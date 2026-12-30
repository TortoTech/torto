use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use egui::{FontData, FontDefinitions, FontFamily};
use skrifa::MetadataProvider as _;

use crate::preferences::{AppLanguage, InterfaceTypography, SYSTEM_INTERFACE_FONT};

fn state_id() -> egui::Id {
    egui::Id::unique("interface-font-fallbacks")
}

struct Face {
    source: fontdb::Source,
    index: u32,
}

impl Face {
    fn query(database: &fontdb::Database, family: &str, weight: fontdb::Weight) -> Option<Self> {
        let id = database.query(&fontdb::Query {
            families: &[fontdb::Family::Name(family)],
            weight,
            ..Default::default()
        })?;
        // fontdb may substitute Regular for Medium. Only advertise an actual 500 face.
        if weight == fontdb::Weight::MEDIUM && database.face(id)?.weight != weight {
            return None;
        }
        let (source, index) = database.face_source(id)?;
        // Keep fallback file locations, not all of the discovery database's
        // font mappings. Font bytes are read only when a face is needed.
        let source = match source {
            fontdb::Source::SharedFile(path, _) => fontdb::Source::File(path),
            source => source,
        };
        Some(Self { source, index })
    }

    fn data(&self, files: &mut HashMap<std::path::PathBuf, Arc<rebook_layout::ReaderFontBlob>>) -> Option<FontData> {
        let bytes = match &self.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                if let Some(bytes) = files.get(path) {
                    bytes.clone()
                } else {
                    let bytes = Arc::new(rebook_layout::shared_system_font(
                        path, rebook_layout::FontUsage::Ui,
                    )?);
                    files.insert(path.clone(), bytes.clone());
                    bytes
                }
            }
            fontdb::Source::Binary(bytes) => Arc::new(rebook_layout::managed_font_blob(
                Arc::new(bytes.as_ref().as_ref().to_vec()), None, rebook_layout::FontUsage::Ui,
            )),
        };
        skrifa::FontRef::from_index(bytes.as_ref().as_ref(), self.index).ok()?;
        Some(FontData::from_blob(bytes, self.index))
    }
}

mod system;
use system::SystemFonts;

struct InterfaceFonts {
    needs_apply: bool,
    definitions: FontDefinitions,
    families: Arc<[String]>,
}

struct FontState {
    configuration: (String, String, AppLanguage),
    ready: Mutex<Option<InterfaceFonts>>,
    provider: Arc<SystemFonts>,
    #[cfg(test)]
    completed: std::sync::Condvar,
}

#[derive(Clone, Copy)]
pub(crate) enum InterfaceWeight {
    Medium,
    Bold,
}

impl InterfaceWeight {
    const ALL: [Self; 2] = [Self::Medium, Self::Bold];

    fn name(self) -> &'static str {
        match self {
            Self::Medium => "system-ui-medium",
            Self::Bold => egui_commonmark_backend::STRONG_FONT_FAMILY,
        }
    }

    fn family(self) -> FontFamily {
        FontFamily::Name(self.name().into())
    }

    fn weight(self) -> fontdb::Weight {
        match self {
            Self::Medium => fontdb::Weight::MEDIUM,
            Self::Bold => fontdb::Weight::BOLD,
        }
    }

    pub(crate) fn font(self, ctx: &egui::Context, size: f32) -> egui::FontId {
        let family = self.family();
        if ctx.fonts(|fonts| fonts.definitions().families.contains_key(&family)) {
            egui::FontId::new(size, family)
        } else {
            egui::FontId::proportional(size)
        }
    }

    // Called on the discovery worker for both the primary and each fallback face.
    // A Latin Medium face says nothing about the weight of its CJK fallback.
    fn apply(self, data: &mut FontData) {
        let Ok(font) = skrifa::FontRef::from_index(data.bytes(), data.index) else {
            return;
        };
        let target = f32::from(self.weight().0);
        if let Some(axis) = font.axes().get_by_tag(skrifa::Tag::new(b"wght"))
            && (axis.min_value()..=axis.max_value()).contains(&target)
        {
            data.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", target)]);
        } else {
            data.tweak.embolden_em =
                rebook_renderer::synthetic_embolden_em(font.attributes().weight.value(), target);
        }
    }
}

