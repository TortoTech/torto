pub(crate) mod layout;
pub(crate) mod themes;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rebook_layout::{
    LineBreakStrategy, ReaderTypesetting, ReaderTypography, SpreadMode, TypesettingMode,
};
use rebook_reader::SelectionGranularity;
use serde::{Deserialize, Serialize};

use crate::persistence::write_json_atomic;

const SETTINGS_VERSION: u32 = 1;
const LEGACY_BODY_LINE_HEIGHT: f32 = 1.72;
const LEGACY_PARAGRAPH_GAP_EM: f32 = 0.75;
const SETTINGS_FILE: &str = "reader-settings.json";
const WINDOW_STATE_FILE: &str = "window-state.json";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct StoredWindowSize {
    width: f64,
    height: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShelfUiState {
    #[serde(default = "default_true")]
    pub(crate) sidebar_expanded: bool,
    #[serde(default)]
    pub(crate) list_view: bool,
    #[serde(default = "default_shelf_page")]
    pub(crate) last_page: String,
    #[serde(default = "default_shelf_filter")]
    pub(crate) active_filter: String,
    #[serde(default)]
    pub(crate) to_read_book_ids: Vec<String>,
    #[serde(default)]
    pub(crate) import_formats: Vec<String>,
}

fn default_true() -> bool {
    true
}
fn default_shelf_page() -> String {
    "shelf".into()
}
fn default_shelf_filter() -> String {
    "all".into()
}

impl Default for ShelfUiState {
    fn default() -> Self {
        Self {
            sidebar_expanded: true,
            list_view: false,
            last_page: default_shelf_page(),
            active_filter: default_shelf_filter(),
            to_read_book_ids: Vec::new(),
            import_formats: Vec::new(),
        }
    }
}

pub(crate) fn load_shelf_ui_state() -> ShelfUiState {
    let Some(project) = crate::smoke::project_dirs() else {
        return ShelfUiState::default();
    };
    let path = project.config_dir().join("shelf-ui-state.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn save_shelf_ui_state(state: &ShelfUiState) -> std::io::Result<()> {
    let Some(project) = crate::smoke::project_dirs() else {
        return Ok(());
    };
    let path = project.config_dir().join("shelf-ui-state.json");
    rebook_app_core::persistence::write_json_atomic(&path, state)
}

pub(crate) fn load_window_size() -> Option<(f64, f64)> {
    let path = settings_path().ok()?.with_file_name(WINDOW_STATE_FILE);
    let bytes = fs::read(path).ok()?;
    let stored: StoredWindowSize = serde_json::from_slice(&bytes).ok()?;
    if !stored.width.is_finite() || !stored.height.is_finite() {
        return None;
    }
    Some((
        stored.width.clamp(720.0, 3840.0),
        stored.height.clamp(520.0, 2160.0),
    ))
}

pub(crate) fn save_window_size(width: f64, height: f64) {
    if !width.is_finite() || !height.is_finite() {
        return;
    }
    let Ok(path) = settings_path().map(|p| p.with_file_name(WINDOW_STATE_FILE)) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let stored = StoredWindowSize {
        width: width.clamp(720.0, 3840.0),
        height: height.clamp(520.0, 2160.0),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&stored) {
        let _ = fs::write(path, bytes);
    }
}
pub(crate) const SYSTEM_INTERFACE_FONT: &str = "System UI";
pub(crate) const DEFAULT_INTERFACE_FONT_SIZE: f32 = 14.0;

pub type PreferencesResult<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) use rebook_app_core::preferences::AppLanguage;
#[cfg(test)]
use rebook_app_core::preferences::language_from_system_locale;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum AppTheme {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "light")]
    Light,
    #[serde(rename = "dark")]
    Dark,
}

impl AppTheme {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReaderTheme {
    Light,
    Dark,
}

impl From<ReaderTheme> for AppTheme {
    fn from(theme: ReaderTheme) -> Self {
        match theme {
            ReaderTheme::Light => Self::Light,
            ReaderTheme::Dark => Self::Dark,
        }
    }
}

impl ReaderTheme {
    pub(crate) const fn from_dark(dark: bool) -> Self {
        if dark {
            Self::Dark
        } else {
            Self::Light
        }
    }

