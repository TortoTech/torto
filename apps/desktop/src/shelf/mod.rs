mod background;
mod chrome;
mod list;
mod selection;
mod sidebar;
pub(crate) mod covers;
mod import;
mod opening;
mod opening_view;
#[cfg(test)]
pub(crate) use opening_view::OpeningShell;
mod reading_activity;
mod sync_button;
mod sync_monitor;
mod sync_schedule;

pub(crate) use opening::{OpenHeaderMessage, OpenTaskMessage};
pub(crate) use sync_monitor::SyncCheckMessage;

use crate::ui::ActionTipExt as _;
use background::BackgroundJob;
use reading_activity::ReadingActivity;

use sync_schedule::SyncSchedule;

pub(crate) use sync_button::SyncButtonState;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, RichText, TextureHandle, Vec2};
use peniko::Blob;
use rebook_app_core::shelf::{self, BookOrder, Filter, Order};

use crate::async_task::{TaskResult, TaskSlot};
use crate::library::{LibraryBook, LibraryMetadataUpdate, LocalLibrary};
use crate::platform::{FileReveal, RevealError};
use crate::preferences::{self, AppLanguage};
use crate::reader::{BookDisplayMetadata, DesktopReader};
use crate::settings::AppliedSettings;
use crate::sync::{
    LocalSyncBook, SyncMode, SyncProgress, SyncReport, SyncSettings, SyncStage, SyncStore,
    append_sync_log, format_error_chain, run_sync,
};
use crate::ui::{
    Icon, ToastKind, dialog_action_button, dialog_danger_button, icon, icon_button, paint_icon,
    navigation_button, navigation_row, palette, show_toast,
};

const NOTICE_AUTO_DISMISS_DELAY: Duration = Duration::from_secs(3);
const SHELF_SCROLLBAR_GUTTER: f32 = 16.0;
const CARD_WIDTH: f32 = 180.0;
const CARD_HEIGHT: f32 = 300.0;
const COVER_INSET: i8 = 10;
const COVER_WIDTH: f32 = 160.0;
const COVER_HEIGHT: f32 = 228.0;
const BOOK_SELECTION_HOLD: Duration = Duration::from_millis(500);
const COVER_RADIUS: egui::CornerRadius = egui::CornerRadius {
    nw: 1,
    sw: 1,
    ne: 5,
    se: 5,
};

fn sync_progress_log(progress: &SyncProgress) -> Option<String> {
    match progress {
        SyncProgress::Stage {
            stage,
            completed,
            total,
        } if *completed == 0 || *completed == *total => {
            Some(format!("sync stage={stage:?} progress={completed}/{total}"))
        }
        SyncProgress::Downloaded {
            completed, total, ..
        } => Some(format!("sync downloaded_book progress={completed}/{total}")),
        SyncProgress::Stage { .. } => None,
        SyncProgress::CoverDownloaded { .. } => None,
    }
}

/// These resources are tied to one opening task and one egui texture namespace.
/// The library, sync engine and shelf navigation remain process-wide.
#[derive(Default)]
pub(crate) struct ReaderPane {
    opening: opening::Opening,
    pending_reader: Option<DesktopReader>,
    covers: covers::CoverCache,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OpenTarget {
    #[default]
    CurrentWindow,
    NewWindow,
}

pub(crate) struct ShelfFeature {
    launches: VecDeque<(LibraryBook, OpenTarget)>,
    default_target: OpenTarget,
    new_window_mouse: Vec<crate::preferences::BookMouseShortcut>,
    new_window_keys: crate::preferences::ShortcutBindings,
    open_books: BTreeSet<String>,
    statistics: crate::statistics::Page,
    shelf: ShelfState,
    imports: import::ImportState,
    pane: Box<ReaderPane>,
    pub(crate) reader_ui: crate::reader::chrome::ReaderUiPreferences,
    /// Book most recently handed to the reader. Reading activity is refreshed
    /// asynchronously, so on return the shelf cannot yet re-derive the
    /// highlight from the order without lagging one book behind.
    last_opened_book_id: Option<String>,
    reader_fonts: Arc<[Blob<u8>]>,
    local_store: Option<SyncStore>,
    sync: SyncUiState,
    language: AppLanguage,
    search_shortcut: crate::preferences::ShortcutBindings,
    import_books_shortcut: crate::preferences::ShortcutBindings,
    return_to_shelf_shortcut: crate::preferences::ShortcutBindings,
    shelf_forward_shortcut: crate::preferences::ShortcutBindings,
    open_settings_shortcut: crate::preferences::ShortcutBindings,
    open_feedback_shortcut: crate::preferences::ShortcutBindings,
    settings_requested: bool,
    feedback_requested: Option<String>,
    read_activity: ReadingActivity,
    view_cache: ShelfViewCache,
    refresh_generation: u64,
    refresh_requested: bool,
    refresh_job: BackgroundJob<(u64, Result<ShelfSnapshot, String>)>,
    cover_job: BackgroundJob<Vec<(String, Vec<u8>)>>,
    publication_info: list::PublicationCache,
    shelf_edits: VecDeque<ShelfEdit>,
    shelf_edit_job: BackgroundJob<(ShelfEdit, Result<(), String>)>,
    pending_reveal: Option<PathBuf>,
    reveal_job: BackgroundJob<FileReveal>,
    legacy_to_read: Vec<String>,
    cover_attempts: std::collections::HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ShelfFilter {
    All,
    Finished,
    ToRead,
    Group(String),
}

// One result per shelf, never a history of previous searches. An active frame
// can finish rendering its snapshot even when a card action changes the library.
#[derive(Default)]
struct ShelfViewCache {
    list: Option<Arc<ShelfList>>,
    counts: Option<Arc<ShelfCounts>>,
}

#[derive(Default)]
struct ShelfCounts {
    finished: usize,
    to_read: usize,
    groups: HashMap<String, usize>,
}

struct ShelfList {
    query: String,
    filter: ShelfFilter,
    books: Vec<LibraryBook>,
    positions: HashMap<String, usize>,
}

impl ShelfViewCache {
    fn list(
        &mut self,
        query: &str,
        filter: &ShelfFilter,
        build: impl FnOnce(&str) -> Vec<LibraryBook>,
    ) -> Arc<ShelfList> {
        let query = query.trim();
        if let Some(list) = &self.list
            && list.query == query
            && &list.filter == filter
        {
            return Arc::clone(list);
        }
        let books = build(&query.to_lowercase());
        let positions = books
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id.clone(), i))
            .collect();
        let list = Arc::new(ShelfList {
            query: query.to_owned(),
            filter: filter.clone(),
            books,
            positions,
        });
        self.list = Some(Arc::clone(&list));
        list
    }
}

impl ShelfFilter {
    fn from_stored(value: &str) -> Self {
        match value {
            "finished" => Self::Finished,
            "to_read" => Self::ToRead,
            other => other
                .strip_prefix("group:")
                .map(|id| Self::Group(id.to_owned()))
                .unwrap_or(Self::All),
        }
    }

    fn to_stored(&self) -> String {
        match self {
            Self::All => "all".into(),
            Self::Finished => "finished".into(),
            Self::ToRead => "to_read".into(),
            Self::Group(id) => format!("group:{id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShelfNavEntry {
    Shelf(ShelfFilter),
    Statistics,
}

struct ShelfState {
    library: LocalLibrary,
    query: String,
    notice: Option<String>,
    notice_dismiss_at: Option<Instant>,
    error: Option<String>,
    error_dismiss_at: Option<Instant>,
    remove_confirmation: Option<ShelfRemoveConfirmation>,
    selected_book_id: Option<String>,
    focus_selected_book: bool,
    groups: Vec<crate::sync::BookGroupState>,
    book_groups: HashMap<String, String>,
    to_read_book_ids: BTreeSet<String>,
    active_filter: ShelfFilter,
    // Only offsets for the current query, never book lists, textures or scroll animations.
    scroll_offsets: HashMap<ShelfFilter, [f32; 2]>,
    restore_scroll: bool,
    sidebar_expanded: bool,
    list_view: bool,
    overlay_open: bool,
    selected_book_ids: std::collections::BTreeSet<String>,
    ignore_book_release: Option<egui::Id>,
    group_dialog: Option<GroupDialogState>,
    batch_remove_confirmation: Option<Vec<String>>,
    nav_history: Vec<ShelfNavEntry>,
    nav_cursor: usize,
}

#[derive(Clone, Debug)]
enum GroupDialogState {
    Create { name: String },
    Rename { id: String, name: String },
    Delete { id: String, name: String },
}

struct SyncUiState {
    settings: SyncSettings,
    password: String,
    task: TaskSlot<SyncTask>,
    button: SyncButtonState,
    schedule: SyncSchedule,
    import_error: Option<String>,
    monitor: sync_monitor::SyncMonitor,
}

struct ShelfSnapshot {
    statistics: crate::statistics::Page,
    activity: HashMap<String, u64>,
    metadata: Vec<LibraryMetadataUpdate>,
    to_read: Option<BTreeSet<String>>,
    groups: Option<ShelfGroups>,
}

struct ShelfGroups {
    list: Vec<crate::sync::BookGroupState>,
    assignments: HashMap<String, String>,
}

enum ShelfEdit {
    SavePreferences(preferences::ShelfUiState),
    MigrateToRead(Vec<String>),
    ToRead(Vec<String>, bool),
    Finished(Vec<String>, bool),
    Group(Vec<String>, Option<String>),
    EditGroup(GroupDialogState),
}

impl ShelfEdit {
    fn apply(&self, store: Option<&SyncStore>) -> Result<(), String> {
        match self {
            Self::SavePreferences(state) => preferences::save_shelf_ui_state(state).map_err(|error| error.to_string()),
            Self::Finished(ids, finished) => rebook_app_core::statistics::set_shelf_finished(ids, *finished)
                .map_err(|error| error.to_string()),
            other => {
                let store = store.ok_or_else(|| "Local reading database unavailable".to_owned())?;
                match other {
                    Self::MigrateToRead(ids) => store.migrate_to_read(ids),
                    Self::ToRead(ids, enabled) => store.set_to_read(ids, *enabled),
                    Self::Group(ids, group) => store.set_books_group(ids, group.as_deref()),
                    Self::EditGroup(dialog) => match dialog {
                        GroupDialogState::Create { name } => store.create_book_group(name).map(|_| ()),
                        GroupDialogState::Rename { id, name } => store.rename_book_group(id, name).map(|_| ()),
                        GroupDialogState::Delete { id, .. } => store.delete_book_group(id).map(|_| ()),
                    },
                    _ => unreachable!(),
                }
                .map_err(|error| error.to_string())
            }
        }
    }
}

fn prepare_shelf_menu(ui: &mut egui::Ui, width: f32) {
    // egui builds nested menus from the parent style instead of its frame.
    let frame = crate::ui::popup_frame(ui.style(), 1.0);
    let style = ui.style_mut();
    style.visuals.window_fill = frame.fill;
    style.visuals.window_stroke = frame.stroke;
    style.visuals.menu_corner_radius = frame.corner_radius;
    style.visuals.popup_shadow = frame.shadow;
    style.spacing.menu_margin = frame.inner_margin;
    style.spacing.item_spacing.y = 2.0;
    ui.set_width(width);
}

fn reveal_label(language: AppLanguage) -> &'static str {
    if cfg!(target_os = "macos") {
        language.text("在访达中显示", "Show in Finder")
    } else if cfg!(target_os = "windows") {
        language.text("打开所在文件夹", "Show in File Explorer")
    } else {
        language.text("打开所在文件夹", "Show in Folder")
    }
}

fn prepare_book_menu(ui: &mut egui::Ui, language: AppLanguage) {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let label_width = |label: &str| {
        ui.painter()
            .layout_no_wrap(label.into(), font.clone(), palette().text)
            .size()
            .x
    };
    // The group submenu has a trailing chevron in addition to the leading icon.
    let group_width = label_width(language.text("分组至...", "Move to group…")) + 19.0;
    let width = [
        language.text("在新窗口打开", "Open in new window"),
        reveal_label(language),
        language.text("添加到待读", "Add to To Read"),
        language.text("从待读移除", "Remove from To Read"),
        language.text("标记为仍在阅读", "Mark as reading"),
        language.text("标记为读完", "Mark as finished"),
        language.text("从分组移除", "Remove from group"),
        language.text("移出书架", "Remove from shelf"),
    ]
    .into_iter()
    .map(label_width)
    .fold(group_width, f32::max);
    prepare_shelf_menu(ui, (width + 54.0).max(180.0));
}

fn shelf_context_menu_separator(ui: &mut egui::Ui) {
    let p = palette();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 9.0), egui::Sense::hover());
    let y = rect.center().y;
    ui.painter().line_segment(
        [
            egui::pos2(rect.left() + 6.0, y),
            egui::pos2(rect.right() - 6.0, y),
        ],
        egui::Stroke::new(1.0, p.border.gamma_multiply(0.7)),
    );
}

fn load_shelf_snapshot(
    mut books: Vec<LibraryBook>,
    store: Option<SyncStore>,
) -> Result<ShelfSnapshot, String> {
    let mut metadata = Vec::new();
    for book in &mut books {
        let update = match crate::generated_metadata::load(&book.id) {
            Ok(update) => update,
            Err(error) => {
                tracing::warn!(%error, "failed to read generated metadata during shelf refresh");
                continue;
            }
        };
        if let Some(update) = update {
            let changed = (!update.title.trim().is_empty() && book.title != update.title)
                || (!update.authors.is_empty() && book.authors != update.authors);
            if changed {
                if !update.title.trim().is_empty() {
                    book.title.clone_from(&update.title);
                }
                if !update.authors.is_empty() {
                    book.authors.clone_from(&update.authors);
                }
                metadata.push(LibraryMetadataUpdate {
                    id: book.id.clone(),
                    title: update.title,
                    authors: update.authors,
                });
            }
        }
    }
    let statistics = crate::statistics::Page::shelf_snapshot(&books, store.as_ref())?;
    // Activity times are a sort order; losing them must not discard the
    // statistics snapshot the shelf badges depend on.
    let activity = store
        .as_ref()
        .map_or(Ok(HashMap::new()), SyncStore::progress_activity_times)
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "continuing shelf refresh without activity times");
            HashMap::new()
        });
    let to_read = store.as_ref().and_then(|store| match store.to_read_states() {
        Ok(states) => Some(states.into_iter().filter_map(|state| state.enabled.then_some(state.book_id)).collect()),
        Err(error) => {
            tracing::warn!(%error, "failed to load To Read state");
            None
        }
    });
    let groups = store.as_ref().and_then(|store| {
        let load = || -> crate::sync::SyncResult<ShelfGroups> {
            Ok(ShelfGroups {
                list: store.list_book_groups()?,
                assignments: store.book_group_map()?,
            })
        };
        load().inspect_err(|error| tracing::warn!(%error, "failed to load shelf groups")).ok()
    });
    Ok(ShelfSnapshot {
        to_read,
        groups,
        statistics,
        activity,
        metadata,
    })
}