impl InterfaceFonts {
    fn new(
        typography: &InterfaceTypography,
        monospace_family: &str,
        language: AppLanguage,
    ) -> Self {
        let mut database = fontdb::Database::new();
        database.load_system_fonts();
        let mut mono_families = vec![
            monospace_family.to_owned(),
            rebook_layout::default_monospace_font().to_owned(),
            "Consolas".into(),
            "Menlo".into(),
            "Courier New".into(),
            "DejaVu Sans Mono".into(),
            "Liberation Mono".into(),
        ];
        mono_families.extend(
            database
                .faces()
                .filter(|face| face.monospaced)
                .filter_map(|face| face.families.first().map(|(name, _)| name.clone())),
        );
        // Configured system faces only. No built-in Latin, mono or emoji fonts.
        let mut definitions = FontDefinitions::empty();
        let mut files = HashMap::new();
        let mut unique = HashSet::new();
        let mono = mono_families
            .into_iter()
            .filter(|family| unique.insert(family.clone()))
            .find_map(|family| {
                let data =
                    Face::query(&database, &family, fontdb::Weight::NORMAL)?.data(&mut files)?;
                let name = format!("system-ui-monospace-{family}");
                definitions.font_data.insert(name.clone(), Arc::new(data));
                Some(name)
            });
        let mut families = Vec::new();
        if typography.font_family != SYSTEM_INTERFACE_FONT {
            families.push(typography.font_family.clone());
        }
        families.extend(
            super::system_ui_font_candidates(language)
                .iter()
                .map(ToString::to_string),
        );
        let selected = families.into_iter().find_map(|family| {
            let data = Face::query(&database, &family, fontdb::Weight::NORMAL)?.data(&mut files)?;
            Some((family, data))
        });
        let mut regular = Vec::new();
        for style in InterfaceWeight::ALL {
            let mut names = Vec::new();
            if let Some((family, regular_data)) = &selected {
                let mut face = Face::query(&database, family, style.weight())
                    .and_then(|face| face.data(&mut files))
                    .unwrap_or_else(|| regular_data.clone());
                style.apply(&mut face);
                let name = format!("system-ui-{}-{family}", style.weight().0);
                definitions.font_data.insert(name.clone(), Arc::new(face));
                names.push(name);
            }
            definitions.families.insert(style.family(), names);
        }
        if let Some((family, data)) = selected {
            let name = format!("system-ui-regular-{family}");
            definitions.font_data.insert(name.clone(), Arc::new(data));
            regular.push(name);
        }
        let mut monospace = mono.into_iter().collect::<Vec<_>>();
        monospace.extend(regular.clone());
        definitions
            .families
            .insert(FontFamily::Proportional, regular);
        definitions
            .families
            .insert(FontFamily::Monospace, monospace);
        // The settings picker can use this same background discovery pass.
        // Keep only names once the font database is dropped.
        let families = database
            .faces()
            .flat_map(|face| face.families.iter().map(|(name, _)| name.as_str()))
            .filter(|name| !name.trim().is_empty() && *name != SYSTEM_INTERFACE_FONT)
            .collect::<BTreeSet<_>>();
        let families = std::iter::once(SYSTEM_INTERFACE_FONT)
            .chain(families)
            .map(str::to_owned)
            .collect();
        Self {
            families,
            needs_apply: true,
            definitions,
        }
    }
}

fn state(ctx: &egui::Context) -> Option<Arc<FontState>> {
    ctx.data(|data| data.get_temp::<Arc<FontState>>(state_id()))
}

pub(crate) fn available_interface_font_families(ctx: &egui::Context) -> Arc<[String]> {
    if let Some(state) = state(ctx)
        && let Ok(ready) = state.ready.try_lock()
        && let Some(fonts) = ready.as_ref()
    {
        return fonts.families.clone();
    }
    // The worker requests a repaint after publishing the list.
    Arc::from([SYSTEM_INTERFACE_FONT.to_owned()])
}

