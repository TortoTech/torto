//! Shelf file/folder import. The UI only owns selection and progress. The
//! worker scans paths, parses one book at a time and commits the manifest once.
mod failures;
use failures::{Failure, FailureDialog};

use super::{
    AppLanguage, Icon, LibraryBook, LibraryMetadataUpdate, ShelfFeature, SyncStore, TaskSlot,
    dialog_action_button, navigation_button, paint_icon, palette, prepare_shelf_menu,
};
use crate::async_task::TaskResult;
use crate::library::{LibraryImportBatch, LocalLibrary};
use crate::sync::BookGroupState;
use crate::ui::{ActionTipExt as _, dialog_actions, dialog_submit_button, selector};
use egui::{RichText, Vec2};
use rebook_app_core::shelf::ImportDestination;
use rebook_formats::BookFormat;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const GROUPS: [(&str, &[BookFormat]); 9] = {
    use BookFormat::*;
    [
        ("EPUB", &[Epub]),
        ("PDF", &[Pdf]),
        ("MOBI/AZW/AZW3", &[Mobi, Azw, Azw3]),
        ("FB2/FBZ", &[Fb2, Fbz]),
        ("CBZ", &[Cbz]),
        ("TXT", &[Txt]),
        ("Markdown", &[Markdown, MarkdownZip]),
        ("CHM", &[Chm]),
        ("LIT", &[Lit]),
    ]
};

#[derive(Clone, Copy)]
struct Formats([bool; GROUPS.len()]);

impl Formats {
    fn from_saved(labels: &[String]) -> Self {
        let mut result = Self(GROUPS.map(|(name, _)| labels.iter().any(|v| v == name)));
        if !result.any() {
            result.0[..2].fill(true);
        }
        result
    }

    fn saved(self) -> Vec<String> {
        GROUPS
            .iter()
            .zip(self.0)
            .filter(|(_, selected)| *selected)
            .map(|((name, _), _)| name.to_string())
            .collect()
    }

    fn any(self) -> bool {
        self.0.contains(&true)
    }

    fn matches(self, path: &Path) -> bool {
        let Some(format) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(BookFormat::from_file_name)
        else {
            return false;
        };
        // Generic archives require explicit file selection. Do not claim
        // arbitrary ZIPs while recursively scanning a user's folders.
        if format == BookFormat::MarkdownZip {
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".zip") && !name.ends_with(".md.zip") && !name.ends_with(".markdown.zip") {
                return false;
            }
        }
        GROUPS
            .iter()
            .zip(self.0)
            .any(|((_, group), selected)| selected && group.contains(&format))
    }
}

#[derive(Clone)]
enum Source {
    Files(Arc<[PathBuf]>),
    Folder(PathBuf, Formats, Option<ImportDestination>),
}

#[derive(Clone)]
enum Request {
    PickFiles,
    PickFolder,
    CreateGroup(String),
    Import(Source, Arc<AtomicBool>),
}

struct FolderDialog {
    folder: Option<PathBuf>,
    formats: Formats,
    destination: Option<ImportDestination>,
}

#[derive(Default)]
pub(super) struct ImportState {
    task: TaskSlot<Request>,
    dialog: Option<FolderDialog>,
    problem: Option<FailureDialog>,
    pub(super) saved_formats: Vec<String>,
    progress: Option<(usize, usize, String)>,
    pub(super) deferred_metadata: Vec<LibraryMetadataUpdate>,
    pub(super) deferred_opens: Vec<(PathBuf, super::OpenTarget)>,
    pub(super) deferred_removals: Vec<String>,
    queue: VecDeque<(u64, Commit)>,
    writer: Option<u64>,
    sync_done: Option<super::SyncTaskMessage>,
}

