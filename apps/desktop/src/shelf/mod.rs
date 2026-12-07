mod background;
pub(crate) mod covers;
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

use background::BackgroundJob;
use reading_activity::ReadingActivity;

use sync_schedule::SyncSchedule;

pub(crate) use sync_button::SyncButtonState;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, RichText, TextureHandle, Vec2};
use peniko::Blob;
use rebook_app_core::shelf::{self, BookOrder, Filter, Order};

use crate::async_task::{TaskResult, TaskSlot};
use crate::library::{LibraryBook, LibraryMetadataUpdate, LocalLibrary};
use crate::preferences::{self, AppLanguage};
use crate::reader::{BookDisplayMetadata, DesktopReader};
use crate::settings::AppliedSettings;
use crate::sync::{
    LocalSyncBook, SyncMode, SyncProgress, SyncReport, SyncSettings, SyncStage, SyncStore,
    append_sync_log, format_error_chain, run_sync,
};
use crate::ui::{
    Icon, ToastKind, dialog_action_button, dialog_danger_button, icon, icon_button, paint_icon,
    palette, show_toast,
};

const NOTICE_AUTO_DISMISS_DELAY: Duration = Duration::from_secs(3);
// Keep shelf notifications below the 28 px top inset and 44 px header so they
// never cover the import or settings actions.
const SHELF_TOAST_TOP_OFFSET: f32 = 84.0;
const SHELF_SCROLLBAR_GUTTER: f32 = 16.0;
const SHELF_ICON_RAIL_WIDTH: f32 = 48.0;
const CARD_WIDTH: f32 = 180.0;
const CARD_HEIGHT: f32 = 300.0;
const COVER_INSET: i8 = 10;
const COVER_WIDTH: f32 = 160.0;
const COVER_HEIGHT: f32 = 228.0;
const SHELF_TITLE_BOLD_OFFSET: f32 = 0.45;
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

pub(crate) struct ShelfFeature {
    statistics: crate::statistics::Page,
    shelf: ShelfState,
    import_task: TaskSlot<()>,
    pending_reader: Option<DesktopReader>,
    opening: opening::Opening,
    sidebar_preferences: crate::reader::chrome::SidebarPreferences,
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
    feedback_requested: bool,
    cover_textures: covers::CoverCache,
    read_activity: ReadingActivity,
    refresh_generation: u64,
    refresh_requested: bool,
    refresh_job: BackgroundJob<(u64, Result<ShelfSnapshot, String>)>,
    cover_job: BackgroundJob<Vec<(String, Vec<u8>)>>,
    shelf_edits: VecDeque<ShelfEdit>,
    shelf_edit_job: BackgroundJob<(ShelfEdit, Result<(), String>)>,
    legacy_to_read: Vec<String>,
    cover_attempts: std::collections::HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShelfFilter {
    All,
    Finished,
    ToRead,
    Group(String),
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
    sidebar_expanded: bool,
    renaming_group: Option<(String, String)>,
    multi_select_mode: bool,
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
                    _ => unreachable!(),
                }
                .map_err(|error| error.to_string())
            }
        }
    }
}

fn shelf_context_menu_frame() -> egui::Frame {
    let p = palette();
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(6))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: egui::Color32::from_black_alpha(28),
        })
}

fn apply_shelf_context_menu_style(ui: &mut egui::Ui) {
    let p = palette();
    let style = ui.style_mut();
    style.visuals.window_fill = p.surface;
    style.visuals.window_stroke = egui::Stroke::new(1.0, p.border);
    style.visuals.menu_corner_radius = egui::CornerRadius::same(12);
    style.visuals.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: egui::Color32::from_black_alpha(28),
    };
    style.spacing.menu_margin = egui::Margin::same(6);
}

fn shelf_context_menu_item(
    ui: &mut egui::Ui,
    width: f32,
    icon: Option<Icon>,
    label: &str,
    trailing_chevron: bool,
    destructive: bool,
    enabled: bool,
) -> egui::Response {
    let p = palette();
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(width, 30.0),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let hovered = enabled && response.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(8),
            p.surface_muted,
        );
    }
    let fg = if !enabled {
        p.muted.gamma_multiply(0.55)
    } else if destructive {
        egui::Color32::from_rgb(217, 45, 32)
    } else {
        p.text
    };
    let text_left = if let Some(icon) = icon {
        let icon_rect =
            egui::Rect::from_center_size(egui::pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(15.0));
        paint_icon(ui, icon_rect, icon, fg);
        rect.left() + 36.0
    } else {
        rect.left() + 12.0
    };
    ui.painter().text(
        egui::pos2(text_left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(crate::ui::scaled_font_size(13.5)),
        fg,
    );
    if trailing_chevron {
        let chevron_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 14.0, rect.center().y),
            Vec2::splat(13.0),
        );
        paint_icon(ui, chevron_rect, Icon::ChevronRight, p.muted);
    }
    response
}

fn shelf_context_menu_separator(ui: &mut egui::Ui, width: f32) {
    let p = palette();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 9.0), egui::Sense::hover());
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
    pub(crate) progress: SyncProgress,
}
pub(crate) type ShelfImportTaskMessage = TaskResult<Option<Vec<PathBuf>>>;

#[derive(Clone, Debug)]
struct ShelfRemoveConfirmation {
    id: String,
    title: String,
}

impl ShelfFeature {
    pub(crate) fn set_reader_fonts(&mut self, fonts: Arc<[Blob<u8>]>) {
        self.reader_fonts = fonts;
        // A cover omitted because its PDF lacked a CJK fallback can now retry.
        self.cover_attempts.clear();
    }

    pub(crate) fn restore_open_locator(&mut self, locator: rebook_publication::LocatorV1) {
        self.opening.restore_locator(locator);
    }
    pub(crate) fn reader_cover_cache(&mut self) -> &mut covers::CoverCache {
        &mut self.cover_textures
    }