    pub(crate) const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub(crate) const fn toggle(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReaderPreferences {
    pub(crate) interface_typography: InterfaceTypography,
    pub(crate) typography: ReaderTypography,
    pub(crate) typesetting: ReaderTypesetting,
    pub(crate) language: AppLanguage,
    pub(crate) spread: SpreadMode,
    pub(crate) reading_mode: ReadingMode,
    pub(crate) focus_style: FocusStyle,
    pub(crate) open_books_in_new_window: bool,
    pub(crate) hide_cursor_in_focus_mode: bool,
    pub(crate) theme: AppTheme,
    pub(crate) reader_theme: Option<ReaderTheme>,
    pub(crate) selection_granularity: SelectionGranularity,
    pub(crate) shortcuts: ShortcutPreferences,
}

impl Default for ReaderPreferences {
    fn default() -> Self {
        Self {
            interface_typography: InterfaceTypography::default(),
            typography: ReaderTypography::default(),
            typesetting: ReaderTypesetting::unified(),
            language: AppLanguage::default(),
            spread: SpreadMode::Double,
            reading_mode: ReadingMode::Focus,
            focus_style: FocusStyle::default(),
            open_books_in_new_window: false,
            hide_cursor_in_focus_mode: false,
            theme: AppTheme::default(),
            reader_theme: None,
            selection_granularity: SelectionGranularity::Free,
            shortcuts: ShortcutPreferences::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ReadingMode {
    Classic,
    #[default]
    Focus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum FocusStyle {
    BackgroundHighlight,
    #[default]
    SurroundingDim,
}

pub(crate) const MAX_SHORTCUT_BINDINGS_PER_ACTION: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct ShortcutBindings(pub(crate) Vec<egui::KeyboardShortcut>);

impl ShortcutBindings {
    pub(crate) fn new(bindings: Vec<egui::KeyboardShortcut>) -> Self {
        let mut unique = Vec::with_capacity(bindings.len().min(MAX_SHORTCUT_BINDINGS_PER_ACTION));
        for binding in bindings {
            if !unique.contains(&binding) {
                unique.push(binding);
                if unique.len() >= MAX_SHORTCUT_BINDINGS_PER_ACTION {
                    break;
                }
            }
        }
        Self(unique)
    }

    pub(crate) fn single(shortcut: egui::KeyboardShortcut) -> Self {
        Self(vec![shortcut])
    }

    pub(crate) fn as_slice(&self) -> &[egui::KeyboardShortcut] {
        &self.0
    }

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, egui::KeyboardShortcut> {
        self.0.iter()
    }

    pub(crate) fn primary(&self) -> Option<egui::KeyboardShortcut> {
        self.0.first().copied()
    }

    pub(crate) fn contains(&self, shortcut: &egui::KeyboardShortcut) -> bool {
        self.0.contains(shortcut)
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn consume(&self, input: &mut egui::InputState) -> bool {
        self.0
            .iter()
            .any(|shortcut| consume_exact_shortcut(input, shortcut))
    }
}

impl From<egui::KeyboardShortcut> for ShortcutBindings {
    fn from(shortcut: egui::KeyboardShortcut) -> Self {
        Self::single(shortcut)
    }
}

impl Serialize for ShortcutBindings {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ShortcutBindings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Single(egui::KeyboardShortcut),
            Many(Vec<egui::KeyboardShortcut>),
        }

        match Wire::deserialize(deserializer)? {
            Wire::Single(shortcut) => Ok(Self::single(shortcut)),
            Wire::Many(bindings) => Ok(Self::new(bindings)),
        }
    }
}

pub(crate) fn consume_exact_shortcut(
    input: &mut egui::InputState,
    shortcut: &egui::KeyboardShortcut,
) -> bool {
    let expected = canonical_shortcut_modifiers(shortcut.modifiers);
    if let Some(index) = input.events.iter().position(|event| {
        matches!(
            event,
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if *key == shortcut.logical_key
                && canonical_shortcut_modifiers(*modifiers) == expected
        )
    }) {
        input.events.remove(index);
        true
    } else {
        false
    }
}

fn canonical_shortcut_modifiers(modifiers: egui::Modifiers) -> egui::Modifiers {
    let command = if cfg!(target_os = "macos") {
        modifiers.mac_cmd || modifiers.command
    } else {
        modifiers.ctrl || modifiers.command
    };
    egui::Modifiers {
        alt: modifiers.alt,
        ctrl: if cfg!(target_os = "macos") {
            modifiers.ctrl
        } else {
            command
        },
        shift: modifiers.shift,
        mac_cmd: if cfg!(target_os = "macos") {
            command
        } else {
            modifiers.mac_cmd
        },
        command,
    }
}

pub(crate) fn format_modifiers_label(modifiers: egui::Modifiers) -> String {
    if cfg!(target_os = "macos") {
        let mut out = String::new();
        if modifiers.ctrl {
            out.push('⌃');
        }
        if modifiers.alt {
            out.push('⌥');
        }
        if modifiers.shift {
            out.push('⇧');
        }
        if modifiers.mac_cmd || modifiers.command {
            out.push('⌘');
        }
        out
    } else {
        let mut parts = Vec::new();
        if modifiers.ctrl || (modifiers.command && !modifiers.mac_cmd) {
            parts.push("Ctrl");
        }
        if modifiers.alt {
            parts.push("Alt");
        }
        if modifiers.shift {
            parts.push("Shift");
        }
        if modifiers.mac_cmd {
            parts.push("Cmd");
        }
        parts.join("+")
    }
}

pub(crate) fn format_shortcut_label(shortcut: egui::KeyboardShortcut) -> String {
    let key = shortcut_key_display(shortcut.logical_key);
    let mods = format_modifiers_label(shortcut.modifiers);
    if mods.is_empty() {
        key.to_string()
    } else if cfg!(target_os = "macos") {
        format!("{mods}{key}")
    } else {
        format!("{mods}+{key}")
    }
}

/// Only space modifier separators. The primary key can itself be "+".
pub(crate) fn shortcut_badge_label(shortcut: egui::KeyboardShortcut) -> String {
    let modifiers = format_modifiers_label(shortcut.modifiers);
    if cfg!(target_os = "macos") || modifiers.is_empty() {
        return format_shortcut_label(shortcut);
    }
    spaced_shortcut(&modifiers, shortcut.logical_key)
}

fn spaced_shortcut(modifiers: &str, key: egui::Key) -> String {
    format!(
        "{} + {}",
        modifiers.replace('+', " + "),
        shortcut_key_display(key)
    )
}

#[test]
fn shortcut_badge_preserves_a_literal_plus_key() {
    assert_eq!(spaced_shortcut("Ctrl", egui::Key::Plus), "Ctrl + +");
    assert_eq!(
        spaced_shortcut("Ctrl+Shift", egui::Key::P),
        "Ctrl + Shift + P"
    );
}

fn shortcut_key_display(key: egui::Key) -> &'static str {
    match key {
        egui::Key::Colon => ":",
        egui::Key::Comma => ",",
        egui::Key::Backslash => "\\",
        egui::Key::Slash => "/",
        egui::Key::Pipe => "|",
        egui::Key::Questionmark => "?",
        egui::Key::Exclamationmark => "!",
        egui::Key::OpenBracket => "[",
        egui::Key::CloseBracket => "]",
        egui::Key::OpenCurlyBracket => "{",
        egui::Key::CloseCurlyBracket => "}",
        egui::Key::Backtick => "`",
        egui::Key::Minus => "-",
        egui::Key::Period => ".",
        egui::Key::Plus => "+",
        egui::Key::Equals => "=",
        egui::Key::Semicolon => ";",
        egui::Key::Quote => "'",
        egui::Key::ArrowUp => "↑",
        egui::Key::ArrowDown => "↓",
        egui::Key::ArrowLeft => "←",
        egui::Key::ArrowRight => "→",
        egui::Key::AltLeft if cfg!(target_os = "macos") => "Left ⌥",
        egui::Key::AltRight if cfg!(target_os = "macos") => "Right ⌥",
        _ => key.name(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum BookMouseShortcut {
    ShiftClick,
    MiddleClick,
}

impl BookMouseShortcut {
    pub(crate) fn from_click(button: egui::PointerButton, modifiers: egui::Modifiers) -> Option<Self> {
        match button {
            egui::PointerButton::Primary if modifiers == egui::Modifiers::SHIFT => Some(Self::ShiftClick),
            egui::PointerButton::Middle if modifiers.is_none() => Some(Self::MiddleClick),
            _ => None,
        }
    }

    pub(crate) fn label(self, language: AppLanguage) -> &'static str {
        match self {
            Self::ShiftClick => language.text("Shift + 鼠标左键", "Shift + Left click"),
            Self::MiddleClick => language.text("鼠标中键", "Middle click"),
        }
    }
}

fn default_book_mouse_shortcuts() -> Vec<BookMouseShortcut> {
    vec![BookMouseShortcut::ShiftClick, BookMouseShortcut::MiddleClick]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShortcutPreferences {
    #[serde(default = "default_book_mouse_shortcuts")]
    pub(crate) new_window_mouse: Vec<BookMouseShortcut>,
    #[serde(default)]
    pub(crate) new_window_keys: ShortcutBindings,
    #[serde(default = "default_fullscreen_shortcut")]
    pub(crate) fullscreen: ShortcutBindings,
    #[serde(default = "default_toggle_left_sidebar_shortcut")]
    pub(crate) toggle_left_sidebar: ShortcutBindings,
    #[serde(default = "default_toggle_right_sidebar_shortcut")]
    pub(crate) toggle_right_sidebar: ShortcutBindings,
    #[serde(default = "default_toggle_translation_shortcut")]
    pub(crate) toggle_translation: ShortcutBindings,
    #[serde(default = "default_search_shortcut")]
    pub(crate) search: ShortcutBindings,
    #[serde(default = "default_copy_shortcut")]
    pub(crate) copy: ShortcutBindings,
    #[serde(default = "default_return_to_shelf_shortcut")]
    pub(crate) return_to_shelf: ShortcutBindings,
    #[serde(default = "default_shelf_forward_shortcut")]
    pub(crate) shelf_forward: ShortcutBindings,
    #[serde(default = "default_toggle_cursor_shortcut")]
    pub(crate) toggle_cursor: ShortcutBindings,
    #[serde(default = "default_open_settings_shortcut")]
    pub(crate) open_settings: ShortcutBindings,
    #[serde(default = "default_open_feedback_shortcut")]
    pub(crate) open_feedback: ShortcutBindings,
    #[serde(default = "default_import_books_shortcut")]
    pub(crate) import_books: ShortcutBindings,
    #[serde(default = "default_previous_section_shortcut")]
    pub(crate) previous_section: ShortcutBindings,
    #[serde(default = "default_next_section_shortcut")]
    pub(crate) next_section: ShortcutBindings,
    #[serde(default = "default_previous_page_or_paragraph_shortcut")]
    pub(crate) previous_page_or_paragraph: ShortcutBindings,
    #[serde(default = "default_next_page_or_paragraph_shortcut")]
    pub(crate) next_page_or_paragraph: ShortcutBindings,
    #[serde(default = "default_focus_actions_shortcut")]
    pub(crate) focus_actions: ShortcutBindings,
    #[serde(default = "default_focus_chat_shortcut")]
    pub(crate) focus_chat: ShortcutBindings,
    #[serde(default = "default_focus_highlight_shortcut")]
    pub(crate) focus_highlight: ShortcutBindings,
    #[serde(default = "default_focus_note_shortcut")]
    pub(crate) focus_note: ShortcutBindings,
    #[serde(default = "default_focus_structure_shortcut")]
    pub(crate) focus_structure: ShortcutBindings,
    #[serde(default = "default_focus_table_chart_shortcut")]
    pub(crate) focus_table_chart: ShortcutBindings,
    #[serde(default = "default_focus_footnotes_shortcut")]
    pub(crate) focus_footnotes: ShortcutBindings,
    #[serde(default = "default_focus_image_preview_shortcut")]
    pub(crate) focus_image_preview: ShortcutBindings,
    #[serde(default = "default_focus_extend_selection_previous_shortcut")]
    pub(crate) focus_extend_selection_previous: ShortcutBindings,
    #[serde(default = "default_focus_extend_selection_next_shortcut")]
    pub(crate) focus_extend_selection_next: ShortcutBindings,
    #[serde(default = "default_focus_first_paragraph_shortcut")]
    pub(crate) focus_first_paragraph: ShortcutBindings,
    #[serde(default = "default_focus_last_paragraph_shortcut")]
    pub(crate) focus_last_paragraph: ShortcutBindings,
}

impl ShortcutPreferences {
    pub(crate) fn has_conflicts(&self) -> bool {
        let mut seen: Vec<egui::KeyboardShortcut> = Vec::new();
        for group in self.active_binding_groups() {
            for &binding in group.as_slice() {
                if seen.contains(&binding) {
                    return true;
                }
                seen.push(binding);
            }
        }
        false
    }

    pub(crate) fn has_oversized_chords(&self) -> bool {
        self.active_binding_groups()
            .into_iter()
            .flat_map(|group| group.iter())
            .any(|binding| shortcut_chord_key_count(binding.modifiers) > MAX_SHORTCUT_KEYS)
    }

    fn active_binding_groups(&self) -> [&ShortcutBindings; 28] {
        [
            &self.new_window_keys,
            &self.fullscreen,
            &self.toggle_left_sidebar,
            &self.toggle_right_sidebar,
            &self.toggle_translation,
            &self.search,
            &self.copy,
            &self.return_to_shelf,
            &self.shelf_forward,
            &self.open_settings,
            &self.open_feedback,
            &self.import_books,
            &self.previous_section,
            &self.next_section,
            &self.previous_page_or_paragraph,
            &self.next_page_or_paragraph,
            &self.focus_actions,
            &self.focus_chat,
            &self.focus_highlight,
            &self.focus_note,
            &self.focus_structure,
            &self.focus_table_chart,
            &self.focus_footnotes,
            &self.focus_image_preview,
            &self.focus_extend_selection_previous,
            &self.focus_extend_selection_next,
            &self.focus_first_paragraph,
            &self.focus_last_paragraph,
        ]
    }

    pub(crate) fn migrate_legacy_defaults(
        &mut self,
        raw_shortcuts: Option<&serde_json::Map<String, serde_json::Value>>,
    ) {
        let is_legacy_field = |name: &str| {
            raw_shortcuts.is_none_or(|map| map.get(name).is_some_and(serde_json::Value::is_object))
        };
        let legacy_return = ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL,
            egui::Key::Q,
        ));
        if is_legacy_field("return_to_shelf") && self.return_to_shelf == legacy_return {
            self.return_to_shelf = default_return_to_shelf_shortcut();
        }
        if is_legacy_field("previous_section")
            && self.previous_section
                == ShortcutBindings::single(egui::KeyboardShortcut::new(
                    egui::Modifiers::NONE,
                    egui::Key::ArrowLeft,
                ))
        {
            self.previous_section = default_previous_section_shortcut();
        }
        if is_legacy_field("next_section")
            && self.next_section
                == ShortcutBindings::single(egui::KeyboardShortcut::new(
                    egui::Modifiers::NONE,
                    egui::Key::ArrowRight,
                ))
        {
            self.next_section = default_next_section_shortcut();
        }
        if is_legacy_field("previous_page_or_paragraph")
            && self.previous_page_or_paragraph
                == ShortcutBindings::single(egui::KeyboardShortcut::new(
                    egui::Modifiers::NONE,
                    egui::Key::ArrowUp,
                ))
        {
            self.previous_page_or_paragraph = default_previous_page_or_paragraph_shortcut();
        }
        if is_legacy_field("next_page_or_paragraph")
            && self.next_page_or_paragraph
                == ShortcutBindings::single(egui::KeyboardShortcut::new(
                    egui::Modifiers::NONE,
                    egui::Key::ArrowDown,
                ))
        {
            self.next_page_or_paragraph = default_next_page_or_paragraph_shortcut();
        }
        #[cfg(target_os = "macos")]
        {
            let pairs: [(
                &str,
                &mut ShortcutBindings,
                egui::KeyboardShortcut,
                fn() -> ShortcutBindings,
            ); 11] = [
                (
                    "fullscreen",
                    &mut self.fullscreen,
                    egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::F11),
                    default_fullscreen_shortcut,
                ),
                (
                    "toggle_left_sidebar",
                    &mut self.toggle_left_sidebar,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::B),
                    default_toggle_left_sidebar_shortcut,
                ),
                (
                    "toggle_right_sidebar",
                    &mut self.toggle_right_sidebar,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::E),
                    default_toggle_right_sidebar_shortcut,
                ),
                (
                    "toggle_translation",
                    &mut self.toggle_translation,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::T),
                    default_toggle_translation_shortcut,
                ),
                (
                    "search",
                    &mut self.search,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::F),
                    default_search_shortcut,
                ),
                (
                    "copy",
                    &mut self.copy,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::C),
                    default_copy_shortcut,
                ),
                (
                    "open_settings",
                    &mut self.open_settings,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Comma),
                    default_open_settings_shortcut,
                ),
                (
                    "open_feedback",
                    &mut self.open_feedback,
                    egui::KeyboardShortcut::new(
                        egui::Modifiers::CTRL | egui::Modifiers::ALT,
                        egui::Key::P,
                    ),
                    default_open_feedback_shortcut,
                ),
                (
                    "import_books",
                    &mut self.import_books,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::O),
                    default_import_books_shortcut,
                ),
                (
                    "focus_first_paragraph",
                    &mut self.focus_first_paragraph,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Home),
                    default_focus_first_paragraph_shortcut,
                ),
                (
                    "focus_last_paragraph",
                    &mut self.focus_last_paragraph,
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::End),
                    default_focus_last_paragraph_shortcut,
                ),
            ];
            for (name, slot, legacy, upgrade) in pairs {
                if is_legacy_field(name) && *slot == ShortcutBindings::single(legacy) {
                    *slot = upgrade();
                }
            }
        }
        // Preserve an existing binding if it already uses the new default.
        if raw_shortcuts.is_some_and(|map| !map.contains_key("shelf_forward"))
            && let Some(binding) = self.shelf_forward.primary()
        {
            let default = std::mem::take(&mut self.shelf_forward);
            if !self.active_binding_groups().iter().any(|group| group.contains(&binding)) {
                self.shelf_forward = default;
            }
        }
    }
}

