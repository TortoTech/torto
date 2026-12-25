//! Shelf file/folder import. The UI only owns selection and progress. The
//! worker scans paths, parses one book at a time and commits the manifest once.
use super::{
    AppLanguage, Icon, LibraryBook, LibraryMetadataUpdate, ShelfFeature, SyncStore, TaskSlot,
    dialog_action_button, navigation_button, paint_icon, palette, prepare_shelf_menu,
};
use crate::async_task::TaskResult;
use crate::library::LibraryImportBatch;
use crate::platform::UserEvent;
use crate::ui::{ActionTipExt as _, dialog_actions, dialog_submit_button};
use egui::{RichText, Vec2};
use rebook_formats::BookFormat;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const GROUPS: [(&str, &[BookFormat]); 8] = {
    use BookFormat::*;
    [
        ("EPUB", &[Epub]),
        ("PDF", &[Pdf]),
        ("MOBI/AZW/AZW3", &[Mobi, Azw, Azw3]),
        ("FB2/FBZ", &[Fb2, Fbz]),
        ("CBZ", &[Cbz]),
        ("TXT", &[Txt]),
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
        GROUPS
            .iter()
            .zip(self.0)
            .any(|((_, group), selected)| selected && group.contains(&format))
    }
}

#[derive(Clone)]
enum Source {
    Files(Arc<[PathBuf]>),
    Folder(PathBuf, Formats),
}

#[derive(Clone)]
enum Request {
    PickFiles,
    PickFolder,
    Import(Source, Arc<AtomicBool>),
}

struct FolderDialog {
    folder: Option<PathBuf>,
    formats: Formats,
}

#[derive(Default)]
pub(super) struct ImportState {
    task: TaskSlot<Request>,
    dialog: Option<FolderDialog>,
    pub(super) saved_formats: Vec<String>,
    progress: Option<(usize, usize, String)>,
    pub(super) deferred_metadata: Vec<LibraryMetadataUpdate>,
    pub(super) deferred_opens: Vec<PathBuf>,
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
    duplicates: usize,
    failed: usize,
    unreadable: usize,
    cancelled: bool,
}

pub(crate) enum Event {
    Picked(Vec<PathBuf>),
    Progress(usize, usize, String),
    Finished(Report),
}

pub(crate) type ShelfImportTaskMessage = TaskResult<Event>;

fn scan(
    root: &Path,
    formats: Formats,
    cancel: &AtomicBool,
    unreadable: &mut usize,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, path = %dir.display(), "cannot scan book directory");
                *unreadable += 1;
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return paths;
            }
            let Ok((entry, kind)) = entry.and_then(|e| e.file_type().map(|kind| (e, kind))) else {
                *unreadable += 1;
                continue;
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
                    Err(_) => {
                        *unreadable += 1;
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
    store: Option<SyncStore>,
    mut progress: impl FnMut(usize, usize, &Path),
) -> Result<Report, String> {
    let mut report = Report::default();
    let paths = match source {
        Source::Files(paths) => paths,
        Source::Folder(root, formats) => {
            scan(&root, formats, cancel, &mut report.unreadable).into()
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
        match batch.add(path) {
            Ok(true) => {}
            Ok(false) => report.duplicates += 1,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "skipping unreadable book");
                report.failed += 1;
            }
        }
    }
    report.cancelled = cancel.load(Ordering::Relaxed);
    if !report.cancelled && !paths.is_empty() {
        progress(paths.len(), paths.len(), Path::new(""));
    }
    report.added = batch.finish().map_err(|e| e.to_string())?;
    if let Some(store) = store {
        for book in &report.added {
            if let Err(error) = store.set_book_present(&book.id, true) {
                tracing::warn!(%error, "failed to register imported book membership");
            }
        }
    }
    Ok(report)
}

impl ImportState {
    pub(super) fn new(saved_formats: Vec<String>) -> Self {
        let mut state = Self::default();
        state.saved_formats = saved_formats;
        state
    }

    pub(super) fn visible(&self) -> bool {
        self.dialog.is_some() || self.task.is_pending()
    }

    pub(super) fn batch_pending(&self) -> bool {
        matches!(self.task.active(), Some(Request::Import(..)))
    }

    pub(super) fn writing(&self) -> bool {
        self.batch_pending() && self.task.pending.is_none()
    }

    pub(super) fn pick_files(&mut self) {
        if !self.visible() {
            self.task.begin(Request::PickFiles);
        }
    }

    fn start(&mut self, source: Source) {
        self.dialog = None;
        self.progress = None;
        self.task
            .begin(Request::Import(source, Arc::new(AtomicBool::new(false))));
    }
}