#[derive(Clone)]
pub(crate) struct SyncTask {
    pub(crate) settings: SyncSettings,
    pub(crate) password: String,
    pub(crate) books: Vec<LocalSyncBook>,
    pub(crate) mode: SyncMode,
}

pub(crate) struct SyncTaskMessage {
    pub(crate) id: u64,
    pub(crate) result: Result<SyncReport, String>,
    pub(crate) rate_limit: Option<Duration>,
}
pub(crate) struct SyncProgressMessage {
    pub(crate) id: u64,
    pub(crate) stage: SyncStage,
    completed: u64,
    total: u64,
}
pub(crate) use import::ShelfImportTaskMessage;

#[derive(Clone, Debug)]
struct ShelfRemoveConfirmation {
    id: String,
    title: String,
}

impl ShelfFeature {
    pub(crate) fn retry_missing_covers(&mut self) {
        // A cover omitted because its PDF lacked a CJK fallback can now retry.
        self.cover_attempts.clear();
    }

    pub(crate) fn restore_open_locator(&mut self, locator: rebook_publication::LocatorV1) {
        self.pane.opening.restore_locator(locator);
    }
    pub(crate) fn pending_open_save(&self) -> Option<rebook_app_core::sync::ProgressSave> {
        self.pane.opening.pending_save()
    }
    pub(crate) fn reader_cover_cache(&mut self) -> &mut covers::CoverCache {
        &mut self.pane.covers
    }

    pub(crate) fn cover_cache_bytes(&self) -> usize {
        self.pane.covers.bytes()
    }
    pub(crate) fn startup_error(&self) -> Option<&str> {
        self.opening_error()
            .or(self.shelf.error.as_deref())
            .or(self.sync.import_error.as_deref())
    }
    pub(crate) fn update_book_metadata(
        &mut self,
        book_id: &str,
        title: &str,
        authors: &[String],
    ) -> crate::library::LibraryResult<bool> {
        if self.imports.writing() {
            self.imports.deferred_metadata.push(LibraryMetadataUpdate {
                id: book_id.to_owned(), title: title.to_owned(), authors: authors.to_vec(),
            });
            return Ok(false);
        }
        let changed = self
            .shelf
            .library
            .update_metadata(book_id, title, authors)?;
        if changed {
            self.refresh_read_activity();
        }
        Ok(changed)
    }

    pub(crate) fn new(library: LocalLibrary, reader_fonts: Arc<[Blob<u8>]>) -> Self {
        let (language, language_error) = preferences::load_app_language().map_or_else(
            |error| {
                (
                    AppLanguage::default(),
                    Some(format!("加载通用设置失败：{error}")),
                )
            },
            |language| (language, None),
        );
        let (settings, settings_error) = SyncSettings::load_default().map_or_else(
            |error| {
                (
                    SyncSettings::new_device(),
                    Some(format!("加载 WebDAV 同步设置失败：{error}")),
                )
            },
            |settings| (settings, None),
        );
        let (password, password_error) = settings.load_password().map_or_else(
            |error| {
                (
                    String::new(),
                    Some(format!("读取 Windows 凭据失败：{error}")),
                )
            },
            |password| (password, None),
        );
        let (local_store, store_error) = SyncStore::open_default(settings.device_id.clone())
            .map_or_else(
                |error| (None, Some(format!("打开本地阅读数据库失败：{error}"))),
                |store| (Some(store), None),
            );
        let initial_error = language_error
            .or(settings_error)
            .or(password_error)
            .or(store_error);
        let can_start_sync = initial_error.is_none();
        let initial_error_dismiss_at = initial_error
            .as_ref()
            .map(|_| Instant::now() + NOTICE_AUTO_DISMISS_DELAY);
        let reader_ui = crate::reader::chrome::ReaderUiPreferences::load();
        let mut opening = opening::Opening::default();
        opening.classic_sidebar = reader_ui.classic();
        let shelf_ui_state = crate::preferences::load_shelf_ui_state();
        let active_filter = ShelfFilter::from_stored(&shelf_ui_state.active_filter);
        let mut nav_history = vec![ShelfNavEntry::Shelf(active_filter.clone())];
        if shelf_ui_state.last_page == "statistics" {
            nav_history.push(ShelfNavEntry::Statistics);
        }
        let nav_cursor = nav_history.len() - 1;
        let mut feature = Self {
            statistics: crate::statistics::Page::default(),
            shelf: ShelfState {
                library,
                query: String::new(),
                notice: None,
                notice_dismiss_at: None,
                error: initial_error,
                error_dismiss_at: initial_error_dismiss_at,
                remove_confirmation: None,
                selected_book_id: None,
                focus_selected_book: true,
                groups: Vec::new(),
                book_groups: HashMap::new(),
                to_read_book_ids: shelf_ui_state.to_read_book_ids.iter().cloned().collect(),
                active_filter,
                scroll_offsets: HashMap::new(),
                restore_scroll: true,
                sidebar_expanded: shelf_ui_state.sidebar_expanded,
                list_view: shelf_ui_state.list_view,
                overlay_open: false,
                selected_book_ids: std::collections::BTreeSet::new(),
                ignore_book_release: None,
                group_dialog: None,
                batch_remove_confirmation: None,
                nav_history,
                nav_cursor,
            },
            imports: import::ImportState::new(shelf_ui_state.import_formats),
            launches: VecDeque::new(),
            default_target: OpenTarget::CurrentWindow,
            new_window_mouse: crate::preferences::ShortcutPreferences::default().new_window_mouse,
            new_window_keys: Default::default(),
            open_books: BTreeSet::new(),
            pane: Box::new(ReaderPane { opening, ..Default::default() }),
            reader_ui,
            last_opened_book_id: None,
            reader_fonts,
            local_store,
            sync: SyncUiState {
                settings,
                password,
                task: TaskSlot::default(),
                button: SyncButtonState::default(),
                schedule: SyncSchedule::default(),
                import_error: None,
                monitor: sync_monitor::SyncMonitor::default(),
            },
            language,
            search_shortcut: crate::preferences::ShortcutPreferences::default().search,
            import_books_shortcut: crate::preferences::ShortcutPreferences::default().import_books,
            return_to_shelf_shortcut: crate::preferences::ShortcutPreferences::default()
                .return_to_shelf,
            shelf_forward_shortcut: crate::preferences::ShortcutPreferences::default().shelf_forward,
            open_settings_shortcut: crate::preferences::ShortcutPreferences::default()
                .open_settings,
            open_feedback_shortcut: crate::preferences::ShortcutPreferences::default()
                .open_feedback,
            settings_requested: false,
            feedback_requested: None,
            read_activity: ReadingActivity::default(),
            view_cache: ShelfViewCache::default(),
            refresh_generation: 0,
            refresh_requested: false,
            refresh_job: BackgroundJob::default(),
            cover_job: BackgroundJob::default(),
            publication_info: Default::default(),
            shelf_edits: VecDeque::new(),
            shelf_edit_job: BackgroundJob::default(),
            pending_reveal: None,
            reveal_job: BackgroundJob::default(),
            legacy_to_read: shelf_ui_state.to_read_book_ids,
            cover_attempts: std::collections::HashSet::new(),
        };
        if feature.local_store.is_some() && !feature.legacy_to_read.is_empty() {
            feature.shelf_edits.push_back(ShelfEdit::MigrateToRead(feature.legacy_to_read.clone()));
        }
        feature.refresh_read_activity();
        feature.register_local_membership();
        if shelf_ui_state.last_page == "statistics" {
            feature.statistics.open();
        }
        if can_start_sync {
            feature.start_sync(SyncMode::Full {
                force_statistics: false,
            });
        }
        feature
    }

    pub(crate) fn open_book(&mut self, path: &Path) {
        self.open_book_at(path, self.default_target);
    }

    pub(crate) fn open_book_at(&mut self, path: &Path, target: OpenTarget) {
        if self.imports.writing() {
            self.imports.deferred_opens.push((path.to_owned(), target));
            return;
        }
        if self.local_store.is_none() {
            self.show_error(self.language.text("本地阅读数据库不可用，无法打开书籍", "The local reading database is unavailable, so the book cannot be opened").into());
            return;
        }
        let (book, imported) = match self.shelf.library.import_for_open(path) {
            Ok(result) => result,
            Err(error) => {
                self.imports.open_failed(self.language, path, error.as_ref());
                return;
            }
        };
        if imported {
            self.register_local_membership();
            self.request_file_sync();
            self.pane.covers.clear();
        }
        crate::statistics::register_book(&book);
        self.launches.push_back((book, target));
    }

    pub(crate) fn take_launch(&mut self) -> Option<(LibraryBook, OpenTarget)> {
        self.launches.pop_front()
    }

    pub(crate) fn swap_pane(&mut self, pane: &mut Box<ReaderPane>) {
        std::mem::swap(&mut self.pane, pane);
    }

    pub(crate) fn start_reader(&mut self, book: LibraryBook, settings: &AppliedSettings) {
        self.open_books.insert(book.id.clone());
        self.pane.opening.classic_sidebar = self.reader_ui.classic();
        self.pane.opening.restart(settings, self.local_store.clone());
        if let Some(store) = self.local_store.clone() {
            self.pane.opening.begin_at(book, store, std::time::Instant::now());
        }
    }

    pub(crate) fn reopen_reader(&mut self, path: &Path, progress: Option<rebook_app_core::sync::ProgressSave>) {
        if let Some(book) = self.shelf.library.books().iter().find(|book| book.path == path)
            && let Some(store) = self.local_store.clone()
        {
            self.pane.opening.begin_at(book.clone(), store, std::time::Instant::now());
            if let Some(save) = progress {
                self.pane.opening.save_before_open(save);
            }
        }
    }

    pub(crate) fn leave_shelf_reader(&mut self, id: &str) -> Option<DesktopReader> {
        self.pane.opening.cancel();
        self.reader_closed(id);
        self.last_opened_book_id = Some(id.to_owned());
        self.resume();
        self.pane.pending_reader.take()
    }

    pub(crate) fn reader_closed(&mut self, id: &str) {
        self.open_books.remove(id);
        if let Some(store) = &self.local_store {
            let wake = store.wake();
            if wake.snapshot().active.as_deref() == Some(id) { wake.active(None); }
        }
        self.refresh_read_activity();
        self.sync.schedule.request(SyncMode::Reading);
    }

    pub(crate) fn focus_book(&self, id: Option<String>) {
        if let Some(store) = &self.local_store { store.wake().active(id); }
    }

    pub(crate) fn open_error(&mut self, message: String) {
        self.show_error(message);
    }

    pub(crate) fn spawn_reader_tasks(
        &mut self, runtime: &tokio::runtime::Runtime, proxy: &crate::platform::WindowProxy,
    ) {
        self.pane.opening.spawn(Arc::clone(&self.reader_fonts), runtime, proxy);

    }

    fn remove_book(&mut self, id: &str) {
        if self.imports.writing() {
            self.imports.deferred_removals.push(id.to_owned());
            return;
        }
        if self.open_books.contains(id) {
            self.show_error(self.language.text("请先关闭这本书的阅读窗口，再移除书籍。", "Close this book’s reader window before removing it.").into());
            return;
        }
        match self.shelf.library.remove(id) {
            Ok(true) => {
                self.request_file_sync();
                if let Some(store) = &self.local_store
                    && let Err(error) = store.set_book_present(id, false)
                {
                    tracing::warn!(%error, "failed to persist local book removal tombstone");
                }
                self.pane.covers.remove(id);
                self.read_activity.remove(id);
                self.show_notice(
                    self.language
                        .text("已从本地书架移除", "Removed from the local shelf")
                        .into(),
                );
                self.shelf.error = None;
            }
            Ok(false) => {
                self.show_error(
                    self.language
                        .text(
                            "书籍已不在本地书架中",
                            "The book is no longer on the local shelf",
                        )
                        .into(),
                );
            }
            Err(error) => {
                self.show_error(format!(
                    "{}: {error}",
                    self.language.text("移除失败", "Remove failed")
                ));
            }
        }
    }

    pub(crate) fn take_opened_reader(&mut self) -> Option<DesktopReader> {
        self.pane.pending_reader.take()
    }

    pub(crate) fn take_settings_request(&mut self) -> bool {
        std::mem::take(&mut self.settings_requested)
    }

    pub(crate) fn take_feedback_request(&mut self) -> Option<String> {
        std::mem::take(&mut self.feedback_requested)
    }

    pub(crate) fn apply_global_settings(&mut self, settings: &AppliedSettings) {
        let changed = crate::sync::account_key(&self.sync.settings)
            != crate::sync::account_key(&settings.sync_settings)
            || self.sync.password != settings.sync_password
            || self.sync.settings.enabled != settings.sync_settings.enabled
            || self.sync.settings.device_id != settings.sync_settings.device_id;
        self.language = settings.language;
        self.default_target = if settings.open_books_in_new_window {
            OpenTarget::NewWindow
        } else {
            OpenTarget::CurrentWindow
        };
        self.new_window_mouse.clone_from(&settings.shortcuts.new_window_mouse);
        self.new_window_keys.clone_from(&settings.shortcuts.new_window_keys);
        self.search_shortcut = settings.shortcuts.search.clone();
        self.import_books_shortcut = settings.shortcuts.import_books.clone();
        self.return_to_shelf_shortcut = settings.shortcuts.return_to_shelf.clone();
        self.shelf_forward_shortcut = settings.shortcuts.shelf_forward.clone();
        self.open_settings_shortcut = settings.shortcuts.open_settings.clone();
        self.open_feedback_shortcut = settings.shortcuts.open_feedback.clone();
        self.sync.settings.clone_from(&settings.sync_settings);
        self.sync.password.clone_from(&settings.sync_password);
        if changed {
            self.sync.monitor.invalidate();
            self.sync.task.cancel();
            self.imports.invalidate_sync();
            self.sync.button = SyncButtonState::default();
            self.sync.schedule = SyncSchedule::default();
            self.read_activity.invalidate();
            self.local_store = SyncStore::open_default(self.sync.settings.device_id.clone()).ok();
            self.refresh_read_activity();
            self.start_sync(SyncMode::Full {
                force_statistics: false,
            });
        }
        // Changes to layout, credentials or account must supersede an opening
        // snapshot, even when its blocking preparation has already started.
        self.pane.opening.restart(settings, self.local_store.clone());
    }