pub(crate) const MAX_SHORTCUT_KEYS: usize = 3;

pub(crate) fn shortcut_chord_key_count(modifiers: egui::Modifiers) -> usize {
    let command_alias = modifiers.command && !modifiers.ctrl && !modifiers.mac_cmd;
    1 + [
        modifiers.alt,
        modifiers.ctrl,
        modifiers.shift,
        modifiers.mac_cmd,
        command_alias,
    ]
    .into_iter()
    .filter(|enabled| *enabled)
    .count()
}

impl Default for ShortcutPreferences {
    fn default() -> Self {
        Self {
            new_window_mouse: default_book_mouse_shortcuts(),
            new_window_keys: ShortcutBindings::default(),
            fullscreen: default_fullscreen_shortcut(),
            toggle_left_sidebar: default_toggle_left_sidebar_shortcut(),
            toggle_right_sidebar: default_toggle_right_sidebar_shortcut(),
            toggle_translation: default_toggle_translation_shortcut(),
            search: default_search_shortcut(),
            copy: default_copy_shortcut(),
            return_to_shelf: default_return_to_shelf_shortcut(),
            shelf_forward: default_shelf_forward_shortcut(),
            toggle_cursor: default_toggle_cursor_shortcut(),
            open_settings: default_open_settings_shortcut(),
            open_feedback: default_open_feedback_shortcut(),
            import_books: default_import_books_shortcut(),
            previous_section: default_previous_section_shortcut(),
            next_section: default_next_section_shortcut(),
            previous_page_or_paragraph: default_previous_page_or_paragraph_shortcut(),
            next_page_or_paragraph: default_next_page_or_paragraph_shortcut(),
            focus_actions: default_focus_actions_shortcut(),
            focus_chat: default_focus_chat_shortcut(),
            focus_highlight: default_focus_highlight_shortcut(),
            focus_note: default_focus_note_shortcut(),
            focus_structure: default_focus_structure_shortcut(),
            focus_table_chart: default_focus_table_chart_shortcut(),
            focus_footnotes: default_focus_footnotes_shortcut(),
            focus_image_preview: default_focus_image_preview_shortcut(),
            focus_extend_selection_previous: default_focus_extend_selection_previous_shortcut(),
            focus_extend_selection_next: default_focus_extend_selection_next_shortcut(),
            focus_first_paragraph: default_focus_first_paragraph_shortcut(),
            focus_last_paragraph: default_focus_last_paragraph_shortcut(),
        }
    }
}