pub(super) fn configure(
    ctx: &egui::Context,
    typography: &InterfaceTypography,
    monospace_family: &str,
    language: AppLanguage,
) {
    let configuration = (
        typography.font_family.clone(),
        monospace_family.into(),
        language.resolved(),
    );
    let current = state(ctx);
    if current
        .as_ref()
        .is_some_and(|current| current.configuration == configuration)
    {
        return;
    }
    let initial = current.is_none();
    if initial {
        // Until system faces arrive, egui 0.37 draws its missing-glyph marker.
        // Binding the Markdown family also makes first-frame headings safe.
        let mut bootstrap = FontDefinitions::empty();
        for style in InterfaceWeight::ALL {
            bootstrap.families.insert(style.family(), vec![]);
        }
        ctx.set_fonts(bootstrap);
    }
    // Fallback lookups depend on the locale, not the reader's code font.
    // Keep resolved glyphs available while a theme's new faces load and
    // when egui rebuilds its font atlas with the new definitions.
    let provider = if let Some(previous) =
        current.filter(|previous| previous.configuration.2 == configuration.2)
    {
        previous.provider.clone()
    } else {
        let provider = SystemFonts::new(language);
        ctx.set_font_providers(vec![provider.clone()]);
        provider
    };
    let state = Arc::new(FontState {
        configuration,
        ready: Mutex::new(None),
        provider,
        #[cfg(test)]
        completed: std::sync::Condvar::new(),
    });
    ctx.data_mut(|data| data.insert_temp(state_id(), state.clone()));
    let wake = ctx.clone();
    let typography = typography.clone();
    let monospace_family = monospace_family.to_owned();
    let started = std::time::Instant::now();
    std::thread::spawn(move || {
        let fonts = InterfaceFonts::new(&typography, &monospace_family, language);
        *state
            .ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fonts);
        #[cfg(test)]
        state.completed.notify_all();
        wake.request_repaint();
        if initial {
            crate::diagnostics::log(
                "startup.ui_fonts",
                &[crate::diagnostics::Field::U64("elapsed_ms", started.elapsed().as_millis() as u64)],
            );
        }
    });
}

pub(crate) fn resolve(ctx: &egui::Context, _shapes: &[egui::epaint::ClippedShape]) -> bool {
    let Some(state) = state(ctx) else {
        return false;
    };
    let mut changed = state.provider.advance(ctx);
    let mut ready = state
        .ready
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(fonts) = ready.as_mut()
        && fonts.needs_apply
    {
        fonts.needs_apply = false;
        ctx.set_fonts(fonts.definitions.clone());
        ctx.request_repaint();
        changed = true;
    }
    changed
}

pub(crate) fn resources_changed(ctx: &egui::Context) {
    if let Some(state) = state(ctx) {
        state.provider.resources_changed();
        ctx.request_repaint();
    }
}

#[cfg(test)]
pub(super) fn wait_for_monospace(ctx: &egui::Context) {
    let slot = state(ctx).unwrap();
    let (mut ready, _) = slot
        .completed
        .wait_timeout_while(
            slot.ready.lock().unwrap(),
            std::time::Duration::from_secs(10),
            |ready| ready.is_none(),
        )
        .unwrap();
    let fonts = ready.as_mut().expect("interface font discovery completed");
    fonts.needs_apply = false;
    ctx.set_fonts(fonts.definitions.clone());
}

#[cfg(test)]
mod monospace_tests {
    use super::*;

    fn selected(ctx: &egui::Context) -> String {
        ctx.data(|data| data.get_temp::<Arc<FontState>>(state_id()))
            .unwrap()
            .ready
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .definitions
            .families[&FontFamily::Monospace][0]
            .clone()
    }

    fn expected_system_monospace_fallback(database: &fontdb::Database) -> String {
        let mut candidates = vec![
            rebook_layout::default_monospace_font().to_owned(),
            "Consolas".into(),
            "Menlo".into(),
            "Courier New".into(),
            "DejaVu Sans Mono".into(),
            "Liberation Mono".into(),
        ];
        candidates.extend(
            database
                .faces()
                .filter(|face| face.monospaced)
                .filter_map(|face| face.families.first().map(|(name, _)| name.clone())),
        );
        let mut files = HashMap::new();
        let mut unique = HashSet::new();
        candidates
            .into_iter()
            .filter(|family| unique.insert(family.clone()))
            .find(|family| {
                Face::query(database, family, fontdb::Weight::NORMAL)
                    .and_then(|face| face.data(&mut files))
                    .is_some()
            })
            .expect("a system monospace family")
    }

