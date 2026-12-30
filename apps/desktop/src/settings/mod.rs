use std::collections::HashMap;

use rebook_layout::{ReaderTypesetting, ReaderTypography, SpreadMode};
use rebook_reader::SelectionGranularity;

use crate::plugins::PluginSettings;
use crate::preferences::{layout::ModeChoice,themes::{self,Themes}};
use crate::preferences::{
    self, AppLanguage, AppTheme, FocusStyle, InterfaceTypography, ReaderPreferences, ReadingMode,
    ShortcutPreferences,
};
use crate::sync::SyncSettings;
use crate::{async_task::TaskSlot, platform::UserEvent};

mod egui_view;
mod provider_models;

pub(crate) use egui_view::{settings_overlay, toggle_switch};
pub(crate) use provider_models::ProviderModelsMessage;
use provider_models::{ProviderModelsRequest, fetch_provider_models};

pub(crate) struct CredentialsMessage {
    pub id: u64,
    pub result: Result<(PluginSettings, String), String>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct AppliedSettings {
    pub(crate) spread: SpreadMode,
    pub(crate) reading_mode: ReadingMode,
    pub(crate) focus_style: FocusStyle,
    pub(crate) open_books_in_new_window: bool,
    pub(crate) hide_cursor_in_focus_mode: bool,
    pub(crate) interface_typography: InterfaceTypography,
    pub(crate) typography: ReaderTypography,
    pub(crate) typesetting: ReaderTypesetting,
    pub(crate) plugin_settings: PluginSettings,
    pub(crate) language: AppLanguage,
    pub(crate) theme: AppTheme,
    pub(crate) reader_theme: Option<crate::preferences::ReaderTheme>,
    pub(crate) selection_granularity: SelectionGranularity,
    pub(crate) shortcuts: ShortcutPreferences,
    pub(crate) sync_settings: SyncSettings,
    pub(crate) sync_password: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ReaderSettingsChange {
    Layout(ModeChoice),
    Profiles(std::sync::Arc<Themes>),
    Theme(crate::preferences::ReaderTheme),
    SelectionGranularity(SelectionGranularity),
    FontSize(f32),
    CjkFont(String),
    LatinFont(String),
    CjkLatinFont(Option<String>),
    LatinCjkFont(Option<String>),
    MonospaceFont(String),
}

impl ReaderSettingsChange {
    pub(crate) fn changes_font_family(&self) -> bool {
        matches!(self, Self::CjkFont(_) | Self::LatinFont(_) | Self::CjkLatinFont(_)
            | Self::LatinCjkFont(_) | Self::MonospaceFont(_))
    }
}

pub(crate) struct SettingsFeature {
    profiles: std::sync::Arc<Themes>,
    theme_writer: Option<themes::Writer>,
    save_themes: bool,
    settings_tab: SettingsTab,
    credential_error: Option<String>,
    credentials_task: TaskSlot<SyncSettings>,
    draft_spread: SpreadMode,
    draft_reading_mode: ReadingMode,
    draft_focus_style: FocusStyle,
    draft_open_books_in_new_window: bool,
    draft_auto_hide_cursor: bool,
    draft_interface_typography: InterfaceTypography,
    draft_typography: ReaderTypography,
    draft_typesetting: ReaderTypesetting,
    draft_plugin_settings: PluginSettings,
    custom_target: bool,
    draft_language: AppLanguage,
    draft_theme: AppTheme,
    draft_shortcuts: ShortcutPreferences,
    draft_sync_settings: SyncSettings,
    draft_sync_password: String,
    applied: AppliedSettings,
    revision: u64,
    error: Option<String>,
    open: bool,
    capturing_shortcut: Option<ShortcutCaptureTarget>,
    layout_probe_selection: Option<(String, String, String)>,
    pending_layout_probe: Option<(rebook_app_core::plugins::AiProvider, String)>,
    provider_models_task: TaskSlot<ProviderModelsRequest>,
    provider_models_cache: HashMap<String, Vec<String>>,
    provider_models_errors: HashMap<String, String>,
    provider_models_loading: Option<String>,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    update_check_requested: bool,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    accept_beta_updates: bool,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    update_preferences_dirty: bool,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    update_preferences_writer: Option<tokio::sync::watch::Sender<bool>>,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    update_requested: bool,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    update_check_status: UpdateCheckStatus,
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct UpdatePreferences {
    #[serde(default)]
    accept_beta_updates: bool,
}

impl SettingsFeature {
    pub(crate) fn new() -> Self {
        let mut preferences = preferences::load_reader_preferences().unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to load reader preferences; using defaults");
            ReaderPreferences::default()
        });
        let mut credential_error = None;
        let mut plugin_settings = PluginSettings::load_default().unwrap_or_else(|error| {
            credential_error = Some(format!("无法读取安全凭据：{error}"));
            PluginSettings::load_config().unwrap_or_default()
        });
        let sync_settings = SyncSettings::load_default().unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to load WebDAV settings; using defaults");
            SyncSettings::new_device()
        });
        let sync_password = sync_settings.load_password().unwrap_or_else(|error| {
            credential_error = Some(format!("无法读取安全凭据：{error}"));
            String::new()
        });
        preferences.typography.normalize();
        let profiles=std::sync::Arc::new(Themes::load(&preferences,plugin_settings.semantic_layout.enabled));
        profiles.draft.apply(&mut preferences);
        plugin_settings.semantic_layout.enabled=profiles.draft.ai;
        themes::publish(profiles.clone());
        let applied = AppliedSettings {
            spread: preferences.spread,
            reading_mode: preferences.reading_mode,
            focus_style: preferences.focus_style,
            open_books_in_new_window: preferences.open_books_in_new_window,
            hide_cursor_in_focus_mode: preferences.hide_cursor_in_focus_mode,
            interface_typography: preferences.interface_typography,
            typography: preferences.typography,
            typesetting: preferences.typesetting,
            plugin_settings,
            language: preferences.language,
            theme: preferences.theme,
            reader_theme: preferences.reader_theme,
            selection_granularity: preferences.selection_granularity,
            shortcuts: preferences.shortcuts,
            sync_settings,
            sync_password,
        };
        let mut feature = Self::from_applied(applied);
        feature.profiles=profiles;
        feature.credential_error = credential_error;
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        {
            feature.accept_beta_updates = Self::update_preferences_path()
                .and_then(std::fs::read)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<UpdatePreferences>(&bytes).ok())
                .is_some_and(|settings| settings.accept_beta_updates);
        }
        feature
    }

    fn from_applied(applied: AppliedSettings) -> Self {
        Self {
            settings_tab: SettingsTab::System,
            credential_error: None,
            credentials_task: TaskSlot::default(),
            draft_spread: applied.spread,
            profiles: Default::default(),theme_writer:None,save_themes:false,
            draft_reading_mode: applied.reading_mode,
            draft_focus_style: applied.focus_style,
            draft_open_books_in_new_window: applied.open_books_in_new_window,
            draft_auto_hide_cursor: applied.hide_cursor_in_focus_mode,
            draft_interface_typography: applied.interface_typography.clone(),
            draft_typography: applied.typography.clone(),
            draft_typesetting: applied.typesetting.clone(),
            draft_plugin_settings: applied.plugin_settings.clone(),
            custom_target: false,
            draft_language: applied.language,
            draft_theme: applied.theme,
            draft_shortcuts: applied.shortcuts.clone(),
            draft_sync_settings: applied.sync_settings.clone(),
            draft_sync_password: applied.sync_password.clone(),
            applied,
            revision: 0,
            error: None,
            open: false,
            capturing_shortcut: None,
            layout_probe_selection: None,
            pending_layout_probe: None,
            provider_models_task: TaskSlot::default(),
            provider_models_cache: rebook_app_core::environment::paths()
                .map(|p| rebook_app_core::provider_models::load_provider_models_cache(p.data_dir()))
                .unwrap_or_default(),
            provider_models_errors: HashMap::new(),
            provider_models_loading: None,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            update_check_requested: false,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            accept_beta_updates: false,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            update_preferences_dirty: false,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            update_preferences_writer: None,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            update_requested: false,
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            update_check_status: UpdateCheckStatus::Idle,
        }
    }

    pub(crate) fn open(&mut self) {
        self.settings_tab = SettingsTab::System;
        self.draft_spread = self.applied.spread;
        self.draft_reading_mode = self.applied.reading_mode;
        self.draft_focus_style = self.applied.focus_style;
        self.draft_open_books_in_new_window = self.applied.open_books_in_new_window;
        self.draft_auto_hide_cursor = self.applied.hide_cursor_in_focus_mode;
        self.draft_interface_typography
            .clone_from(&self.applied.interface_typography);
        self.draft_typography.clone_from(&self.applied.typography);
        self.draft_typesetting.clone_from(&self.applied.typesetting);
        self.draft_plugin_settings
            .clone_from(&self.applied.plugin_settings);
        self.draft_language = self.applied.language;
        self.draft_theme = self.applied.theme;
        self.draft_shortcuts.clone_from(&self.applied.shortcuts);
        self.draft_sync_settings
            .clone_from(&self.applied.sync_settings);
        self.draft_sync_password
            .clone_from(&self.applied.sync_password);
        self.error = None;
        self.capturing_shortcut = None;
        self.open = true;
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn applied(&self) -> &AppliedSettings {
        &self.applied
    }

    fn schedule_layout_probe(&mut self) {
        let config = &self.draft_plugin_settings;
        let selection =
            if !config.semantic_layout.model.is_empty() {
                config
                    .providers
                    .iter()
                    .find(|provider| provider.id == config.semantic_layout.provider)
                    .map(|provider| {
                        (
                            provider.id.clone(),
                            provider.base_url.clone(),
                            config.semantic_layout.model.clone(),
                        )
                    })
            } else {
                None
            };
        if self.layout_probe_selection != selection {
            self.pending_layout_probe = selection.as_ref().and_then(|(id, _, model)| {
                config
                    .providers
                    .iter()
                    .find(|provider| provider.id == *id)
                    .map(|provider| (provider.clone(), model.clone()))
            });
            self.layout_probe_selection = selection;
        }
    }

    pub(crate) fn spawn_pending_tasks(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<UserEvent>,
    ) {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if std::mem::take(&mut self.update_preferences_dirty) {
            let enabled = self.accept_beta_updates;
            let writer = self.update_preferences_writer.get_or_insert_with(|| {
                let (writer, mut updates) = tokio::sync::watch::channel(enabled);
                runtime.spawn(async move {
                    loop {
                        let accept_beta_updates = *updates.borrow_and_update();
                        let saved = tokio::task::spawn_blocking(move || {
                            rebook_app_core::persistence::write_json_atomic(
                                &Self::update_preferences_path()?,
                                &UpdatePreferences { accept_beta_updates },
                            )
                        }).await;
                        match saved {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => tracing::warn!(%error, "failed to save update preferences"),
                            Err(error) => tracing::warn!(%error, "update preferences writer failed"),
                        }
                        if updates.changed().await.is_err() {
                            break;
                        }
                    }
                });
                writer
            });
            writer.send_if_modified(|previous| {
                let changed = *previous != enabled;
                *previous = enabled;
                changed
            });
        }
        if let Some(request) = self.credentials_task.take_pending() {
            let proxy = proxy.clone();
            runtime.spawn_blocking(move || {
                let result = (|| {
                    rebook_app_core::credentials::retry_unlock().map_err(|e| e.to_string())?;
                    let plugins = PluginSettings::load_default().map_err(|e| e.to_string())?;
                    let password = request.payload.load_password().map_err(|e| e.to_string())?;
                    Ok((plugins, password))
                })();
                let _ = proxy.send_event(UserEvent::SettingsCredentials(CredentialsMessage {
                    id: request.id,
                    result,
                }));
            });
        }
        if let Some((provider, model)) = self.pending_layout_probe.take() {
            let proxy = proxy.clone();
            runtime.spawn(async move {
                rebook_app_core::plugins::semantic_layout::probe_layout_model(&provider, &model).await;
                let _ = proxy.send_event(UserEvent::RepaintAfter(std::time::Duration::ZERO));
            });
        }
        let Some(request) = self.provider_models_task.take_pending() else {
            return;
        };
        let proxy = proxy.clone();
        runtime.spawn(async move {
            let result = fetch_provider_models(&request.payload).await;
            let _ = proxy.send_event(UserEvent::SettingsProviderModels(ProviderModelsMessage {
                id: request.id,
                result,
            }));
        });
    }

    pub(crate) fn complete_credentials(&mut self, message: CredentialsMessage) {
        if self.credentials_task.complete(message.id).is_none() {
            return;
        }
        match message.result {
            Ok((mut plugins, password)) => {
                plugins.semantic_layout.enabled=self.profiles.draft.ai;
                self.applied.plugin_settings = plugins.clone();
                self.applied.sync_password = password.clone();
                self.draft_plugin_settings = plugins;
                self.custom_target = false;
                self.draft_sync_password = password;
                self.credential_error = None;
                self.revision = self.revision.wrapping_add(1);
            }
            Err(error) => self.credential_error = Some(error),
        }
    }

    pub(crate) fn complete_provider_models(&mut self, message: ProviderModelsMessage) {
        let Some(request) = self.provider_models_task.complete(message.id) else {
            return;
        };
        if self.provider_models_loading.as_deref() == Some(&request.provider_id) {
            self.provider_models_loading = None;
        }
        match message.result {
            Ok(models) => {
                self.provider_models_errors.remove(&request.provider_id);
                if let Some(paths) = rebook_app_core::environment::paths() {
                    let _ = rebook_app_core::provider_models::save_provider_models_cache(
                        paths.data_dir(),
                        &request.provider_id,
                        &models,
                    );
                }
                self.provider_models_cache
                    .insert(request.provider_id, models);
            }
            Err(error) => {
                self.provider_models_errors
                    .insert(request.provider_id, error);
            }
        }
    }

    fn request_provider_models(&mut self, request: ProviderModelsRequest) {
        self.provider_models_errors.remove(&request.provider_id);
        self.provider_models_loading = Some(request.provider_id.clone());
        self.provider_models_task.begin(request);
    }

    fn invalidate_provider_models(&mut self, provider_id: &str) {
        self.provider_models_cache.remove(provider_id);
        self.provider_models_errors.remove(provider_id);
        if self.provider_models_loading.as_deref() == Some(provider_id) {
            self.provider_models_task.cancel();
            self.provider_models_loading = None;
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    fn update_preferences_path() -> std::io::Result<std::path::PathBuf> {
        rebook_app_core::environment::paths()
            .map(|paths| paths.config.join("update-settings.json"))
            .ok_or_else(|| std::io::Error::other("Unable to resolve the update preferences directory"))
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn accepts_beta_updates(&self) -> bool {
        self.accept_beta_updates
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    fn set_beta_updates(&mut self, accept_beta_updates: bool) {
        self.accept_beta_updates = accept_beta_updates;
        self.update_preferences_dirty = true;
        self.update_check_requested = true;
        self.update_check_status = UpdateCheckStatus::Checking;
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn take_update_check_request(&mut self) -> bool {
        std::mem::take(&mut self.update_check_requested)
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn take_update_request(&mut self) -> bool {
        std::mem::take(&mut self.update_requested)
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn complete_update_check(
        &mut self,
        result: crate::updater::ManualUpdateCheckResult,
    ) {
        self.update_check_status = match result {
            crate::updater::ManualUpdateCheckResult::UpToDate => UpdateCheckStatus::UpToDate,
            crate::updater::ManualUpdateCheckResult::Available(version) => {
                UpdateCheckStatus::Available(version)
            }
            crate::updater::ManualUpdateCheckResult::Failed(error) => {
                UpdateCheckStatus::Failed(error)
            }
        };
    }

    pub(crate) fn migrate_legacy_custom_fonts(
        &mut self,
        custom_fonts: &[crate::fonts::CustomFont],
    ) -> bool {
        if custom_fonts.is_empty() {
            return false;
        }
        let resolve = |name: &str| -> Option<String> {
            let trimmed = name.trim();
            if trimmed.is_empty()
                || crate::fonts::is_custom_font_id(trimmed)
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui"
                )
                || !crate::fonts::catalog::indices_for_family(trimmed).is_empty()
            {
                return None;
            }
            let mut matches = custom_fonts
                .iter()
                .filter(|font| font.family.eq_ignore_ascii_case(trimmed));
            let first = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            Some(first.id.clone())
        };
        let migrate_slot = |slot: &mut String| -> bool {
            if let Some(id) = resolve(slot) {
                *slot = id;
                true
            } else {
                false
            }
        };
        let mut changed = false;
        let t = &mut self.applied.typography;
        changed |= migrate_slot(&mut t.default_cjk_font);
        changed |= migrate_slot(&mut t.serif_font);
        changed |= migrate_slot(&mut t.sans_serif_font);
        changed |= migrate_slot(&mut t.other_font);
        changed |= migrate_slot(&mut t.monospace_font);
        if let Some(choice) = t.cjk_default_font.as_mut() {
            changed |= migrate_slot(&mut choice.family);
        }
        if let Some(family) = t.latin_cjk_font.as_mut() {
            changed |= migrate_slot(family);
        }
        if changed {
            self.draft_typography = self.applied.typography.clone();
            std::sync::Arc::make_mut(&mut self.profiles).draft.typography=self.applied.typography.clone();
            themes::publish(self.profiles.clone());self.save_themes=true;
            let preferences = ReaderPreferences {
                interface_typography: self.applied.interface_typography.clone(),
                typography: self.applied.typography.clone(),
                typesetting: self.applied.typesetting.clone(),
                language: self.applied.language,
                spread: self.applied.spread,
                reading_mode: self.applied.reading_mode,
                focus_style: self.applied.focus_style,
                open_books_in_new_window: self.applied.open_books_in_new_window,
                hide_cursor_in_focus_mode: self.applied.hide_cursor_in_focus_mode,
                theme: self.applied.theme,
                reader_theme: self.applied.reader_theme,
                selection_granularity: self.applied.selection_granularity,
                shortcuts: self.applied.shortcuts.clone(),
            };
            if let Err(error) = preferences::save_reader_preferences(&preferences) {
                tracing::warn!(%error, "failed to persist migrated custom font preferences");
            }
        }
        changed
    }

    pub(crate) fn flush_themes(&mut self,ctx:&egui::Context)->Result<(),String>{
        if self.save_themes {
            if self.theme_writer.is_none(){self.theme_writer=Some(themes::Writer::new(ctx.clone()).map_err(|e|e.to_string())?)}
            self.theme_writer.as_ref().unwrap().save(self.profiles.clone())?;
            self.save_themes=false;
        }
        if let Some(w)=&self.theme_writer {
            for (value,error) in w.errors.try_iter(){
                if std::sync::Arc::ptr_eq(&value,&self.profiles){return Err(error)}
            }
        }
        Ok(())
    }

    pub(crate) fn apply_reader_change(
        &mut self,
        change: ReaderSettingsChange,
    ) -> Result<(), String> {
        let mut preferences = ReaderPreferences {
            interface_typography: self.applied.interface_typography.clone(),
            typography: self.applied.typography.clone(),
            typesetting: self.applied.typesetting.clone(),
            language: self.applied.language,
            spread: self.applied.spread,
            reading_mode: self.applied.reading_mode,
            focus_style: self.applied.focus_style,
            open_books_in_new_window: self.applied.open_books_in_new_window,
            hide_cursor_in_focus_mode: self.applied.hide_cursor_in_focus_mode,
            theme: self.applied.theme,
            reader_theme: self.applied.reader_theme,
            selection_granularity: self.applied.selection_granularity,
            shortcuts: self.applied.shortcuts.clone(),
        };
        let layout_changed = matches!(
            change,
            ReaderSettingsChange::Profiles(_) |
            ReaderSettingsChange::Layout(_)
                | ReaderSettingsChange::Theme(_)
                | ReaderSettingsChange::FontSize(_)
                | ReaderSettingsChange::CjkFont(_)
                | ReaderSettingsChange::LatinFont(_)
                | ReaderSettingsChange::CjkLatinFont(_)
                | ReaderSettingsChange::LatinCjkFont(_)
                | ReaderSettingsChange::MonospaceFont(_)
        );
        let mut profiles=self.profiles.clone();
        match change {
            ReaderSettingsChange::Profiles(next)=>{
                if next==self.profiles {return Ok(())}
                profiles=next;
                profiles.draft.apply(&mut preferences);
            }
            ReaderSettingsChange::Layout(choice) => {
                let layout = choice.layout(preferences.spread);
                preferences.reading_mode = layout.mode;
                preferences.spread = layout.spread;
            }
            ReaderSettingsChange::Theme(theme) => preferences.reader_theme = Some(theme),
            ReaderSettingsChange::SelectionGranularity(granularity) => {
                preferences.selection_granularity = granularity;
            }
            ReaderSettingsChange::FontSize(size) => {
                preferences.typography.font_size = size;
                preferences.typography.normalize();
            }
            ReaderSettingsChange::CjkFont(family) => {
                preferences.typography.default_cjk_font = family;
                preferences.typography.normalize();
            }
            ReaderSettingsChange::LatinFont(family) => {
                preferences.typography.default_font = rebook_layout::ReaderDefaultFont::Other;
                preferences.typography.other_font = family;
                preferences.typography.normalize();
            }
            ReaderSettingsChange::CjkLatinFont(family) => {
                preferences.typography.cjk_default_font =
                    family.filter(|f| !f.trim().is_empty()).map(|family| {
                        rebook_layout::ReaderFontChoice {
                            category: rebook_layout::ReaderDefaultFont::Other,
                            family,
                        }
                    });
                preferences.typography.normalize();
            }
            ReaderSettingsChange::LatinCjkFont(family) => {
                preferences.typography.latin_cjk_font =
                    family.filter(|f| !f.trim().is_empty());
                preferences.typography.normalize();
            }
            ReaderSettingsChange::MonospaceFont(family) => {
                preferences.typography.monospace_font = family;
                preferences.typography.normalize();
            }
        }
        if layout_changed {
            let v=&mut std::sync::Arc::make_mut(&mut profiles).draft;
            v.set_spread(preferences.spread);
            v.mode=preferences.reading_mode;
            v.typography.clone_from(&preferences.typography);
            v.focus=preferences.focus_style;
            v.paper=preferences.reader_theme.unwrap_or(crate::preferences::ReaderTheme::Light);
        }
        let values_unchanged = profiles==self.profiles && preferences.spread == self.applied.spread
            && preferences.reading_mode == self.applied.reading_mode
            && preferences.open_books_in_new_window == self.applied.open_books_in_new_window
            && preferences.hide_cursor_in_focus_mode == self.applied.hide_cursor_in_focus_mode
            && preferences.theme == self.applied.theme
            && preferences.reader_theme == self.applied.reader_theme
            && preferences.selection_granularity == self.applied.selection_granularity
            && preferences.typography == self.applied.typography;
        if !reader_change_needs_apply(values_unchanged, layout_changed) {
            return Ok(());
        }
        if !values_unchanged && !layout_changed {
            preferences::save_reader_preferences(&preferences).map_err(|error| {
                format!(
                    "{}: {error}",
                    self.applied
                        .language
                        .text("保存阅读设置失败", "Failed to save reader settings")
                )
            })?;
        }
        if profiles!=self.profiles{
            self.applied.typesetting.clone_from(&profiles.draft.typesetting);
            self.draft_typesetting.clone_from(&profiles.draft.typesetting);
            self.applied.plugin_settings.semantic_layout.enabled=profiles.draft.ai;
            self.draft_plugin_settings.semantic_layout.enabled=profiles.draft.ai;
            self.profiles=profiles;
            themes::publish(self.profiles.clone());
            self.save_themes=true;
        }
        self.applied.spread = preferences.spread;
        self.applied.reading_mode = preferences.reading_mode;
        self.applied.focus_style = preferences.focus_style;
        self.applied.open_books_in_new_window = preferences.open_books_in_new_window;
        self.applied.hide_cursor_in_focus_mode = preferences.hide_cursor_in_focus_mode;
        self.applied.theme = preferences.theme;
        self.applied.reader_theme = preferences.reader_theme;
        self.applied.selection_granularity = preferences.selection_granularity;
        self.applied.typography = preferences.typography.clone();
        self.draft_spread = preferences.spread;
        self.draft_reading_mode = preferences.reading_mode;
        self.draft_focus_style = preferences.focus_style;

        self.draft_typography = preferences.typography;
        if layout_changed {
            self.revision = self.revision.wrapping_add(1);
        }
        Ok(())
    }

    fn close_overlay(&mut self) {
        self.capturing_shortcut = None;
        self.open = false;
    }

    fn close_and_apply(&mut self) {
        if !settings_close_needs_apply(&self.draft_settings(), &self.applied) {
            self.close_overlay();
        } else {
            self.apply_settings();
        }
    }

    fn draft_settings(&self) -> AppliedSettings {
        AppliedSettings {
            spread: self.draft_spread,
            reading_mode: self.draft_reading_mode,
            focus_style: self.draft_focus_style,
            open_books_in_new_window: self.draft_open_books_in_new_window,
            hide_cursor_in_focus_mode: self.draft_auto_hide_cursor,
            interface_typography: self.draft_interface_typography.clone(),
            typography: self.draft_typography.clone(),
            typesetting: self.draft_typesetting.clone(),
            plugin_settings: self.draft_plugin_settings.clone(),
            language: self.draft_language,
            theme: self.draft_theme,
            reader_theme: self.applied.reader_theme,
            selection_granularity: self.applied.selection_granularity,
            shortcuts: self.draft_shortcuts.clone(),
            sync_settings: self.draft_sync_settings.clone(),
            sync_password: if self.draft_sync_password.is_empty() {
                self.applied.sync_password.clone()
            } else {
                self.draft_sync_password.clone()
            },
        }
    }

    fn apply_settings(&mut self) {
        if self.credential_error.is_some() || self.credentials_task.is_pending() {
            // Never interpret unavailable keys as an instruction to erase them.
            self.error = Some(
                self.draft_language
                    .text(
                        "请先恢复凭据读取，再保存设置",
                        "Restore credential access before saving settings",
                    )
                    .into(),
            );
            return;
        }
        let mut plugin_settings = self.draft_plugin_settings.clone();
        plugin_settings.normalize();
        plugin_settings.fill_layout_image_model();
        let mut typography = self.draft_typography.clone();
        typography.normalize();
        let mut typesetting = self.draft_typesetting.clone();
        typesetting.normalize();
        let mut interface_typography = self.draft_interface_typography.clone();
        interface_typography.normalize();
        let mut sync_settings = self.draft_sync_settings.clone();
        sync_settings.normalize();
        let language = self.draft_language;
        let theme = self.draft_theme;
        if self.draft_shortcuts.has_conflicts() {
            self.error = Some(
                language
                    .text(
                        "快捷键存在重复，请修改后再保存",
                        "Some shortcuts conflict. Change them before saving.",
                    )
                    .into(),
            );
            return;
        }
        if self.draft_shortcuts.has_oversized_chords() {
            self.error = Some(
                language
                    .text(
                        "快捷键最多支持三个按键",
                        "Shortcuts support up to three keys.",
                    )
                    .into(),
            );
            return;
        }
        let reader_preferences = ReaderPreferences {
            interface_typography: interface_typography.clone(),
            typography: typography.clone(),
            typesetting: typesetting.clone(),
            language,
            theme,
            reader_theme: self.applied.reader_theme,
            spread: self.draft_spread,
            reading_mode: self.draft_reading_mode,
            focus_style: self.draft_focus_style,
            open_books_in_new_window: self.draft_open_books_in_new_window,
            hide_cursor_in_focus_mode: self.draft_auto_hide_cursor,
            selection_granularity: self.applied.selection_granularity,
            shortcuts: self.draft_shortcuts.clone(),
        };
        if sync_settings.enabled
            && let Err(error) = sync_settings.validate()
        {
            self.error = Some(format!(
                "{}: {error}",
                language.text("云盘设置无效", "Invalid cloud settings")
            ));
            return;
        }
        let sync_password = if self.draft_sync_password.is_empty() {
            self.applied.sync_password.clone()
        } else {
            self.draft_sync_password.clone()
        };
        let next_applied = AppliedSettings {
            spread: self.draft_spread,
            reading_mode: self.draft_reading_mode,
            focus_style: self.draft_focus_style,
            open_books_in_new_window: self.draft_open_books_in_new_window,
            hide_cursor_in_focus_mode: self.draft_auto_hide_cursor,
            interface_typography,
            typography,
            typesetting,
            plugin_settings,
            language,
            theme,
            reader_theme: self.applied.reader_theme,
            selection_granularity: self.applied.selection_granularity,
            shortcuts: self.draft_shortcuts.clone(),
            sync_settings,
            sync_password,
        };
        if next_applied == self.applied {
            self.close_overlay();
            return;
        }
        if let Err(error) = persist_settings(
            &reader_preferences,
            &next_applied.plugin_settings,
            &next_applied.sync_settings,
            &self.draft_sync_password,
        ) {
            self.error = Some(error);
            return;
        }
        self.applied = next_applied;
        self.draft_sync_password
            .clone_from(&self.applied.sync_password);
        self.error = None;
        self.revision = self.revision.wrapping_add(1);
        self.close_overlay();
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }
}

const fn reader_change_needs_apply(values_unchanged: bool, layout_changed: bool) -> bool {
    !values_unchanged || layout_changed
}

fn settings_close_needs_apply(draft: &AppliedSettings, applied: &AppliedSettings) -> bool {
    draft != applied
}

fn persist_settings(
    reader_preferences: &ReaderPreferences,
    plugin_settings: &PluginSettings,
    sync_settings: &SyncSettings,
    sync_password: &str,
) -> Result<(), String> {
    let language = reader_preferences.language;
    plugin_settings.save_default().map_err(|error| {
        format!(
            "{}: {error}",
            language.text("保存 AI 设置失败", "Failed to save AI settings")
        )
    })?;
    preferences::save_reader_preferences(reader_preferences).map_err(|error| {
        format!(
            "{}: {error}",
            language.text("保存阅读设置失败", "Failed to save reader settings")
        )
    })?;
    sync_settings.save_default().map_err(|error| {
        format!(
            "{}: {error}",
            language.text("保存云盘设置失败", "Failed to save cloud settings")
        )
    })?;
    if !sync_password.is_empty() {
        sync_settings
            .save_password(sync_password)
            .map_err(|error| {
                format!(
                    "{}: {error}",
                    language.text(
                        "保存 Windows 凭据失败",
                        "Failed to save the Windows credential"
                    )
                )
            })?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsTab {
    #[default]
    System,
    Typography,
    Ai,
    AiChat,
    Ocr,
    Translation,
    Shortcuts,
    Cloud,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShortcutCaptureTarget {
    action: ShortcutAction,
    slot: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ShortcutAction {
    Fullscreen,
    ToggleLeftSidebar,
    ToggleRightSidebar,
    ToggleTranslation,
    Search,
    Copy,
    ReturnToShelf,
    ShelfForward,
    OpenSettings,
    OpenFeedback,
    OpenBookNewWindow,
    ImportBooks,
    PreviousSection,
    NextSection,
    PreviousPageOrParagraph,
    NextPageOrParagraph,
    FocusActions,
    FocusChat,
    FocusHighlight,
    FocusNote,
    FocusStructure,
    FocusTableChart,
    FocusFootnotes,
    FocusImagePreview,
    FocusExtendSelectionPrevious,
    FocusExtendSelectionNext,
    FocusFirstParagraph,
    FocusLastParagraph,
}

impl ShortcutAction {
    const ALL: [Self; 28] = [
        Self::OpenBookNewWindow,
        Self::Fullscreen,
        Self::ToggleLeftSidebar,
        Self::ToggleRightSidebar,
        Self::ToggleTranslation,
        Self::Search,
        Self::Copy,
        Self::ReturnToShelf,
        Self::ShelfForward,
        Self::OpenSettings,
        Self::OpenFeedback,
        Self::ImportBooks,
        Self::PreviousSection,
        Self::NextSection,
        Self::PreviousPageOrParagraph,
        Self::NextPageOrParagraph,
        Self::FocusActions,
        Self::FocusHighlight,
        Self::FocusNote,
        Self::FocusStructure,
        Self::FocusTableChart,
        Self::FocusChat,
        Self::FocusFootnotes,
        Self::FocusImagePreview,
        Self::FocusExtendSelectionPrevious,
        Self::FocusExtendSelectionNext,
        Self::FocusFirstParagraph,
        Self::FocusLastParagraph,
    ];

    fn label(self, language: AppLanguage) -> &'static str {
        match self {
            Self::Fullscreen => language.text("全屏", "Fullscreen"),
            Self::ToggleLeftSidebar => language.text("切换左侧栏", "Toggle left sidebar"),
            Self::ToggleRightSidebar => language.text("切换对话框", "Toggle chat panel"),
            Self::ToggleTranslation => language.text("翻译开关", "Toggle translation"),
            Self::Search => language.text("搜索", "Search"),
            Self::Copy => language.text("复制", "Copy"),
            Self::ReturnToShelf => language.text("返回", "Back"),
            Self::ShelfForward => language.text("前进", "Forward"),
            Self::OpenSettings => language.text("打开设置", "Open settings"),
            Self::OpenFeedback => language.text("反馈问题", "Report an issue"),
            Self::OpenBookNewWindow => language.text("新窗口打开书", "Open book in new window"),
            Self::ImportBooks => language.text("导入书籍", "Import books"),
            Self::PreviousSection => language.text("上一节", "Previous section"),
            Self::NextSection => language.text("下一节", "Next section"),
            Self::PreviousPageOrParagraph => {
                language.text("上一页/段", "Previous page/paragraph")
            }
            Self::NextPageOrParagraph => language.text("下一页/段", "Next page/paragraph"),
            Self::FocusActions => language.text("唤起工具栏", "Open action toolbar"),
            Self::FocusChat => language.text("聚焦对话输入", "Focus chat input"),
            Self::FocusHighlight => language.text("高亮段落", "Highlight paragraph"),
            Self::FocusNote => language.text("写想法", "Write a note"),
            Self::FocusStructure => language.text("按句分段", "Split by sentence"),
            Self::FocusTableChart => language.text("可视化当前块", "Visualize current block"),
            Self::FocusFootnotes => language.text("预览注释", "Preview annotations"),
            Self::FocusImagePreview => language.text("预览图表", "Preview figure or table"),
            Self::FocusExtendSelectionPrevious => {
                language.text("向上扩展选区", "Extend selection upward")
            }
            Self::FocusExtendSelectionNext => {
                language.text("向下扩展选区", "Extend selection downward")
            }
            Self::FocusFirstParagraph => language.text("聚焦第一段", "Focus first paragraph"),
            Self::FocusLastParagraph => language.text("聚焦最后一段", "Focus last paragraph"),
        }
    }

    fn bindings<'a>(
        self,
        shortcuts: &'a ShortcutPreferences,
    ) -> &'a crate::preferences::ShortcutBindings {
        match self {
            Self::Fullscreen => &shortcuts.fullscreen,
            Self::ToggleLeftSidebar => &shortcuts.toggle_left_sidebar,
            Self::ToggleRightSidebar => &shortcuts.toggle_right_sidebar,
            Self::ToggleTranslation => &shortcuts.toggle_translation,
            Self::Search => &shortcuts.search,
            Self::Copy => &shortcuts.copy,
            Self::ReturnToShelf => &shortcuts.return_to_shelf,
            Self::ShelfForward => &shortcuts.shelf_forward,
            Self::OpenSettings => &shortcuts.open_settings,
            Self::OpenFeedback => &shortcuts.open_feedback,
            Self::OpenBookNewWindow => &shortcuts.new_window_keys,
            Self::ImportBooks => &shortcuts.import_books,
            Self::PreviousSection => &shortcuts.previous_section,
            Self::NextSection => &shortcuts.next_section,
            Self::PreviousPageOrParagraph => &shortcuts.previous_page_or_paragraph,
            Self::NextPageOrParagraph => &shortcuts.next_page_or_paragraph,
            Self::FocusActions => &shortcuts.focus_actions,
            Self::FocusChat => &shortcuts.focus_chat,
            Self::FocusHighlight => &shortcuts.focus_highlight,
            Self::FocusNote => &shortcuts.focus_note,
            Self::FocusStructure => &shortcuts.focus_structure,
            Self::FocusTableChart => &shortcuts.focus_table_chart,
            Self::FocusFootnotes => &shortcuts.focus_footnotes,
            Self::FocusImagePreview => &shortcuts.focus_image_preview,
            Self::FocusExtendSelectionPrevious => &shortcuts.focus_extend_selection_previous,
            Self::FocusExtendSelectionNext => &shortcuts.focus_extend_selection_next,
            Self::FocusFirstParagraph => &shortcuts.focus_first_paragraph,
            Self::FocusLastParagraph => &shortcuts.focus_last_paragraph,
        }
    }

    fn bindings_mut<'a>(
        self,
        shortcuts: &'a mut ShortcutPreferences,
    ) -> &'a mut crate::preferences::ShortcutBindings {
        match self {
            Self::Fullscreen => &mut shortcuts.fullscreen,
            Self::ToggleLeftSidebar => &mut shortcuts.toggle_left_sidebar,
            Self::ToggleRightSidebar => &mut shortcuts.toggle_right_sidebar,
            Self::ToggleTranslation => &mut shortcuts.toggle_translation,
            Self::Search => &mut shortcuts.search,
            Self::Copy => &mut shortcuts.copy,
            Self::ReturnToShelf => &mut shortcuts.return_to_shelf,
            Self::ShelfForward => &mut shortcuts.shelf_forward,
            Self::OpenSettings => &mut shortcuts.open_settings,
            Self::OpenFeedback => &mut shortcuts.open_feedback,
            Self::OpenBookNewWindow => &mut shortcuts.new_window_keys,
            Self::ImportBooks => &mut shortcuts.import_books,
            Self::PreviousSection => &mut shortcuts.previous_section,
            Self::NextSection => &mut shortcuts.next_section,
            Self::PreviousPageOrParagraph => &mut shortcuts.previous_page_or_paragraph,
            Self::NextPageOrParagraph => &mut shortcuts.next_page_or_paragraph,
            Self::FocusActions => &mut shortcuts.focus_actions,
            Self::FocusChat => &mut shortcuts.focus_chat,
            Self::FocusHighlight => &mut shortcuts.focus_highlight,
            Self::FocusNote => &mut shortcuts.focus_note,
            Self::FocusStructure => &mut shortcuts.focus_structure,
            Self::FocusTableChart => &mut shortcuts.focus_table_chart,
            Self::FocusFootnotes => &mut shortcuts.focus_footnotes,
            Self::FocusImagePreview => &mut shortcuts.focus_image_preview,
            Self::FocusExtendSelectionPrevious => &mut shortcuts.focus_extend_selection_previous,
            Self::FocusExtendSelectionNext => &mut shortcuts.focus_extend_selection_next,
            Self::FocusFirstParagraph => &mut shortcuts.focus_first_paragraph,
            Self::FocusLastParagraph => &mut shortcuts.focus_last_paragraph,
        }
    }

    fn find_conflict(
        self,
        shortcuts: &ShortcutPreferences,
        candidate: egui::KeyboardShortcut,
    ) -> Option<ShortcutAction> {
        Self::ALL
            .into_iter()
            .find(|&other| other != self && other.bindings(shortcuts).contains(&candidate))
    }

    // Mouse bindings occupy the leading slots of the same editable row.
    fn mouse_bindings(self, shortcuts: &ShortcutPreferences) -> &[crate::preferences::BookMouseShortcut] {
        match self {
            Self::OpenBookNewWindow => &shortcuts.new_window_mouse,
            _ => &[],
        }
    }

    fn set_mouse_binding(
        self,
        shortcuts: &mut ShortcutPreferences,
        slot: Option<usize>,
        binding: crate::preferences::BookMouseShortcut,
    ) {
        if self != Self::OpenBookNewWindow || shortcuts.new_window_mouse.contains(&binding) {
            return;
        }
        if let Some(index) = slot {
            self.remove_binding(shortcuts, index);
        }
        if shortcuts.new_window_mouse.len() + shortcuts.new_window_keys.len()
            < crate::preferences::MAX_SHORTCUT_BINDINGS_PER_ACTION
        {
            let index = slot.unwrap_or(usize::MAX).min(shortcuts.new_window_mouse.len());
            shortcuts.new_window_mouse.insert(index, binding);
        }
    }

    fn set_binding(
        self,
        shortcuts: &mut ShortcutPreferences,
        slot: Option<usize>,
        binding: egui::KeyboardShortcut,
    ) {
        let mouse_count = self.mouse_bindings(shortcuts).len();
        let slot = match slot {
            Some(index) if index < mouse_count => {
                if self.bindings(shortcuts).contains(&binding) {
                    return;
                }
                shortcuts.new_window_mouse.remove(index);
                None
            }
            Some(index) => Some(index - mouse_count),
            None => None,
        };
        let mouse_count = self.mouse_bindings(shortcuts).len();
        let list = &mut self.bindings_mut(shortcuts).0;
        if let Some(index) = slot {
            if index < list.len() {
                if !list.iter().enumerate().any(|(i, b)| i != index && *b == binding) {
                    list[index] = binding;
                }
                return;
            }
        }
        if !list.contains(&binding)
            && list.len() + mouse_count < crate::preferences::MAX_SHORTCUT_BINDINGS_PER_ACTION
        {
            list.push(binding);
        }
    }

    fn remove_binding(self, shortcuts: &mut ShortcutPreferences, index: usize) {
        let mouse_count = self.mouse_bindings(shortcuts).len();
        if index < mouse_count {
            shortcuts.new_window_mouse.remove(index);
            return;
        }
        let index = index - mouse_count;
        let list = &mut self.bindings_mut(shortcuts).0;
        if index < list.len() {
            list.remove(index);
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
enum UpdateCheckStatus {
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_window_shortcut_migration_rebinding_and_reset() {
        use crate::preferences::BookMouseShortcut::{MiddleClick, ShiftClick};
        let mut keys: ShortcutPreferences = serde_json::from_str("{}").unwrap();
        let action = ShortcutAction::OpenBookNewWindow;
        assert_eq!(keys.new_window_mouse, [ShiftClick, MiddleClick]);
        let key = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
        action.set_binding(&mut keys, Some(0), key);
        assert_eq!(keys.new_window_mouse, [MiddleClick]);
        assert_eq!(action.bindings(&keys).primary(), Some(key));
        assert_eq!(ShortcutAction::OpenFeedback.find_conflict(&keys, key), Some(action));
        action.remove_binding(&mut keys, 0);
        let restored: ShortcutPreferences = serde_json::from_str(&serde_json::to_string(&keys).unwrap()).unwrap();
        assert!(restored.new_window_mouse.is_empty());
        assert_eq!(action.bindings(&restored).primary(), Some(key));
        action.set_mouse_binding(&mut keys, Some(0), ShiftClick);
        assert!(action.bindings(&keys).is_empty());
        assert_eq!(keys.new_window_mouse, [ShiftClick]);
        assert_eq!(ShortcutPreferences::default().new_window_mouse, [ShiftClick, MiddleClick]);
    }

    #[test]
    fn table_chart_shortcut_defaults_migrates_and_detects_conflicts() {
        let mut shortcuts = ShortcutPreferences::default();
        assert_eq!(
            ShortcutAction::FocusTableChart.bindings(&shortcuts).primary(),
            Some(egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::Num4))
        );
        let mut legacy = serde_json::to_value(&shortcuts).unwrap();
        legacy.as_object_mut().unwrap().remove("focus_table_chart");
        assert_eq!(
            serde_json::from_value::<ShortcutPreferences>(legacy).unwrap(),
            shortcuts
        );
        let custom = egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Num4);
        ShortcutAction::FocusTableChart.set_binding(&mut shortcuts, Some(0), custom);
        assert_eq!(
            ShortcutAction::FocusTableChart.bindings(&shortcuts).primary(),
            Some(custom)
        );
        assert!(!shortcuts.has_conflicts());
        let conflict = shortcuts.focus_image_preview.primary().unwrap();
        assert_eq!(
            ShortcutAction::FocusTableChart.find_conflict(&shortcuts, conflict),
            Some(ShortcutAction::FocusImagePreview)
        );
        ShortcutAction::FocusTableChart.set_binding(&mut shortcuts, Some(0), conflict);
        assert!(shortcuts.has_conflicts());
    }

    #[test]
    fn feedback_shortcut_can_be_customized_and_checked_for_conflicts() {
        let mut shortcuts = ShortcutPreferences::default();
        assert!(!shortcuts.open_feedback.is_empty());
        assert!(!shortcuts.has_conflicts());
        let custom = egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            egui::Key::P,
        );
        ShortcutAction::OpenFeedback.set_binding(&mut shortcuts, Some(0), custom);
        let restored: ShortcutPreferences =
            serde_json::from_value(serde_json::to_value(&shortcuts).unwrap()).unwrap();
        assert_eq!(
            ShortcutAction::OpenFeedback.bindings(&restored).primary(),
            Some(custom)
        );
        let conflicting = shortcuts.open_settings.primary().unwrap();
        ShortcutAction::OpenFeedback.set_binding(&mut shortcuts, Some(0), conflicting);
        assert!(shortcuts.has_conflicts());
    }

    #[test]
    fn repeated_layout_request_still_reapplies_the_active_reader() {
        assert!(reader_change_needs_apply(true, true));
        assert!(!reader_change_needs_apply(true, false));
        assert!(reader_change_needs_apply(false, false));
    }

    #[test]
    fn closing_settings_applies_only_changed_drafts() {
        let preferences = ReaderPreferences::default();
        let applied = AppliedSettings {
            spread: preferences.spread,
            reading_mode: preferences.reading_mode,
            focus_style: preferences.focus_style,
            open_books_in_new_window: preferences.open_books_in_new_window,
            hide_cursor_in_focus_mode: preferences.hide_cursor_in_focus_mode,
            interface_typography: preferences.interface_typography,
            typography: preferences.typography,
            typesetting: preferences.typesetting,
            plugin_settings: PluginSettings::default(),
            language: preferences.language,
            theme: preferences.theme,
            reader_theme: preferences.reader_theme,
            selection_granularity: preferences.selection_granularity,
            shortcuts: preferences.shortcuts,
            sync_settings: SyncSettings::new_device(),
            sync_password: String::new(),
        };
        assert!(!settings_close_needs_apply(&applied, &applied));

        let mut changed = applied.clone();
        changed.focus_style = FocusStyle::BackgroundHighlight;
        assert!(settings_close_needs_apply(&changed, &applied));
        let mut state = SettingsFeature::from_applied(applied.clone());
        state.draft_focus_style = FocusStyle::BackgroundHighlight;
        state.draft_reading_mode = ReadingMode::Classic;
        assert_eq!(
            state.draft_settings().focus_style,
            FocusStyle::BackgroundHighlight
        );

        // A denied unlock must not persist empty draft keys or alter the
        // applied model configuration, even if another setting was edited.
        state.credential_error = Some("denied".into());
        state.apply_settings();
        assert_eq!(state.revision, 0);
        assert!(state.applied == applied);
        assert!(state.error.is_some());

        let id = state
            .credentials_task
            .begin(state.applied.sync_settings.clone());
        state.credentials_task.take_pending().unwrap();
        state.complete_credentials(CredentialsMessage {
            id: id + 1,
            result: Ok((PluginSettings::default(), "stale".into())),
        });
        assert!(state.credential_error.is_some());
        assert!(state.applied.sync_password.is_empty());
        state.complete_credentials(CredentialsMessage {
            id,
            result: Ok((PluginSettings::default(), "unlocked".into())),
        });
        assert!(state.credential_error.is_none());
        assert_eq!(state.applied.sync_password, "unlocked");

        let mut changed = applied.clone();
        changed.theme = match applied.theme {
            AppTheme::System => AppTheme::Light,
            AppTheme::Light => AppTheme::Dark,
            AppTheme::Dark => AppTheme::System,
        };
        assert!(settings_close_needs_apply(&changed, &applied));
    }
}