#[cfg(target_os = "macos")]
const PRIMARY_MODIFIER: egui::Modifiers = egui::Modifiers::MAC_CMD;
#[cfg(not(target_os = "macos"))]
const PRIMARY_MODIFIER: egui::Modifiers = egui::Modifiers::CTRL;

fn default_fullscreen_shortcut() -> ShortcutBindings {
    #[cfg(target_os = "macos")]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL | egui::Modifiers::MAC_CMD,
            egui::Key::F,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::F11,
        ))
    }
}

fn default_toggle_left_sidebar_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(PRIMARY_MODIFIER, egui::Key::B))
}

fn default_toggle_right_sidebar_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(PRIMARY_MODIFIER, egui::Key::E))
}

fn default_toggle_translation_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(PRIMARY_MODIFIER, egui::Key::T))
}

fn default_search_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(PRIMARY_MODIFIER, egui::Key::F))
}

fn default_copy_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(PRIMARY_MODIFIER, egui::Key::C))
}

fn default_return_to_shelf_shortcut() -> ShortcutBindings {
    #[cfg(target_os = "macos")]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::MAC_CMD,
            egui::Key::OpenBracket,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::ALT,
            egui::Key::ArrowLeft,
        ))
    }
}

fn default_shelf_forward_shortcut() -> ShortcutBindings {
    #[cfg(target_os = "macos")]
    let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::MAC_CMD, egui::Key::CloseBracket);
    #[cfg(not(target_os = "macos"))]
    let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::ALT, egui::Key::ArrowRight);
    ShortcutBindings::single(shortcut)
}