impl Drop for ImportState {
    fn drop(&mut self) {
        if let Some(Request::Import(_, cancel)) = self.task.active() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
pub(crate) struct Report {
    added: Vec<LibraryBook>,
    destination: Option<ImportDestination>,
    group_failed: bool,
    duplicates: usize,
    failures: Vec<Failure>,
    unreadable: usize,
    cancelled: bool,
}

pub(crate) enum Event {
    Picked(Vec<PathBuf>),
    GroupCreated(BookGroupState),
    Progress(usize, usize, String),
    Ready(Commit),
    Committed(Result<Published, String>),
}

pub(crate) type ShelfImportTaskMessage = TaskResult<Event>;

// Only ready-to-publish changes enter this queue. No network, book parsing
// or file scanning happens while a worker owns the manifest.
pub(crate) enum Commit {
    Local(LibraryImportBatch, Report),
    Download(LibraryImportBatch, PathBuf, u64),
    Cover(String, tempfile::TempPath),
}

pub(crate) enum Published {
    Local(Report),
    Download(Vec<LibraryBook>, u64),
    Cover(String),
}

impl Commit {
    pub(super) fn stage_cover(root: &Path, id: String, bytes: &[u8]) -> std::io::Result<Self> {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(bytes)?;
        Ok(Self::Cover(id, file.into_temp_path()))
    }

    fn publish(
        self,
        root: &Path,
        store: Option<SyncStore>,
        settings: &crate::sync::SyncSettings,
    ) -> crate::library::LibraryResult<Published> {
        match self {
            Self::Local(batch, mut report) => {
                let staged = batch.staged_books().len();
                report.added = batch.finish()?;
                report.duplicates += staged - report.added.len();
                if !report.added.is_empty() {
                    // Only the final commit knows which books were new. A cloud
                    // download may have published a duplicate during the scan.
                    if let Some(store) = &store {
                        let ids = report.added.iter().map(|b| b.id.as_str());
                        if let Err(error) = store.set_books_present(ids, true) {
                            tracing::warn!(%error, "failed to register imported book membership");
                        }
                    }
                    if let Some(target) = &report.destination {
                        let ids: Vec<_> = report.added.iter().map(|b| b.id.clone()).collect();
                        if let Err(error) = target.apply(store.as_ref(), &ids) {
                            tracing::warn!(%error, "failed to apply import destination");
                            report.group_failed = true;
                        }
                    }
                }
                Ok(Published::Local(report))
            }
            Self::Download(batch, cache_path, total) => {
                // A removal can land after the cloud download was planned.
                let removed = if let Some(store) = &store {
                    store.is_locally_removed(&batch.staged_books()[0].id)?
                } else {
                    false
                };
                let added = if removed { Vec::new() } else { batch.finish()? };
                std::fs::remove_file(cache_path).ok();
                Ok(Published::Download(added, total))
            }
            Self::Cover(id, path) => {
                LocalLibrary::store_missing_cover_from(root, &id, &std::fs::read(path)?)?;
                crate::sync::acknowledge_downloaded_cover(settings, &id)?;
                Ok(Published::Cover(id))
            }
        }
    }
}

fn scan(
    root: &Path,
    formats: Formats,
    cancel: &AtomicBool,
    report: &mut Report,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if rebook_formats::is_epub_directory(&dir) {
            if formats.matches(&dir) {
                paths.push(dir);
            }
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, path = %dir.display(), "cannot scan book directory");
                report.inaccessible(&dir, &error);
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return paths;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    report.inaccessible(&dir, &error);
                    continue;
                }
            };
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    report.inaccessible(&entry.path(), &error);
                    continue;
                }
            };
            // Never descend through a link, including Windows junctions.
            if kind.is_symlink() {
                continue;
            }
            #[cfg(windows)]
            if kind.is_dir() {
                use std::os::windows::fs::MetadataExt;
                match entry.metadata() {
                    Ok(m) if m.file_attributes() & 0x400 != 0 => continue,
                    Err(error) => {
                        report.inaccessible(&entry.path(), &error);
                        continue;
                    }
                    _ => {}
                }
            }
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && formats.matches(&entry.path()) {
                paths.push(entry.path());
            }
        }
    }
    paths
}