    pub(crate) fn shutdown_sync(&mut self)->Option<SyncTask> {
        self.sync.monitor.invalidate();self.sync.task.cancel();
        self.sync.settings.enabled.then(||SyncTask {
            settings:self.sync.settings.clone(),password:self.sync.password.clone(),books:Vec::new(),mode:SyncMode::Reading,
        })
    }
    pub(crate) fn sync_lifecycle(&mut self,foreground:bool) {
        if foreground {
            if let Some(store)=&self.local_store {let wake=store.wake();wake.active(wake.snapshot().active);}
        }else{
            self.sync.schedule.request(SyncMode::Reading);
            if let Some(store)=&self.local_store {store.wake().changed(rebook_app_core::sync::SyncChange::Flush);}
        }
    }
    pub(crate) fn resume(&mut self) {
        if let Ok(language) = preferences::load_app_language() {
            self.language = language;
        }
        self.refresh_read_activity();
        self.shelf.selected_book_id = selection_after_reader(
            self.last_opened_book_id.as_deref(),
            self.shelf.library.books(),
        );
        self.shelf.focus_selected_book = true;
        self.sync.schedule.request(SyncMode::Reading);
    }

    fn refresh_read_activity(&mut self) {
        self.view_cache = ShelfViewCache::default();
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        self.refresh_requested = true;
    }

    fn open_statistics(&mut self) {
        self.statistics.open();
        if !self.refresh_requested && !self.refresh_job.is_running() {
            self.refresh_read_activity();
        }
    }

    pub(crate) fn sync_status(&self) -> &SyncButtonState {
        &self.sync.button
    }

    fn poll_background(&mut self) {
        if let Some(reveal) = self.reveal_job.poll()
            && self.pending_reveal.is_none()
            && self.shelf.library.books().iter().any(|book| book.path == reveal.path)
            && let Err(error) = reveal.finish()
        {
            let message = match error {
                RevealError::Missing => self
                    .language
                    .text("未找到本地书籍文件", "Local book file not found"),
                RevealError::Unavailable(error) => {
                    tracing::warn!(%error, "could not reveal the book in the file manager");
                    self.language
                        .text("无法打开所在文件夹", "Could not open the containing folder")
                }
            };
            self.show_error(message.into());
        }
        if let Some((edit, result)) = self.shelf_edit_job.poll() {
            match result {
                Ok(()) => {
                    let refresh = !matches!(&edit, ShelfEdit::SavePreferences(_));
                    match edit {
                        ShelfEdit::MigrateToRead(_) => {
                            self.legacy_to_read.clear();
                            self.persist_shelf_ui_state();
                        }
                        ShelfEdit::Finished(..) => self.sync.schedule.request(SyncMode::Statistics),
                        ShelfEdit::Group(..) => {
                            self.show_notice(self.language.text("已更新书籍分组", "Book group updated").into());
                        }
                        ShelfEdit::EditGroup(GroupDialogState::Delete { .. }) => {
                            self.show_notice(self.language.text("已删除分组", "Group deleted").into());
                        }
                        ShelfEdit::ToRead(..) | ShelfEdit::SavePreferences(..) | ShelfEdit::EditGroup(_) => {}
                    }
                    if refresh {
                        self.refresh_read_activity();
                    }
                }
                Err(error) => {
                    if let ShelfEdit::EditGroup(dialog) = edit
                        && self.shelf.group_dialog.is_none()
                    {
                        self.shelf.group_dialog = Some(dialog);
                    }
                    self.show_error(error);
                }
            }
        }
        self.poll_shelf_snapshot();
    }

    fn poll_shelf_snapshot(&mut self) {
        if self.read_activity.poll() {
            self.refresh_read_activity();
        }
        // Only a manifest commit conflicts with applying these results.
        if self.imports.writing() {
            return;
        }
        if let Some(covers) = self.cover_job.poll() && !covers.is_empty() {
            self.view_cache.list = None;
            if let Err(error) = self.shelf.library.update_missing_covers(&covers) {
                tracing::warn!(%error, "failed to persist generated covers");
            }
        }
        if let Some((generation, result)) = self.refresh_job.poll()
            && generation == self.refresh_generation
        {
            match result {
                Ok(snapshot) => {
                    self.view_cache = ShelfViewCache::default();
                    self.statistics.apply_shelf_snapshot(snapshot.statistics);
                    self.read_activity.apply_snapshot(snapshot.activity);
                    if let Some(to_read) = snapshot.to_read {
                        self.shelf.to_read_book_ids = to_read;
                    }
                    if let Some(groups) = snapshot.groups {
                        self.shelf.groups = groups.list;
                        self.shelf.book_groups = groups.assignments;
                        self.validate_group_filter();
                    }
                    if let Err(error) = self.shelf.library.update_metadata_batch(&snapshot.metadata)
                    {
                        self.sync_failed(error.to_string());
                    }
                }
                Err(error) => {
                    self.read_activity.load_failed();
                    tracing::warn!(%error, "failed to refresh shelf data");
                    self.statistics.shelf_snapshot_failed(error);
                }
            }
        }
    }

    pub(crate) fn request_file_sync(&mut self) {
        self.refresh_read_activity();
        self.sync.schedule.request(SyncMode::Full {
            force_statistics: false,
        });
    }

    fn register_local_membership(&self) {
        if let Some(store) = &self.local_store {
            for book in self.shelf.library.books() {
                if let Err(error) = store.set_book_present(&book.id, true) {
                    tracing::warn!(%error, "failed to register local book membership");
                }
            }
        }
    }

    pub(crate) fn poll_background_tasks(&mut self) {
        self.sync.button.expire(Instant::now());
        self.poll_background();
    }

    fn sync_monitor_key(&self) -> sync_monitor::MonitorKey {
        sync_monitor::MonitorKey {
            enabled: self.sync.settings.enabled,
            account: crate::sync::account_key(&self.sync.settings),
            device_id: self.sync.settings.device_id.clone(),
            store_path: self
                .local_store
                .as_ref()
                .map(|store| store.path().to_owned()),
            running: self.sync.task.is_pending(),
            schedule: self.sync.schedule.clone(),
        }
    }

    pub(crate) fn complete_sync_check(&mut self, message: SyncCheckMessage) -> bool {
        let key = self.sync_monitor_key();
        let Some(decision) = self.sync.monitor.complete(message, &key) else {
            return false;
        };
        self.sync.schedule = decision.schedule;
        if decision.refresh {
            self.refresh_read_activity();
        }
        if let Some(mode) = decision.mode {
            self.start_sync(mode);
        }
        true
    }

    fn start_sync(&mut self, mode: SyncMode) {
        if matches!(mode,SyncMode::Full {..}) && let Some(store)=&self.local_store {
            self.sync.schedule.attach_signal(&store.wake().snapshot());
        }
        if self.sync.task.is_pending() {
            self.sync.schedule.request(mode);
            return;
        }
        if !self.sync.settings.enabled {
            return;
        }
        if !self.sync.schedule.start_requested(mode, Instant::now()) {
            return;
        }
        self.sync.button = SyncButtonState::starting();
        if let Err(error) = self.sync.settings.validate() {
            self.sync.schedule.completed(mode, false, Instant::now());
            self.sync_failed(format!(
                "{}: {error}",
                self.language.text("无法开始同步", "Unable to start sync")
            ));
            return;
        }
        if self.sync.password.is_empty() {
            self.sync.schedule.completed(mode, false, Instant::now());
            self.sync_failed(
                self.language
                    .text(
                        "无法开始同步：请先填写 WebDAV 密码",
                        "Unable to start sync: enter the WebDAV password first",
                    )
                    .into(),
            );
            return;
        }
        self.sync.import_error = None;
        self.sync.schedule.derived_token = crate::sync::derived_change_token().ok().flatten();
        self.sync.task.begin(SyncTask {
            mode,
            settings: self.sync.settings.clone(),
            password: self.sync.password.clone(),
            books: if matches!(mode, SyncMode::Reading | SyncMode::Current | SyncMode::Statistics) {
                Vec::new()
            } else {
                self.shelf
                    .library
                    .books()
                    .iter()
                    .map(|book| LocalSyncBook {
                        id: book.id.clone(),
                        title: book.title.clone(),
                        authors: book.authors.clone(),
                        file_name: book.file_name.clone(),
                        path: book.path.clone(),
                        cover_path: if mode == SyncMode::Derived {
                            None
                        } else {
                            book.cover_path.clone()
                        },
                        added_at: book.added_at,
                    })
                    .collect()
            },
        });
    }

    pub(crate) fn spawn_pending_tasks(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<crate::platform::UserEvent>,
    ) {
        if !self.reveal_job.is_running()
            && let Some(path) = self.pending_reveal.take()
            && self.shelf.library.books().iter().any(|book| book.path == path)
        {
            let wake = proxy.clone();
            self.reveal_job.start(
                runtime,
                move || FileReveal::run(path),
                move || {
                    let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
                },
            );
        }
        if !self.shelf_edit_job.is_running()
            && let Some(edit) = self.shelf_edits.pop_front()
        {
            let store = self.local_store.clone();
            let wake = proxy.clone();
            self.shelf_edit_job.start(
                runtime,
                move || {
                    let result = edit.apply(store.as_ref());
                    (edit, result)
                },
                move || {
                    let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
                },
            );
        }
        let wake = proxy.clone();
        self.read_activity.spawn(runtime, move || {
            let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
        });
        let wake = proxy.clone();
        self.pane.covers.spawn(runtime, move || {
            let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
        });
        let wake = proxy.clone();
        self.publication_info.spawn(runtime, move || {
            let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
        });
        if !self.imports.batch_pending() && !self.cover_job.is_running() {
            let books = self
                .shelf
                .library
                .books()
                .iter()
                .filter(|book| {
                    book.cover_path.is_none() && !self.cover_attempts.contains(&book.id)
                })
                .take(8)
                .map(|book| (book.id.clone(), book.path.clone()))
                .collect::<Vec<_>>();
            if !books.is_empty() {
                self.cover_attempts
                    .extend(books.iter().map(|(id, _)| id.clone()));
                let wake = proxy.clone();
                self.cover_job.start(
                    runtime,
                    move || {
                        books
                            .into_iter()
                            .filter_map(|(id, path)| {
                                let publication = rebook_formats::open_file(path).ok()?;
                                publication.cover_bytes().map(|bytes| (id, bytes.to_vec()))
                            })
                            .collect()
                    },
                    move || {
                        let _ = wake
                            .send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
                    },
                );
            }
        }
        if self.refresh_requested
            && !self.imports.batch_pending()
            && !self.refresh_job.is_running()
            && !self.read_activity.is_pending()
        {
            self.refresh_requested = false;
            let generation = self.refresh_generation;
            let books = self
                .shelf
                .library
                .books()
                .iter()
                .map(|book| LibraryBook {
                    cached_toc: None,
                    id: book.id.clone(),
                    title: book.title.clone(),
                    authors: book.authors.clone(),
                    file_name: book.file_name.clone(),
                    path: book.path.clone(),
                    cover_path: None,
                    added_at: book.added_at,
                })
                .collect();
            let store = self.local_store.clone();
            let wake = proxy.clone();
            self.refresh_job.start(
                runtime,
                move || {
                    let started = Instant::now();
                    let result = load_shelf_snapshot(books, store);
                    tracing::debug!(
                        elapsed_ms = started.elapsed().as_millis(),
                        "background shelf refresh completed"
                    );
                    (generation, result)
                },
                move || {
                    let _ =
                        wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
                },
            );
        }
        let key = self.sync_monitor_key();
        let wake = proxy.clone();
        self.sync
            .monitor
            .update(runtime, self.local_store.clone(), key, move |message| {
                let _ = wake.send_event(crate::platform::UserEvent::ShelfSyncCheck(message));
            });
        let import_proxy = proxy.clone();
        self.spawn_import(runtime, move |message| {
            let _ = import_proxy.send_event(crate::platform::UserEvent::ShelfImport(message));
        });

        if let Some(request) = self.sync.task.take_pending() {
            let root = self.shelf.library.root().to_owned();
            let proxy = proxy.clone();
            let worker = runtime.spawn(async move {
                let id = request.id;
                let payload = request.payload;
                if let Err(log_error) = append_sync_log(
                    "INFO",
                    &format!("sync started books={}", payload.books.len()),
                ) {
                    tracing::warn!(%log_error, "failed to append WebDAV sync log");
                }
                let progress_proxy = proxy.clone();
                let mut last_stage = None;
                let mut rate_limit = None;
                let result = match run_sync(
                    payload.settings,
                    payload.password,
                    payload.books,
                    payload.mode,
                    move |progress| {
                        if let Some(message) = sync_progress_log(&progress)
                            && let Err(error) = append_sync_log("INFO", &message)
                        {
                            tracing::warn!(%error, "failed to append WebDAV sync log");
                        }
                        let prepare = match progress {
                            SyncProgress::Stage { stage, completed, total } => {
                                if stage == SyncStage::Uploading {
                                    return;
                                }
                                if last_stage.replace(stage) == Some(stage)
                                    && !matches!(stage, SyncStage::Books | SyncStage::UploadingBooks | SyncStage::ReadingApplied)
                                {
                                    return;
                                }
                                let _ = progress_proxy.send_event(crate::platform::UserEvent::ShelfSyncProgress(
                                    SyncProgressMessage { id, stage, completed, total },
                                ));
                                return;
                            }
                            SyncProgress::Downloaded { book, cache_path, books_total, .. } => {
                                tokio::task::block_in_place(|| {
                                    crate::library::LibraryImportBatch::from_remote(&root, *book)
                                        .map(|batch| import::Commit::Download(batch, cache_path, books_total))
                                })
                            }
                            SyncProgress::CoverDownloaded { book_id, bytes } => {
                                tokio::task::block_in_place(|| {
                                    import::Commit::stage_cover(&root, book_id, &bytes).map_err(Into::into)
                                })
                            }
                        };
                        // Prepare on the producer side to keep whole books and covers
                        // out of the UI event queue, even on a fast WebDAV link.
                        let result = prepare
                            .map(import::Event::Ready)
                            .map_err(|error| error.to_string());
                        let _ = progress_proxy.send_event(crate::platform::UserEvent::ShelfImport(
                            TaskResult { id, result },
                        ));
                    },
                )
                .await
                {
                    Ok(report) => {
                        if let Err(log_error) = append_sync_log(
                            "INFO",
                            &format!(
                                "sync completed uploaded_books={} downloads={} updated_progress={}",
                                report.uploaded_books,
                                report.downloaded_books,
                                report.updated_progress,
                            ),
                        ) {
                            tracing::warn!(%log_error, "failed to append WebDAV sync log");
                        }
                        Ok(report)
                    }
                    Err(error) => {
                        rate_limit = error
                            .downcast_ref::<crate::sync::RateLimited>()
                            .map(|error| error.retry_after);
                        let detail = format_error_chain(error.as_ref());
                        Err(detail)
                    }
                };
                let _ = proxy.send_event(crate::platform::UserEvent::ShelfSync(SyncTaskMessage {
                    id,
                    result,
                    rate_limit,
                }));
            });
            self.sync.task.attach_worker(worker);
        }
    }