fn default_toggle_cursor_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::CTRL,
        egui::Key::H,
    ))
}

fn default_open_settings_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        PRIMARY_MODIFIER,
        egui::Key::Comma,
    ))
}

fn default_open_feedback_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        PRIMARY_MODIFIER | egui::Modifiers::ALT,
        egui::Key::P,
    ))
}

fn default_import_books_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(PRIMARY_MODIFIER, egui::Key::O))
}

fn default_previous_section_shortcut() -> ShortcutBindings {
    ShortcutBindings::new(vec![
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::ArrowLeft),
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::A),
    ])
}

fn default_next_section_shortcut() -> ShortcutBindings {
    ShortcutBindings::new(vec![
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::ArrowRight),
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::D),
    ])
}

fn default_previous_page_or_paragraph_shortcut() -> ShortcutBindings {
    ShortcutBindings::new(vec![
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::ArrowUp),
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::W),
    ])
}

fn default_next_page_or_paragraph_shortcut() -> ShortcutBindings {
    ShortcutBindings::new(vec![
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::ArrowDown),
        egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::S),
    ])
}

fn default_focus_actions_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Space,
    ))
}

fn default_focus_chat_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Tab,
    ))
}

fn default_focus_highlight_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Num1,
    ))
}

fn default_focus_note_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Num2,
    ))
}

fn default_focus_structure_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Num3,
    ))
}

fn default_focus_image_preview_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Num0,
    ))
}

fn default_focus_table_chart_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::Num4,
    ))
}

fn default_focus_footnotes_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::NONE,
        egui::Key::AltLeft,
    ))
}

fn default_focus_extend_selection_previous_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::SHIFT,
        egui::Key::ArrowUp,
    ))
}

fn default_focus_extend_selection_next_shortcut() -> ShortcutBindings {
    ShortcutBindings::single(egui::KeyboardShortcut::new(
        egui::Modifiers::SHIFT,
        egui::Key::ArrowDown,
    ))
}

fn default_focus_first_paragraph_shortcut() -> ShortcutBindings {
    #[cfg(target_os = "macos")]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::MAC_CMD,
            egui::Key::ArrowUp,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL,
            egui::Key::Home,
        ))
    }
}