fn run(
    mut batch: LibraryImportBatch,
    source: Source,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize, &Path),
) -> Commit {
    let mut report = Report::default();
    let paths = match source {
        Source::Files(paths) => paths,
        Source::Folder(root, formats, destination) => {
            report.destination = destination;
            scan(&root, formats, cancel, &mut report).into()
        }
    };
    for (index, path) in paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(index, paths.len(), path);
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match batch.add_cancellable(path, || cancel.load(Ordering::Relaxed)) {
            Err(_) if cancel.load(Ordering::Relaxed) => break,
            Ok(true) => {}
            Ok(false) => report.duplicates += 1,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "skipping unreadable book");
                report.failures.push(Failure::book(path, index + 1, error.as_ref()));
            }
        }
    }
    report.log_failures();
    report.cancelled = cancel.load(Ordering::Relaxed);
    if !report.cancelled && !paths.is_empty() {
        progress(paths.len(), paths.len(), Path::new(""));
    }
    Commit::Local(batch, report)
}

impl ImportState {
    pub(super) fn new(saved_formats: Vec<String>) -> Self {
        let mut state = Self::default();
        state.saved_formats = saved_formats;
        state
    }

    pub(super) fn visible(&self) -> bool {
        self.problem.is_some() || self.dialog.is_some() || self.task.is_pending()
    }

    pub(super) fn batch_pending(&self) -> bool {
        matches!(self.task.active(), Some(Request::Import(..)))
    }

    pub(super) fn writing(&self) -> bool {
        self.writer.is_some()
    }

    pub(super) fn has_commits(&self, id: u64) -> bool {
        self.writer == Some(id) || self.queue.iter().any(|(pending, _)| *pending == id)
    }

    pub(super) fn defer_sync(&mut self, message: super::SyncTaskMessage) {
        self.sync_done = Some(message);
    }

    pub(super) fn invalidate_sync(&mut self) {
        self.sync_done = None;
    }

    fn enqueue(&mut self, id: u64, job: Commit) {
        // A user import only waits for the current local disk write, even if a
        // large sync has already delivered a queue of downloaded books.
        if matches!(job, Commit::Local(..)) {
            self.queue.push_front((id, job));
        } else {
            self.queue.push_back((id, job));
        }
    }

    pub(super) fn create_group(&mut self, name: &str) -> bool {
        if self.dialog.is_none() || self.task.is_pending() {
            return false;
        }
        self.task.begin(Request::CreateGroup(name.to_owned()));
        true
    }

    pub(super) fn pick_files(&mut self) {
        if !self.visible() {
            self.task.begin(Request::PickFiles);
        }
    }

    fn start(&mut self, source: Source) {
        self.dialog = None;
        self.problem = None;
        self.progress = None;
        self.task
            .begin(Request::Import(source, Arc::new(AtomicBool::new(false))));
    }
}

