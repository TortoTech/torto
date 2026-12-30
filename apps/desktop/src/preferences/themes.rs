//! Global reading appearance. Keep named profiles and the working copy together:
//! saving general preferences can never overwrite a newer reader edit.
use super::*;
use rebook_layout::{ReaderTypesetting, ReaderTypography, SpreadMode};
use std::sync::{Arc, OnceLock, mpsc};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Values {
    pub typography: ReaderTypography,
    pub typesetting: ReaderTypesetting,
    pub mode: ReadingMode,
    #[serde(with = "spread")]
    spread: SpreadMode,
    // Scroll replaces the spread in the reader, but it shouldn't reset the count.
    #[serde(default)]
    single_before_scroll: bool,
    pub focus: FocusStyle,
    pub ai: bool,
    pub brightness: u8,
    pub paper: ReaderTheme,
}
mod spread {
    use super::*;
    pub fn serialize<S: serde::Serializer>(v: &SpreadMode, s: S) -> Result<S::Ok, S::Error> {
        StoredSpreadMode::from(*v).serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SpreadMode, D::Error> {
        Ok(StoredSpreadMode::deserialize(d)?.into())
    }
}
impl Values {
    fn from_prefs(p: &ReaderPreferences, ai: bool) -> Self {
        Self {
            typography: p.typography.clone(),
            typesetting: p.typesetting.clone(),
            mode: p.reading_mode,
            spread: p.spread,
            single_before_scroll: false,
            focus: p.focus_style,
            ai,
            brightness: 100,
            paper: p.reader_theme.unwrap_or(ReaderTheme::Light),
        }
    }
    pub fn paginated_spread(&self) -> SpreadMode {
        match self.spread {
            SpreadMode::Scroll if self.single_before_scroll => SpreadMode::Single,
            SpreadMode::Scroll => SpreadMode::Double,
            spread => spread,
        }
    }
    pub fn scrolling(&self) -> bool {
        self.spread == SpreadMode::Scroll
    }
    pub fn set_spread(&mut self, spread: SpreadMode) {
        self.single_before_scroll =
            spread == SpreadMode::Scroll && self.paginated_spread() == SpreadMode::Single;
        self.spread = spread;
    }
    pub fn apply(&self, p: &mut ReaderPreferences) {
        p.typography.clone_from(&self.typography);
        p.typesetting.clone_from(&self.typesetting);
        p.reading_mode = self.mode;
        p.spread = self.spread;
        p.focus_style = self.focus;
        p.reader_theme = Some(self.paper);
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Theme {
    pub id: u64,
    pub name: String,
    pub values: Values,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Themes {
    version: u8,
    next: u64,
    pub selected: u64,
    #[serde(default)]
    pub hide_standard: bool,
    pub list: Vec<Theme>,
    pub draft: Values,
}
impl Default for Themes {
    fn default() -> Self {
        Self::migrate(&ReaderPreferences::default(), false)
    }
}
impl Themes {
    pub fn migrate(old: &ReaderPreferences, ai: bool) -> Self {
        let mut base = ReaderPreferences::default();
        normalize_reading_typography(&mut base.typography);
        let standard = Values::from_prefs(&base, ai);
        let mut draft = Values::from_prefs(old, ai);
        if draft.mode == ReadingMode::Focus && draft.spread == SpreadMode::Single {
            draft.set_spread(SpreadMode::Double);
        }
        normalize_reading_typography(&mut draft.typography);
        let mut result = Self {
            version: 1,
            next: 1,
            selected: 0,
            hide_standard: false,
            list: vec![Theme {
                id: 0,
                name: String::new(),
                values: standard,
            }],
            draft,
        };
        if result.dirty() {
            result.add(
                old.language
                    .text("原有设置", "Previous settings")
                    .to_owned(),
            );
        }
        result
    }
    pub fn selected_theme(&self) -> Option<&Theme> {
        self.list.iter().find(|p| p.id == self.selected)
    }
    pub fn dirty(&self) -> bool {
        self.selected_theme().is_some_and(|p| p.values != self.draft)
    }
    pub fn select(&mut self, id: u64) {
        if let Some(p) = self.list.iter().find(|p| p.id == id) {
            self.selected = id;
            self.draft = p.values.clone()
        }
    }
    pub fn name_ok(&self, name: &str, except: Option<u64>) -> bool {
        let n = name.trim().to_lowercase();
        !n.is_empty()
            && !["标准", "自定义", "standard", "custom"].contains(&n.as_str())
            && !self
                .list
                .iter()
                .any(|p| Some(p.id) != except && p.name.to_lowercase() == n)
    }
    pub fn add(&mut self, name: String) {
        self.selected = self.next;
        self.next += 1;
        self.list.push(Theme {
            id: self.selected,
            name,
            values: self.draft.clone(),
        });
    }
    pub fn update(&mut self) {
        if let Some(p) = self
            .list
            .iter_mut()
            .find(|p| p.id != 0 && p.id == self.selected)
        {
            p.values = self.draft.clone()
        }
    }
    pub fn remove(&mut self, id: u64) {
        if id == 0 {
            return;
        }
        self.list.retain(|p| p.id != id);
        if self.selected == id {
            self.select(0)
        }
    }
    pub fn load(p: &ReaderPreferences, ai: bool) -> Self {
        let saved = path()
            .and_then(fs::read)
            .and_then(|raw| serde_json::from_slice::<Self>(&raw).map_err(io::Error::other));
        let mut themes = match saved {
            Ok(t)
                if t.version == 1
                    && t.list.first().is_some_and(|v| v.id == 0)
                    && t.list.iter().any(|v| v.id == t.selected)
                    && t.list.iter().all(|v| v.id < t.next) =>
            {
                t
            }
            _ => Self::migrate(p, ai),
        };
        themes.upgrade_standard_spread();
        for value in themes
            .list
            .iter_mut()
            .map(|t| &mut t.values)
            .chain(std::iter::once(&mut themes.draft))
        {
            normalize_reading_typography(&mut value.typography);
            value.typesetting.normalize();
            value.brightness = value.brightness.clamp(30, 100)
        }
        themes
    }

    fn upgrade_standard_spread(&mut self) {
        // The old built-in theme carried an implicit single column in Focus.
        // Keep explicit Classic choices and named themes, including their drafts.
        let standard = &mut self.list[0].values;
        if standard.spread == SpreadMode::Single {
            standard.set_spread(SpreadMode::Double);
            if self.selected == 0
                && self.draft.mode == ReadingMode::Focus
                && self.draft.spread == SpreadMode::Single
            {
                self.draft.set_spread(SpreadMode::Double);
            }
        }
    }
}
fn path() -> io::Result<PathBuf> {
    Ok(super::settings_path()?.with_file_name("reading-themes-v1.json"))
}
static LIVE: OnceLock<arc_swap::ArcSwap<Themes>> = OnceLock::new();
pub fn publish(themes: Arc<Themes>) {
    LIVE.get_or_init(|| arc_swap::ArcSwap::from(themes.clone()))
        .store(themes)
}
pub fn live() -> Option<Arc<Themes>> {
    LIVE.get().map(|s| s.load_full())
}
pub type SaveError = (Arc<Themes>, String);
pub struct Writer {
    tx: Option<mpsc::Sender<Arc<Themes>>>,
    pub errors: mpsc::Receiver<SaveError>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Writer {
    pub fn new(ctx: egui::Context) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Arc<Themes>>();
        let (err, errors) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("reading-themes".into())
            .spawn(move || {
                while let Ok(mut value) = rx.recv() {
                    for latest in rx.try_iter() {
                        value = latest
                    }
                    if let Err(e) = path().and_then(|p| {
                        rebook_app_core::persistence::write_json_atomic(&p, value.as_ref())
                    }) {
                        let _ = err.send((value, e.to_string()));
                        ctx.request_repaint()
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            errors,
            worker: Some(worker),
        })
    }
    pub fn save(&self, v: Arc<Themes>) -> Result<(), String> {
        self.tx.as_ref().unwrap().send(v).map_err(|e| e.to_string())
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standard_visibility_survives_reopening_and_defaults_to_visible_for_old_profiles() {
        let mut saved = serde_json::to_value(Themes::default()).unwrap();
        saved.as_object_mut().unwrap().remove("hide_standard");
        let mut themes: Themes = serde_json::from_value(saved).unwrap();
        assert!(!themes.hide_standard);
        themes.hide_standard = true;
        themes.add("Night".into());
        themes.select(0);
        let reopened: Themes =
            serde_json::from_slice(&serde_json::to_vec(&themes).unwrap()).unwrap();
        assert!(reopened.hide_standard && !reopened.dirty());
    }

    #[test]
    fn pagination_defaults_to_two_and_remembers_one_across_modes_and_themes() {
        let mut themes = Themes::default();
        assert_eq!(themes.draft.paginated_spread(), SpreadMode::Double);
        themes.draft.mode = ReadingMode::Classic;
        themes.draft.set_spread(SpreadMode::Single);
        themes.draft.set_spread(SpreadMode::Scroll);
        themes.draft.mode = ReadingMode::Focus;
        themes.draft.set_spread(SpreadMode::Scroll);
        themes.add("Narrow".into());
        let id = themes.selected;
        let mut themes: Themes =
            serde_json::from_slice(&serde_json::to_vec(&themes).unwrap()).unwrap();
        themes.select(0);
        assert_eq!(themes.draft.paginated_spread(), SpreadMode::Double);
        themes.select(id);
        assert_eq!(themes.draft.paginated_spread(), SpreadMode::Single);
        themes.draft.set_spread(SpreadMode::Double);
        themes.draft.set_spread(SpreadMode::Scroll);
        assert_eq!(themes.draft.paginated_spread(), SpreadMode::Double);
    }

    #[test]
    fn standard_default_upgrade_preserves_explicit_single_column_choices() {
        let mut legacy = Themes::default();
        legacy.list[0].values.set_spread(SpreadMode::Single);
        legacy.select(0);
        let mut classic = legacy.clone();
        classic.draft.mode = ReadingMode::Classic;
        classic.upgrade_standard_spread();
        assert_eq!(classic.draft.paginated_spread(), SpreadMode::Single);
        legacy.upgrade_standard_spread();
        assert_eq!(legacy.draft.paginated_spread(), SpreadMode::Double);
        assert!(!legacy.dirty());
        legacy.draft.set_spread(SpreadMode::Single);
        legacy.upgrade_standard_spread();
        assert_eq!(legacy.draft.paginated_spread(), SpreadMode::Single);
    }

    #[test]
    fn switching_themes_preserves_the_system_cursor_setting() {
        let mut prefs = ReaderPreferences::default();
        let mut themes = Themes::migrate(&prefs, false);
        themes.add("Evening".into());
        prefs.hide_cursor_in_focus_mode = true;
        themes.select(0);
        themes.draft.apply(&mut prefs);
        assert!(prefs.hide_cursor_in_focus_mode);
        assert!(!themes.dirty());
    }

    #[test]
    fn migrate_and_reopen_preserves_selected_profile_and_unsaved_edits() {
        let mut old = ReaderPreferences::default();
        old.reading_mode = ReadingMode::Classic;
        old.spread = SpreadMode::Double;
        old.reader_theme = Some(ReaderTheme::Dark);
        let mut t = Themes::migrate(&old, true);
        assert_eq!(t.list.len(), 2);
        assert!(!t.dirty());
        assert!(t.draft.ai);
        t.draft.brightness = 65;
        let mut t: Themes = serde_json::from_slice(&serde_json::to_vec(&t).unwrap()).unwrap();
        assert!(t.dirty());
        assert_eq!(t.selected, 1);
        assert_eq!(t.draft.brightness, 65);
        t.add("Night".into());
        assert!(!t.name_ok(" night ", None));
        assert!(!t.name_ok("自定义", None));
        t.remove(1);
        assert_eq!(t.selected, 2);
        t.remove(2);
        assert_eq!(t.selected, 0);
        assert_eq!(t.draft.paper, ReaderTheme::Light);
        t.draft.ai = false;
        t.update();
        assert!(t.dirty());
        t.select(0);
        assert!(t.draft.ai);
    }
}