    fn sync_failed(&mut self, error: String) {
        self.sync.button = SyncButtonState::Failed {
            detail: error.clone(),
            retry_at: self.sync.schedule.rate_limit_deadline(Instant::now()),
        };
        if let Err(log_error) = append_sync_log("ERROR", &error) {
            tracing::warn!(%log_error, "failed to append WebDAV sync log");
        }
    }

    pub(crate) fn complete_sync(&mut self, message: SyncTaskMessage) {
        // Downloads were submitted before this terminal event. Do not report
        // success or start another pass until their local writes are durable.
        if self.sync.task.in_flight(message.id).is_some() && self.imports.has_commits(message.id) {
            self.imports.defer_sync(message);
            return;
        }
        let Some(task) = self.sync.task.complete(message.id) else {
            return;
        };
        self.sync.schedule.finished(
            task.mode,
            if self.sync.import_error.is_some() {
                Err(message.rate_limit)
            } else {
                message.result.as_ref().map_err(|_| message.rate_limit)
            },
            Instant::now(),
        );
        if matches!(task.mode, SyncMode::Full { .. } | SyncMode::Derived | SyncMode::Statistics)
            || message
                .result
                .as_ref()
                .is_ok_and(|report| report.updated_progress > 0 || report.merged_annotations > 0)
        {
            self.refresh_read_activity();
        }
        match message.result {
            Ok(report) => {
                if let Some(error) = self.sync.import_error.take() {
                    self.sync_failed(error);
                    return;
                }
                if let Some(error) = report.statistics_error {
                    self.sync_failed(format!(
                        "{}: {error}",
                        self.language.text(
                            "书籍已同步，阅读统计同步失败，将单独重试",
                            "Books synced; reading statistics failed and will retry separately",
                        )
                    ));
                    return;
                }
                self.sync.button = SyncButtonState::completed(Instant::now());
            }
            Err(error) => self.sync_failed(error),
        }
    }

    pub(crate) fn update_sync_progress(&mut self, message: SyncProgressMessage) {
        if self.sync.task.in_flight(message.id).is_none() {
            return;
        }
        self.sync.button.update_stage(message.stage, message.completed, message.total);
    }

    pub(crate) fn ui(&mut self, root_ui: &mut egui::Ui, interaction_blocked: bool) {
        self.pane.covers.begin_frame(root_ui.ctx());
        self.publication_info.begin_frame();
        let ctx = root_ui.ctx().clone();
        self.dismiss_transient_messages_if_due(&ctx);
        let external_overlay = interaction_blocked;
        let interaction_blocked = interaction_blocked || self.imports.visible();
        let confirming = self.shelf.group_dialog.is_some()
            || self.shelf.remove_confirmation.is_some()
            || self.shelf.batch_remove_confirmation.is_some();
        if !interaction_blocked && !confirming && !egui::Popup::is_any_open(&ctx) {
            self.handle_navigation_shortcuts(&ctx);
        }
        self.shelf_layout(root_ui, interaction_blocked || confirming);
        self.pane.covers.trim();
        if !external_overlay && self.imports.visible() {
            if self.imports.show_problem(&ctx, self.language, &mut self.feedback_requested) {
                return;
            }
            if self.shelf.group_dialog.is_some() {
                self.group_modal(&ctx);
            } else {
                self.imports.modal(&ctx, self.language, &self.shelf.groups, &mut self.shelf.group_dialog);
            }
        } else if !interaction_blocked {
            self.dialogs(&ctx);
        }
    }

    fn shelf_content(
        &mut self,
        ui: &mut egui::Ui,
        viewport: egui::Rect,
        interaction_blocked: bool,
        search_response: egui::Response,
    ) {
        let list = self.shelf_list();
        let books = &list.books;
        let mut content = viewport;
        if self.shelf.list_view && !books.is_empty() {
            content.min.x -= list::CHECKBOX_GUTTER;
        }
        let id = if self.shelf.list_view { "list" } else { "grid" };
        let ui = &mut chrome::child(ui, id, content);
        self.shelf
            .selected_book_ids
            .retain(|id| list.positions.contains_key(id));
        if search_response.changed() {
            self.shelf.scroll_offsets.clear();
            self.shelf.restore_scroll = true;
            self.shelf.selected_book_id = books.first().map(|book| book.id.clone());
            // Keep the editor active while the user continues typing. The first result
            // remains the logical keyboard selection and Enter opens it.
            self.shelf.focus_selected_book = false;
        } else if update_shelf_selection(
            &mut self.shelf.selected_book_id,
            &list,
            self.read_activity.is_ready(),
        ) {
            // A fallback keyboard selection must not move a restored or scrolled viewport.
            self.shelf.focus_selected_book = !search_response.has_focus()
                && !self.shelf.restore_scroll
                && self.shelf.scroll_offset() == 0.0;
        }
        if books.is_empty() {
            self.shelf.scroll_offsets.remove(&list.filter);
            self.shelf.restore_scroll = true;
            self.empty_shelf(ui, list.query.is_empty() && list.filter == ShelfFilter::All);
        } else {
            let mut grid = egui::ScrollArea::vertical();
            // Apply once on entry, cancelling stale momentum without interfering with wheel input.
            if std::mem::take(&mut self.shelf.restore_scroll) {
                grid = grid.vertical_scroll_offset(self.shelf.scroll_offset());
            }
            let output = grid.max_height(ui.available_height())
                .show(ui, |ui| {
                    ui.set_width(
                        (ui.available_width() - SHELF_SCROLLBAR_GUTTER).max(CARD_WIDTH),
                    );
                    self.book_grid(
                        ui,
                        &list,
                        search_response.has_focus(),
                        interaction_blocked,
                    );
                    // Scroll the last row clear of the floating toolbar without resizing the grid.
                    ui.add_space(if self.shelf.has_selection() { selection::bottom_space() } else { 28.0 });
                });
            self.shelf.remember_scroll(output.state.clamped_offset().y);
        }
        if self.shelf.has_selection() {
            self.shelf_batch_bar(ui, viewport, books, interaction_blocked);
        }
    }

    fn statistics_content(&mut self, ui: &mut egui::Ui, interaction_blocked: bool) {
        self.statistics.ui(
            ui,
            self.language,
            interaction_blocked,
            &mut |ui, id, size| {
                let book = self
                    .shelf
                    .library
                    .books()
                    .iter()
                    .find(|book| book.id == id)?;
                self.pane.covers.texture_sized(
                    ui.ctx(),
                    id,
                    book.cover_path.as_deref()?,
                    size,
                )
            },
        );
    }

    fn shelf_header(&mut self, ui: &mut egui::Ui, interaction_blocked: bool, narrow: bool) {
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 44.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let row = ui.max_rect();
                let header_circle_btn = |ui: &mut egui::Ui,
                                         ic: Icon,
                                         enabled: bool,
                                         tooltip: crate::ui::ActionTip<'_>|
                 -> egui::Response {
                    let sense = if enabled {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
                    };
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(32.0), sense);
                    let hovered = enabled && !interaction_blocked && resp.hovered();
                    let resp = if !enabled || interaction_blocked {
                        resp
                    } else {
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                    };
                    if enabled && !interaction_blocked {
                        ui.painter().circle_filled(rect.center(), 16.0, crate::ui::action_fill(&resp, false));
                    }
                    paint_icon(
                        ui,
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
                        ic,
                        if !enabled {
                            palette().icon.gamma_multiply(0.38)
                        } else if hovered {
                            palette().text
                        } else {
                            palette().icon
                        },
                    );
                    if interaction_blocked {
                        resp
                    } else {
                        resp.action_tip(tooltip)
                    }
                };