impl ShelfFeature {
    pub(super) fn spawn_import(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        send: impl Fn(ShelfImportTaskMessage) + Send + Clone + 'static,
    ) {
        self.spawn_commit(runtime, send.clone());
        let imports = &mut self.imports;
        let Some(request) = imports.task.take_pending() else {
            return;
        };
        let id = request.id;
        let notify = move |result| send(TaskResult { id, result });
        let worker = match request.payload {
            Request::PickFiles | Request::PickFolder => runtime.spawn(async move {
                let picker = rfd::AsyncFileDialog::new();
                let files = if matches!(request.payload, Request::PickFiles) {
                    picker
                        .add_filter(
                            "E-books",
                            &[
                                "epub", "mobi", "azw", "azw3", "fb2", "fbz", "cbz", "chm", "lit",
                                "txt", "md", "markdown", "mdz", "zip", "pdf",
                            ],
                        )
                        .pick_files()
                        .await
                        .unwrap_or_default()
                } else {
                    picker.pick_folder().await.into_iter().collect()
                };
                notify(Ok(Event::Picked(
                    files.into_iter().map(|f| f.path().to_owned()).collect(),
                )));
            }),
            Request::CreateGroup(name) => {
                let store = self.local_store.clone();
                runtime.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let store = store.ok_or_else(|| "Local reading database unavailable".to_owned())?;
                        store.create_book_group(&name).map_err(|e| e.to_string())
                    }).await.map_err(|e| e.to_string()).and_then(|r| r);
                    notify(result.map(Event::GroupCreated));
                })
            }
            Request::Import(source, cancel) => {
                let batch = self.shelf.library.begin_import_batch();
                let send = notify.clone();
                runtime.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let mut last = None::<Instant>;
                        run(batch, source, &cancel, |done, total, path| {
                            if done == total
                                || last.is_none_or(|at| at.elapsed() >= Duration::from_millis(80))
                            {
                                let name = path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned();
                                send(Ok(Event::Progress(done, total, name)));
                                last = Some(Instant::now());
                            }
                        })
                    })
                    .await
                    .map_err(|e| e.to_string());
                    notify(result.map(Event::Ready));
                })
            }
        };
        imports.task.attach_worker(worker);
    }

    fn spawn_commit(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        send: impl Fn(ShelfImportTaskMessage) + Send + Clone + 'static,
    ) {
        if self.imports.writing() {
            return;
        }
        while let Some((id, job)) = self.imports.queue.pop_front() {
            if self.imports.task.in_flight(id).is_none() && self.sync.task.in_flight(id).is_none() {
                // The account or task was replaced. Clean staging files off the UI thread.
                runtime.spawn_blocking(move || drop(job));
                continue;
            }
            self.imports.writer = Some(id);
            let root = self.shelf.library.root().to_owned();
            let settings = self.sync.settings.clone();
            let store = self.local_store.clone();
            runtime.spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    job.publish(&root, store, &settings)
                        .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                send(TaskResult {
                    id,
                    result: Ok(Event::Committed(result)),
                });
            });
            break;
        }
    }

    fn committed(&mut self, id: u64, result: Result<Published, String>) {
        if self.imports.writer != Some(id) {
            return;
        }
        self.imports.writer = None;
        // A committed local file remains valid if the user switched accounts
        // mid-write, but its progress/error must not affect the new sync.
        let current = self.sync.task.in_flight(id).is_some();
        match result {
            Ok(Published::Local(report)) => {
                if let Some(request) = self.imports.task.complete(id) {
                    self.finish_local(request, report);
                }
            }
            Ok(Published::Download(added, total)) => {
                if !added.is_empty() {
                    self.shelf.library.adopt_imports(added);
                    self.refresh_read_activity();
                }
                if current {
                    self.sync.button.book_ready(total);
                }
            }
            Ok(Published::Cover(book_id)) => {
                self.shelf.library.adopt_cover(&book_id);
                self.view_cache.list = None;
                self.pane.covers.remove(&book_id);
            }
            Err(error) => self.import_failed(id, error),
        }
        self.apply_deferred_library_changes();
        if let Some(message) = self.imports.sync_done.take() {
            self.complete_sync(message);
        }
    }

    fn import_failed(&mut self, id: u64, error: String) {
        if self.sync.task.in_flight(id).is_some() {
            self.sync.import_error = Some(format!(
                "{}: {error}",
                self.language
                    .text("导入云端书籍失败", "Failed to import a cloud book")
            ));
        } else if let Some(request) = self.imports.task.complete(id) {
            self.imports.progress = None;
            if let Request::CreateGroup(name) = request {
                self.shelf.group_dialog = Some(super::GroupDialogState::Create { name });
                self.show_error(error);
            } else {
                self.imports.problem = Some(FailureDialog::batch(self.language, &request, error));
            }
        }
    }

    pub(crate) fn complete_import(&mut self, message: ShelfImportTaskMessage) {
        let id = message.id;
        match message.result {
            Err(error) => self.import_failed(id, error),
            Ok(Event::Ready(job)) => self.imports.enqueue(id, job),
            Ok(Event::Committed(result)) => self.committed(id, result),
            Ok(Event::Progress(done, total, name)) => {
                if matches!(self.imports.task.in_flight(id), Some(Request::Import(..))) {
                    self.imports.progress = Some((done, total, name));
                }
            }
            Ok(Event::GroupCreated(group)) => {
                if let Some(Request::CreateGroup(_)) = self.imports.task.complete(id)
                    && let Some(dialog) = &mut self.imports.dialog
                {
                    dialog.destination = Some((&group).into());
                    if !self.shelf.groups.iter().any(|g| g.id == group.id) {
                        self.shelf.groups.push(group);
                    }
                    self.refresh_read_activity();
                }
            }
            Ok(Event::Picked(paths)) => match self.imports.task.complete(id) {
                Some(Request::PickFiles) if !paths.is_empty() => {
                    self.imports.start(Source::Files(paths.into()))
                }
                Some(Request::PickFolder) => {
                    if let Some(folder) = paths.into_iter().next()
                        && let Some(dialog) = &mut self.imports.dialog
                    {
                        dialog.folder = Some(folder);
                    }
                }
                _ => {}
            },
        }
    }

    fn finish_local(&mut self, request: Request, mut report: Report) {
        self.imports.progress = None;
        let summary = report.summary(self.language);
        let imported = !report.added.is_empty();
        let failed = !report.failures.is_empty();
        if imported {
            if !report.group_failed {
                match &report.destination {
                    Some(ImportDestination::Group { id, .. }) => {
                        self.shelf.book_groups.extend(report.added.iter().map(|b| (b.id.clone(), id.clone())));
                    }
                    Some(ImportDestination::ToRead) => {
                        self.shelf.to_read_book_ids.extend(report.added.iter().map(|b| b.id.clone()));
                    }
                    Some(ImportDestination::Finished) => {
                        self.sync.schedule.request(super::SyncMode::Full { force_statistics: true });
                    }
                    None => {}
                }
            }
            self.shelf
                .library
                .adopt_imports(std::mem::take(&mut report.added));
            self.request_file_sync();
        }
        if let Request::Import(Source::Folder(_, formats, _), _) = &request
            && !report.cancelled
            && (!failed || imported)
            && (report.duplicates != 0 || imported)
        {
            self.imports.saved_formats = formats.saved();
            self.persist_shelf_ui_state();
        }
        if failed {
            self.imports.problem = Some(FailureDialog::new(self.language, &request, summary, report.failures));
        } else if report.group_failed {
            self.show_error(summary);
        } else {
            self.show_notice(summary);
        }
    }

    fn apply_deferred_library_changes(&mut self) {
        // Apply edits arriving from independent reader windows after the
        // batch's manifest has been adopted, even on cancellation or error.
        if !self.imports.writing() {
            let updates = std::mem::take(&mut self.imports.deferred_metadata);
            if !updates.is_empty() {
                match self.shelf.library.update_metadata_batch(&updates) {
                    Ok(true) => self.refresh_read_activity(),
                    Ok(false) => {}
                    Err(error) => self.show_error(error.to_string()),
                }
            }
            for id in std::mem::take(&mut self.imports.deferred_removals) {
                self.remove_book(&id);
            }
            for (path, target) in std::mem::take(&mut self.imports.deferred_opens) {
                self.open_book_at(&path, target);
            }
        }
    }
}