fn default_focus_last_paragraph_shortcut() -> ShortcutBindings {
    #[cfg(target_os = "macos")]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::MAC_CMD,
            egui::Key::ArrowDown,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        ShortcutBindings::single(egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL,
            egui::Key::End,
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct InterfaceTypography {
    pub(crate) font_family: String,
    pub(crate) font_size: f32,
}

impl InterfaceTypography {
    pub(crate) fn normalize(&mut self) {
        self.font_family = self.font_family.trim().to_owned();
        if self.font_family.is_empty() {
            self.font_family = SYSTEM_INTERFACE_FONT.into();
        }
        if !self.font_size.is_finite() {
            self.font_size = DEFAULT_INTERFACE_FONT_SIZE;
        }
        self.font_size = self.font_size.clamp(10.0, 24.0);
    }
}

impl Default for InterfaceTypography {
    fn default() -> Self {
        Self {
            font_family: SYSTEM_INTERFACE_FONT.into(),
            font_size: DEFAULT_INTERFACE_FONT_SIZE,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct StoredReaderPreferences {
    version: u32,
    #[serde(default)]
    interface_typography: InterfaceTypography,
    #[serde(default)]
    typography: ReaderTypography,
    #[serde(default = "default_typesetting")]
    typesetting: ReaderTypesetting,
    #[serde(default)]
    language: AppLanguage,
    #[serde(default)]
    theme: StoredAppTheme,
    #[serde(default)]
    reader_theme: Option<ReaderTheme>,
    #[serde(default)]
    spread: StoredSpreadMode,
    #[serde(default)]
    reading_mode: StoredReadingMode,
    #[serde(default)]
    focus_style: FocusStyle,
    #[serde(default)]
    open_books_in_new_window: bool,
    #[serde(default)]
    hide_cursor_in_focus_mode: bool,
    #[serde(default)]
    selection_granularity: StoredSelectionGranularity,
    #[serde(default)]
    shortcuts: ShortcutPreferences,
}

fn default_typesetting() -> ReaderTypesetting {
    ReaderTypesetting::unified()
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredReadingMode {
    Classic,
    #[default]
    Focus,
}

impl From<StoredReadingMode> for ReadingMode {
    fn from(value: StoredReadingMode) -> Self {
        match value {
            StoredReadingMode::Classic => Self::Classic,
            StoredReadingMode::Focus => Self::Focus,
        }
    }
}

impl From<ReadingMode> for StoredReadingMode {
    fn from(value: ReadingMode) -> Self {
        match value {
            ReadingMode::Classic => Self::Classic,
            ReadingMode::Focus => Self::Focus,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredSpreadMode {
    Single,
    #[default]
    Double,
    Scroll,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredSelectionGranularity {
    #[default]
    Free,
    Word,
    Sentence,
    Paragraph,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredAppTheme {
    #[default]
    System,
    Light,
    Dark,
    Glass,
}

impl From<StoredAppTheme> for AppTheme {
    fn from(value: StoredAppTheme) -> Self {
        match value {
            StoredAppTheme::System => Self::System,
            StoredAppTheme::Light | StoredAppTheme::Glass => Self::Light,
            StoredAppTheme::Dark => Self::Dark,
        }
    }
}

impl From<AppTheme> for StoredAppTheme {
    fn from(value: AppTheme) -> Self {
        match value {
            AppTheme::System => Self::System,
            AppTheme::Light => Self::Light,
            AppTheme::Dark => Self::Dark,
        }
    }
}

impl From<StoredSelectionGranularity> for SelectionGranularity {
    fn from(value: StoredSelectionGranularity) -> Self {
        match value {
            StoredSelectionGranularity::Free => Self::Free,
            StoredSelectionGranularity::Word => Self::Word,
            StoredSelectionGranularity::Sentence => Self::Sentence,
            StoredSelectionGranularity::Paragraph => Self::Paragraph,
        }
    }
}

impl From<SelectionGranularity> for StoredSelectionGranularity {
    fn from(value: SelectionGranularity) -> Self {
        match value {
            SelectionGranularity::Free => Self::Free,
            SelectionGranularity::Word => Self::Word,
            SelectionGranularity::Sentence => Self::Sentence,
            SelectionGranularity::Paragraph => Self::Paragraph,
        }
    }
}

impl From<StoredSpreadMode> for SpreadMode {
    fn from(value: StoredSpreadMode) -> Self {
        match value {
            StoredSpreadMode::Single => Self::Single,
            StoredSpreadMode::Double => Self::Double,
            StoredSpreadMode::Scroll => Self::Scroll,
        }
    }
}

impl From<SpreadMode> for StoredSpreadMode {
    fn from(value: SpreadMode) -> Self {
        match value {
            SpreadMode::Single => Self::Single,
            SpreadMode::Double => Self::Double,
            SpreadMode::Scroll => Self::Scroll,
        }
    }
}

fn normalize_reading_typography(typography: &mut ReaderTypography) {
    use rebook_app_core::reading::{FONT_SIZES, font_size_index};

    typography.normalize();
    typography.font_size = FONT_SIZES[font_size_index(typography.font_size)];
}

pub(crate) fn load_reader_preferences() -> PreferencesResult<ReaderPreferences> {
    let mut p=load_from(settings_path()?)?;
    if let Some(t) = themes::live() {
        t.draft.apply(&mut p);
    }
    Ok(p)
}

pub(crate) fn save_reader_preferences(preferences: &ReaderPreferences) -> PreferencesResult<()> {
    save_to(&settings_path()?, preferences)
}

pub(crate) fn load_app_language() -> PreferencesResult<AppLanguage> {
    Ok(load_reader_preferences()?.language)
}

fn settings_path() -> io::Result<PathBuf> {
    let project = crate::smoke::project_dirs()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法确定阅读设置目录"))?;
    Ok(project.config_dir().join(SETTINGS_FILE))
}

fn load_from(path: PathBuf) -> PreferencesResult<ReaderPreferences> {
    if !path.exists() {
        return Ok(ReaderPreferences::default());
    }
    let raw = fs::read(path)?;
    let raw_shortcuts = serde_json::from_slice::<serde_json::Value>(&raw)
        .ok()
        .and_then(|value| value.get("shortcuts").and_then(|v| v.as_object()).cloned());
    let stored: StoredReaderPreferences = serde_json::from_slice(&raw)?;
    if stored.version != SETTINGS_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("不支持的阅读设置版本：{}", stored.version),
        )
        .into());
    }
    let mut interface_typography = stored.interface_typography;
    interface_typography.normalize();
    let mut typography = stored.typography;
    normalize_reading_typography(&mut typography);
    let mut typesetting = stored.typesetting;
    typesetting.normalize();
    migrate_legacy_typesetting_defaults(&mut typesetting);
    let mut shortcuts = stored.shortcuts;
    shortcuts.migrate_legacy_defaults(raw_shortcuts.as_ref());
    Ok(ReaderPreferences {
        interface_typography,
        typography,
        typesetting,
        language: stored.language,
        spread: stored.spread.into(),
        reading_mode: stored.reading_mode.into(),
        focus_style: stored.focus_style,
        open_books_in_new_window: stored.open_books_in_new_window,
        hide_cursor_in_focus_mode: stored.hide_cursor_in_focus_mode,
        theme: stored.theme.into(),
        reader_theme: stored.reader_theme,
        selection_granularity: stored.selection_granularity.into(),
        shortcuts,
    })
}

fn migrate_legacy_typesetting_defaults(typesetting: &mut ReaderTypesetting) {
    if typesetting.mode == TypesettingMode::Unified {
        typesetting.line_break_strategy = LineBreakStrategy::Optimized;
    }
    if (typesetting.body_line_height - LEGACY_BODY_LINE_HEIGHT).abs() < f32::EPSILON {
        typesetting.body_line_height = 1.5;
    }
    if (typesetting.paragraph_gap_em - LEGACY_PARAGRAPH_GAP_EM).abs() < f32::EPSILON {
        typesetting.paragraph_gap_em = 0.5;
    }
}

fn save_to(path: &Path, preferences: &ReaderPreferences) -> PreferencesResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "阅读设置路径没有父目录"))?;
    fs::create_dir_all(parent)?;
    let mut interface_typography = preferences.interface_typography.clone();
    interface_typography.normalize();
    let mut typography = preferences.typography.clone();
    normalize_reading_typography(&mut typography);
    let mut typesetting = preferences.typesetting.clone();
    typesetting.normalize();
    let stored = StoredReaderPreferences {
        version: SETTINGS_VERSION,
        interface_typography,
        typography,
        typesetting,
        language: preferences.language,
        spread: preferences.spread.into(),
        reading_mode: preferences.reading_mode.into(),
        focus_style: preferences.focus_style,
        open_books_in_new_window: preferences.open_books_in_new_window,
        hide_cursor_in_focus_mode: preferences.hide_cursor_in_focus_mode,
        theme: preferences.theme.into(),
        reader_theme: preferences.reader_theme,
        selection_granularity: preferences.selection_granularity.into(),
        shortcuts: preferences.shortcuts.clone(),
    };
    write_json_atomic(path, &stored)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_forward_defaults_without_displacing_legacy_bindings() {
        let mut shortcuts: ShortcutPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(shortcuts.shelf_forward, default_shelf_forward_shortcut());
        assert!(!shortcuts.has_conflicts());

        let existing = shortcuts.shelf_forward.clone();
        let legacy = serde_json::json!({ "search": existing });
        shortcuts = serde_json::from_value(legacy.clone()).unwrap();
        assert!(shortcuts.has_conflicts());
        shortcuts.migrate_legacy_defaults(legacy.as_object());
        assert_eq!(shortcuts.search, existing);
        assert!(shortcuts.shelf_forward.is_empty());
        assert!(!shortcuts.has_conflicts());
        let saved = serde_json::to_value(shortcuts).unwrap();
        let reloaded: ShortcutPreferences = serde_json::from_value(saved).unwrap();
        assert!(reloaded.shelf_forward.is_empty());
    }

    #[test]
    fn focus_edge_shortcuts_migrate_and_participate_in_conflict_checks() {
        let mut shortcuts: ShortcutPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(
            shortcuts.focus_first_paragraph,
            default_focus_first_paragraph_shortcut()
        );
        assert_eq!(
            shortcuts.focus_last_paragraph,
            default_focus_last_paragraph_shortcut()
        );
        assert!(!shortcuts.has_conflicts());
        shortcuts.focus_last_paragraph = shortcuts.focus_first_paragraph.clone();
        assert!(shortcuts.has_conflicts());
        shortcuts.focus_last_paragraph =
            egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::F8).into();
        let restored: ShortcutPreferences =
            serde_json::from_str(&serde_json::to_string(&shortcuts).unwrap()).unwrap();
        assert_eq!(
            restored.focus_last_paragraph,
            shortcuts.focus_last_paragraph
        );
        assert!(!restored.has_conflicts());
    }
    use rebook_layout::{ReaderDefaultFont, ReaderFontChoice};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn typography_round_trips_and_normalizes() {
        let path = test_path();
        let typography = ReaderTypography {
            default_font: ReaderDefaultFont::Serif,
            default_cjk_font: "  Microsoft YaHei  ".into(),
            serif_font: "Literata".into(),
            sans_serif_font: "Noto Sans".into(),
            other_font: "Decorative Reader".into(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "  Georgia  ".into(),
            }),
            latin_cjk_font: Some("  Noto Serif SC  ".into()),
            monospace_font: "Fira Code".into(),
            font_size: 27.0,
            minimum_font_size: 9.0,
            font_weight: 550,
        };

        let preferences = ReaderPreferences {
            interface_typography: InterfaceTypography {
                font_family: "  Microsoft YaHei UI  ".into(),
                font_size: 15.0,
            },
            typography,
            typesetting: ReaderTypesetting {
                heading_scale: 1.8,
                paragraph_gap_em: 0.9,
                ..ReaderTypesetting::unified()
            },
            language: AppLanguage::English,
            spread: SpreadMode::Single,
            reading_mode: ReadingMode::Focus,
            focus_style: FocusStyle::SurroundingDim,
            open_books_in_new_window: true,
            hide_cursor_in_focus_mode: true,
            theme: AppTheme::Dark,
            reader_theme: None,
            selection_granularity: SelectionGranularity::Sentence,
            shortcuts: ShortcutPreferences {
                toggle_left_sidebar: egui::KeyboardShortcut::new(
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                    egui::Key::L,
                )
                .into(),
                ..ShortcutPreferences::default()
            },
        };
        save_to(&path, &preferences).unwrap();
        let loaded = load_from(path.clone()).unwrap();

        assert_eq!(loaded.typography.default_font, ReaderDefaultFont::Serif);
        assert_eq!(
            loaded.interface_typography.font_family,
            "Microsoft YaHei UI"
        );
        assert!((loaded.interface_typography.font_size - 15.0).abs() < f32::EPSILON);
        assert_eq!(loaded.typography.default_cjk_font, "Microsoft YaHei");
        assert_eq!(loaded.typography.other_font, "Decorative Reader");
        assert_eq!(
            loaded.typography.cjk_default_font,
            Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "Georgia".into(),
            })
        );
        assert_eq!(
            loaded.typography.latin_cjk_font.as_deref(),
            Some("Noto Serif SC")
        );
        assert!((loaded.typography.font_size - 27.0).abs() < f32::EPSILON);
        assert!((loaded.typography.minimum_font_size - 9.0).abs() < f32::EPSILON);
        assert_eq!(loaded.typography.font_weight, 550);
        assert_eq!(loaded.typesetting.mode, TypesettingMode::Unified);
        assert!((loaded.typesetting.heading_scale - 1.8).abs() < f32::EPSILON);
        assert!((loaded.typesetting.paragraph_gap_em - 0.9).abs() < f32::EPSILON);
        assert_eq!(loaded.language, AppLanguage::English);
        assert_eq!(loaded.spread, SpreadMode::Single);
        assert_eq!(loaded.reading_mode, ReadingMode::Focus);
        assert!(loaded.open_books_in_new_window);
        assert!(loaded.hide_cursor_in_focus_mode);
        assert_eq!(loaded.focus_style, FocusStyle::SurroundingDim);
        assert_eq!(loaded.theme, AppTheme::Dark);
        assert_eq!(loaded.selection_granularity, SelectionGranularity::Sentence);
        assert_eq!(
            loaded.shortcuts.toggle_left_sidebar,
            ShortcutBindings::single(egui::KeyboardShortcut::new(
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                egui::Key::L
            ))
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn preferences_without_a_language_follow_the_system() {
        let json = r#"{"version":1}"#;
        let stored: StoredReaderPreferences = serde_json::from_str(json).unwrap();
        assert_eq!(stored.language, AppLanguage::System);
        assert_eq!(stored.interface_typography, InterfaceTypography::default());
        assert_eq!(stored.typesetting.mode, TypesettingMode::Unified);
        assert!(matches!(stored.spread, StoredSpreadMode::Double));
        assert!(matches!(stored.reading_mode, StoredReadingMode::Focus));
        assert!(!stored.open_books_in_new_window);
        assert!(!stored.hide_cursor_in_focus_mode);
        assert_eq!(stored.focus_style, FocusStyle::SurroundingDim);
        assert!(matches!(stored.theme, StoredAppTheme::System));
        assert!(matches!(
            stored.selection_granularity,
            StoredSelectionGranularity::Free
        ));
        assert_eq!(stored.shortcuts, ShortcutPreferences::default());
    }

    #[test]
    fn explicit_focus_styles_survive_the_default_change() {
        for (name, expected) in [
            ("background-highlight", FocusStyle::BackgroundHighlight),
            ("surrounding-dim", FocusStyle::SurroundingDim),
        ] {
            let json = format!(r#"{{"version":1,"focus_style":"{name}"}}"#);
            let stored: StoredReaderPreferences = serde_json::from_str(&json).unwrap();
            assert_eq!(stored.focus_style, expected);
        }
    }

    #[test]
    fn legacy_shortcuts_gain_new_action_defaults() {
        let json = r#"{"version":1,"shortcuts":{}}"#;
        let stored: StoredReaderPreferences = serde_json::from_str(json).unwrap();
        assert_eq!(stored.shortcuts.open_feedback, default_open_feedback_shortcut());
        assert_eq!(stored.shortcuts.search, default_search_shortcut());
        assert_eq!(stored.shortcuts.copy, default_copy_shortcut());
        assert_eq!(stored.shortcuts.open_settings, default_open_settings_shortcut());
        assert_eq!(stored.shortcuts.import_books, default_import_books_shortcut());
        assert_eq!(
            stored.shortcuts.previous_section,
            default_previous_section_shortcut()
        );
        assert_eq!(stored.shortcuts.next_section, default_next_section_shortcut());
        assert_eq!(
            stored.shortcuts.previous_page_or_paragraph,
            default_previous_page_or_paragraph_shortcut()
        );
        assert_eq!(
            stored.shortcuts.next_page_or_paragraph,
            default_next_page_or_paragraph_shortcut()
        );
        assert_eq!(
            stored.shortcuts.focus_extend_selection_previous,
            default_focus_extend_selection_previous_shortcut()
        );
        assert_eq!(
            stored.shortcuts.focus_extend_selection_next,
            default_focus_extend_selection_next_shortcut()
        );
    }

    #[test]
    fn legacy_typesetting_defaults_migrate_to_the_compact_profile() {
        let mut typesetting = ReaderTypesetting {
            line_break_strategy: LineBreakStrategy::Greedy,
            body_line_height: LEGACY_BODY_LINE_HEIGHT,
            paragraph_gap_em: LEGACY_PARAGRAPH_GAP_EM,
            ..ReaderTypesetting::unified()
        };

        migrate_legacy_typesetting_defaults(&mut typesetting);

        assert!((typesetting.body_line_height - 1.5).abs() < f32::EPSILON);
        assert!((typesetting.paragraph_gap_em - 0.5).abs() < f32::EPSILON);
        assert_eq!(
            typesetting.line_break_strategy,
            LineBreakStrategy::Optimized
        );
    }

    #[test]
    fn system_locale_is_resolved_to_a_supported_interface_language() {
        assert_eq!(
            language_from_system_locale("zh-CN"),
            AppLanguage::SimplifiedChinese
        );
        assert_eq!(
            language_from_system_locale("zh-TW"),
            AppLanguage::TraditionalChinese
        );
        assert_eq!(language_from_system_locale("en-US"), AppLanguage::English);
        assert_eq!(AppLanguage::default(), AppLanguage::System);
    }

    #[test]
    fn shortcut_defaults_match_the_reader_contract_and_detect_conflicts() {
        let mut shortcuts = ShortcutPreferences::default();
        assert_eq!(shortcuts.fullscreen, default_fullscreen_shortcut());
        assert_eq!(
            shortcuts.toggle_left_sidebar,
            default_toggle_left_sidebar_shortcut()
        );
        assert_eq!(
            shortcuts.toggle_right_sidebar,
            default_toggle_right_sidebar_shortcut()
        );
        assert_eq!(
            shortcuts.toggle_translation,
            default_toggle_translation_shortcut()
        );
        assert_eq!(shortcuts.search, default_search_shortcut());
        assert_eq!(shortcuts.copy, default_copy_shortcut());
        assert_eq!(shortcuts.return_to_shelf, default_return_to_shelf_shortcut());
        assert_eq!(shortcuts.open_settings, default_open_settings_shortcut());
        assert_eq!(shortcuts.import_books, default_import_books_shortcut());
        assert!(shortcuts.previous_section.contains(&egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::ArrowLeft
        )));
        assert!(shortcuts.previous_section.contains(&egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::A
        )));
        assert!(shortcuts.next_section.contains(&egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::ArrowRight
        )));
        assert!(shortcuts.next_section.contains(&egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::D
        )));
        assert!(shortcuts
            .previous_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::ArrowUp
            )));
        assert!(shortcuts
            .previous_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::W
            )));
        assert!(shortcuts
            .next_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::ArrowDown
            )));
        assert!(shortcuts
            .next_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::S
            )));
        assert!(!shortcuts.has_conflicts());

        shortcuts.focus_note = shortcuts.focus_highlight.clone();
        assert!(shortcuts.has_conflicts());

        let oversized = egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL | egui::Modifiers::SHIFT | egui::Modifiers::ALT,
            egui::Key::N,
        );
        shortcuts.focus_note = oversized.into();
        assert_eq!(shortcut_chord_key_count(oversized.modifiers), 4);
        assert!(shortcuts.has_oversized_chords());
    }

    #[test]
    fn legacy_glass_theme_migrates_to_light() {
        let json = r#"{"version":1,"theme":"glass"}"#;
        let stored: StoredReaderPreferences = serde_json::from_str(json).unwrap();

        assert_eq!(AppTheme::from(stored.theme), AppTheme::Light);
    }

    #[test]
    fn app_theme_cycles_through_system_light_and_dark() {
        assert_eq!(AppTheme::System.next(), AppTheme::Light);
        assert_eq!(AppTheme::Light.next(), AppTheme::Dark);
        assert_eq!(AppTheme::Dark.next(), AppTheme::System);
    }

    #[test]
    fn scroll_mode_round_trips_through_stored_preferences() {
        let stored = StoredSpreadMode::from(SpreadMode::Scroll);
        let json = serde_json::to_string(&stored).unwrap();

        assert_eq!(json, "\"scroll\"");
        assert_eq!(SpreadMode::from(stored), SpreadMode::Scroll);
    }

    #[test]
    fn selection_granularity_round_trips_through_stored_preferences() {
        for granularity in [
            SelectionGranularity::Free,
            SelectionGranularity::Word,
            SelectionGranularity::Sentence,
            SelectionGranularity::Paragraph,
        ] {
            let stored = StoredSelectionGranularity::from(granularity);
            let json = serde_json::to_string(&stored).unwrap();
            let decoded: StoredSelectionGranularity = serde_json::from_str(&json).unwrap();

            assert_eq!(SelectionGranularity::from(decoded), granularity);
        }
    }

    #[test]
    fn interface_typography_normalizes_missing_and_out_of_range_values() {
        let mut typography = InterfaceTypography {
            font_family: "   ".into(),
            font_size: f32::NAN,
        };
        typography.normalize();
        assert_eq!(typography, InterfaceTypography::default());

        typography.font_size = 100.0;
        typography.normalize();
        assert!((typography.font_size - 24.0).abs() < f32::EPSILON);
    }

    fn test_path() -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rebook-reader-settings-{}-{timestamp}.json",
            std::process::id()
        ))
    }
}