impl ShelfFeature {
    pub(super) fn spawn_import(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<UserEvent>,
    ) {
        let imports = &mut self.imports;
        if imports.task.pending.is_none() {
            return;
        }
        // Sync may still deliver new books or covers. Wait for its terminal
        // event before snapshotting the manifest, without polling the worker.
        if imports.batch_pending() && self.sync.task.is_pending() {
            return;
        }
        let Some(request) = imports.task.take_pending() else {
            return;
        };
        let id = request.id;
        let proxy = proxy.clone();
        let notify = move |result| {
            let _ = proxy.send_event(UserEvent::ShelfImport(TaskResult { id, result }));
        };
        let worker = match request.payload {
            Request::PickFiles | Request::PickFolder => runtime.spawn(async move {
                let picker = rfd::AsyncFileDialog::new();
                let files = if matches!(request.payload, Request::PickFiles) {
                    picker
                        .add_filter(
                            "E-books",
                            &[
                                "epub", "mobi", "azw", "azw3", "fb2", "fbz", "cbz", "chm", "lit",
                                "txt", "pdf",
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
            Request::Import(source, cancel) => {
                let batch = self.shelf.library.begin_import_batch();
                let store = self.local_store.clone();
                let send = notify.clone();
                runtime.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let mut last = None::<Instant>;
                        run(batch, source, &cancel, store, |done, total, path| {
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
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
                    notify(result.map(Event::Finished));
                })
            }
        };
        imports.task.attach_worker(worker);
    }

    pub(crate) fn complete_import(&mut self, message: ShelfImportTaskMessage) {
        if let Ok(Event::Progress(done, total, name)) = message.result {
            if matches!(
                self.imports.task.in_flight(message.id),
                Some(Request::Import(..))
            ) {
                self.imports.progress = Some((done, total, name));
            }
            return;
        }
        let Some(request) = self.imports.task.complete(message.id) else {
            return;
        };
        match message.result {
            Ok(Event::Picked(paths)) => match request {
                Request::PickFiles if !paths.is_empty() => {
                    self.imports.start(Source::Files(paths.into()))
                }
                Request::PickFolder => {
                    if let Some(folder) = paths.into_iter().next()
                        && let Some(dialog) = &mut self.imports.dialog
                    {
                        dialog.folder = Some(folder);
                    }
                }
                _ => {}
            },
            Ok(Event::Finished(mut report)) => {
                self.imports.progress = None;
                let summary = report.summary(self.language);
                let imported = !report.added.is_empty();
                let failed = !imported && (report.failed != 0 || report.unreadable != 0);
                if imported {
                    self.shelf
                        .library
                        .adopt_imports(std::mem::take(&mut report.added));
                    self.request_file_sync();
                }
                if let Request::Import(Source::Folder(_, formats), _) = request
                    && !report.cancelled
                    && !failed
                    && (report.duplicates != 0 || imported)
                {
                    self.imports.saved_formats = formats.saved();
                    self.persist_shelf_ui_state();
                }
                if failed {
                    self.show_error(summary);
                } else {
                    self.show_notice(summary);
                }
            }
            Err(error) => self.show_error(format!(
                "{}: {error}",
                self.language.text("导入失败", "Import failed")
            )),
            Ok(Event::Progress(..)) => unreachable!(),
        }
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
            for path in std::mem::take(&mut self.imports.deferred_opens) {
                self.open_book(&path);
            }
        }
    }
}

impl Report {
    fn summary(&self, language: AppLanguage) -> String {
        let zh = language.resolved() == AppLanguage::SimplifiedChinese;
        let count = self.added.len();
        if !self.cancelled && count + self.duplicates + self.failed + self.unreadable == 0 {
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
            parts.push(if zh {
                format!("已导入 {count} 本书")
            } else {
                format!("Imported {count} books")
            });
        }
        if self.duplicates > 0 {
            let n = self.duplicates;
            parts.push(if zh {
                format!("跳过 {n} 本重复书籍")
            } else {
                format!("Skipped {n} duplicates")
            });
        }
        if self.failed > 0 {
            let n = self.failed;
            parts.push(if zh {
                format!("{n} 本导入失败")
            } else {
                format!("{n} failed")
            });
        }
        if self.unreadable > 0 {
            let n = self.unreadable;
            parts.push(if zh {
                format!("{n} 项无法访问")
            } else {
                format!("{n} inaccessible entries")
            });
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
    ) {
        egui::Popup::menu(button)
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
                        folder: None,
                        formats: Formats::from_saved(&self.saved_formats),
                    });
                    ui.close();
                }
            });
    }

    pub(super) fn modal(&mut self, ctx: &egui::Context, language: AppLanguage) {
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
                    } else if !self.writing() {
                        ui.label(language.text("正在等待书架同步完成…", "Waiting for library sync…"));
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
                if self.writing() {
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
                self.start(Source::Folder(folder.clone(), dialog.formats));
            }
        }
    }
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