impl Report {
    fn summary(&self, language: AppLanguage) -> String {
        let zh = matches!(language.resolved(), AppLanguage::SimplifiedChinese | AppLanguage::TraditionalChinese);
        let count = self.added.len();
        if !self.cancelled && count + self.duplicates + self.failures.len() == 0 {
            return language
                .text(
                    "未找到符合所选格式的书籍",
                    "No books match the selected formats",
                )
                .into();
        }
        let mut parts = Vec::new();
        if self.cancelled {
            parts.push(language.text("已取消导入", "Import cancelled").to_owned());
        }
        if count > 0 {
            // The summary is included in error feedback, so keep group names
            // out of failure drafts.
            if let Some(target) = &self.destination && !self.group_failed && self.failures.is_empty() {
                parts.push(language.text("已导入 {n} 本至「{n}」", "Imported {n} books into “{n}”")
                    .replacen("{n}", &count.to_string(), 1).replacen("{n}", destination_label(target, language), 1));
            } else {
                parts.push(language.text("已导入 {n} 本", "Imported {n} books").replace("{n}", &count.to_string()));
            }
            if self.group_failed {
                parts.push(language.text("书籍已导入书架，但未能加入分组。", "Could not add the imported books to the group. They are still in your library.").to_owned());
            }
        }
        if self.duplicates > 0 {
            let n = self.duplicates;
            parts.push(language.text("重复 {n} 本", "Skipped {n} duplicates").replace("{n}", &n.to_string()));
        }
        let n = self.failures.len() - self.unreadable;
        if n > 0 {
            parts.push(language.text("失败 {n} 本", "{n} failed").replace("{n}", &n.to_string()));
        }
        if self.unreadable > 0 {
            let n = self.unreadable;
            parts.push(language.text("{n} 项无法访问", "{n} inaccessible entries").replace("{n}", &n.to_string()));
        }
        parts.join(if zh { "，" } else { ", " })
    }
}