    #[test]
    fn interface_uses_reader_monospace_and_reloads_after_selection_changes() {
        let ctx = egui::Context::default();
        let typography = InterfaceTypography::default();
        let mut database = fontdb::Database::new();
        database.load_system_fonts();
        let first = expected_system_monospace_fallback(&database);
        assert_eq!(
            &*available_interface_font_families(&ctx),
            &[SYSTEM_INTERFACE_FONT]
        );
        configure(&ctx, &typography, &first, AppLanguage::English);
        wait_for_monospace(&ctx);
        let names = available_interface_font_families(&ctx);
        assert_eq!(names[0], SYSTEM_INTERFACE_FONT);
        assert!(names[1..].windows(2).all(|pair| pair[0] < pair[1]));
        assert!(names.contains(&first));
        assert_eq!(selected(&ctx), format!("system-ui-monospace-{first}"));

        let other = database
            .faces()
            .filter(|face| face.monospaced)
            .flat_map(|face| &face.families)
            .map(|(name, _)| name)
            .find(|name| name.as_str() != first.as_str())
            .expect("another system monospace family");
        configure(&ctx, &typography, other, AppLanguage::English);
        wait_for_monospace(&ctx);
        assert_eq!(selected(&ctx), format!("system-ui-monospace-{other}"));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label(egui::RichText::new("let value = 123;").monospace());
        });
        ctx.fonts_mut(|fonts| {
            assert!(!fonts.definitions().font_data.contains_key("Hack"));
            assert!(fonts.has_glyphs(&egui::FontId::monospace(14.0), "let value = 123;"));
            assert!(
                !fonts
                    .definitions()
                    .font_data
                    .contains_key(&format!("system-ui-monospace-{first}"))
            );
        });
        output.textures_delta.clear();
    }

    #[test]
    fn unavailable_reader_monospace_uses_system_fallback() {
        let ctx = egui::Context::default();
        let mut database = fontdb::Database::new();
        database.load_system_fonts();
        let expected = expected_system_monospace_fallback(&database);
        configure(
            &ctx,
            &InterfaceTypography::default(),
            "Missing Torto Test Mono",
            AppLanguage::English,
        );
        wait_for_monospace(&ctx);
        assert_eq!(
            selected(&ctx),
            format!("system-ui-monospace-{expected}")
        );
    }
}

#[cfg(test)]
mod system_tests {
    use super::*;