                #[cfg(target_os = "macos")]
                let left_start = (row.left() - 2.0).max(0.0);
                #[cfg(not(target_os = "macos"))]
                let left_start = (row.left() + 8.0).min(row.right());
                let toggle_rect = egui::Rect::from_min_size(
                    egui::pos2(left_start, row.top()),
                    Vec2::new(32.0, row.height()),
                );
                let nav_group_width = 2.0 * crate::ui::ICON_BUTTON_SIZE + crate::ui::TOOLBAR_GAP;
                // Keep history controls stationary when the sidebar slides.
                let nav_left = toggle_rect.right() + 12.0;
                let nav_rect = egui::Rect::from_min_size(
                    egui::pos2(nav_left, row.top()),
                    Vec2::new(nav_group_width, row.height()),
                );
                let controls_union = toggle_rect.union(nav_rect);
                crate::app::window_chrome::exclude(ui.ctx(), controls_union);
                let sidebar_open = self.shelf.sidebar_visible(narrow);
                let can_back = self.can_nav_back();
                let can_forward = self.can_nav_forward();
                let mut go_back = false;
                let mut go_forward = false;
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(toggle_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(ui.clip_rect().union(toggle_rect));
                        if header_circle_btn(
                            ui,
                            Icon::PanelLeft { open: sidebar_open },
                            true,
                            if sidebar_open {
                                self.language.text("收起侧边栏", "Collapse sidebar")
                            } else {
                                self.language.text("展开侧边栏", "Expand sidebar")
                            }.into(),
                        )
                        .clicked()
                            && !interaction_blocked
                        {
                            self.shelf.toggle_sidebar(narrow);
                            if !narrow {
                                self.persist_shelf_ui_state();
                            }
                        }
                    },
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(nav_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(ui.clip_rect().union(nav_rect));
                        ui.spacing_mut().item_spacing.x = crate::ui::TOOLBAR_GAP;
                        if header_circle_btn(
                            ui,
                            Icon::ChevronLeft,
                            can_back,
                            crate::ui::ActionTip::shortcut(
                                self.language.text("返回", "Back"),
                                &self.return_to_shelf_shortcut,
                            ),
                        )
                        .clicked()
                            && !interaction_blocked
                        {
                            go_back = true;
                        }
                        if header_circle_btn(
                            ui,
                            Icon::ChevronRight,
                            can_forward,
                            crate::ui::ActionTip::shortcut(
                                self.language.text("前进", "Forward"),
                                &self.shelf_forward_shortcut,
                            ),
                        )
                        .clicked()
                            && !interaction_blocked
                        {
                            go_forward = true;
                        }
                    },
                );
                if go_back {
                    self.nav_back();
                } else if go_forward {
                    self.nav_forward();
                }
            },
        );
    }

    fn empty_shelf(&mut self, ui: &mut egui::Ui, no_books: bool) {
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 280.0),
            egui::Layout::centered_and_justified(egui::Direction::TopDown),
            |ui| {
                ui.vertical_centered(|ui| {
                    ui.add(icon(Icon::BookOpen).size(30.0).color(palette().muted));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(if no_books {
                            self.language.text("书架还是空的", "Your library is empty")
                        } else {
                            self.language.text("没有匹配的书籍", "No matching books")
                        })
                        .size(crate::ui::scaled_font_size(16.0))
                        .strong()
                        .color(palette().text),
                    );
                    if no_books {
                        ui.label(
                            RichText::new(self.language.text(
                                "导入 EPUB、MOBI、PDF 等文件开始阅读",
                                "Import EPUB, MOBI, PDF, and other books to begin",
                            ))
                            .size(crate::ui::scaled_font_size(12.0))
                            .color(palette().muted),
                        );
                    }
                });
            },
        );
    }

    fn shelf_list(&mut self) -> Arc<ShelfList> {
        let shelf = &self.shelf;
        self.view_cache
            .list(&shelf.query, &shelf.active_filter, |query| {
                let (status, group) = match &shelf.active_filter {
                    ShelfFilter::All => (Filter::All, None),
                    ShelfFilter::Finished => (Filter::Finished, None),
                    ShelfFilter::ToRead => (Filter::ToRead, None),
                    ShelfFilter::Group(id) => (Filter::All, Some(id.as_str())),
                };
                let mut books: Vec<_> = shelf
                    .library
                    .books()
                    .iter()
                    .filter(|book| shelf::matches_query(&book.title, &book.authors, query))
                    .filter(|book| {
                        status.matches(
                            shelf.to_read_book_ids.contains(&book.id),
                            self.statistics.status(&book.id) == crate::statistics::Status::Finished,
                        ) && shelf::matches_group(
                            shelf.book_groups.get(&book.id).map(String::as_str),
                            group,
                        )
                    })
                    .map(|book| LibraryBook {
                        cached_toc: None,
                        ..book.clone()
                    })
                    .collect();
                sort_shelf_books(&mut books, self.read_activity.times());
                books
            })
    }

    fn book_grid(
        &mut self,
        ui: &mut egui::Ui,
        list: &ShelfList,
        search_has_focus: bool,
        interaction_blocked: bool,
    ) {
        let books = &list.books;
        if ui.input(|input| input.pointer.primary_pressed() || !input.focused) {
            self.shelf.ignore_book_release = None;
        }
        let metrics = if self.shelf.list_view {
            list::metrics(ui.available_width())
        } else {
            shelf_card_metrics(ui.available_width())
        };
        let columns = metrics.columns;
        let mut selected_index = self
            .shelf
            .selected_book_id
            .as_ref()
            .and_then(|selected| list.positions.get(selected).copied())
            .unwrap_or(0);
        let can_open = !interaction_blocked
            && self.shelf.remove_confirmation.is_none()
            && !egui::Popup::is_any_open(ui.ctx());
        let shortcut = can_open && !search_has_focus && !self.shelf.has_selection()
            && !books.is_empty() && ui.input_mut(|input| self.new_window_keys.consume(input));
        let keyboard_action = if can_open && !shortcut {
            shelf_keyboard_action(ui, search_has_focus)
        } else {
            None
        };
        let mut open_path = shortcut.then(|| (books[selected_index].path.clone(), OpenTarget::NewWindow));
        match keyboard_action {
            Some(ShelfKeyboardAction::Move(direction)) => {
                selected_index =
                    move_shelf_selection(selected_index, books.len(), columns, direction);
                self.shelf.selected_book_id = Some(books[selected_index].id.clone());
                self.shelf.focus_selected_book = true;
            }
            Some(ShelfKeyboardAction::FocusSelection) => {
                self.shelf.focus_selected_book = true;
            }
            Some(ShelfKeyboardAction::Open) if self.shelf.has_selection() => {
                self.shelf.toggle_selection(&books[selected_index].id);
            }
            Some(ShelfKeyboardAction::Open) => {
                open_path = Some((books[selected_index].path.clone(), self.default_target));
            }
            None => {}
        }
        let request_selected_focus = std::mem::take(&mut self.shelf.focus_selected_book);
        let target_visible = show_virtual_shelf_grid(
            ui,
            books.len(),
            columns,
            metrics.card_size(),
            if self.shelf.list_view { 0.0 } else { 24.0 },
            request_selected_focus.then_some(selected_index),
            |ui, index| {
                let book = &books[index];
                if let Some(target) = ui
                    .push_id(&book.id, |ui| {
                        self.book_card(
                            ui,
                            books,
                            index,
                            metrics,
                            request_selected_focus,
                            interaction_blocked,
                        )
                    })
                    .inner
                {
                    self.shelf.selected_book_id = Some(book.id.clone());
                    open_path = Some((book.path.clone(), target));
                }
            },
        );
        if request_selected_focus && !target_visible {
            self.shelf.focus_selected_book = true;
            ui.ctx().request_repaint();
        }
        if let Some((path, target)) = open_path {
            self.open_book_at(&path, target);
        }
    }

    fn book_card(
        &mut self,
        ui: &mut egui::Ui,
        books: &[LibraryBook],
        index: usize,
        metrics: ShelfCardMetrics,
        request_focus: bool,
        interaction_blocked: bool,
    ) -> Option<OpenTarget> {
        let book = &books[index];
        let selected = self.shelf.selected_book_id.as_deref() == Some(book.id.as_str());
        let (rect, response) =
            ui.allocate_exact_size(metrics.card_size(), egui::Sense::click());
        let response = if interaction_blocked {
            response
        } else {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        };
        if selected && request_focus && !interaction_blocked {
            response.request_focus();
            response.scroll_to_me(None);
        }
        if response.has_focus() && !interaction_blocked {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(response.id, shelf_book_focus_filter());
            });
        }
        if !interaction_blocked
            && !self.shelf.has_selection()
            && shelf_book_long_pressed(&response)
        {
            self.shelf.toggle_selection(&book.id);
            self.shelf.ignore_book_release = Some(response.id);
            ui.ctx().request_repaint();
        }
        let is_hovered = !interaction_blocked && response.hovered();
        let list_view = self.shelf.list_view;
        let focused = selected && !self.shelf.has_selection();
        if list_view {
            self.paint_list_background(ui, rect, books, index, focused && response.has_focus());
        } else if focused {
            ui.painter().rect_filled(rect, 10.0, crate::ui::navigation_fill(&response, true));
        }
        let grid_cover = (!list_view)
            .then(|| self.paint_grid_card(ui, book, rect, metrics, is_hovered));
        // Separate popup IDs distinguish a button click from a right-click on the same book.
        let more_id = response.id.with("book-more-menu");
        let more_open = !response.secondary_clicked() && egui::Popup::is_id_open(ui.ctx(), more_id);
        let more_rect = book_more_rect(rect, grid_cover);
        let show_more = !interaction_blocked && !self.shelf.has_selection() && (is_hovered || more_open);
        let over_more = show_more && is_hovered && ui.rect_contains_pointer(more_rect)
            && (list_view || ui.input(|i| i.pointer.hover_pos()).is_some_and(|pos| {
                pos.distance(more_rect.center()) <= selection::BADGE_HIT_RADIUS
            }));
        if show_more {
            paint_book_more_button(ui, more_rect.center(), list_view, over_more || more_open);
        }
        if list_view {
            self.paint_list_row(ui, book, rect, &response, is_hovered && !over_more);
        }

        let mut open = None;
        let clicked = !interaction_blocked
            && shelf_book_clicked(&response, self.shelf.ignore_book_release);
        let middle = !interaction_blocked && response.clicked_by(egui::PointerButton::Middle);
        let more_clicked = clicked && over_more;
        if (clicked && !more_clicked) || middle {
            let badge_click = response.interact_pointer_pos().is_some_and(|pos| match grid_cover {
                Some(cover) => selection::badge_hit(cover, pos),
                None => list::checkbox(rect).expand(6.0).contains(pos),
            });
            let modifier_multi = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
            if clicked && (self.shelf.has_selection() || modifier_multi || badge_click) {
                self.shelf.toggle_selection(&book.id);
                // Earlier cards in the grid still have the previous selection state.
                ui.ctx().request_repaint();
            } else if !self.shelf.has_selection() {
                let button = if middle { egui::PointerButton::Middle } else { egui::PointerButton::Primary };
                open = book_click_target(button, response.ctx.input(|i| i.modifiers),
                    self.default_target, &self.new_window_mouse);
            }
        }
        if self.shelf.has_selection() || is_hovered {
            let checked = self.shelf.selected_book_ids.contains(&book.id);
            if let Some(cover) = grid_cover {
                selection::paint_badge(ui.painter(), cover, checked);
            } else {
                list::paint_checkbox(ui, rect, checked);
            }
        }
        if !interaction_blocked && !response.long_touched() {
            let popup = if more_clicked || more_open {
                egui::Popup::menu(&response).id(more_id).anchor(more_rect)
            } else {
                egui::Popup::context_menu(&response)
            };
            popup.frame(crate::ui::popup_frame(ui.style(), 1.0))
                .show(|ui| {
                    let current_group = self.shelf.book_groups.get(&book.id).cloned();
                    let groups_snapshot = self.shelf.groups.clone();
                    let in_to_read = self.shelf.active_filter == ShelfFilter::ToRead
                        || self.shelf.to_read_book_ids.contains(&book.id);
                    let is_finished = self.shelf.active_filter == ShelfFilter::Finished
                        || self.statistics.status(&book.id) == crate::statistics::Status::Finished;
                    prepare_book_menu(ui, self.language);
                    if navigation_button(
                        ui,
                        Icon::ExternalLink,
                        self.language.text("在新窗口打开", "Open in new window"),
                        false,
                    ).clicked() {
                        open = Some(OpenTarget::NewWindow);
                        ui.close();
                    }
                    if navigation_button(ui, Icon::FolderOpen, reveal_label(self.language), false)
                        .clicked()
                    {
                        self.pending_reveal = Some(book.path.clone());
                        ui.close();
                    }
                    shelf_context_menu_separator(ui);

                    if in_to_read {
                        if navigation_button(
                            ui,
                            Icon::X,
                            self.language.text("从待读移除", "Remove from To Read"),
                            false,
                        )
                        .clicked()
                        {
                            self.shelf_edits.push_back(ShelfEdit::ToRead(vec![book.id.clone()], false));
                            ui.close();
                        }
                    } else if navigation_button(
                        ui,
                        Icon::CircleArrowRight,
                        self.language.text("添加到待读", "Add to To Read"),
                        false,
                    )
                    .clicked()
                    {
                        self.shelf_edits.push_back(ShelfEdit::ToRead(vec![book.id.clone()], true));
                        ui.close();
                    }

                    let add_to_group_resp = navigation_row(
                        ui,
                        Some(Icon::FolderMove),
                        self.language.text("分组至...", "Move to group…"),
                        false,
                        Some(Icon::ChevronRight),
                        palette().text,
                    );
                    egui::containers::menu::SubMenu::new().show(ui, &add_to_group_resp, |ui| {
                        prepare_shelf_menu(ui, crate::ui::interface_size(152.0).max(152.0));
                        if groups_snapshot.is_empty() {
                            ui.add_enabled_ui(false, |ui| {
                                navigation_row(ui, None, self.language.text("暂无分组", "No groups"), false, None, palette().muted)
                            });
                        } else {
                            for group in &groups_snapshot {
                                let is_current =
                                    current_group.as_deref() == Some(group.id.as_str());
                                if navigation_row(
                                    ui,
                                    None,
                                    &group.name,
                                    false,
                                    is_current.then_some(Icon::Check),
                                    palette().text,
                                )
                                .clicked()
                                {
                                    self.assign_books_to_group(
                                        &[book.id.clone()],
                                        Some(&group.id),
                                    );
                                    ui.close();
                                }
                            }
                        }
                    });

                    if is_finished {
                        if navigation_button(
                            ui,
                            Icon::BookOpen,
                            self.language.text("标记为仍在阅读", "Mark as reading"),
                            false,
                        )
                        .clicked()
                        {
                            self.shelf_edits.push_back(ShelfEdit::Finished(vec![book.id.clone()], false));
                            ui.close();
                        }
                    } else if navigation_button(
                        ui,
                        Icon::CheckCircle,
                        self.language.text("标记为读完", "Mark as finished"),
                        false,
                    )
                    .clicked()
                    {
                        self.shelf_edits.push_back(ShelfEdit::Finished(vec![book.id.clone()], true));
                        ui.close();
                    }

                    if matches!(self.shelf.active_filter, ShelfFilter::Group(_))
                        && current_group.is_some()
                        && navigation_button(
                            ui,
                            Icon::X,
                            self.language.text("从分组移除", "Remove from group"),
                            false,
                        )
                        .clicked()
                    {
                        self.assign_books_to_group(&[book.id.clone()], None);
                        ui.close();
                    }

                    shelf_context_menu_separator(ui);

                    if navigation_row(
                        ui,
                        Some(Icon::Trash2),
                        self.language.text("移出书架", "Remove from shelf"),
                        false,
                        None,
                        egui::Color32::from_rgb(217, 45, 32),
                    )
                    .clicked()
                    {
                        self.shelf.remove_confirmation = Some(ShelfRemoveConfirmation {
                            id: book.id.clone(),
                            title: book.title.clone(),
                        });
                        ui.close();
                    }
                });
            if !list_view && !over_more && !more_open {
                response.on_hover_text(&book.title);
            }
        }
        open
    }

    fn paint_grid_card(
        &mut self,
        ui: &egui::Ui,
        book: &LibraryBook,
        rect: egui::Rect,
        metrics: ShelfCardMetrics,
        is_hovered: bool,
    ) -> egui::Rect {
        let texture = self.cover_texture(ui.ctx(), book);
        let painter = ui.painter();
        let slot_rect = egui::Rect::from_min_size(
            rect.min + Vec2::splat(f32::from(COVER_INSET)),
            Vec2::new(metrics.cover_width, metrics.cover_height),
        );
        let cover_rect = if let Some(texture) = texture {
            let cover = cover_contain_rect(slot_rect, texture.size_vec2());
            paint_apple_books_cover(ui, cover, &texture, is_hovered);
            cover
        } else {
            painter.rect_filled(slot_rect, COVER_RADIUS, palette().surface_muted);
            if is_hovered {
                painter.rect_filled(
                    slot_rect,
                    COVER_RADIUS,
                    egui::Color32::from_white_alpha(if palette().background.r() < 128 { 14 } else { 18 }),
                );
            }
            paint_icon(
                ui,
                egui::Rect::from_center_size(slot_rect.center(), Vec2::splat(24.0)),
                Icon::BookOpen,
                palette().muted,
            );
            slot_rect
        };

        let title_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 12.0, slot_rect.bottom() + 12.0),
            Vec2::new(metrics.card_width - 24.0, 20.0),
        );
        let title = painter.layout_job(single_line_card_text_job(
            book.title.clone(),
            crate::ui::InterfaceWeight::Bold.font(ui.ctx(), crate::ui::scaled_font_size(12.0)),
            palette().text,
            title_rect.width(),
        ));
        painter.with_clip_rect(title_rect).galley(title_rect.min, title, palette().text);

        painter.text(
            egui::pos2(rect.left() + 12.0, rect.bottom() - 18.0),
            egui::Align2::LEFT_CENTER,
            self.statistics.badge(&book.id, self.language),
            egui::FontId::proportional(11.0),
            palette().muted,
        );
        cover_rect
    }

    fn cover_texture(&mut self, ctx: &egui::Context, book: &LibraryBook) -> Option<TextureHandle> {
        self.pane.covers
            .texture(ctx, &book.id, book.cover_path.as_deref()?)
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(error) = &self.shelf.error {
            show_toast(
                ctx,
                "shelf-error",
                error,
                ToastKind::Error,
                chrome::notice_offset(),
                false,
            );
        } else if let Some(notice) = &self.shelf.notice {
            show_toast(
                ctx,
                "shelf-notice",
                notice,
                ToastKind::Success,
                chrome::notice_offset(),
                false,
            );
        }
        let confirmation = self.shelf.remove_confirmation.clone();
        if let Some(confirmation) = confirmation {
            let mut cancel = false;
            let mut remove = false;
            let screen_width = crate::ui::overlay_rect(ctx).width();
            let modal_width = (screen_width - 48.0).clamp(280.0, 380.0).min(screen_width);
            let modal = crate::ui::modal(ctx, egui::Id::unique("shelf-remove-book-modal"), 0.42)
                .frame(
                    egui::Frame::new()
                        .fill(palette().surface)
                        .stroke(egui::Stroke::new(1.0, palette().border))
                        .corner_radius(12)
                        .inner_margin(egui::Margin::symmetric(22, 18)),
                )
                .show(ctx, |ui| {
                    ui.set_width(modal_width);
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                    ui.label(
                        RichText::new(self.language.text("移除书籍", "Remove book"))
                            .size(crate::ui::scaled_font_size(17.0))
                            .strong()
                            .color(palette().text),
                    );
                    ui.label(
                        RichText::new(self.language.text(
                            "只会移除这台设备上的本地副本，不会删除云端文件。",
                            "This only removes the local copy from this device. Cloud files are not deleted.",
                        ))
                        .size(crate::ui::scaled_font_size(12.0))
                        .color(palette().muted),
                    );
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(palette().surface_muted)
                        .stroke(egui::Stroke::new(1.0, palette().border))
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width((modal_width - 24.0).max(1.0));
                            ui.label(
                                RichText::new(&confirmation.title)
                                    .size(crate::ui::scaled_font_size(13.0))
                                    .strong()
                                    .color(palette().text),
                            );
                        });
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if dialog_danger_button(ui, self.language.text("移除", "Remove")).clicked()
                        {
                            remove = true;
                        }
                        if dialog_action_button(ui, self.language.text("取消", "Cancel"), false)
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });
            cancel |= modal.should_close();
            if remove {
                self.shelf.remove_confirmation = None;
                self.remove_book(&confirmation.id);
            } else if cancel {
                self.shelf.remove_confirmation = None;
            }
        }
        self.group_modal(ctx);
        self.batch_remove_modal(ctx);
    }

    fn navigate(&mut self, entry: ShelfNavEntry) {
        self.shelf.overlay_open = false;
        if self.shelf.nav_history.get(self.shelf.nav_cursor) == Some(&entry) {
            if self.statistics.open {
                self.statistics.close_detail();
            }
            return;
        }
        self.shelf.nav_history.truncate(self.shelf.nav_cursor + 1);
        self.shelf.nav_history.push(entry.clone());
        self.shelf.nav_cursor = self.shelf.nav_history.len() - 1;
        self.apply_nav_entry(entry);
    }

    fn can_nav_back(&self) -> bool {
        self.shelf.nav_cursor > 0 || (self.statistics.open && self.statistics.has_detail())
    }

    fn can_nav_forward(&self) -> bool {
        self.shelf.nav_cursor + 1 < self.shelf.nav_history.len()
    }

    fn apply_nav_entry(&mut self, entry: ShelfNavEntry) {
        self.shelf.overlay_open = false;
        self.shelf.exit_selection();
        match entry {
            ShelfNavEntry::Shelf(filter) => {
                self.statistics.open = false;
                self.statistics.close_detail();
                self.shelf.enter_filter(filter);
            }
            ShelfNavEntry::Statistics => {
                if !self.statistics.open {
                    self.open_statistics();
                }
            }
        }
        self.persist_shelf_ui_state();
    }

    fn nav_back(&mut self) {
        if self.statistics.open && self.statistics.close_detail() {
            return;
        }
        if self.shelf.nav_cursor > 0 {
            self.shelf.nav_cursor -= 1;
            let entry = self.shelf.nav_history[self.shelf.nav_cursor].clone();
            self.apply_nav_entry(entry);
        }
    }

    fn nav_forward(&mut self) {
        if self.can_nav_forward() {
            self.shelf.nav_cursor += 1;
            let entry = self.shelf.nav_history[self.shelf.nav_cursor].clone();
            self.apply_nav_entry(entry);
        }
    }

    fn handle_navigation_shortcuts(&mut self, ctx: &egui::Context) {
        if self.shelf.overlay_open {
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.shelf.overlay_open = false;
            }
            return;
        }
        if ctx.text_edit_focused() {
            return;
        }
        if self.shelf.has_selection()
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.shelf.exit_selection();
            return;
        }
        if self.can_nav_back()
            && ctx.input_mut(|input| {
                self.return_to_shelf_shortcut.consume(input)
                    || (self.statistics.open
                        && input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            })
        {
            self.nav_back();
        } else if self.can_nav_forward()
            && ctx.input_mut(|input| self.shelf_forward_shortcut.consume(input))
        {
            self.nav_forward();
        }
    }

    fn persist_shelf_ui_state(&mut self) {
        let snapshot = crate::preferences::ShelfUiState {
            sidebar_expanded: self.shelf.sidebar_expanded,
            list_view: self.shelf.list_view,
            last_page: if self.statistics.open {
                "statistics".into()
            } else {
                "shelf".into()
            },
            active_filter: self.shelf.active_filter.to_stored(),
            to_read_book_ids: self.legacy_to_read.clone(),
            import_formats: self.imports.saved_formats.clone(),
        };
        self.shelf_edits.retain(|edit| !matches!(edit, ShelfEdit::SavePreferences(_)));
        self.shelf_edits.push_back(ShelfEdit::SavePreferences(snapshot));
    }

    fn validate_group_filter(&mut self) {
        // Drop stale history targets as well as the current filter after a
        // local deletion or a remote change, without adding history entries.
        let groups = &self.shelf.groups;
        let removed = |filter: &ShelfFilter| {
            matches!(filter, ShelfFilter::Group(id) if !groups.iter().any(|group| group.id == *id))
        };
        self.shelf.scroll_offsets.retain(|filter, _| !removed(filter));
        if self.shelf.nav_history.iter().any(|entry| {
            matches!(entry, ShelfNavEntry::Shelf(filter) if removed(filter))
        }) {
            let mut cursor = 0;
            let mut history = Vec::new();
            for (index, mut entry) in self.shelf.nav_history.drain(..).enumerate() {
                if matches!(&entry, ShelfNavEntry::Shelf(filter) if removed(filter)) {
                    entry = ShelfNavEntry::Shelf(ShelfFilter::All);
                }
                if history.last() != Some(&entry) {
                    history.push(entry);
                }
                if index == self.shelf.nav_cursor {
                    cursor = history.len() - 1;
                }
            }
            self.shelf.nav_history = history;
            self.shelf.nav_cursor = cursor;
        }
        if removed(&self.shelf.active_filter) {
            self.shelf.enter_filter(ShelfFilter::All);
            self.shelf.exit_selection();
            self.persist_shelf_ui_state();
        }
    }

    fn assign_books_to_group(&mut self, book_ids: &[String], group_id: Option<&str>) {
        self.shelf_edits.push_back(ShelfEdit::Group(book_ids.to_vec(), group_id.map(str::to_owned)));
    }

    fn group_modal(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.shelf.group_dialog.clone() else {
            return;
        };
        let deleting = matches!(dialog, GroupDialogState::Delete { .. });
        let mut cancel = false;
        let mut submit = false;
        let screen_width = crate::ui::overlay_rect(ctx).width();
        let modal_width = (screen_width - 48.0).clamp(280.0, 360.0).min(screen_width);
        let modal = crate::ui::modal(ctx, egui::Id::unique("shelf-group-modal"), 0.42)
            .frame(
                egui::Frame::new()
                    .fill(palette().surface)
                    .stroke(egui::Stroke::new(1.0, palette().border))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(22, 18)),
            )
            .show(ctx, |ui| {
                ui.set_width(modal_width);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                let title = match &dialog {
                    GroupDialogState::Create { .. } => self.language.text("新建分组", "New group"),
                    GroupDialogState::Rename { .. } => self.language.text("重命名分组", "Rename group"),
                    GroupDialogState::Delete { .. } => self.language.text("删除分组", "Delete group"),
                };
                ui.label(
                    RichText::new(title)
                        .size(crate::ui::scaled_font_size(17.0))
                        .strong()
                        .color(palette().text),
                );
                let valid = match &mut dialog {
                    GroupDialogState::Delete { name, .. } => {
                        ui.label(format!("「{name}」"));
                        ui.label(self.language.text("分组中的书籍会保留在书架上。", "Books in this group will stay in your library."));
                        true
                    }
                    GroupDialogState::Create { name } | GroupDialogState::Rename { name, .. } => {
                        let id = ui.scope_id().with("group-name");
                        let first_frame = ctx.read_response(id).is_none();
                        let entry = crate::ui::singleline_field(
                            ui,
                            ui.available_width(),
                            egui::TextEdit::singleline(name)
                                .id(id)
                                .hint_text(self.language.text("输入分组名称", "Group name")),
                        );
                        if first_frame {
                            entry.request_focus();
                            if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
                                state.cursor.set_char_range(Some(
                                    egui::text::CCursorRange::select_all_str(name),
                                ));
                                state.store(ctx, id);
                            }
                        }
                        if entry.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit = !name.trim().is_empty();
                        }
                        !name.trim().is_empty()
                    }
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if deleting {
                        submit = dialog_danger_button(ui, self.language.text("删除", "Delete")).clicked();
                    } else {
                        submit |= ui.add_enabled_ui(valid, |ui| {
                            dialog_action_button(ui, self.language.text("确定", "Save"), true).clicked()
                        }).inner;
                    }
                    if dialog_action_button(ui, self.language.text("取消", "Cancel"), false)
                        .clicked()
                    {
                        cancel = true;
                    }
                });
            });
        cancel |= modal.should_close();
        if submit {
            self.shelf.group_dialog = None;
            if let GroupDialogState::Create { name } = &dialog
                && self.imports.create_group(name)
            {
                return;
            }
            self.shelf_edits.push_back(ShelfEdit::EditGroup(dialog));
        } else if cancel {
            self.shelf.group_dialog = None;
        } else {
            self.shelf.group_dialog = Some(dialog);
        }
    }

    fn batch_remove_modal(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.shelf.batch_remove_confirmation.clone() else {
            return;
        };
        let mut cancel = false;
        let mut remove = false;
        let screen_width = crate::ui::overlay_rect(ctx).width();
        let modal_width = (screen_width - 48.0).clamp(280.0, 380.0).min(screen_width);
        let modal = crate::ui::modal(ctx, egui::Id::unique("shelf-batch-remove-modal"), 0.42)
            .frame(
                egui::Frame::new()
                    .fill(palette().surface)
                    .stroke(egui::Stroke::new(1.0, palette().border))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(22, 18)),
            )
            .show(ctx, |ui| {
                ui.set_width(modal_width);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                ui.label(
                    RichText::new(self.language.text("移除 {n} 本书籍","Remove {n} books").replace("{n}", &ids.len().to_string()))
                    .size(crate::ui::scaled_font_size(17.0))
                    .strong()
                    .color(palette().text),
                );
                ui.label(
                    RichText::new(self.language.text(
                        "只会移除这台设备上的本地副本，不会删除云端文件。",
                        "This only removes local copies from this device. Cloud files are not deleted.",
                    ))
                    .size(crate::ui::scaled_font_size(12.0))
                    .color(palette().muted),
                );
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if dialog_danger_button(ui, self.language.text("移除", "Remove")).clicked() {
                        remove = true;
                    }
                    if dialog_action_button(ui, self.language.text("取消", "Cancel"), false)
                        .clicked()
                    {
                        cancel = true;
                    }
                });
            });
        cancel |= modal.should_close();
        if remove {
            self.shelf.batch_remove_confirmation = None;
            for id in &ids {
                self.remove_book(id);
            }
            self.shelf.exit_selection();
        } else if cancel {
            self.shelf.batch_remove_confirmation = None;
        }
    }

    fn show_notice(&mut self, message: String) {
        self.shelf.error = None;
        self.shelf.error_dismiss_at = None;
        self.shelf.notice = Some(message);
        self.shelf.notice_dismiss_at = Some(Instant::now() + NOTICE_AUTO_DISMISS_DELAY);
    }

    fn show_error(&mut self, message: String) {
        self.shelf.notice = None;
        self.shelf.notice_dismiss_at = None;
        self.shelf.error = Some(message);
        self.shelf.error_dismiss_at = Some(Instant::now() + NOTICE_AUTO_DISMISS_DELAY);
    }

    fn dismiss_transient_messages_if_due(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if self
            .shelf
            .notice_dismiss_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.shelf.notice = None;
            self.shelf.notice_dismiss_at = None;
        }
        if self
            .shelf
            .error_dismiss_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.shelf.error = None;
            self.shelf.error_dismiss_at = None;
        }
        if let Some(deadline) = [self.shelf.notice_dismiss_at, self.shelf.error_dismiss_at]
            .into_iter()
            .flatten()
            .min()
        {
            ctx.request_repaint_after(deadline.saturating_duration_since(now));
        }
    }
}