impl ImportState {
    pub(super) fn menu(
        &mut self,
        button: &egui::Response,
        language: AppLanguage,
        shortcut: &crate::preferences::ShortcutBindings,
        shelf: Option<&super::ShelfState>,
    ) {
        egui::Popup::menu(button)
            .align(egui::emath::RectAlign::BOTTOM_END)
            .gap(5.0)
            .frame(crate::ui::popup_frame(&button.ctx.global_style(), 1.0))
            .show(|ui| {
                let file = language.text("从本地文件导入", "Import from files");
                let folder = language.text("从文件夹导入", "Import from folder");
                let font = egui::TextStyle::Body.resolve(ui.style());
                let width = [file, folder]
                    .map(|s| {
                        ui.painter()
                            .layout_no_wrap(s.into(), font.clone(), palette().text)
                            .size()
                            .x
                            + 54.0
                    })
                    .into_iter()
                    .fold(180.0_f32, f32::max);
                prepare_shelf_menu(ui, width);
                if navigation_button(ui, Icon::File, file, false)
                    .action_tip(crate::ui::ActionTip::shortcut(file, shortcut))
                    .clicked()
                {
                    self.pick_files();
                    ui.close();
                }
                if navigation_button(ui, Icon::Folder, folder, false).clicked() {
                    self.dialog = Some(FolderDialog {
                        destination: shelf.and_then(|s| match &s.active_filter {
                            super::ShelfFilter::ToRead => Some(ImportDestination::ToRead),
                            super::ShelfFilter::Finished => Some(ImportDestination::Finished),
                            super::ShelfFilter::Group(id) => s.groups.iter().find(|g| &g.id == id).map(Into::into),
                            super::ShelfFilter::All => None,
                        }),
                        folder: None,
                        formats: Formats::from_saved(&self.saved_formats),
                    });
                    ui.close();
                }
            });
    }