    #[test]
    fn missing_weights_expand_cached_glyphs_without_changing_layout() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        let regular = defs.font_data["Hack"].clone();
        for style in InterfaceWeight::ALL {
            let mut face = (*regular).clone();
            style.apply(&mut face);
            assert!(Arc::ptr_eq(&regular.font, &face.font));
            let name = format!("test-{}", style.weight().0);
            defs.font_data.insert(name.clone(), Arc::new(face));
            defs.families.insert(style.family(), vec![name]);
        }
        ctx.set_fonts(defs);
        ctx.run_ui(Default::default(), |ui| {
            let [normal, medium, bold] = [
                egui::FontId::monospace(24.),
                InterfaceWeight::Medium.font(ui.ctx(), 24.),
                InterfaceWeight::Bold.font(ui.ctx(), 24.),
            ]
            .map(|font| ui.painter().layout_no_wrap("H".into(), font, egui::Color32::BLACK));
            assert_eq!(normal.size(), medium.size());
            assert_eq!(normal.size(), bold.size());
            let atlas = ui.ctx().fonts(|fonts| fonts.image());
            let coverage = |text: &egui::Galley| {
                let uv = text.rows[0].glyphs[0].uv_rect;
                let mut sum = 0u32;
                for y in uv.min[1]..uv.max[1] {
                    for x in uv.min[0]..uv.max[0] {
                        sum += u32::from(atlas[(usize::from(x), usize::from(y))].a());
                    }
                }
                sum
            };
            assert!(coverage(&normal) < coverage(&medium));
            assert!(coverage(&medium) < coverage(&bold));
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn system_fallback_renders_cjk_and_color_emoji_without_embedded_fonts() {
        let ctx = egui::Context::default();
        let typography = InterfaceTypography {
            font_family: if cfg!(target_os = "macos") {
                "Arial"
            } else if cfg!(target_os = "windows") {
                "Segoe UI"
            } else {
                "DejaVu Sans"
            }
            .into(),
            ..Default::default()
        };
        configure(
            &ctx,
            &typography,
            rebook_layout::default_monospace_font(),
            AppLanguage::English,
        );
        // The first pass must also be safe while discovery is still pending.
        ctx.run_ui(Default::default(), |ui| {
            ui.label(egui::RichText::new("Starting").family(FontFamily::Name(
                egui_commonmark_backend::STRONG_FONT_FAMILY.into(),
            )));
        })
        .drop_without_applying_deltas();
        wait_for_monospace(&ctx);
        let provider = state(&ctx).unwrap().provider.clone();
        let mut colored = false;
        let mut covered = false;
        for _ in 0..12 {
            let output = ctx.run_ui(Default::default(), |ui| {
                ui.label("English 中文 😀 🐢");
            });
            for delta in output.textures_delta.set.values().flatten() {
                let egui::ImageData::Color(image) = &delta.image;
                colored |= image
                    .pixels
                    .iter()
                    .any(|pixel| pixel.r() != pixel.g() || pixel.g() != pixel.b());
            }
            ctx.fonts_mut(|fonts| {
                covered = fonts.has_glyphs(&egui::FontId::proportional(14.0), "English 中文 😀 🐢");
                let definitions = fonts.definitions();
                assert!(definitions.font_data.keys().all(|name| {
                    ![
                        "Ubuntu-Light",
                        "Hack",
                        "NotoEmoji-Regular",
                        "emoji-icon-font",
                    ]
                    .contains(&name.as_str())
                }));
                assert_eq!(
                    definitions.families[&FontFamily::Proportional][0],
                    format!("system-ui-regular-{}", typography.font_family)
                );
            });
            output.drop_without_applying_deltas();
            resolve(&ctx, &[]);
            provider.wait();
            resolve(&ctx, &[]);
            if covered && colored {
                break;
            }
        }
        assert!(covered, "system fonts cover Latin, CJK and Emoji");
        assert!(colored, "native color Emoji reach the egui texture atlas");
        // Once those fonts are loaded, repeated frames must not restart discovery.
        for _ in 0..3 {
            ctx.run_ui(Default::default(), |ui| {
                ui.label("English 中文 😀 🐢");
            })
            .drop_without_applying_deltas();
            assert!(!resolve(&ctx, &[]));
        }

        // Switching reading themes can change only the code font. Neither the
        // first frame nor the frame applying the new font may lose UI glyphs.
        configure(&ctx, &typography, &typography.font_family, AppLanguage::English);
        for apply in [false, true] {
            if apply {
                wait_for_monospace(&ctx);
            }
            ctx.run_ui(Default::default(), |ui| {
                ui.label("English 中文 😀 🐢");
            })
            .drop_without_applying_deltas();
            assert!(ctx.fonts_mut(|fonts| {
                fonts.has_glyphs(&egui::FontId::proportional(14.0), "English 中文 😀 🐢")
            }));
        }
    }

    #[test]
    fn file_backed_faces_share_font_bytes() {
        let mut database = fontdb::Database::new();
        database.load_system_fonts();
        let (source, index) = database
            .faces()
            .find_map(|face| {
                let (source, index) = database.face_source(face.id)?;
                matches!(
                    source,
                    fontdb::Source::File(_) | fontdb::Source::SharedFile(_, _)
                )
                .then_some((source, index))
            })
            .expect("a system font file");
        let regular = Face {
            source: source.clone(),
            index,
        };
        let other_index = database
            .faces()
            .find_map(|face| {
                let (other, index) = database.face_source(face.id)?;
                match (&source, other) {
                    (fontdb::Source::File(a), fontdb::Source::File(b)) if *a == b => Some(index),
                    _ => None,
                }
            })
            .unwrap_or(index);
        let other = Face {
            source,
            index: other_index,
        };
        let mut files = HashMap::new();
        let a = regular.data(&mut files).unwrap();
        let b = other.data(&mut files).unwrap();
        assert!(Arc::ptr_eq(&a.font, &b.font));
        assert_eq!(files.len(), 1);
        assert_eq!(a.index, index);
        assert_eq!(b.index, other_index);
    }
}