fn single_line_card_text_job(
    text: String,
    font_id: egui::FontId,
    color: Color32,
    max_width: f32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple(text, font_id, color, max_width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShelfSelectionDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShelfKeyboardAction {
    Move(ShelfSelectionDirection),
    FocusSelection,
    Open,
}

const fn shelf_book_focus_filter() -> egui::EventFilter {
    egui::EventFilter {
        tab: false,
        horizontal_arrows: true,
        vertical_arrows: true,
        escape: false,
    }
}

/// Allocates the entire scroll extent but instantiates only visible rows and
/// one row of overscan. Returns whether the requested keyboard target exists.
#[derive(Clone, Copy, Debug)]
struct ShelfCardMetrics {
    columns: usize,
    card_width: f32,
    card_height: f32,
    cover_width: f32,
    cover_height: f32,
}

impl ShelfCardMetrics {
    fn card_size(self) -> Vec2 {
        Vec2::new(self.card_width, self.card_height)
    }
}

const SHELF_GRID_GAP_X: f32 = 6.0;

fn shelf_card_metrics(available_width: f32) -> ShelfCardMetrics {
    let columns = shelf_grid_columns(available_width);
    let total_gap = SHELF_GRID_GAP_X * columns.saturating_sub(1) as f32;
    let card_width = ((available_width - total_gap) / columns as f32)
        .floor()
        .clamp(CARD_WIDTH, 232.0);
    let cover_width = (card_width - f32::from(COVER_INSET) * 2.0).max(80.0);
    let cover_height = (cover_width * (COVER_HEIGHT / COVER_WIDTH)).round();
    let card_height = cover_height + (CARD_HEIGHT - COVER_HEIGHT);
    ShelfCardMetrics {
        columns,
        card_width,
        card_height,
        cover_width,
        cover_height,
    }
}

fn show_virtual_shelf_grid(
    ui: &mut egui::Ui,
    count: usize,
    columns: usize,
    card_size: Vec2,
    row_gap: f32,
    focus_index: Option<usize>,
    mut card: impl FnMut(&mut egui::Ui, usize),
) -> bool {
    let row_height = card_size.y + row_gap;
    let rows = count.div_ceil(columns);
    let (grid_rect, _) = ui.allocate_exact_size(
        Vec2::new(
            ui.available_width(),
            (rows as f32 * row_height - row_gap).max(0.0),
        ),
        egui::Sense::hover(),
    );
    if let Some(index) = focus_index {
        ui.scroll_to_rect(
            egui::Rect::from_min_size(
                grid_rect.min + Vec2::new(0.0, (index / columns) as f32 * row_height),
                card_size,
            ),
            None,
        );
    }
    let clip = ui.clip_rect();
    let first_row = (((clip.top() - grid_rect.top()) / row_height)
        .floor()
        .max(0.0) as usize)
        .saturating_sub(1)
        .min(rows);
    let last_row = (((clip.bottom() - grid_rect.top()) / row_height)
        .ceil()
        .max(0.0) as usize)
        .saturating_add(1)
        .min(rows);
    let visible = first_row * columns..(last_row * columns).min(count);
    let target_visible = focus_index.is_none_or(|index| visible.contains(&index));
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
            grid_rect.min + Vec2::new(0.0, first_row as f32 * row_height),
            Vec2::new(
                grid_rect.width(),
                (last_row - first_row) as f32 * row_height,
            ),
        )),
        |ui| {
            egui::Grid::new("shelf-grid")
                .num_columns(columns)
                .spacing(Vec2::new(SHELF_GRID_GAP_X, row_gap))
                .show(ui, |ui| {
                    for index in visible {
                        card(ui, index);
                        if (index + 1) % columns == 0 {
                            ui.end_row();
                        }
                    }
                });
        },
    );
    target_visible
}