    pub(crate) fn cover_cache_bytes(&self) -> usize {
        self.cover_textures.bytes()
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
        let sidebar_preferences = crate::reader::chrome::SidebarPreferences::load();
        let mut opening = opening::Opening::default();
        opening.classic_sidebar = sidebar_preferences.classic;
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
                sidebar_expanded: shelf_ui_state.sidebar_expanded,
                renaming_group: None,
                multi_select_mode: false,
                selected_book_ids: std::collections::BTreeSet::new(),
                ignore_book_release: None,
                group_dialog: None,
                batch_remove_confirmation: None,
                nav_history,
                nav_cursor,
            },
            import_task: TaskSlot::default(),
            pending_reader: None,
            opening,
            sidebar_preferences,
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
            feedback_requested: false,
            cover_textures: covers::CoverCache::default(),
            read_activity: ReadingActivity::default(),
            refresh_generation: 0,
            refresh_requested: false,
            refresh_job: BackgroundJob::default(),
            cover_job: BackgroundJob::default(),
            shelf_edits: VecDeque::new(),
            shelf_edit_job: BackgroundJob::default(),
            legacy_to_read: shelf_ui_state.to_read_book_ids,
            cover_attempts: std::collections::HashSet::new(),
        };
        if feature.local_store.is_some() && !feature.legacy_to_read.is_empty() {
            feature.shelf_edits.push_back(ShelfEdit::MigrateToRead(feature.legacy_to_read.clone()));
        }
        feature.refresh_read_activity();
        feature.register_local_membership();
        feature.reload_groups();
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
        let started = std::time::Instant::now();
        let Some(local_store) = self.local_store.clone() else {
            self.show_error(
                self.language
                    .text(
                        "本地阅读数据库不可用，无法打开书籍",
                        "The local reading database is unavailable, so the book cannot be opened",
                    )
                    .into(),
            );
            return;
        };
        let (book, imported) = match self.shelf.library.import_for_open(path) {
            Ok(result) => result,
            Err(error) => {
                self.show_error(format!(
                    "{}: {error}",
                    self.language.text("无法打开书籍", "Unable to open book")
                ));
                return;
            }
        };
        if imported {
            self.register_local_membership();
            self.request_file_sync();
            self.cover_textures.clear();
        }
        crate::statistics::register_book(&book);
        self.opening.begin_at(book, local_store, started);
    }

    fn import_books(&mut self, paths: &[PathBuf]) {
        self.shelf.error = None;
        match self.shelf.library.import_files(paths) {
            Ok(summary) => {
                if summary.imported > 0 {
                    self.register_local_membership();
                    self.request_file_sync();
                }
                self.cover_textures.clear();
                let message = match (
                    self.language.resolved(),
                    summary.imported,
                    summary.duplicates,
                ) {
                    (AppLanguage::SimplifiedChinese, 0, duplicate) => {
                        format!("所选的 {duplicate} 本书已在书架中")
                    }
                    (AppLanguage::SimplifiedChinese, imported, 0) => {
                        format!("已导入 {imported} 本书")
                    }
                    (AppLanguage::SimplifiedChinese, imported, duplicate) => {
                        format!("已导入 {imported} 本书，跳过 {duplicate} 本重复书籍")
                    }
                    (AppLanguage::English, 0, duplicate) => {
                        format!("All {duplicate} selected books are already on the shelf")
                    }
                    (AppLanguage::English, imported, 0) => format!("Imported {imported} books"),
                    (AppLanguage::English, imported, duplicate) => {
                        format!("Imported {imported} books and skipped {duplicate} duplicates")
                    }
                    (AppLanguage::System, _, _) => unreachable!(),
                };
                self.show_notice(message);
            }
            Err(error) => {
                self.show_error(format!(
                    "{}: {error}",
                    self.language.text("导入失败", "Import failed")
                ));
            }
        }
    }

    fn remove_book(&mut self, id: &str) {
        match self.shelf.library.remove(id) {
            Ok(true) => {
                self.request_file_sync();
                if let Some(store) = &self.local_store
                    && let Err(error) = store.set_book_present(id, false)
                {
                    tracing::warn!(%error, "failed to persist local book removal tombstone");
                }
                self.cover_textures.remove(id);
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
        self.pending_reader.take()
    }

    pub(crate) fn take_settings_request(&mut self) -> bool {
        std::mem::take(&mut self.settings_requested)
    }

    pub(crate) fn take_feedback_request(&mut self) -> bool {
        std::mem::take(&mut self.feedback_requested)
    }

    pub(crate) fn apply_global_settings(&mut self, settings: &AppliedSettings) {
        let changed = crate::sync::account_key(&self.sync.settings)
            != crate::sync::account_key(&settings.sync_settings)
            || self.sync.password != settings.sync_password
            || self.sync.settings.enabled != settings.sync_settings.enabled
            || self.sync.settings.device_id != settings.sync_settings.device_id;
        self.language = settings.language;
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
        self.opening.restart(settings, self.local_store.clone());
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
                        ShelfEdit::ToRead(..) | ShelfEdit::SavePreferences(..) => {}
                    }
                    if refresh {
                        self.refresh_read_activity();
                    }
                }
                Err(error) => self.show_error(error),
            }
        }
        self.poll_shelf_snapshot();
    }

    fn poll_shelf_snapshot(&mut self) {
        if self.read_activity.poll() {
            self.refresh_read_activity();
        }
        if let Some(covers) = self.cover_job.poll()
            && let Err(error) = self.shelf.library.update_missing_covers(&covers)
        {
            tracing::warn!(%error, "failed to persist generated covers");
        }
        if let Some((generation, result)) = self.refresh_job.poll()
            && generation == self.refresh_generation
        {
            match result {
                Ok(snapshot) => {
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
                        cover_bytes: if mode == SyncMode::Derived {
                            None
                        } else {
                            book.cover_bytes.clone()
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
        self.sidebar_preferences.spawn_pending(runtime);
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
        self.opening
            .spawn(Arc::clone(&self.reader_fonts), runtime, proxy);
        let wake = proxy.clone();
        self.read_activity.spawn(runtime, move || {
            let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
        });
        let wake = proxy.clone();
        self.cover_textures.spawn(runtime, move || {
            let _ = wake.send_event(crate::platform::UserEvent::RepaintAfter(Duration::ZERO));
        });
        if !self.cover_job.is_running() {
            let books = self
                .shelf
                .library
                .books()
                .iter()
                .filter(|book| {
                    book.cover_bytes.is_none() && !self.cover_attempts.contains(&book.id)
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
                    cover_bytes: None,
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
        if let Some(request) = self.import_task.take_pending() {
            let proxy = proxy.clone();
            runtime.spawn(async move {
                let paths = rfd::AsyncFileDialog::new()
                    .add_filter(
                        "E-books",
                        &[
                            "epub", "mobi", "azw", "azw3", "fb2", "fbz", "cbz", "chm", "lit", "txt", "pdf",
                        ],
                    )
                    .pick_files()
                    .await
                    .map(|files| {
                        files
                            .into_iter()
                            .map(|file| file.path().to_path_buf())
                            .collect()
                    });
                let _ = proxy.send_event(crate::platform::UserEvent::ShelfImport(
                    ShelfImportTaskMessage {
                        id: request.id,
                        result: Ok(paths),
                    },
                ));
            });
        }

        if let Some(request) = self.sync.task.take_pending() {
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
                        if let SyncProgress::Stage { stage, .. } = &progress {
                            if *stage == SyncStage::Uploading {
                                return;
                            }
                            if last_stage.replace(*stage) == Some(*stage)
                                && !matches!(stage, SyncStage::Books | SyncStage::UploadingBooks | SyncStage::ReadingApplied)
                            {
                                return;
                            }
                        }
                        let _ = progress_proxy.send_event(
                            crate::platform::UserEvent::ShelfSyncProgress(SyncProgressMessage {
                                id,
                                progress,
                            }),
                        );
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

    pub(crate) fn complete_import(&mut self, message: ShelfImportTaskMessage) {
        if self.import_task.complete(message.id).is_none() {
            return;
        }
        match message.result {
            Ok(Some(paths)) => self.import_books(&paths),
            Ok(None) => {}
            Err(error) => self.show_error(format!(
                "{}: {error}",
                self.language
                    .text("打开文件选择器失败", "Unable to open file picker")
            )),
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
        match message.progress {
            SyncProgress::Stage {
                stage,
                completed,
                total,
            } => {
                self.sync.button.update_stage(stage, completed, total);
            }
            SyncProgress::Downloaded {
                book,
                cache_path,
                books_total,
                ..
            } => {
                match self.shelf.library.import_remote(*book) {
                    Ok(imported) => {
                        if imported {
                            self.cover_textures.clear();
                        }
                        fs::remove_file(&cache_path).ok();
                        self.sync.button.book_ready(books_total);
                    }
                    Err(error) => {
                        self.sync.import_error = Some(format!(
                            "{}: {error}",
                            self.language
                                .text("导入云端书籍失败", "Failed to import a cloud book")
                        ));
                    }
                }
            }
            SyncProgress::CoverDownloaded { book_id, bytes } => {
                let result = self.shelf.library.update_missing_covers(&[(book_id.clone(), bytes)])
                    .and_then(|()| crate::sync::acknowledge_downloaded_cover(&self.sync.settings, &book_id));
                match result {
                    Ok(()) => self.cover_textures.remove(&book_id),
                    Err(error) => self.sync.import_error = Some(error.to_string()),
                }
            }
        }
    }

    pub(crate) fn ui(&mut self, root_ui: &mut egui::Ui, interaction_blocked: bool) {
        self.cover_textures.begin_frame(root_ui.ctx());
        let ctx = root_ui.ctx().clone();
        self.dismiss_transient_messages_if_due(&ctx);
        self.handle_navigation_shortcuts(&ctx, interaction_blocked);

        let is_dark = palette().background.r() < 128;
        let main_bg = if is_dark {
            palette().background
        } else {
            Color32::from_rgb(255, 255, 255)
        };
        // Header and body share the page selected at the start of the frame.
        let statistics_open = self.statistics.open;
        let drawer_eased = shelf_drawer_progress(&ctx, self.shelf.sidebar_expanded, statistics_open);
        let drawer_top = root_ui.available_rect_before_wrap().top();
        let drawer_width = 210.0 * drawer_eased;
        let rail_collapsed_bg = if is_dark {
            palette().background
        } else {
            Color32::from_rgb(252, 252, 253)
        };
        let drawer_bg = if is_dark {
            palette().surface
        } else {
            Color32::from_rgb(245, 246, 248)
        };
        let lerp_u8 = |a: u8, b: u8, t: f32| -> u8 {
            (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
        };
        let rail_bg = Color32::from_rgba_unmultiplied(
            lerp_u8(rail_collapsed_bg.r(), drawer_bg.r(), drawer_eased),
            lerp_u8(rail_collapsed_bg.g(), drawer_bg.g(), drawer_eased),
            lerp_u8(rail_collapsed_bg.b(), drawer_bg.b(), drawer_eased),
            255,
        );
        let divider_color = if is_dark {
            Color32::from_white_alpha(24)
        } else {
            Color32::from_black_alpha(26)
        };
        let drawer_divider_color = Color32::from_rgba_unmultiplied(
            divider_color.r(),
            divider_color.g(),
            divider_color.b(),
            (divider_color.a() as f32 * drawer_eased).round() as u8,
        );

        // Top window header (always present on both Shelf and Statistics pages)
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        egui::Panel::top("shelf-window-header")
            .exact_size(crate::app::window_chrome::HEIGHT)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(main_bg))
            .show(root_ui, |ui| {
                let rect = ui.max_rect();
                let rail_header = egui::Rect::from_min_max(
                    rect.min,
                    egui::pos2(
                        (rect.left() + SHELF_ICON_RAIL_WIDTH).min(rect.right()),
                        rect.bottom(),
                    ),
                );
                ui.painter().rect_filled(rail_header, 0.0, rail_bg);
                if drawer_width > 0.5 {
                    let drawer_header = egui::Rect::from_min_max(
                        egui::pos2(rail_header.right(), rect.top()),
                        egui::pos2(
                            (rail_header.right() + drawer_width).min(rect.right()),
                            rect.bottom(),
                        ),
                    );
                    ui.painter().rect_filled(drawer_header, 0.0, drawer_bg);
                }
                crate::app::window_chrome::header(ui.ctx(), rect);
                crate::app::window_chrome::set_background(ui.ctx(), main_bg);
                let reserved = crate::app::window_chrome::reserve_width(ui.ctx());
                let actions = egui::Rect::from_min_max(
                    rect.min,
                    egui::pos2(
                        (rect.right() - reserved - 12.0).max(rect.left() + 1.0),
                        rect.bottom(),
                    ),
                );
                crate::app::window_chrome::bounded_ui(ui, actions, |ui| {
                    self.shelf_header(ui, interaction_blocked, drawer_width)
                })
            });

        // Permanent far-left icon rail (ChatGPT/Codex desktop style)
        let rail = egui::Panel::left("shelf-icon-rail")
            .exact_size(SHELF_ICON_RAIL_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(rail_bg)
                    .inner_margin(egui::Margin {
                        left: 5,
                        right: 5,
                        top: 8,
                        bottom: 10,
                    }),
            )
            .show(root_ui, |ui| self.shelf_icon_rail(ui, interaction_blocked))
            .response
            .rect;
        // Paint inside the allocated rail below the header so it never cuts through
        // the window controls (matching ChatGPT desktop).
        root_ui.painter().rect_filled(
            egui::Rect::from_min_max(
                egui::pos2((rail.right() - 1.0).max(rail.left()), rail.top() + 8.0),
                rail.right_bottom(),
            ),
            0.0,
            divider_color,
        );

        if statistics_open != self.statistics.open {
            ctx.request_repaint();
        }
        if statistics_open {
            self.statistics.ui(
                root_ui,
                self.language,
                interaction_blocked,
                &mut |ui, id, size| {
                    let book = self
                        .shelf
                        .library
                        .books()
                        .iter()
                        .find(|book| book.id == id)?;
                    self.cover_textures.texture_sized(
                        ui.ctx(),
                        id,
                        book.cover_bytes.as_deref()?,
                        size,
                    )
                },
            );
            self.cover_textures.trim();
            return;
        }

        // Expandable library drawer with smooth horizontal slide animation
        let drawer = (drawer_width > 0.5).then(|| {
            egui::Panel::left("shelf-library-drawer")
                .exact_size(drawer_width)
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(drawer_bg))
                .show(root_ui, |ui| {
                    let panel_rect = ui.max_rect();
                    let content_rect = egui::Rect::from_min_size(
                        egui::pos2(panel_rect.left() + 10.0, panel_rect.top() + 8.0),
                        Vec2::new(190.0, (panel_rect.height() - 18.0).max(1.0)),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                        ui.set_clip_rect(ui.clip_rect().intersect(panel_rect));
                        ui.set_opacity(drawer_eased.clamp(0.0, 1.0));
                        self.shelf_library_drawer(ui, interaction_blocked);
                    });
                })
                .response
                .rect
        });

        let focus_search = !interaction_blocked
            && ctx.input_mut(|input| self.search_shortcut.consume(input));
        let import_books = !interaction_blocked
            && ctx.input_mut(|input| self.import_books_shortcut.consume(input));
        if import_books && !self.import_task.is_pending() {
            self.import_task.begin(());
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(main_bg)
                    .inner_margin(egui::Margin {
                        left: 16,
                        right: 16,
                        top: 12,
                        bottom: 0,
                    }),
            )
            .show(root_ui, |ui| {
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                self.shelf_header(ui, interaction_blocked, drawer_width);
                let search_hint =
                    shelf_search_hint(self.language, self.shelf.library.books().len());
                let search_response = egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: COVER_INSET,
                        right: COVER_INSET,
                        ..Default::default()
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let resp = shelf_search_field(
                                ui, &mut self.shelf.query, &search_hint, 184.0,
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let cancel = self.shelf.multi_select_mode;
                                let label = if cancel {
                                    self.language.text("取消", "Cancel")
                                } else {
                                    self.language.text("选择", "Select")
                                };
                                let response = ui.add_enabled_ui(!interaction_blocked, |ui| {
                                    shelf_selection_button(ui, label, (!cancel).then_some(Icon::CheckCircle))
                                }).inner;
                                if response.clicked() {
                                    self.shelf.multi_select_mode = !cancel;
                                    if cancel {
                                        self.shelf.selected_book_ids.clear();
                                    }
                                }
                            });
                            resp
                        })
                        .inner
                    })
                    .inner;
                if interaction_blocked && search_response.has_focus() {
                    search_response.surrender_focus();
                }
                if focus_search {
                    search_response.request_focus();
                    self.shelf.focus_selected_book = false;
                }
                ui.add_space(10.0);

                let query = self.shelf.query.trim().to_lowercase();
                let active_filter = self.shelf.active_filter.clone();
                let mut books: Vec<LibraryBook> = self
                    .shelf
                    .library
                    .books()
                    .iter()
                    .filter(|book| shelf::matches_query(&book.title, &book.authors, &query))
                    .filter(|book| {
                        let (status, group) = match &active_filter {
                            ShelfFilter::All => (Filter::All, None),
                            ShelfFilter::Finished => (Filter::Finished, None),
                            ShelfFilter::ToRead => (Filter::ToRead, None),
                            ShelfFilter::Group(id) => (Filter::All, Some(id.as_str())),
                        };
                        status.matches(
                            self.shelf.to_read_book_ids.contains(&book.id),
                            self.statistics.status(&book.id) == crate::statistics::Status::Finished,
                        ) && shelf::matches_group(
                            self.shelf.book_groups.get(&book.id).map(String::as_str),
                            group,
                        )
                    })
                    // Covers remain in the library; copying their encoded
                    // bytes on every animation frame dominates shelf CPU work.
                    .map(|book| LibraryBook {
                        cached_toc: None,
                        id: book.id.clone(),
                        title: book.title.clone(),
                        authors: book.authors.clone(),
                        file_name: book.file_name.clone(),
                        path: book.path.clone(),
                        cover_bytes: None,
                        added_at: book.added_at,
                    })
                    .collect();
                sort_shelf_books(&mut books, self.read_activity.times());
                if !self.shelf.selected_book_ids.is_empty() {
                    let visible: HashSet<_> = books.iter().map(|book| book.id.as_str()).collect();
                    self.shelf.selected_book_ids.retain(|id| visible.contains(id.as_str()));
                }
                if search_response.changed() {
                    self.shelf.selected_book_id = books.first().map(|book| book.id.clone());
                    // Keep the editor active while the user continues typing. The first result
                    // remains the logical keyboard selection and Enter opens it.
                    self.shelf.focus_selected_book = false;
                } else if update_shelf_selection(
                    &mut self.shelf.selected_book_id,
                    &books,
                    self.read_activity.is_ready(),
                ) {
                    self.shelf.focus_selected_book = !search_response.has_focus();
                }
                if books.is_empty() {
                    self.empty_shelf(ui, query.is_empty() && active_filter == ShelfFilter::All);
                } else {
                    let bottom_reserve = if self.shelf.multi_select_mode { 56.0 } else { 0.0 };
                    egui::ScrollArea::vertical()
                        .max_height((ui.available_height() - bottom_reserve).max(120.0))
                        .show(ui, |ui| {
                            ui.set_width(
                                (ui.available_width() - SHELF_SCROLLBAR_GUTTER).max(CARD_WIDTH),
                            );
                            self.book_grid(
                                ui,
                                &books,
                                search_response.has_focus(),
                                interaction_blocked,
                            );
                            ui.add_space(28.0);
                        });
                }
                if self.shelf.multi_select_mode {
                    self.shelf_batch_bar(ui, &books, interaction_blocked);
                }
            });
        if let Some(drawer) = drawer {
            // A single stroke uses the body's allocated edge through the header.
            root_ui.painter().line_segment(
                [egui::pos2(drawer.right(), drawer_top), drawer.right_bottom()],
                egui::Stroke::new(1.0, drawer_divider_color),
            );
        }
        self.cover_textures.trim();
        if !interaction_blocked {
            self.dialogs(&ctx);
        }
    }

    fn shelf_header(&mut self, ui: &mut egui::Ui, interaction_blocked: bool, drawer_width: f32) {
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 44.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let row = ui.max_rect();
                #[cfg(target_os = "macos")]
                let left_start = (row.left() - 10.0).max(0.0);
                #[cfg(not(target_os = "macos"))]
                let left_start = (row.left() + 8.0).min(row.right());
                let is_dark = palette().background.r() < 128;
                let default_icon_color = if is_dark {
                    Color32::from_rgb(148, 148, 156)
                } else {
                    Color32::from_rgb(138, 138, 146)
                };
                let disabled_icon_color = if is_dark {
                    Color32::from_white_alpha(52)
                } else {
                    Color32::from_black_alpha(52)
                };
                let hover_circle_bg = if is_dark {
                    Color32::from_white_alpha(20)
                } else {
                    Color32::from_black_alpha(15)
                };
                let header_circle_btn = |ui: &mut egui::Ui,
                                         ic: Icon,
                                         enabled: bool,
                                         tooltip: &str|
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
                    if hovered {
                        ui.painter().circle_filled(rect.center(), 15.0, hover_circle_bg);
                    }
                    paint_icon(
                        ui,
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
                        ic,
                        if !enabled {
                            disabled_icon_color
                        } else if hovered {
                            palette().text
                        } else {
                            default_icon_color
                        },
                    );
                    if interaction_blocked {
                        resp
                    } else {
                        resp.on_hover_text(tooltip)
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
                // ChatGPT desktop header positioning:
                // - macOS collapsed: `< >` sit snugly next to `PanelLeft` (+2pt gap).
                // - macOS expanded: `< >` slide to the inner right edge of the expanded sidebar.
                // - Windows/Linux: `PanelLeft` centers over the 48pt rail (`x = 8pt`), and
                //   `< >` stay at a fixed +12pt gap to its right in both states.
                #[cfg(target_os = "macos")]
                let nav_group_width = 32.0 + 32.0;
                #[cfg(not(target_os = "macos"))]
                let nav_group_width = 32.0 + 6.0 + 32.0;
                #[cfg(target_os = "macos")]
                let nav_left = {
                    let collapsed_x = toggle_rect.right() + 2.0;
                    let sidebar_right = SHELF_ICON_RAIL_WIDTH + drawer_width;
                    let expanded_x = sidebar_right - nav_group_width - 10.0;
                    collapsed_x.max(expanded_x)
                };
                #[cfg(not(target_os = "macos"))]
                let nav_left = toggle_rect.right() + 12.0;
                let nav_rect = egui::Rect::from_min_size(
                    egui::pos2(nav_left, row.top()),
                    Vec2::new(nav_group_width, row.height()),
                );
                let controls_union = toggle_rect.union(nav_rect);
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                crate::app::window_chrome::exclude(ui.ctx(), controls_union);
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
                            Icon::PanelLeft,
                            true,
                            if !self.statistics.open && self.shelf.sidebar_expanded {
                                self.language.text("收起侧边栏", "Collapse sidebar")
                            } else {
                                self.language.text("展开侧边栏", "Expand sidebar")
                            },
                        )
                        .clicked()
                            && !interaction_blocked
                        {
                            if self.statistics.open {
                                self.statistics.open = false;
                                self.shelf.sidebar_expanded = true;
                                let filter = self.shelf.active_filter.clone();
                                self.push_nav(ShelfNavEntry::Shelf(filter));
                            } else {
                                self.shelf.sidebar_expanded = !self.shelf.sidebar_expanded;
                            }
                            self.persist_shelf_ui_state();
                        }
                    },
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(nav_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(ui.clip_rect().union(nav_rect));
                        #[cfg(target_os = "macos")]
                        {
                            ui.spacing_mut().item_spacing.x = 0.0;
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            ui.spacing_mut().item_spacing.x = 6.0;
                        }
                        if header_circle_btn(
                            ui,
                            Icon::ChevronLeft,
                            can_back,
                            &crate::preferences::tooltip_with_shortcut(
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
                            &crate::preferences::tooltip_with_shortcut(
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

    fn book_grid(
        &mut self,
        ui: &mut egui::Ui,
        books: &[LibraryBook],
        search_has_focus: bool,
        interaction_blocked: bool,
    ) {
        if ui.input(|input| input.pointer.primary_pressed() || !input.focused) {
            self.shelf.ignore_book_release = None;
        }
        let metrics = shelf_card_metrics(ui.available_width());
        let columns = metrics.columns;
        let selected_index = self
            .shelf
            .selected_book_id
            .as_ref()
            .and_then(|selected| books.iter().position(|book| &book.id == selected))
            .unwrap_or(0);
        let keyboard_action = if !interaction_blocked && self.shelf.remove_confirmation.is_none() {
            shelf_keyboard_action(ui, search_has_focus)
        } else {
            None
        };
        let mut open_path = None;
        match keyboard_action {
            Some(ShelfKeyboardAction::Move(direction)) => {
                let next_index =
                    move_shelf_selection(selected_index, books.len(), columns, direction);
                self.shelf.selected_book_id = Some(books[next_index].id.clone());
                self.shelf.focus_selected_book = true;
            }
            Some(ShelfKeyboardAction::FocusSelection) => {
                self.shelf.focus_selected_book = true;
            }
            Some(ShelfKeyboardAction::Open) => {
                open_path = Some(books[selected_index].path.clone());
            }
            None => {}
        }
        let selected_id = self.shelf.selected_book_id.clone();
        let selected_index = selected_id
            .as_ref()
            .and_then(|id| books.iter().position(|book| &book.id == id))
            .unwrap_or(0);
        let request_selected_focus = std::mem::take(&mut self.shelf.focus_selected_book);
        let target_visible = show_virtual_shelf_grid(
            ui,
            books.len(),
            columns,
            metrics.card_size(),
            request_selected_focus.then_some(selected_index),
            |ui, index| {
                let book = &books[index];
                let selected = selected_id.as_deref() == Some(book.id.as_str());
                if ui
                    .push_id(&book.id, |ui| {
                        self.book_card(
                            ui,
                            book,
                            metrics,
                            selected,
                            selected && request_selected_focus,
                            interaction_blocked,
                        )
                    })
                    .inner
                {
                    self.shelf.selected_book_id = Some(book.id.clone());
                    open_path = Some(book.path.clone());
                }
            },
        );
        if request_selected_focus && !target_visible {
            self.shelf.focus_selected_book = true;
            ui.ctx().request_repaint();
        }
        if let Some(path) = open_path {
            self.open_book(&path);
        }
    }

    fn book_card(
        &mut self,
        ui: &mut egui::Ui,
        book: &LibraryBook,
        metrics: ShelfCardMetrics,
        selected: bool,
        request_focus: bool,
        interaction_blocked: bool,
    ) -> bool {
        let (rect, response) =
            ui.allocate_exact_size(metrics.card_size(), egui::Sense::click());
        let response = if interaction_blocked {
            response
        } else {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        };
        if request_focus && !interaction_blocked {
            response.request_focus();
            response.scroll_to_me(None);
        }
        if response.has_focus() && !interaction_blocked {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(response.id, shelf_book_focus_filter());
            });
        }
        if !interaction_blocked
            && !self.shelf.multi_select_mode
            && shelf_book_long_pressed(&response)
        {
            self.shelf.multi_select_mode = true;
            self.shelf.selected_book_id = Some(book.id.clone());
            self.shelf.selected_book_ids.insert(book.id.clone());
            self.shelf.ignore_book_release = Some(response.id);
            ui.ctx().request_repaint();
        }
        let texture = self.cover_texture(ui.ctx(), book);
        let is_multi_selected = self.shelf.multi_select_mode
            && self.shelf.selected_book_ids.contains(&book.id);
        let is_hovered = !interaction_blocked && response.hovered();
        let painter = ui.painter();
        if selected && !self.shelf.multi_select_mode {
            painter.rect_filled(rect, 10.0, palette().accent_soft.gamma_multiply(0.65));
        }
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

        if self.shelf.multi_select_mode {
            paint_book_selection_badge(painter, cover_rect, is_multi_selected);
        }

        let title_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 12.0, slot_rect.bottom() + 12.0),
            Vec2::new(metrics.card_width - 24.0, 20.0),
        );
        let title = painter.layout_job(single_line_card_text_job(
            book.title.clone(),
            egui::FontId::proportional(crate::ui::scaled_font_size(12.0)),
            palette().text,
            title_rect.width() - SHELF_TITLE_BOLD_OFFSET,
        ));
        let title_painter = painter.with_clip_rect(title_rect);
        title_painter.galley(title_rect.min, title.clone(), palette().text);
        title_painter.galley(
            title_rect.min + egui::vec2(SHELF_TITLE_BOLD_OFFSET, 0.0),
            title,
            palette().text,
        );

        let mut clicked = !interaction_blocked
            && shelf_book_clicked(&response, self.shelf.ignore_book_release);
        if clicked {
            let modifier_multi = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
            if self.shelf.multi_select_mode || modifier_multi {
                self.shelf.multi_select_mode = true;
                if !self.shelf.selected_book_ids.remove(&book.id) {
                    self.shelf.selected_book_ids.insert(book.id.clone());
                }
                clicked = false;
            }
        }
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.bottom() - 18.0),
            egui::Align2::LEFT_CENTER,
            self.statistics.badge(&book.id, self.language),
            egui::FontId::proportional(11.0),
            palette().muted,
        );
        if !interaction_blocked && !response.long_touched() {
            let current_group = self.shelf.book_groups.get(&book.id).cloned();
            let groups_snapshot = self.shelf.groups.clone();
            let in_to_read = self.shelf.active_filter == ShelfFilter::ToRead
                || self.shelf.to_read_book_ids.contains(&book.id);
            let is_finished = self.shelf.active_filter == ShelfFilter::Finished
                || self.statistics.status(&book.id) == crate::statistics::Status::Finished;
            egui::Popup::context_menu(&response)
                .frame(shelf_context_menu_frame())
                .show(|ui| {
                    const MENU_W: f32 = 160.0;
                    const SUBMENU_W: f32 = 152.0;
                    apply_shelf_context_menu_style(ui);
                    ui.set_width(MENU_W);
                    ui.spacing_mut().item_spacing.y = 2.0;

                    if in_to_read {
                        if shelf_context_menu_item(
                            ui,
                            MENU_W,
                            Some(Icon::X),
                            self.language.text("从待读移除", "Remove from To Read"),
                            false,
                            false,
                            true,
                        )
                        .clicked()
                        {
                            self.shelf_edits.push_back(ShelfEdit::ToRead(vec![book.id.clone()], false));
                            ui.close();
                        }
                    } else if shelf_context_menu_item(
                        ui,
                        MENU_W,
                        Some(Icon::CircleArrowRight),
                        self.language.text("添加到待读", "Add to To Read"),
                        false,
                        false,
                        true,
                    )
                    .clicked()
                    {
                        self.shelf_edits.push_back(ShelfEdit::ToRead(vec![book.id.clone()], true));
                        ui.close();
                    }

                    let add_to_group_resp = shelf_context_menu_item(
                        ui,
                        MENU_W,
                        Some(Icon::FolderMove),
                        self.language.text("分组至...", "Move to group…"),
                        true,
                        false,
                        true,
                    );
                    egui::containers::menu::SubMenu::new().show(ui, &add_to_group_resp, |ui| {
                        ui.set_width(SUBMENU_W);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if groups_snapshot.is_empty() {
                            shelf_context_menu_item(
                                ui,
                                SUBMENU_W,
                                None,
                                self.language.text("暂无分组", "No groups"),
                                false,
                                false,
                                false,
                            );
                        } else {
                            for group in &groups_snapshot {
                                let is_current =
                                    current_group.as_deref() == Some(group.id.as_str());
                                let label = if is_current {
                                    format!("{} ✓", group.name)
                                } else {
                                    group.name.clone()
                                };
                                if shelf_context_menu_item(
                                    ui,
                                    SUBMENU_W,
                                    None,
                                    &label,
                                    false,
                                    false,
                                    true,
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
                        if shelf_context_menu_item(
                            ui,
                            MENU_W,
                            Some(Icon::BookOpen),
                            self.language.text("标记为仍在阅读", "Mark as reading"),
                            false,
                            false,
                            true,
                        )
                        .clicked()
                        {
                            self.shelf_edits.push_back(ShelfEdit::Finished(vec![book.id.clone()], false));
                            ui.close();
                        }
                    } else if shelf_context_menu_item(
                        ui,
                        MENU_W,
                        Some(Icon::CheckCircle),
                        self.language.text("标记为读完", "Mark as finished"),
                        false,
                        false,
                        true,
                    )
                    .clicked()
                    {
                        self.shelf_edits.push_back(ShelfEdit::Finished(vec![book.id.clone()], true));
                        ui.close();
                    }

                    if matches!(self.shelf.active_filter, ShelfFilter::Group(_))
                        && current_group.is_some()
                        && shelf_context_menu_item(
                            ui,
                            MENU_W,
                            Some(Icon::X),
                            self.language.text("从分组移除", "Remove from group"),
                            false,
                            false,
                            true,
                        )
                        .clicked()
                    {
                        self.assign_books_to_group(&[book.id.clone()], None);
                        ui.close();
                    }

                    shelf_context_menu_separator(ui, MENU_W);

                    if shelf_context_menu_item(
                        ui,
                        MENU_W,
                        Some(Icon::Trash2),
                        self.language.text("移出书架", "Remove from shelf"),
                        false,
                        true,
                        true,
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
            response.on_hover_text(&book.title);
        }
        clicked
    }

    fn cover_texture(&mut self, ctx: &egui::Context, book: &LibraryBook) -> Option<TextureHandle> {
        let original = self
            .shelf
            .library
            .books()
            .iter()
            .find(|original| original.id == book.id)?;
        self.cover_textures
            .texture(ctx, &book.id, original.cover_bytes.as_deref()?)
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(error) = &self.shelf.error {
            show_toast(
                ctx,
                "shelf-error",
                error,
                ToastKind::Error,
                Vec2::new(-24.0, SHELF_TOAST_TOP_OFFSET),
                false,
            );
        } else if let Some(notice) = &self.shelf.notice {
            show_toast(
                ctx,
                "shelf-notice",
                notice,
                ToastKind::Success,
                Vec2::new(-24.0, SHELF_TOAST_TOP_OFFSET),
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

    fn push_nav(&mut self, entry: ShelfNavEntry) {
        if self.shelf.nav_history.get(self.shelf.nav_cursor) == Some(&entry) {
            return;
        }
        self.shelf.nav_history.truncate(self.shelf.nav_cursor + 1);
        self.shelf.nav_history.push(entry);
        self.shelf.nav_cursor = self.shelf.nav_history.len() - 1;
    }

    fn can_nav_back(&self) -> bool {
        self.shelf.nav_cursor > 0 || (self.statistics.open && self.statistics.has_detail())
    }

    fn can_nav_forward(&self) -> bool {
        self.shelf.nav_cursor + 1 < self.shelf.nav_history.len()
    }

    fn apply_nav_entry(&mut self, entry: ShelfNavEntry) {
        self.shelf.multi_select_mode = false;
        self.shelf.selected_book_ids.clear();
        match entry {
            ShelfNavEntry::Shelf(filter) => {
                self.statistics.open = false;
                self.shelf.active_filter = filter;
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

    fn handle_navigation_shortcuts(&mut self, ctx: &egui::Context, interaction_blocked: bool) {
        if interaction_blocked
            || self.shelf.group_dialog.is_some()
            || self.shelf.remove_confirmation.is_some()
            || self.shelf.batch_remove_confirmation.is_some()
            || ctx.text_edit_focused()
        {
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
            last_page: if self.statistics.open {
                "statistics".into()
            } else {
                "shelf".into()
            },
            active_filter: self.shelf.active_filter.to_stored(),
            to_read_book_ids: self.legacy_to_read.clone(),
        };
        self.shelf_edits.retain(|edit| !matches!(edit, ShelfEdit::SavePreferences(_)));
        self.shelf_edits.push_back(ShelfEdit::SavePreferences(snapshot));
    }

    fn reload_groups(&mut self) {
        let Some(store) = &self.local_store else {
            return;
        };
        if let Ok(groups) = store.list_book_groups() {
            self.shelf.groups = groups;
        }
        if let Ok(map) = store.book_group_map() {
            self.shelf.book_groups = map;
        }
        self.validate_group_filter();
        self.refresh_read_activity();
    }

    fn validate_group_filter(&mut self) {
        if let ShelfFilter::Group(active) = &self.shelf.active_filter
            && !self.shelf.groups.iter().any(|g| &g.id == active)
        {
            self.shelf.active_filter = ShelfFilter::All;
            self.shelf.multi_select_mode = false;
            self.shelf.selected_book_ids.clear();
        }
    }

    fn assign_books_to_group(&mut self, book_ids: &[String], group_id: Option<&str>) {
        self.shelf_edits.push_back(ShelfEdit::Group(book_ids.to_vec(), group_id.map(str::to_owned)));
    }

    fn shelf_icon_rail(&mut self, ui: &mut egui::Ui, interaction_blocked: bool) {
        let is_dark = palette().background.r() < 128;
        let default_icon_color = if is_dark {
            Color32::from_rgb(148, 148, 156)
        } else {
            Color32::from_rgb(138, 138, 146)
        };
        let circle_bg = if is_dark {
            Color32::from_white_alpha(20)
        } else {
            Color32::from_black_alpha(15)
        };
        let rail_btn = |ui: &mut egui::Ui,
                        outline_icon: Icon,
                        filled_icon: Option<Icon>,
                        active: bool,
                        tooltip: &str|
         -> egui::Response {
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::click());
            let hovered = !interaction_blocked && resp.hovered();
            let resp = if interaction_blocked {
                resp
            } else {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            };
            if active || hovered {
                ui.painter().circle_filled(rect.center(), 18.0, circle_bg);
            }
            let ic = if active {
                filled_icon.unwrap_or(outline_icon)
            } else {
                outline_icon
            };
            let color = if active || hovered {
                palette().text
            } else {
                default_icon_color
            };
            paint_icon(
                ui,
                egui::Rect::from_center_size(rect.center(), Vec2::splat(20.5)),
                ic,
                color,
            );
            if interaction_blocked {
                resp
            } else {
                resp.on_hover_text(tooltip)
            }
        };

        ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let library_active = !self.statistics.open;
            if rail_btn(
                ui,
                Icon::Library,
                Some(Icon::LibraryFilled),
                library_active,
                self.language.text("书库", "Library"),
            )
            .clicked()
                && !interaction_blocked
            {
                if self.statistics.open {
                    self.statistics.open = false;
                    self.shelf.sidebar_expanded = true;
                    let filter = self.shelf.active_filter.clone();
                    self.push_nav(ShelfNavEntry::Shelf(filter));
                } else {
                    self.shelf.sidebar_expanded = !self.shelf.sidebar_expanded;
                }
                self.persist_shelf_ui_state();
            }

            let stats_active = self.statistics.open;
            if rail_btn(
                ui,
                Icon::Chart,
                Some(Icon::ChartFilled),
                stats_active,
                self.language.text("阅读统计", "Reading statistics"),
            )
            .clicked()
                && !interaction_blocked
            {
                if !self.statistics.open {
                    self.open_statistics();
                    self.push_nav(ShelfNavEntry::Statistics);
                    self.persist_shelf_ui_state();
                }
            }

            ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                if rail_btn(
                    ui,
                    Icon::Settings,
                    None,
                    false,
                    &crate::preferences::tooltip_with_shortcut(
                        self.language.text("设置", "Settings"),
                        &self.open_settings_shortcut,
                    ),
                )
                .clicked()
                    && !interaction_blocked
                {
                    self.settings_requested = true;
                }
                if rail_btn(
                    ui,
                    Icon::Mail,
                    None,
                    false,
                    &crate::preferences::tooltip_with_shortcut(
                        self.language.text("反馈问题", "Report an issue"),
                        &self.open_feedback_shortcut,
                    ),
                )
                .clicked()
                    && !interaction_blocked
                {
                    self.feedback_requested = true;
                }
            });
        });
    }

    fn shelf_library_drawer(&mut self, ui: &mut egui::Ui, interaction_blocked: bool) {
        let total_count = self.shelf.library.books().len();
        let finished_count = self
            .shelf
            .library
            .books()
            .iter()
            .filter(|b| self.statistics.status(&b.id) == crate::statistics::Status::Finished)
            .count();
        let to_read_count = self
            .shelf
            .library
            .books()
            .iter()
            .filter(|b| self.shelf.to_read_book_ids.contains(&b.id))
            .count();

        let active_filter = self.shelf.active_filter.clone();
        let mut next_filter: Option<ShelfFilter> = None;
        let mut open_create = false;
        let mut start_inline_rename: Option<(String, String)> = None;
        let mut commit_rename: Option<(String, String)> = None;
        let mut cancel_rename = false;
        let mut delete_target: Option<String> = None;

        ui.spacing_mut().item_spacing.y = 4.0;
        let mut trigger_import = false;
        let is_dark = ui.visuals().dark_mode;
        let group_section_color = if is_dark {
            Color32::from_rgb(148, 148, 156)
        } else {
            Color32::from_rgb(138, 138, 146)
        };
        let empty_group_color = if is_dark {
            Color32::from_rgb(106, 106, 114)
        } else {
            Color32::from_rgb(176, 178, 184)
        };
        let drawer_title_color = if is_dark {
            palette().text
        } else {
            Color32::from_rgb(24, 24, 27)
        };
        let drawer_item_color = if is_dark {
            palette().text
        } else {
            Color32::from_rgb(38, 38, 42)
        };
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 38.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.add_space(6.0);
                let title_text = self.language.text("书库", "Library");
                let title_font = egui::FontId::new(
                    crate::ui::scaled_font_size(16.5),
                    egui::FontFamily::Name(egui_commonmark_backend::STRONG_FONT_FAMILY.into()),
                );
                let galley = ui
                    .painter()
                    .layout_no_wrap(title_text.to_string(), title_font, drawer_title_color);
                let (title_rect, _) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
                ui.painter()
                    .galley(title_rect.min, galley, drawer_title_color);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::click());
                    if !interaction_blocked && resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, 6.0, palette().surface_muted);
                    }
                    paint_icon(
                        ui,
                        egui::Rect::from_center_size(rect.center(), Vec2::splat(14.0)),
                        Icon::Plus,
                        if !interaction_blocked && resp.hovered() {
                            palette().text
                        } else {
                            group_section_color
                        },
                    );
                    if !interaction_blocked
                        && resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(crate::preferences::tooltip_with_shortcut(
                                self.language.text("导入书籍", "Import books"),
                                &self.import_books_shortcut,
                            ))
                            .clicked()
                        && !self.import_task.is_pending()
                    {
                        trigger_import = true;
                    }
                });
            },
        );
        if trigger_import {
            self.import_task.begin(());
        }
        ui.add_space(8.0);

        let nav_row = |ui: &mut egui::Ui,
                       ic: Icon,
                       label: &str,
                       count: usize,
                       selected: bool|
         -> egui::Response {
            let (rect, resp) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), 32.0),
                egui::Sense::click(),
            );
            let resp = if interaction_blocked {
                resp
            } else {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            };
            if selected {
                ui.painter().rect_filled(
                    rect,
                    7.0,
                    palette().accent_soft.gamma_multiply(0.8),
                );
            } else if !interaction_blocked && resp.hovered() {
                ui.painter()
                    .rect_filled(rect, 7.0, palette().surface_muted);
            }
            let icon_size = match ic {
                Icon::Library => 16.0,
                Icon::CheckCircle => 16.0,
                Icon::CircleArrowRight => 18.0,
                _ => 16.0,
            };
            paint_icon(
                ui,
                egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 16.0, rect.center().y),
                    Vec2::splat(icon_size),
                ),
                ic,
                if selected {
                    palette().accent
                } else {
                    palette().muted
                },
            );
            ui.painter().text(
                egui::pos2(rect.left() + 32.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                egui::FontId::proportional(crate::ui::scaled_font_size(13.0)),
                drawer_item_color,
            );
            ui.painter().text(
                egui::pos2(rect.right() - 10.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                count.to_string(),
                egui::FontId::proportional(11.0),
                palette().muted,
            );
            resp
        };

        if nav_row(
            ui,
            Icon::Library,
            self.language.text("全部", "All"),
            total_count,
            active_filter == ShelfFilter::All,
        )
        .clicked()
            && !interaction_blocked
        {
            next_filter = Some(ShelfFilter::All);
        }
        if nav_row(
            ui,
            Icon::CircleArrowRight,
            self.language.text("待读", "To Read"),
            to_read_count,
            active_filter == ShelfFilter::ToRead,
        )
        .clicked()
            && !interaction_blocked
        {
            next_filter = Some(ShelfFilter::ToRead);
        }
        if nav_row(
            ui,
            Icon::CheckCircle,
            self.language.text("已读完", "Finished"),
            finished_count,
            active_filter == ShelfFilter::Finished,
        )
        .clicked()
            && !interaction_blocked
        {
            next_filter = Some(ShelfFilter::Finished);
        }

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(
                RichText::new(self.language.text("分组", "Groups"))
                    .size(crate::ui::scaled_font_size(13.0))
                    .color(group_section_color),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::click());
                if !interaction_blocked && resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, 6.0, palette().surface_muted);
                }
                paint_icon(
                    ui,
                    egui::Rect::from_center_size(rect.center(), Vec2::splat(14.0)),
                    Icon::Plus,
                    group_section_color,
                );
                if !interaction_blocked
                    && resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(self.language.text("新建分组", "New group"))
                        .clicked()
                {
                    open_create = true;
                }
            });
        });
        ui.add_space(4.0);

        let groups = self.shelf.groups.clone();
        egui::ScrollArea::vertical()
            .id_salt("shelf-drawer-groups")
            .show(ui, |ui| {
                if groups.is_empty() {
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(self.language.text("暂无分组", "No groups"))
                                .size(crate::ui::scaled_font_size(13.0))
                                .color(empty_group_color),
                        );
                    });
                }
                for group in &groups {
                    let is_renaming = self
                        .shelf
                        .renaming_group
                        .as_ref()
                        .is_some_and(|(id, _)| id == &group.id);
                    if is_renaming {
                        if let Some((ref id, ref mut draft)) = self.shelf.renaming_group {
                            let edit = ui.add(
                                egui::TextEdit::singleline(draft)
                                    .font(egui::FontId::proportional(crate::ui::scaled_font_size(
                                        13.0,
                                    )))
                                    .desired_width(ui.available_width())
                                    .margin(egui::Margin::symmetric(8, 5)),
                            );
                            let escape_pressed = ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                            });
                            let enter_pressed = ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                            });
                            if escape_pressed {
                                cancel_rename = true;
                            } else if edit.lost_focus() || enter_pressed {
                                commit_rename = Some((id.clone(), draft.clone()));
                            } else if !edit.has_focus() {
                                edit.request_focus();
                            }
                        }
                        continue;
                    }

                    let count = self
                        .shelf
                        .book_groups
                        .values()
                        .filter(|gid| gid.as_str() == group.id.as_str())
                        .count();
                    let selected = active_filter == ShelfFilter::Group(group.id.clone());
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 30.0),
                        egui::Sense::click(),
                    );
                    let hovered = !interaction_blocked && ui.rect_contains_pointer(rect);
                    let resp = if interaction_blocked {
                        resp
                    } else {
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                    };
                    if selected {
                        ui.painter().rect_filled(
                            rect,
                            7.0,
                            palette().accent_soft.gamma_multiply(0.8),
                        );
                    } else if hovered {
                        ui.painter()
                            .rect_filled(rect, 7.0, palette().surface_muted);
                    }

                    let text_right = if hovered {
                        rect.right() - 50.0
                    } else {
                        rect.right() - 32.0
                    };
                    let text_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.left() + 10.0, rect.top()),
                        egui::pos2(text_right.max(rect.left() + 20.0), rect.bottom()),
                    );
                    let galley = ui.painter().layout_job(single_line_card_text_job(
                        group.name.clone(),
                        egui::FontId::proportional(crate::ui::scaled_font_size(13.0)),
                        drawer_item_color,
                        text_rect.width(),
                    ));
                    ui.painter().with_clip_rect(text_rect).galley(
                        egui::pos2(
                            text_rect.left(),
                            text_rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        drawer_item_color,
                    );

                    ui.painter().text(
                        egui::pos2(rect.right() - 10.0, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        count.to_string(),
                        egui::FontId::proportional(11.0),
                        palette().muted,
                    );

                    if !interaction_blocked {
                        if resp.double_clicked() {
                            start_inline_rename = Some((group.id.clone(), group.name.clone()));
                        } else if resp.clicked() {
                            next_filter = Some(ShelfFilter::Group(group.id.clone()));
                        }
                        egui::Popup::context_menu(&resp)
                            .frame(shelf_context_menu_frame())
                            .show(|ui| {
                                const MENU_W: f32 = 128.0;
                                ui.set_width(MENU_W);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if shelf_context_menu_item(
                                    ui,
                                    MENU_W,
                                    Some(Icon::Pencil),
                                    self.language.text("重命名", "Rename"),
                                    false,
                                    false,
                                    true,
                                )
                                .clicked()
                                {
                                    start_inline_rename =
                                        Some((group.id.clone(), group.name.clone()));
                                    ui.close();
                                }
                                shelf_context_menu_separator(ui, MENU_W);
                                if shelf_context_menu_item(
                                    ui,
                                    MENU_W,
                                    Some(Icon::Trash2),
                                    self.language.text("删除", "Delete"),
                                    false,
                                    true,
                                    true,
                                )
                                .clicked()
                                {
                                    delete_target = Some(group.id.clone());
                                    ui.close();
                                }
                            });
                    }
                }
            });

        if let Some(filter) = next_filter {
            if self.shelf.active_filter != filter {
                self.shelf.multi_select_mode = false;
                self.shelf.selected_book_ids.clear();
            }
            self.shelf.active_filter = filter.clone();
            self.push_nav(ShelfNavEntry::Shelf(filter));
            self.persist_shelf_ui_state();
        }
        if open_create {
            let base = self.language.text("未命名分组", "Untitled Group");
            let mut candidate = base.to_string();
            let mut suffix = 2usize;
            while self.shelf.groups.iter().any(|g| g.name == candidate) {
                candidate = format!("{base} {suffix}");
                suffix += 1;
            }
            if let Some(store) = self.local_store.as_ref() {
                match store.create_book_group(&candidate) {
                    Ok(created) => {
                        self.reload_groups();
                        self.shelf.renaming_group = Some((created.id, created.name));
                    }
                    Err(error) => {
                        self.shelf.error = Some(error.to_string());
                    }
                }
            }
        }
        if let Some((id, name)) = start_inline_rename {
            self.shelf.renaming_group = Some((id, name));
        }
        if cancel_rename {
            self.shelf.renaming_group = None;
        }
        if let Some((id, name)) = commit_rename {
            self.shelf.renaming_group = None;
            if let Some(store) = &self.local_store
                && !name.trim().is_empty()
            {
                match store.rename_book_group(&id, &name) {
                    Ok(_) => self.reload_groups(),
                    Err(error) => self.show_error(error.to_string()),
                }
            }
        }
        if let Some(id) = delete_target
            && let Some(store) = &self.local_store
        {
            match store.delete_book_group(&id) {
                Ok(_) => {
                    self.reload_groups();
                    self.persist_shelf_ui_state();
                    self.show_notice(
                        self.language
                            .text("已删除分组", "Group deleted")
                            .to_owned(),
                    );
                }
                Err(error) => self.show_error(error.to_string()),
            }
        }
    }

    fn shelf_batch_bar(
        &mut self,
        ui: &mut egui::Ui,
        visible_books: &[LibraryBook],
        interaction_blocked: bool,
    ) {
        let selected_count = self.shelf.selected_book_ids.len();
        let all_visible_selected = !visible_books.is_empty()
            && visible_books
                .iter()
                .all(|book| self.shelf.selected_book_ids.contains(&book.id));
        let groups = self.shelf.groups.clone();
        let selected_ids: Vec<String> = self.shelf.selected_book_ids.iter().cloned().collect();

        let in_group_filter = matches!(self.shelf.active_filter, ShelfFilter::Group(_));
        egui::Frame::new()
            .fill(palette().surface)
            .stroke(egui::Stroke::new(1.0, palette().border))
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 32.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(if self.language == AppLanguage::English {
                                format!("{selected_count} selected")
                            } else {
                                format!("已选择 {selected_count} 本")
                            })
                            .size(crate::ui::scaled_font_size(13.0))
                            .strong()
                            .color(palette().text),
                        );
                        ui.add_space(8.0);
                        let select_all_label = if all_visible_selected {
                            self.language.text("取消全选", "Deselect all")
                        } else {
                            self.language.text("全选", "Select all")
                        };
                        if ui
                            .add_enabled(!interaction_blocked, egui::Button::new(select_all_label))
                            .clicked()
                        {
                            if all_visible_selected {
                                for book in visible_books {
                                    self.shelf.selected_book_ids.remove(&book.id);
                                }
                            } else {
                                for book in visible_books {
                                    self.shelf.selected_book_ids.insert(book.id.clone());
                                }
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (close_rect, close_resp) =
                                ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
                            let close_resp = close_resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(self.language.text("退出多选", "Exit selection"));
                            if close_resp.hovered() {
                                ui.painter().rect_filled(
                                    close_rect,
                                    egui::CornerRadius::same(7),
                                    palette().surface_muted,
                                );
                            }
                            paint_icon(
                                ui,
                                egui::Rect::from_center_size(
                                    close_rect.center(),
                                    Vec2::splat(15.0),
                                ),
                                Icon::X,
                                if close_resp.hovered() {
                                    palette().text
                                } else {
                                    palette().muted
                                },
                            );
                            if close_resp.clicked() {
                                self.shelf.multi_select_mode = false;
                                self.shelf.selected_book_ids.clear();
                            }
                            if selected_count > 0 {
                                let in_to_read = self.shelf.active_filter == ShelfFilter::ToRead
                                    || selected_ids
                                        .iter()
                                        .all(|id| self.shelf.to_read_book_ids.contains(id));
                                let all_finished =
                                    self.shelf.active_filter == ShelfFilter::Finished
                                        || selected_ids.iter().all(|id| {
                                            self.statistics.status(id)
                                                == crate::statistics::Status::Finished
                                        });
                                let action_btn = dialog_action_button(
                                    ui,
                                    self.language.text("操作", "Actions"),
                                    true,
                                );
                                egui::Popup::menu(&action_btn)
                                    .frame(shelf_context_menu_frame())
                                    .show(|ui| {
                                        const MENU_W: f32 = 160.0;
                                        const SUBMENU_W: f32 = 152.0;
                                        apply_shelf_context_menu_style(ui);
                                        ui.set_width(MENU_W);
                                        ui.spacing_mut().item_spacing.y = 2.0;

                                        if in_to_read {
                                            if shelf_context_menu_item(
                                                ui,
                                                MENU_W,
                                                Some(Icon::X),
                                                self.language
                                                    .text("从待读移除", "Remove from To Read"),
                                                false,
                                                false,
                                                true,
                                            )
                                            .clicked()
                                            {
                                                self.shelf_edits.push_back(ShelfEdit::ToRead(selected_ids.clone(), false));
                                                self.shelf.multi_select_mode = false;
                                                self.shelf.selected_book_ids.clear();
                                                ui.close();
                                            }
                                        } else if shelf_context_menu_item(
                                            ui,
                                            MENU_W,
                                            Some(Icon::CircleArrowRight),
                                            self.language.text("添加到待读", "Add to To Read"),
                                            false,
                                            false,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.shelf_edits.push_back(ShelfEdit::ToRead(selected_ids.clone(), true));
                                            self.shelf.multi_select_mode = false;
                                            self.shelf.selected_book_ids.clear();
                                            ui.close();
                                        }

                                        let add_to_group_resp = shelf_context_menu_item(
                                            ui,
                                            MENU_W,
                                            Some(Icon::FolderMove),
                                            self.language.text("分组至...", "Move to group…"),
                                            true,
                                            false,
                                            true,
                                        );
                                        egui::containers::menu::SubMenu::new().show(
                                            ui,
                                            &add_to_group_resp,
                                            |ui| {
                                                ui.set_width(SUBMENU_W);
                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                if groups.is_empty() {
                                                    shelf_context_menu_item(
                                                        ui,
                                                        SUBMENU_W,
                                                        None,
                                                        self.language.text("暂无分组", "No groups"),
                                                        false,
                                                        false,
                                                        false,
                                                    );
                                                } else {
                                                    for group in &groups {
                                                        if shelf_context_menu_item(
                                                            ui,
                                                            SUBMENU_W,
                                                            None,
                                                            &group.name,
                                                            false,
                                                            false,
                                                            true,
                                                        )
                                                        .clicked()
                                                        {
                                                            self.assign_books_to_group(
                                                                &selected_ids,
                                                                Some(&group.id),
                                                            );
                                                            self.shelf.multi_select_mode = false;
                                                            self.shelf.selected_book_ids.clear();
                                                            ui.close();
                                                        }
                                                    }
                                                }
                                            },
                                        );

                                        if all_finished {
                                            if shelf_context_menu_item(
                                                ui,
                                                MENU_W,
                                                Some(Icon::BookOpen),
                                                self.language
                                                    .text("标记为仍在阅读", "Mark as reading"),
                                                false,
                                                false,
                                                true,
                                            )
                                            .clicked()
                                            {
                                                self.shelf_edits.push_back(ShelfEdit::Finished(selected_ids.clone(), false));
                                                self.shelf.multi_select_mode = false;
                                                self.shelf.selected_book_ids.clear();
                                                ui.close();
                                            }
                                        } else if shelf_context_menu_item(
                                            ui,
                                            MENU_W,
                                            Some(Icon::CheckCircle),
                                            self.language.text("标记为读完", "Mark as finished"),
                                            false,
                                            false,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.shelf_edits.push_back(ShelfEdit::Finished(selected_ids.clone(), true));
                                            self.shelf.multi_select_mode = false;
                                            self.shelf.selected_book_ids.clear();
                                            ui.close();
                                        }

                                        if in_group_filter
                                            && shelf_context_menu_item(
                                                ui,
                                                MENU_W,
                                                Some(Icon::X),
                                                self.language
                                                    .text("从分组移除", "Remove from group"),
                                                false,
                                                false,
                                                true,
                                            )
                                            .clicked()
                                        {
                                            self.assign_books_to_group(&selected_ids, None);
                                            self.shelf.multi_select_mode = false;
                                            self.shelf.selected_book_ids.clear();
                                            ui.close();
                                        }

                                        shelf_context_menu_separator(ui, MENU_W);

                                        if shelf_context_menu_item(
                                            ui,
                                            MENU_W,
                                            Some(Icon::Trash2),
                                            self.language.text("移出书架", "Remove from shelf"),
                                            false,
                                            true,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.shelf.batch_remove_confirmation =
                                                Some(selected_ids.clone());
                                            ui.close();
                                        }
                                    });
                            }
                        });
                    },
                );
            });
    }

    fn group_modal(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.shelf.group_dialog.clone() else {
            return;
        };
        let is_create = matches!(dialog, GroupDialogState::Create { .. });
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
                let title = if is_create {
                    self.language.text("新建分组", "New group")
                } else {
                    self.language.text("重命名分组", "Rename group")
                };
                ui.label(
                    RichText::new(title)
                        .size(crate::ui::scaled_font_size(17.0))
                        .strong()
                        .color(palette().text),
                );
                let name = match &mut dialog {
                    GroupDialogState::Create { name } | GroupDialogState::Rename { name, .. } => {
                        name
                    }
                };
                let edit = ui.add(
                    egui::TextEdit::singleline(name)
                        .desired_width(f32::INFINITY)
                        .hint_text(self.language.text("输入分组名称", "Group name")),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if dialog_action_button(ui, self.language.text("确定", "Save"), true).clicked()
                    {
                        submit = true;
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
            if let Some(store) = &self.local_store {
                let res = match &dialog {
                    GroupDialogState::Create { name } => store.create_book_group(name).map(|_| ()),
                    GroupDialogState::Rename { id, name } => {
                        store.rename_book_group(id, name).map(|_| ())
                    }
                };
                match res {
                    Ok(()) => {
                        self.shelf.group_dialog = None;
                        self.reload_groups();
                    }
                    Err(error) => {
                        self.shelf.group_dialog = Some(dialog);
                        self.show_error(error.to_string());
                    }
                }
            }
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
                    RichText::new(if self.language == AppLanguage::English {
                        format!("Remove {} books", ids.len())
                    } else {
                        format!("移除 {} 本书籍", ids.len())
                    })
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
            self.shelf.selected_book_ids.clear();
            self.shelf.multi_select_mode = false;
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
    focus_index: Option<usize>,
    mut card: impl FnMut(&mut egui::Ui, usize),
) -> bool {
    let row_height = card_size.y + 24.0;
    let rows = count.div_ceil(columns);
    let (grid_rect, _) = ui.allocate_exact_size(
        Vec2::new(
            ui.available_width(),
            (rows as f32 * row_height - 24.0).max(0.0),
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
                .spacing(Vec2::new(SHELF_GRID_GAP_X, 24.0))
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

const SHELF_CONTENT_LEFT_MARGIN: i8 = 36;

fn shelf_selection_button(ui: &mut egui::Ui, label: &str, icon: Option<Icon>) -> egui::Response {
    const ICON_SIZE: f32 = 16.0;
    let galley = ui.painter().layout_no_wrap(
        label.into(),
        egui::FontId::proportional(crate::ui::scaled_font_size(14.0)),
        Color32::PLACEHOLDER,
    );
    let icon_width = if icon.is_some() { ICON_SIZE + 2.0 } else { 0.0 };
    let content_width = galley.size().x + icon_width;
    let size = Vec2::new((content_width + 16.0).max(72.0), 32.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let highlighted = response.hovered() || response.has_focus();
    let pressed = response.is_pointer_button_down_on()
        && ui.input(|input| input.pointer.primary_down());
    let animation = response.id.with("selection-ink");
    if pressed || response.clicked() {
        ui.ctx().animate_value_with_time(animation, 0.45, 0.0);
    }
    let opacity = if pressed {
        0.45
    } else {
        ui.ctx().animate_value_with_time(animation, 1.0, 0.16)
    };
    let foreground = if highlighted { palette().text } else { palette().muted };
    let ink = foreground.gamma_multiply(opacity);
    if response.hovered() && ui.is_enabled() {
        ui.painter().rect_filled(rect, 8.0, palette().surface_muted);
    }
    let left = rect.center().x - content_width / 2.0;
    if let Some(icon) = icon {
        let center = egui::pos2(left + ICON_SIZE / 2.0, rect.center().y);
        paint_icon(ui, egui::Rect::from_center_size(center, Vec2::splat(ICON_SIZE)), icon, ink);
    }
    let text_y = crate::ui::visually_centered_text_y(rect.center().y, &galley);
    ui.painter().galley(egui::pos2(left + icon_width, text_y), galley, ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn shelf_search_field(
    ui: &mut egui::Ui,
    query: &mut String,
    hint: &str,
    toolbar_space: f32,
) -> egui::Response {
    let width = (ui.available_width() - toolbar_space).clamp(32.0, 260.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 32.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 8.0, palette().surface);
    ui.painter().rect_stroke(
        rect,
        8.0,
        egui::Stroke::new(1.0, palette().border),
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink2(Vec2::new(10.0, 4.0));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(inner));
            ui.add(icon(Icon::Search).size(15.0).color(palette().muted));
            ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text(hint)
                    .desired_width(ui.available_width())
                    .margin(egui::Margin::ZERO)
                    .frame(egui::Frame::NONE)
                    .align(egui::Align2::LEFT_CENTER),
            )
        },
    )
    .inner
}

fn shelf_import_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    icon_button(ui, Icon::Plus).on_hover_text(label)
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

fn shelf_book_clicked(response: &egui::Response, ignored_release: Option<egui::Id>) -> bool {
    response.clicked()
        && !(ignored_release == Some(response.id) && response.clicked_by(egui::PointerButton::Primary))
}

fn paint_book_selection_badge(painter: &egui::Painter, cover: egui::Rect, selected: bool) {
    const RADIUS: f32 = 12.0;
    const INSET: f32 = 4.0;
    let center = cover.right_bottom() - Vec2::splat(RADIUS + INSET);
    let check = [
        center + egui::vec2(-4.5, -0.2),
        center + egui::vec2(-1.3, 3.1),
        center + egui::vec2(4.9, -3.2),
    ];
    let ink = if selected {
        painter.rect_filled(cover, COVER_RADIUS, Color32::from_black_alpha(82));
        painter.circle_filled(center, RADIUS - 0.75, palette().accent);
        Color32::WHITE
    } else {
        let shadow = Color32::from_black_alpha(45);
        painter.circle_stroke(center, RADIUS - 1.5, egui::Stroke::new(3.0, shadow));
        painter.line(
            check.map(|point| point + egui::vec2(0.0, 0.75)).to_vec(),
            egui::Stroke::new(2.0, shadow),
        );
        Color32::from_white_alpha(204)
    };
    painter.circle_stroke(center, RADIUS - 1.0, egui::Stroke::new(1.5, ink));
    painter.line(check.to_vec(), egui::Stroke::new(2.0, ink));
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

fn shelf_drawer_progress(ctx: &egui::Context, expanded: bool, statistics_open: bool) -> f32 {
    let duration = if statistics_open { 0.0 } else { 0.15 };
    ctx.animate_bool_with_time_and_easing(
        egui::Id::unique("shelf-drawer-slide"),
        expanded && !statistics_open,
        duration,
        egui::emath::easing::quadratic_in_out,
    )
}

fn shelf_search_hint(language: AppLanguage, book_count: usize) -> String {
    match language.resolved() {
        AppLanguage::SimplifiedChinese => "搜索书名或作者".into(),
        AppLanguage::English if book_count == 1 => "Search title or author in 1 book".into(),
        AppLanguage::English => format!("Search titles or authors in {book_count} books"),
        AppLanguage::System => unreachable!(),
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
    books: &[LibraryBook],
    activity_ready: bool,
) -> bool {
    if !activity_ready
        || selected
            .as_ref()
            .is_some_and(|id| books.iter().any(|book| &book.id == id))
    {
        return false;
    }
    let next = books.first().map(|book| book.id.clone());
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
    fn statistics_closes_the_drawer_in_one_frame() {
        let ctx = egui::Context::default();
        let frame = |time, expanded, statistics_open| {
            let mut progress = 0.0;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                },
                |_| progress = shelf_drawer_progress(&ctx, expanded, statistics_open),
            );
            output.textures_delta.clear();
            progress
        };

        assert_eq!(frame(1.0, true, false), 1.0);
        let manual_collapse = frame(1.01, false, false);
        assert!(manual_collapse > 0.0 && manual_collapse < 1.0);
        assert_eq!(frame(1.02, true, true), 0.0);
        assert_eq!(frame(1.03, true, true), 0.0);
        assert!(frame(1.04, true, false) > 0.0);
    }

    #[test]
    fn shelf_selection_button_highlights_hover_and_releases_ink_gradually() {
        let ctx = egui::Context::default();
        let position = egui::pos2(24.0, 24.0);
        let pointer_button = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let frame = |time, events, label, icon| {
            let mut control = None;
            let mut output = ctx.run_ui(
                egui::RawInput { time: Some(time), events, ..Default::default() },
                |ui| {
                    let response = shelf_selection_button(ui, label, icon);
                    control = Some((response.rect, response.clicked()));
                },
            );
            output.textures_delta.clear();
            let (rect, clicked) = control.unwrap();
            let hover_background = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(shape)
                    if shape.rect == rect && shape.fill == palette().surface_muted)
            });
            let opacity = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.fallback_color.a()),
                _ => None,
            }).unwrap();
            (hover_background, opacity, clicked)
        };

        let glyph = Some(Icon::CheckCircle);
        frame(0.0, vec![], "Select", glyph);
        assert_eq!(frame(0.1, vec![egui::Event::PointerMoved(position)], "Select", glyph), (true, 255, false));
        let (_, pressed_ink, _) = frame(0.2, vec![pointer_button(true)], "Select", glyph);
        assert!(pressed_ink < 255);
        assert_eq!(frame(0.25, vec![pointer_button(false)], "Select", glyph), (true, pressed_ink, true));
        let (_, recovering_ink, _) = frame(0.32, vec![], "Cancel", None);
        assert!(recovering_ink > pressed_ink && recovering_ink < 255);
        assert_eq!(frame(0.45, vec![egui::Event::PointerMoved(egui::pos2(200.0, 60.0))], "Cancel", None), (false, 255, false));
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
    fn selection_badges_use_the_actual_cover_corner_and_unselected_fill_is_transparent() {
        let ctx = egui::Context::default();
        let unselected = egui::Rect::from_min_size(egui::pos2(20.0, 10.0), Vec2::new(70.0, 112.0));
        let selected = egui::Rect::from_min_size(egui::pos2(120.0, 30.0), Vec2::new(86.0, 92.0));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_book_selection_badge(ui.painter(), unselected, false);
            paint_book_selection_badge(ui.painter(), selected, true);
        });
        output.textures_delta.clear();
        let circles = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Circle(circle) => Some(circle),
            _ => None,
        }).collect::<Vec<_>>();
        let unselected_center = unselected.right_bottom() - Vec2::splat(16.0);
        let selected_center = selected.right_bottom() - Vec2::splat(16.0);
        assert!(circles.iter().any(|circle| circle.center == unselected_center));
        assert!(circles.iter().filter(|circle| circle.center == unselected_center)
            .all(|circle| circle.fill == Color32::TRANSPARENT));
        assert!(circles.iter().any(|circle| circle.center == selected_center && circle.fill == palette().accent));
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

    fn book(id: &str, added_at: u64) -> LibraryBook {
        LibraryBook {
            cached_toc: None,
            id: id.into(),
            title: id.into(),
            authors: Vec::new(),
            file_name: format!("{id}.epub"),
            path: PathBuf::from(format!("{id}.epub")),
            cover_bytes: None,
            added_at,
        }
    }

    #[test]
    fn shelf_search_stays_inset_and_import_is_a_standard_icon() {
        let ctx = egui::Context::default();
        let mut query = String::new();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(720.0, 520.0),
                )),
                ..Default::default()
            },
            |root| {
                let row = egui::Rect::from_min_size(
                    egui::pos2(f32::from(SHELF_CONTENT_LEFT_MARGIN), 0.0),
                    Vec2::new(300.0, 44.0),
                );
                root.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(row)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        let search = shelf_search_field(ui, &mut query, "Search books", 0.0);
                        assert!(search.rect.top() >= 6.0 && search.rect.bottom() <= 38.0);
                    },
                );
                root.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(row.translate(Vec2::new(0.0, 48.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        let search = shelf_search_field(ui, &mut query, "Search books", 184.0);
                        assert!(search.rect.right() <= row.right() - 184.0);
                    },
                );
                root.scope_builder(
                    egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                        egui::pos2(400.0, 6.0),
                        Vec2::new(32.0, 32.0),
                    )),
                    |ui| {
                        assert_eq!(
                            shelf_import_button(ui, "Import").rect.size(),
                            Vec2::splat(32.0)
                        );
                    },
                );
            },
        );
        let field = output
            .shapes
            .iter()
            .find_map(|shape| {
                if let egui::Shape::Rect(rect) = &shape.shape {
                    if rect.fill == palette().surface {
                        return Some(rect.rect);
                    }
                }
                None
            })
            .expect("search field background");
        assert_eq!(field.left(), f32::from(SHELF_CONTENT_LEFT_MARGIN));
        assert_eq!(field.top(), 6.0);
        assert_eq!(field.size(), Vec2::new(260.0, 32.0));
        output.textures_delta.clear();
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
            &books,
            activity.is_ready()
        ));
        assert_eq!(selected, None, "loading must not select the newest import");

        // The same result that the background refresh publishes.
        activity.apply_snapshot(store.progress_activity_times().unwrap());
        sort_shelf_books(&mut books, activity.times());
        assert_eq!(books[0].id, "read");
        assert!(update_shelf_selection(
            &mut selected,
            &books,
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
        assert!(!update_shelf_selection(&mut selected, &books, false));
        sort_shelf_books(&mut books, &HashMap::from([("read".into(), 400)]));
        assert!(!update_shelf_selection(&mut selected, &books, true));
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