    pub(super) fn modal(
        &mut self,
        ctx: &egui::Context,
        language: AppLanguage,
        groups: &[BookGroupState],
        group_dialog: &mut Option<super::GroupDialogState>,
    ) {
        if !self.batch_pending() && self.dialog.is_none() {
            return;
        }
        let area = crate::ui::overlay_rect(ctx);
        let width = (area.width() - 68.0).clamp(180.0, 460.0);
        let p = palette();
        let mut pick = false;
        let mut submit = false;
        let mut cancel = false;
        let busy = self.task.is_pending();
        let modal = crate::ui::modal(ctx, egui::Id::unique("shelf-import"), 0.42)
            .frame(egui::Frame::new().fill(p.surface).stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(12).inner_margin(egui::Margin::symmetric(22, 18)))
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                let title = if self.dialog.is_some() {
                    language.text("从文件夹导入", "Import from folder")
                } else {
                    language.text("正在导入书籍", "Importing books")
                };
                ui.label(RichText::new(title).size(crate::ui::scaled_font_size(17.0)).strong().color(p.text));
                if let Some(dialog) = &mut self.dialog {
                    egui::ScrollArea::vertical().auto_shrink([false, true])
                        .max_height((area.height() - 160.0).max(90.0))
                        .show(ui, |ui| {
                            ui.add_enabled_ui(!busy, |ui| {
                                ui.label(RichText::new(language.text("文件夹", "Folder")).color(p.muted));
                                pick = folder_button(ui, dialog.folder.as_deref(), language);
                                ui.add_space(4.0);
                                ui.label(RichText::new(language.text("文件格式", "File formats")).color(p.muted));
                                let n = if ui.available_width() < crate::ui::scaled_font_size(320.0) { 1 } else { 2 };
                                for (row, formats) in GROUPS.chunks(n).enumerate() {
                                    ui.columns(n, |cols| {
                                        for (column, (label, _)) in formats.iter().enumerate() {
                                            cols[column].checkbox(&mut dialog.formats.0[row * n + column], *label)
                                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        }
                                    });
                                }
                                ui.add_space(4.0);
                                if group_selector(ui, language, groups, &mut dialog.destination) {
                                    *group_dialog = Some(super::GroupDialogState::Create { name: String::new() });
                                }
                                ui.add_space(2.0);
                                ui.label(RichText::new(language.text(
                                    "将扫描所选文件夹及其所有子文件夹，导入所有符合所选格式的书籍。",
                                    "Books in the selected formats will be imported from this folder and all its subfolders."
                                )).color(p.muted).size(crate::ui::scaled_font_size(12.0)));
                            });
                        });
                    let valid = !busy && dialog.folder.is_some() && dialog.formats.any();
                    dialog_actions(ui, |ui| {
                        submit = dialog_submit_button(ui, language.text("导入","Import"), valid, false).clicked();
                        cancel = dialog_action_button(ui, language.text("取消", "Cancel"), false).clicked();
                    });
                } else if let Some(Request::Import(source, stop)) = self.task.active() {
                    let stopping = stop.load(Ordering::Relaxed);
                    let finalizing = self.progress.as_ref().is_some_and(|(done, total, _)| done == total);
                    if stopping {
                        ui.label(language.text("正在取消…", "Cancelling…"));
                    } else if let Some((done, total, name)) = &self.progress {
                        ui.add(egui::ProgressBar::new(*done as f32 / *total as f32)
                            .desired_width(width).desired_height(7.0).fill(p.accent));
                        ui.label(format!("{done} / {total}"));
                        let label = if finalizing { language.text("正在保存…", "Saving…") } else { name };
                        ui.add(egui::Label::new(RichText::new(label).color(p.muted)).truncate());
                    } else if matches!(source, Source::Folder(..)) {
                        ui.label(language.text("正在扫描文件夹…", "Scanning folder…"));
                    } else {
                        ui.label(language.text("正在准备导入…", "Preparing import…"));
                    }
                    dialog_actions(ui, |ui| {
                        cancel = ui.add_enabled_ui(!stopping && !finalizing, |ui| {
                            dialog_action_button(ui, language.text("取消", "Cancel"), false)
                        }).inner.clicked();
                    });
                }
            });
        if let Some(Request::Import(_, stop)) = self.task.active() {
            if cancel || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                if self.task.pending.is_none() {
                    stop.store(true, Ordering::Relaxed);
                } else {
                    self.task.cancel();
                }
                ctx.request_repaint();
            }
        } else if !busy {
            if cancel || modal.should_close() {
                self.dialog = None;
            } else if pick {
                self.task.begin(Request::PickFolder);
            } else if submit
                && let Some(dialog) = &self.dialog
                && let Some(folder) = &dialog.folder
                && dialog.formats.any()
            {
                self.start(Source::Folder(folder.clone(), dialog.formats, dialog.destination.clone()));
            }
        }
    }
}