fn shelf_grid_columns(available_width: f32) -> usize {
    let mut columns = 1_usize;
    let mut occupied = CARD_WIDTH;
    while occupied + SHELF_GRID_GAP_X + CARD_WIDTH <= available_width {
        columns += 1;
        occupied += SHELF_GRID_GAP_X + CARD_WIDTH;
    }
    columns
}

fn shelf_keyboard_action(ui: &mut egui::Ui, search_has_focus: bool) -> Option<ShelfKeyboardAction> {
    ui.input_mut(|input| {
        if search_has_focus {
            if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                return Some(ShelfKeyboardAction::FocusSelection);
            }
            if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                return Some(ShelfKeyboardAction::Open);
            }
            return None;
        }
        if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
            Some(ShelfKeyboardAction::Move(ShelfSelectionDirection::Left))
        } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) {
            Some(ShelfKeyboardAction::Move(ShelfSelectionDirection::Right))
        } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
            Some(ShelfKeyboardAction::Move(ShelfSelectionDirection::Up))
        } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
            Some(ShelfKeyboardAction::Move(ShelfSelectionDirection::Down))
        } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
            Some(ShelfKeyboardAction::Open)
        } else {
            None
        }
    })
}

fn move_shelf_selection(
    current: usize,
    book_count: usize,
    columns: usize,
    direction: ShelfSelectionDirection,
) -> usize {
    if book_count == 0 {
        return 0;
    }
    let current = current.min(book_count - 1);
    let columns = columns.max(1);
    match direction {
        ShelfSelectionDirection::Left => current.saturating_sub(1),
        ShelfSelectionDirection::Right => (current + 1).min(book_count - 1),
        ShelfSelectionDirection::Up => current.saturating_sub(columns),
        ShelfSelectionDirection::Down => (current + columns).min(book_count - 1),
    }
}

fn cover_contain_rect(slot: egui::Rect, image_size: Vec2) -> egui::Rect {
    if image_size.x <= 0.0
        || image_size.y <= 0.0
        || !image_size.x.is_finite()
        || !image_size.y.is_finite()
    {
        return slot;
    }
    let aspect = (image_size.x / image_size.y).clamp(0.55, 1.35);
    let slot_aspect = slot.width() / slot.height().max(1.0);
    let (width, height) = if aspect > slot_aspect {
        let w = slot.width();
        (w, (w / aspect).min(slot.height()))
    } else {
        let h = slot.height();
        ((h * aspect).min(slot.width()), h)
    };
    let left = slot.center().x - width * 0.5;
    let top = slot.bottom() - height;
    egui::Rect::from_min_size(egui::pos2(left, top), Vec2::new(width, height))
}

fn book_more_rect(rect: egui::Rect, grid_cover: Option<egui::Rect>) -> egui::Rect {
    let center = match grid_cover {
        Some(cover) => cover.right_top() + egui::vec2(-selection::BADGE_INSET, selection::BADGE_INSET),
        None => rect.right_center() - egui::vec2(24., 0.),
    };
    egui::Rect::from_center_size(center, Vec2::splat(2. * selection::BADGE_HIT_RADIUS))
}

fn paint_book_more_button(ui: &egui::Ui, center: egui::Pos2, list_view: bool, active: bool) {
    let p = palette();
    let (gap, ink) = if list_view {
        if active {
            ui.painter().circle_filled(center, 14., p.hovered_fill);
        }
        (5., if active { p.text } else { p.icon })
    } else {
        // Keep the opacity constant so hover is visible even on white covers.
        let fill = if active {
            p.background.lerp_to_gamma(p.text, 0.2)
        } else {
            p.background
        };
        ui.painter().circle_filled(center, selection::BADGE_RADIUS, fill.gamma_multiply(0.65));
        (4., p.text)
    };
    for dx in [-gap, 0., gap] {
        ui.painter().circle_filled(center + egui::vec2(dx, 0.), 1.25, ink);
    }
}

fn shelf_book_long_pressed(response: &egui::Response) -> bool {
    if response.long_touched() {
        return true;
    }
    if !response.is_pointer_button_down_on() || !response.contains_pointer() {
        return false;
    }
    let remaining = response.ctx.input(|input| {
        let pointer = &input.pointer;
        if !input.focused || !pointer.primary_down() || !pointer.could_any_button_be_click() {
            return None;
        }
        let started = pointer.press_start_time()?;
        Some((BOOK_SELECTION_HOLD.as_secs_f64() - (input.time - started)).max(0.0))
    });
    match remaining {
        Some(seconds) if seconds <= 0.0 => true,
        Some(seconds) => {
            response.ctx.request_repaint_after(Duration::from_secs_f64(seconds));
            false
        }
        None => false,
    }
}

fn book_click_target(
    button: egui::PointerButton,
    modifiers: egui::Modifiers,
    default: OpenTarget,
    shortcuts: &[crate::preferences::BookMouseShortcut],
) -> Option<OpenTarget> {
    if crate::preferences::BookMouseShortcut::from_click(button, modifiers)
        .is_some_and(|binding| shortcuts.contains(&binding))
    {
        Some(OpenTarget::NewWindow)
    } else {
        (button == egui::PointerButton::Primary).then_some(default)
    }
}

fn shelf_book_clicked(response: &egui::Response, ignored_release: Option<egui::Id>) -> bool {
    response.clicked()
        && !(ignored_release == Some(response.id) && response.clicked_by(egui::PointerButton::Primary))
}

fn paint_apple_books_cover(
    ui: &egui::Ui,
    cover_rect: egui::Rect,
    texture: &egui::TextureHandle,
    hovered: bool,
) {
    let book_radius = COVER_RADIUS;
    let painter = ui.painter();
    let is_dark = palette().background.r() < 128;
    let (contact_a, mid_a, ambient_a) = if is_dark {
        (56, 42, 30)
    } else {
        (42, 30, 20)
    };
    let shadows = [
        // Tight neutral contact shadow directly beneath the book
        (
            cover_rect,
            egui::Shadow {
                offset: [0, 1],
                blur: 3,
                spread: 0,
                color: egui::Color32::from_black_alpha(contact_a),
            },
        ),
        // Medium elevation shadow
        (
            cover_rect.shrink2(Vec2::new(2.0, 1.0)),
            egui::Shadow {
                offset: [0, 5],
                blur: 14,
                spread: 0,
                color: egui::Color32::from_black_alpha(mid_a),
            },
        ),
        // Wide soft ambient drop shadow
        (
            cover_rect.shrink2(Vec2::new(4.0, 2.0)),
            egui::Shadow {
                offset: [0, 9],
                blur: 28,
                spread: 0,
                color: egui::Color32::from_black_alpha(ambient_a),
            },
        ),
    ];
    for (shadow_rect, shadow) in shadows {
        painter.add(shadow.as_shape(shadow_rect, book_radius));
    }
    egui::Image::new(texture)
        .uv(cover_uv_rect(cover_rect.size(), texture.size_vec2()))
        .fit_to_exact_size(cover_rect.size())
        .corner_radius(book_radius)
        .show_loading_spinner(false)
        .paint_at(ui, cover_rect);

    // Restrained Apple Books left-edge spine crease (~6% width, smooth gradient,
    // inset vertically by 1pt so it stays cleanly inside the corner radius).
    let w = cover_rect.width();
    let stops: &[(f32, egui::Color32)] = &[
        (0.000, egui::Color32::from_black_alpha(28)),
        (0.010, egui::Color32::from_white_alpha(44)),
        (0.022, egui::Color32::from_black_alpha(30)),
        (0.036, egui::Color32::from_white_alpha(14)),
        (0.060, egui::Color32::TRANSPARENT),
    ];
    let mut mesh = egui::Mesh::default();
    let top = cover_rect.top() + 1.0;
    let bottom = cover_rect.bottom() - 1.0;
    for (i, &(t, color)) in stops.iter().enumerate() {
        let x = cover_rect.left() + w * t;
        mesh.colored_vertex(egui::pos2(x, top), color);
        mesh.colored_vertex(egui::pos2(x, bottom), color);
        if i > 0 {
            let base = (i as u32 - 1) * 2;
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 1, base + 3, base + 2);
        }
    }
    painter.add(egui::Shape::mesh(mesh));

    // Subtle top-edge specular highlight (instead of a full-perimeter white ring)
    painter.line_segment(
        [
            egui::pos2(cover_rect.left() + 1.0, cover_rect.top() + 0.5),
            egui::pos2(cover_rect.right() - 5.0, cover_rect.top() + 0.5),
        ],
        egui::Stroke::new(
            0.5,
            egui::Color32::from_white_alpha(if is_dark { 26 } else { 48 }),
        ),
    );

    // Restrained outer hairline; in dark mode use low-contrast light edge so dark covers separate
    let outline_color = if is_dark {
        egui::Color32::from_white_alpha(24)
    } else {
        egui::Color32::from_black_alpha(26)
    };
    painter.rect_stroke(
        cover_rect,
        book_radius,
        egui::Stroke::new(0.5, outline_color),
        egui::StrokeKind::Outside,
    );

    // Cover-fitted hover cue that keeps the drop shadow clean and stable
    if hovered {
        painter.rect_filled(
            cover_rect,
            book_radius,
            egui::Color32::from_white_alpha(if is_dark { 14 } else { 18 }),
        );
    }
}

#[allow(dead_code)]
fn cover_uv_rect(bounds_size: Vec2, image_size: Vec2) -> egui::Rect {
    let full = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    if bounds_size.x <= 0.0
        || bounds_size.y <= 0.0
        || !bounds_size.x.is_finite()
        || !bounds_size.y.is_finite()
        || image_size.x <= 0.0
        || image_size.y <= 0.0
        || !image_size.x.is_finite()
        || !image_size.y.is_finite()
    {
        return full;
    }
    let bounds_aspect = bounds_size.x / bounds_size.y;
    let image_aspect = image_size.x / image_size.y;
    if image_aspect > bounds_aspect {
        let visible_width = bounds_aspect / image_aspect;
        let inset = (1.0 - visible_width) / 2.0;
        egui::Rect::from_min_max(egui::pos2(inset, 0.0), egui::pos2(1.0 - inset, 1.0))
    } else if image_aspect < bounds_aspect {
        let visible_height = image_aspect / bounds_aspect;
        let inset = (1.0 - visible_height) / 2.0;
        egui::Rect::from_min_max(egui::pos2(0.0, inset), egui::pos2(1.0, 1.0 - inset))
    } else {
        full
    }
}

fn shelf_search_hint(language: AppLanguage, book_count: usize) -> String {
    match language.resolved() {
        AppLanguage::SimplifiedChinese => "搜索书名或作者".into(),
        AppLanguage::English if book_count == 1 => "Search title or author in 1 book".into(),
        AppLanguage::English => format!("Search titles or authors in {book_count} books"),
        other => other
            .text("搜索书名或作者", "Search by title or author")
            .into(),
    }
}

/// The card to highlight when the reader returns to the shelf. The book that
/// was open wins, because the activity refresh that reorders the shelf may not
/// have landed yet; otherwise the caller leaves the choice to the sorted list.
fn selection_after_reader(last_opened: Option<&str>, books: &[LibraryBook]) -> Option<String> {
    last_opened
        .filter(|id| books.iter().any(|book| book.id == *id))
        .map(ToOwned::to_owned)
}

/// Defer automatic selection until reading activity arrives. An explicit
/// choice made during startup, including search or keyboard navigation, wins.
fn update_shelf_selection(
    selected: &mut Option<String>,
    list: &ShelfList,
    activity_ready: bool,
) -> bool {
    if !activity_ready
        || selected
            .as_ref()
            .is_some_and(|id| list.positions.contains_key(id))
    {
        return false;
    }
    let next = list.books.first().map(|book| book.id.clone());
    let changed = *selected != next;
    *selected = next;
    changed
}

fn sort_shelf_books(books: &mut [LibraryBook], read_activity: &HashMap<String, u64>) {
    shelf::sort_books(books, Order::Recent, |book| BookOrder {
        id: &book.id,
        title: &book.title,
        added_at: book.added_at,
        last_read: read_activity.get(&book.id).copied().unwrap_or_default(),
        progress: 0.0,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_clicks_follow_window_preference_and_explicit_shortcuts() {
        use egui::{Modifiers, PointerButton::{Middle, Primary, Secondary}};
        use OpenTarget::{CurrentWindow, NewWindow};
        let bindings = crate::preferences::ShortcutPreferences::default().new_window_mouse;
        for target in [CurrentWindow, NewWindow] {
            let click = |button, modifiers| book_click_target(button, modifiers, target, &bindings);
            assert_eq!(click(Primary, Modifiers::NONE), Some(target));
            assert_eq!(click(Primary, Modifiers::SHIFT), Some(NewWindow));
            assert_eq!(click(Middle, Modifiers::NONE), Some(NewWindow));
            assert_eq!(click(Secondary, Modifiers::NONE), None);
            assert_eq!(book_click_target(Middle, Modifiers::NONE, target, &[]), None);
            assert_eq!(book_click_target(Primary, Modifiers::SHIFT, target, &[]), Some(target));
        }
    }

    #[test]
    fn book_long_press_uses_the_hold_deadline_and_consumes_only_its_release() {
        let ctx = egui::Context::default();
        let position = egui::pos2(24.0, 24.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut ignored_release = None;
        let mut frame = |time, events| {
            let mut result = (false, false);
            let mut output = ctx.run_ui(
                egui::RawInput { time: Some(time), events, ..Default::default() },
                |ui| {
                    if ui.input(|input| input.pointer.primary_pressed()) {
                        ignored_release = None;
                    }
                    let (_, response) = ui.allocate_exact_size(Vec2::splat(120.0), egui::Sense::click());
                    let held = ignored_release.is_none() && shelf_book_long_pressed(&response);
                    if held {
                        ignored_release = Some(response.id);
                    }
                    result = (held, shelf_book_clicked(&response, ignored_release));
                },
            );
            output.textures_delta.clear();
            result
        };

        frame(0.0, vec![egui::Event::PointerMoved(position)]);
        assert_eq!(frame(0.1, vec![button(true)]), (false, false));
        assert_eq!(frame(0.4, vec![]), (false, false));
        assert_eq!(frame(0.65, vec![]), (true, false));
        assert_eq!(frame(0.7, vec![button(false)]), (false, false));
        assert_eq!(frame(1.0, vec![button(true)]), (false, false));
        assert_eq!(frame(1.1, vec![button(false)]), (false, true));

        frame(2.0, vec![button(true)]);
        frame(2.1, vec![egui::Event::PointerMoved(position + Vec2::new(24.0, 0.0))]);
        frame(2.3, vec![egui::Event::PointerMoved(position)]);
        assert_eq!(frame(2.55, vec![]), (false, false));
        assert_eq!(frame(2.6, vec![button(false)]), (false, false));
    }

    #[test]
    fn virtual_shelf_preserves_scroll_extent_and_keyboard_jump() {
        let ctx = egui::Context::default();
        let mut focus_pending = true;
        let mut saw_target = false;
        for frame in 0..5 {
            let mut cards = Vec::new();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(650.0, 600.0),
                    )),
                    time: Some(frame as f64),
                    ..Default::default()
                },
                |ui| {
                    cards.clear();
                    let output = egui::ScrollArea::vertical().show(ui, |ui| {
                        show_virtual_shelf_grid(
                            ui,
                            70,
                            3,
                            Vec2::new(CARD_WIDTH, CARD_HEIGHT),
                            24.0,
                            focus_pending.then_some(69),
                            |ui, index| {
                                cards.push(index);
                                ui.allocate_exact_size(
                                    Vec2::new(CARD_WIDTH, CARD_HEIGHT),
                                    egui::Sense::click(),
                                );
                            },
                        )
                    });
                    assert!((output.content_size.y - (24.0 * 324.0 - 24.0)).abs() < 1.0);
                    if output.inner {
                        focus_pending = false;
                        saw_target = true;
                    }
                },
            );
            output.textures_delta.clear();
            assert!(cards.len() <= 15, "rendered {} cards", cards.len());
            if saw_target {
                assert!(cards.contains(&69));
                break;
            }
        }
        assert!(saw_target, "offscreen keyboard target must become visible");
    }

    fn test_list(books: &[LibraryBook]) -> Arc<ShelfList> {
        ShelfViewCache::default().list("", &ShelfFilter::All, |_| books.to_vec())
    }

    #[test]
    fn shelf_list_reuses_only_the_current_query_filter_and_snapshot() {
        let mut cache = ShelfViewCache::default();
        let first = cache.list(" Author ", &ShelfFilter::All, |query| {
            assert_eq!(query, "author");
            vec![book("first", 1), book("second", 2)]
        });
        let again = cache.list("Author", &ShelfFilter::All, |_| {
            panic!("rebuilt while scrolling")
        });
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(again.positions["second"], 1);

        let group = ShelfFilter::Group("group".into());
        let filtered = cache.list("Author", &group, |_| vec![book("second", 2)]);
        assert_eq!(filtered.positions["second"], 0);
        let empty = cache.list("other", &group, |_| Vec::new());
        assert!(empty.books.is_empty());
        cache = ShelfViewCache::default();
        let refreshed = cache.list("other", &group, |_| vec![book("added", 3)]);
        assert_eq!(refreshed.positions["added"], 0);
        assert_eq!(first.books.len(), 2);
    }

    fn book(id: &str, added_at: u64) -> LibraryBook {
        LibraryBook {
            cached_toc: None,
            id: id.into(),
            title: id.into(),
            authors: Vec::new(),
            file_name: format!("{id}.epub"),
            path: PathBuf::from(format!("{id}.epub")),
            cover_path: None,
            added_at,
        }
    }

    #[test]
    fn shelf_menus_follow_body_size_and_leave_room_for_trailing_icons() {
        use egui::{FontId, Shape, TextStyle};
        let ctx = egui::Context::default();
        let names = ["Remove from To Read", "Move to group…", "A very long group name that must be truncated"];
        for size in [12.0, 14.0, 24.0] {
            let mut rows = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.style_mut().text_styles.insert(TextStyle::Body, FontId::proportional(size));
                prepare_book_menu(ui, AppLanguage::English);
                rows.push(navigation_button(ui, Icon::X, names[0], false).rect);
                rows.push(navigation_row(
                    ui, Some(Icon::FolderMove), names[1], false,
                    Some(Icon::ChevronRight), palette().text,
                ).rect);
                prepare_shelf_menu(ui, 152.0);
                rows.push(navigation_row(
                    ui, None, names[2], false,
                    Some(Icon::Check), palette().text,
                ).rect);
            });
            output.textures_delta.clear();
            let labels = output.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Text(t) if names.contains(&t.galley.text()) => Some(t),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(labels.len(), 3);
            for (i, (label, rect)) in labels.iter().zip(rows).enumerate() {
                assert_eq!(rect.height(), 36.0);
                assert_eq!(label.galley.job.sections[0].format.font_id.size, size);
                assert_eq!(label.galley.elided, i == 2);
                assert!((label.pos.y + label.galley.mesh_bounds.center().y - rect.center().y).abs() < 0.01);
                if i != 0 {
                    assert!(label.pos.x + label.galley.size().x <= rect.right() - 23.0);
                }
            }
        }
    }

    #[test]
    fn cover_uv_uses_a_centered_object_fit_cover_crop() {
        let wide = cover_uv_rect(Vec2::new(2.0, 3.0), Vec2::new(2.0, 1.0));
        assert!((wide.center().x - 0.5).abs() < f32::EPSILON);
        assert!((wide.width() - 1.0 / 3.0).abs() < 0.001);
        assert!((wide.height() - 1.0).abs() < f32::EPSILON);

        let tall = cover_uv_rect(Vec2::new(2.0, 3.0), Vec2::new(1.0, 3.0));
        assert!((tall.center().y - 0.5).abs() < f32::EPSILON);
        assert!((tall.width() - 1.0).abs() < f32::EPSILON);
        assert!((tall.height() - 0.5).abs() < 0.001);
    }

    #[test]
    fn shelf_titles_use_the_same_single_line_truncation_contract_as_egui_labels() {
        let job = single_line_card_text_job(
            "A title that is much wider than the shelf card".into(),
            egui::FontId::proportional(12.0),
            Color32::WHITE,
            120.0,
        );
        assert_eq!(job.wrap.max_rows, 1);
        assert!(job.wrap.break_anywhere);
        assert_eq!(job.wrap.max_width, 120.0);
    }

    #[test]
    fn books_are_sorted_by_the_latest_import_or_reading_activity() {
        let mut books = vec![
            book("newly-imported", 400),
            book("recently-read", 100),
            book("older-activity", 200),
        ];
        let activity = HashMap::from([
            ("recently-read".into(), 500),
            ("older-activity".into(), 250),
        ]);

        sort_shelf_books(&mut books, &activity);

        assert_eq!(
            books
                .iter()
                .map(|book| book.id.as_str())
                .collect::<Vec<_>>(),
            vec!["recently-read", "newly-imported", "older-activity"]
        );
    }

    #[test]
    fn a_newer_unread_import_precedes_an_older_reading_activity() {
        let mut books = vec![book("read", 100), book("unread", 400)];
        let activity = HashMap::from([("read".into(), 300)]);

        sort_shelf_books(&mut books, &activity);

        assert_eq!(
            books
                .iter()
                .map(|book| book.id.as_str())
                .collect::<Vec<_>>(),
            vec!["unread", "read"]
        );
    }

    #[test]
    fn unread_books_are_sorted_by_latest_import_time() {
        let mut books = vec![book("old", 10), book("new", 30), book("middle", 20)];

        sort_shelf_books(&mut books, &HashMap::new());

        assert_eq!(
            books
                .iter()
                .map(|book| book.id.as_str())
                .collect::<Vec<_>>(),
            vec!["new", "middle", "old"]
        );
    }

    #[test]
    fn returning_from_the_reader_keeps_the_book_that_was_read_selected() {
        // Book "a" is still ranked first because its activity refresh is in
        // flight when the shelf paints its first frame back from the reader.
        let mut books = vec![book("a", 300), book("b", 100)];
        sort_shelf_books(&mut books, &HashMap::from([("a".into(), 400)]));
        assert_eq!(books[0].id, "a");

        assert_eq!(
            selection_after_reader(Some("b"), &books).as_deref(),
            Some("b")
        );
        assert_eq!(selection_after_reader(None, &books), None);
        assert_eq!(selection_after_reader(Some("missing"), &books), None);
    }

    #[test]
    fn startup_reads_the_activity_that_decides_the_first_highlight() {
        use rebook_publication::{LocatorV1, PublicationId, PublicationUrl};

        let path = std::env::temp_dir().join(format!(
            "torto-shelf-startup-activity-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        let store = SyncStore::open_at(path.clone(), "device-a").unwrap();
        let mut locator = LocatorV1::at_start(
            PublicationId::new("read").unwrap(),
            PublicationUrl::parse("chapter.xhtml").unwrap(),
        );
        locator.total_progression = Some(0.4);
        store.save_progress("read", &locator).unwrap();

        // "imported" was added after "read" was last opened, so a first frame
        // that has no activity yet would highlight the import instead.
        let mut books = vec![book("read", 100), book("imported", 300)];
        let mut activity = ReadingActivity::default();
        let mut selected = None;
        sort_shelf_books(&mut books, activity.times());
        assert_eq!(books[0].id, "imported");
        assert!(!update_shelf_selection(
            &mut selected,
            &test_list(&books),
            activity.is_ready()
        ));
        assert_eq!(selected, None, "loading must not select the newest import");

        // The same result that the background refresh publishes.
        activity.apply_snapshot(store.progress_activity_times().unwrap());
        sort_shelf_books(&mut books, activity.times());
        assert_eq!(books[0].id, "read");
        assert!(update_shelf_selection(
            &mut selected,
            &test_list(&books),
            activity.is_ready()
        ));
        assert_eq!(selected.as_deref(), Some("read"));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
    }

    #[test]
    fn startup_activity_does_not_replace_an_explicit_selection() {
        let mut books = vec![book("read", 100), book("imported", 300)];
        let mut selected = Some("imported".to_owned());
        assert!(!update_shelf_selection(&mut selected, &test_list(&books), false));
        sort_shelf_books(&mut books, &HashMap::from([("read".into(), 400)]));
        assert!(!update_shelf_selection(&mut selected, &test_list(&books), true));
        assert_eq!(selected.as_deref(), Some("imported"));
    }

    #[test]
    fn shelf_search_hint_includes_the_library_book_count() {
        assert_eq!(
            shelf_search_hint(AppLanguage::SimplifiedChinese, 27),
            "搜索书名或作者"
        );
        assert_eq!(
            shelf_search_hint(AppLanguage::English, 1),
            "Search title or author in 1 book"
        );
        assert_eq!(
            shelf_search_hint(AppLanguage::English, 27),
            "Search titles or authors in 27 books"
        );
    }

    #[test]
    fn shelf_selection_moves_within_the_current_grid() {
        assert_eq!(
            move_shelf_selection(0, 8, 3, ShelfSelectionDirection::Right),
            1
        );
        assert_eq!(
            move_shelf_selection(1, 8, 3, ShelfSelectionDirection::Down),
            4
        );
        assert_eq!(
            move_shelf_selection(4, 8, 3, ShelfSelectionDirection::Up),
            1
        );
        assert_eq!(
            move_shelf_selection(1, 8, 3, ShelfSelectionDirection::Left),
            0
        );
    }

    #[test]
    fn shelf_selection_stays_inside_partial_last_rows() {
        assert_eq!(
            move_shelf_selection(5, 8, 3, ShelfSelectionDirection::Down),
            7
        );
        assert_eq!(
            move_shelf_selection(7, 8, 3, ShelfSelectionDirection::Right),
            7
        );
        assert_eq!(
            move_shelf_selection(0, 8, 3, ShelfSelectionDirection::Up),
            0
        );
    }

    #[test]
    fn shelf_book_focus_keeps_arrow_keys_inside_the_grid() {
        let filter = shelf_book_focus_filter();

        assert!(filter.horizontal_arrows);
        assert!(filter.vertical_arrows);
        assert!(!filter.tab);
        assert!(!filter.escape);
    }
}