fn destination_label(target: &ImportDestination, language: AppLanguage) -> &str {
    match target {
        ImportDestination::ToRead => language.text("待读", "To Read"),
        ImportDestination::Finished => language.text("已读完", "Finished"),
        ImportDestination::Group { name, .. } => name,
    }
}

fn group_selector(
    ui: &mut egui::Ui,
    language: AppLanguage,
    groups: &[BookGroupState],
    selected: &mut Option<ImportDestination>,
) -> bool {
    let title = language.text("导入分组", "Import into group");
    let none = language.text("不分组", "No group");
    if let Some(ImportDestination::Group { id, name }) = selected
        && let Some(group) = groups.iter().find(|g| g.id == *id)
        && *name != group.name
    {
        name.clone_from(&group.name);
    }
    let mut create = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).color(palette().muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let width = ui.available_width().min(crate::ui::interface_size(180.0));
            let name = selected.as_ref().map_or(none, |target| destination_label(target, language));
            let button = selector::button(ui, title, name, Some(width));
            selector::menu(&button, width.max(210.0), |ui| {
                if selector::option(ui, none, selected.is_none()).clicked() {
                    *selected = None;
                }
                for target in [ImportDestination::ToRead, ImportDestination::Finished] {
                    if selector::option(ui, destination_label(&target, language), selected.as_ref() == Some(&target)).clicked() {
                        *selected = Some(target);
                    }
                }
                if !groups.is_empty() {
                    ui.separator();
                }
                let row_height = selector::option_height(ui);
                egui::ScrollArea::vertical().max_height(row_height * 5.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, row_height, groups.len(), |ui, rows| {
                        for group in &groups[rows] {
                            let current = matches!(selected, Some(ImportDestination::Group { id, .. }) if *id == group.id);
                            if selector::option(ui, &group.name, current).clicked() {
                                *selected = Some(group.into());
                            }
                        }
                    });
                ui.separator();
                create = navigation_button(ui, Icon::Plus, language.text("新建分组", "New group"), false).clicked();
                if create { ui.close(); }
            });
        });
    });
    create
}

fn folder_button(ui: &mut egui::Ui, path: Option<&Path>, language: AppLanguage) -> bool {
    let p = palette();
    let font = egui::TextStyle::Body.resolve(ui.style());
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), (font.size + 18.0).max(36.0)),
        egui::Sense::click(),
    );
    let painter = ui.painter();
    painter.rect(
        rect,
        8,
        p.surface.blend(crate::ui::action_fill(&response, false)),
        egui::Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    paint_icon(
        ui,
        egui::Rect::from_center_size(rect.left_center() + Vec2::new(19.0, 0.0), Vec2::splat(16.0)),
        Icon::Folder,
        p.muted,
    );
    let full = path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| language.text("选择一个文件夹", "Choose a folder").into());
    let color = if path.is_some() { p.text } else { p.muted };
    let max_width = (rect.width() - 48.0).max(1.0);
    let text = middle_ellipsis(&full, |s| {
        painter
            .layout_no_wrap(s.to_owned(), font.clone(), color)
            .size()
            .x
            <= max_width
    });
    painter.with_clip_rect(rect.shrink(4.0)).text(
        rect.left_center() + Vec2::new(36.0, 0.0),
        egui::Align2::LEFT_CENTER,
        &text,
        font,
        color,
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let response = if text != full {
        response.action_tip(full.as_str())
    } else {
        response
    };
    response.clicked()
}

fn middle_ellipsis(full: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(full) {
        return full.to_owned();
    }
    let chars = full.chars().collect::<Vec<_>>();
    let shortened = |n: usize| {
        chars[..n / 2]
            .iter()
            .copied()
            .chain(['…'])
            .chain(chars[chars.len() - n.div_ceil(2)..].iter().copied())
            .collect::<String>()
    };
    let (mut lo, mut hi) = (0, chars.len());
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if fits(&shortened(mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    shortened(lo)
}

#[cfg(test)]
mod tests;
