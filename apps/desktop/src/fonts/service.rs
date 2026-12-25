use super::{catalog::{self, catalog}, store};
use rebook_app_core::fonts::custom::{self, Alias};
pub(crate) use custom::CustomFont;
pub(super) use rebook_app_core::fonts::service::Update;
use crate::{platform::UserEvent, preferences::AppLanguage};
use tokio::task::JoinHandle;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Pending,
    Downloading(u8),
    Ready,
    Failed(String),
}
impl Status {
    pub(crate) fn label(&self, language: AppLanguage) -> String {
        match self {
            Self::Pending => language.text("未下载", "Not downloaded").into(),
            Self::Downloading(percent) => {
                format!("{} {percent}%", language.text("下载中", "Downloading"))
            }
            Self::Ready => language.text("已就绪", "Ready").into(),
            Self::Failed(_) => language
                .text(
                    "下载失败，使用系统字体",
                    "Download failed; using system fonts",
                )
                .into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CustomImportTarget {
    Cjk,
    CjkLatin,
    Latin,
    LatinCjk,
    Monospace,
}

pub(crate) const CUSTOM_FONT_ID_PREFIX: &str = "torto-import-";

pub(crate) fn is_custom_font_id(family: &str) -> bool {
    family.starts_with(CUSTOM_FONT_ID_PREFIX)
}

pub(crate) struct CustomImportMessage {
    pub(crate) target: CustomImportTarget,
    pub(crate) result: Result<Vec<CustomFont>, String>,
}

pub(crate) struct Message {
    generation: u64,
    pub(super) update: Update,
    custom_fonts: Option<Vec<CustomFont>>,
}

pub(crate) struct FontService {
    pub(crate) custom_fonts: Vec<CustomFont>,
    pub(crate) statuses: Vec<Status>,
    generation: u64,
    requested: bool,
    rescan_requested: bool,
    pending_indices: Vec<usize>,
    running: bool,
    worker: Option<JoinHandle<()>>,
    pub(crate) revision: u64,
    pub(crate) initialized: bool,
}
impl Default for FontService {
    fn default() -> Self {
        Self {
            custom_fonts: Vec::new(),
            statuses: vec![Status::Pending; catalog().fonts.len()],
            generation: 0,
            requested: true,
            rescan_requested: false,
            pending_indices: Vec::new(),
            running: false,
            worker: None,
            revision: 0,
            initialized: false,
        }
    }
}
impl FontService {
    pub(crate) fn settled(&self) -> bool {
        self.initialized && !self.running && !self.requested
    }
    pub(crate) fn preload_ready(&self) -> bool {
        catalog::preload_indices()
            .into_iter()
            .all(|index| self.statuses.get(index) == Some(&Status::Ready))
    }
    pub(crate) fn rescan(&mut self) {
        self.rescan_requested = true;
    }

    pub(crate) fn retry(&mut self) {
        if !self.running
            || self
                .statuses
                .iter()
                .any(|status| matches!(status, Status::Failed(_)))
        {
            // Coalesce manual retries behind the active batch. A failed font
            // must not lose a retry click while another font is downloading.
            self.requested = true;
        }
    }

    pub(crate) fn is_family_ready(&self, family: &str) -> bool {
        let indices = catalog::indices_for_family(family);
        indices.is_empty()
            || indices
                .iter()
                .all(|index| self.statuses.get(*index) == Some(&Status::Ready))
    }

    pub(crate) fn request_family_download(&mut self, family: &str) {
        let indices = catalog::indices_for_family(family);
        let mut added = false;
        for index in indices {
            if self.statuses.get(index) != Some(&Status::Ready)
                && !self.pending_indices.contains(&index)
            {
                if let Some(slot) = self.statuses.get_mut(index) {
                    *slot = Status::Downloading(0);
                }
                self.pending_indices.push(index);
                added = true;
            }
        }
        if added {
            self.requested = true;
        }
    }

    pub(crate) fn spawn(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<UserEvent>,
    ) {
        if self.running || !(self.requested || self.rescan_requested) {
            return;
        }
        let download = std::mem::take(&mut self.requested);
        self.rescan_requested = false;
        self.running = true;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let proxy = proxy.clone();
        let mut indices = std::mem::take(&mut self.pending_indices);
        if download && indices.is_empty() {
            indices = catalog::preload_indices();
        }
        self.worker = Some(runtime.spawn(async move {
            let root = match store::directory() {
                Ok(root) => root,
                Err(error) => {
                    for index in &indices {
                        let _ = proxy.send_event(UserEvent::Fonts(Message {
                            generation, update: Update::Finished(*index, Err(error.clone())), custom_fonts: None,
                        }));
                    }
                    let _ = proxy.send_event(UserEvent::Fonts(Message { generation, update: Update::Stopped, custom_fonts: None }));
                    return;
                }
            };
            let custom_root = root.clone();
            let custom = tokio::task::spawn_blocking(move || custom::scan(&custom_root, Alias::Desktop)).await.unwrap_or_default();
            let send = |update| {
                let custom_fonts = matches!(&update, Update::Loaded(_)).then(|| custom.clone());
                let _ = proxy.send_event(UserEvent::Fonts(Message { generation, update, custom_fonts }));
            };
            rebook_app_core::fonts::service::run_indices(
                root,
                download && !crate::smoke::enabled(),
                indices,
                send,
            )
            .await;
        }));
    }

    /// Reject stale progress and completion, including after a retry/profile switch.
    /// Returns true when metadata or the terminal state changes.
    pub(crate) fn complete(&mut self, message: Message) -> bool {
        if message.generation != self.generation || !self.running {
            return false;
        }
        let changed = match message.update {
            Update::Loaded(cached) => {
                self.initialized = true;
                if let Some(custom_fonts) = message.custom_fonts {
                    self.custom_fonts = custom_fonts;
                }
                for (index, cached) in cached.into_iter().enumerate() {
                    if cached {
                        self.statuses[index] = Status::Ready;
                    } else if matches!(self.statuses[index], Status::Ready) {
                        self.statuses[index] = Status::Pending;
                    }
                }
                true
            }
            Update::Progress(index, percent) => {
                self.statuses[index] = Status::Downloading(percent);
                false
            }
            Update::Finished(index, result) => {
                self.statuses[index] = match result {
                    Ok(()) => Status::Ready,
                    Err(error) => Status::Failed(error),
                };
                true
            }
            Update::Stopped => {
                self.initialized = true;
                self.running = false;
                self.worker = None;
                true
            }
        };
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    pub(crate) fn catalog_count(&self) -> usize {
        self.statuses.iter().filter(|status| matches!(status, Status::Ready)).count()
    }

    pub(crate) fn add_custom_fonts(&mut self, imported: Vec<CustomFont>) {
        for font in imported {
            if let Some(existing) = self
                .custom_fonts
                .iter_mut()
                .find(|item| item.id == font.id)
            {
                *existing = font;
            } else {
                self.custom_fonts.push(font);
            }
        }
        self.custom_fonts
            .sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
        self.revision = self.revision.wrapping_add(1);
    }

    pub(crate) fn spawn_custom_import(
        &self,
        target: CustomImportTarget,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<UserEvent>,
    ) {
        let proxy = proxy.clone();
        runtime.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .add_filter("Font", &["ttf", "otf", "ttc"])
                .pick_files()
                .await;
            let Some(handles) = picked else {
                return;
            };
            let paths: Vec<std::path::PathBuf> =
                handles.into_iter().map(|h| h.path().to_path_buf()).collect();
            let result = tokio::task::spawn_blocking(move || import_custom_font_files(&paths))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let _ = proxy.send_event(UserEvent::CustomFontsImported(CustomImportMessage {
                target,
                result,
            }));
        });
    }
}

fn import_custom_font_files(paths: &[std::path::PathBuf]) -> Result<Vec<CustomFont>, String> {
    let root = store::directory()?;
    paths.iter().map(|path| custom::import(&root, path, Alias::Desktop)).collect()
}
impl Drop for FontService {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

// Labels are read by the existing selectors without changing stored family names.
#[derive(Clone)]
struct Labels {
    statuses: Vec<Status>,
    language: AppLanguage,
    custom_cjk: Vec<(String, String)>,
    custom_latin: Vec<(String, String)>,
    custom_files: Vec<(String, String)>,
}
pub(crate) fn publish_labels(
    ctx: &egui::Context,
    statuses: &[Status],
    custom_fonts: &[CustomFont],
    language: AppLanguage,
) {
    let mut custom_cjk = Vec::new();
    let mut custom_latin = Vec::new();
    let mut custom_files = Vec::new();
    for font in custom_fonts {
        let label = if language.text("zh", "en") == "zh" {
            font.display_name.clone()
        } else {
            font.family.clone()
        };
        custom_files.push((font.id.clone(), font.file_name.clone()));
        if font.is_cjk {
            custom_cjk.push((font.id.clone(), label));
        } else {
            custom_latin.push((font.id.clone(), label));
        }
    }
    ctx.data_mut(|data| {
        data.insert_temp(
            egui::Id::unique("downloaded-font-labels"),
            Labels {
                statuses: statuses.to_vec(),
                language,
                custom_cjk,
                custom_latin,
                custom_files,
            },
        )
    });
}

pub(crate) fn family_hover_file_name(ctx: &egui::Context, family: &str) -> Option<String> {
    if is_custom_font_id(family) {
        return ctx
            .data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))
            .and_then(|l| {
                l.custom_files
                    .into_iter()
                    .find(|(id, _)| id == family)
                    .map(|(_, file_name)| file_name)
            });
    }
    catalog()
        .fonts
        .iter()
        .find(|asset| asset.family == family && !asset.file.is_empty())
        .map(|asset| asset.file.clone())
}

pub(crate) fn custom_cjk_families(ctx: &egui::Context) -> Vec<(String, String)> {
    ctx.data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))
        .map(|l| l.custom_cjk)
        .unwrap_or_default()
}

pub(crate) fn custom_latin_families(ctx: &egui::Context) -> Vec<(String, String)> {
    ctx.data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))
        .map(|l| l.custom_latin)
        .unwrap_or_default()
}

pub(crate) fn request_custom_import(ctx: &egui::Context, target: CustomImportTarget) {
    ctx.data_mut(|data| {
        data.insert_temp(
            egui::Id::unique("font-custom-import-request"),
            Some(target),
        );
    });
}

pub(crate) fn take_custom_import_request(ctx: &egui::Context) -> Option<CustomImportTarget> {
    ctx.data_mut(|data| {
        data.remove_temp::<Option<CustomImportTarget>>(egui::Id::unique(
            "font-custom-import-request",
        ))
    })
    .flatten()
}

pub(crate) fn family_status(ctx: &egui::Context, family: &str) -> Option<Status> {
    let indices = catalog::indices_for_family(family);
    if indices.is_empty() {
        return None;
    }
    let labels = ctx.data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))?;
    let mut downloading = false;
    let mut failed = None;
    let mut total = 0u64;
    let mut completed = 0u64;
    let mut ready = true;
    for index in indices {
        let size = catalog().fonts[index].size.max(1) as u64;
        total += size;
        let percent = match labels.statuses.get(index) {
            Some(Status::Ready) => 100,
            Some(Status::Downloading(p)) => {
                downloading = true;
                ready = false;
                u64::from(*p)
            }
            Some(Status::Failed(err)) => {
                failed = Some(err);
                ready = false;
                0
            }
            _ => {
                ready = false;
                0
            }
        };
        completed += size * percent;
    }
    // A family may consist of several files downloaded in sequence. Only
    // announce completion after every file passes verification.
    Some(if downloading {
        Status::Downloading((completed / total).min(99) as u8)
    } else if let Some(err) = failed {
        Status::Failed(err.clone())
    } else if ready {
        Status::Ready
    } else {
        Status::Pending
    })
}

#[test]
fn family_progress_includes_ready_files_and_waits_for_verification() {
    let ctx = egui::Context::default();
    let indices = catalog::indices_for_family("Literata");
    assert_eq!(indices.len(), 2);
    let mut statuses = vec![Status::Pending; catalog().fonts.len()];
    let mut read = |a, b| {
        statuses[indices[0]] = a;
        statuses[indices[1]] = b;
        publish_labels(&ctx, &statuses, &[], AppLanguage::English);
        family_status(&ctx, "Literata").unwrap()
    };
    use Status::*;
    let size = |i: usize| catalog().fonts[indices[i]].size;
    let half = (100 * size(0) / (size(0) + size(1))) as u8;
    assert_eq!(read(Downloading(100), Downloading(0)), Downloading(half));
    assert_eq!(read(Ready, Downloading(0)), Downloading(half));
    assert_eq!(read(Ready, Downloading(100)), Downloading(99));
    assert_eq!(read(Ready, Failed("error".into())), Failed("error".into()));
    assert_eq!(read(Ready, Ready), Ready);
    assert_eq!(family_status(&ctx, "serif"), None);
}

pub(crate) fn family_label(ctx: &egui::Context, family: &str) -> String {
    let display = catalog::display_name(family);
    let Some(labels) =
        ctx.data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))
    else {
        return display.into();
    };
    let indices = catalog::indices_for_family(family);
    if indices.is_empty() {
        return display.into();
    }
    let pending = indices
        .iter()
        .filter_map(|index| labels.statuses.get(*index))
        .find(|status| **status != Status::Ready);
    pending.map_or_else(
        || display.into(),
        |status| format!("{display} · {}", status.label(labels.language)),
    )
}

pub(crate) fn request_family(ctx: &egui::Context, family: &str) {
    let indices = catalog::indices_for_family(family);
    if indices.is_empty() {
        return;
    }
    let ready = ctx
        .data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))
        .is_some_and(|labels| {
            indices
                .iter()
                .all(|index| labels.statuses.get(*index) == Some(&Status::Ready))
        });
    if !ready {
        ctx.data_mut(|data| {
            let mut requests = data
                .get_temp::<Vec<String>>(egui::Id::unique("font-download-requested-families"))
                .unwrap_or_default();
            if !requests.iter().any(|item| item == family) {
                requests.push(family.to_owned());
            }
            data.insert_temp(
                egui::Id::unique("font-download-requested-families"),
                requests,
            );
        });
    }
}

pub(crate) fn any_downloading(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<Labels>(egui::Id::unique("downloaded-font-labels")))
        .is_some_and(|labels| {
            labels
                .statuses
                .iter()
                .any(|status| matches!(status, Status::Downloading(_)))
        })
}

pub(crate) fn is_family_ready(ctx: &egui::Context, family: &str) -> bool {
    matches!(family_status(ctx, family), None | Some(Status::Ready))
}

pub(crate) fn request_family_with_apply(
    ctx: &egui::Context,
    family: &str,
    change: crate::settings::ReaderSettingsChange,
) {
    request_family(ctx, family);
    ctx.data_mut(|data| {
        data.insert_temp(
            egui::Id::unique("font-download-pending-apply"),
            Some((family.to_owned(), change)),
        );
    });
}

pub(crate) fn take_apply_request(
    ctx: &egui::Context,
) -> Option<(String, crate::settings::ReaderSettingsChange)> {
    ctx.data_mut(|data| {
        data.remove_temp::<Option<(String, crate::settings::ReaderSettingsChange)>>(
            egui::Id::unique("font-download-pending-apply"),
        )
    })
    .flatten()
}

pub(crate) fn take_requests(ctx: &egui::Context) -> Vec<String> {
    ctx.data_mut(|data| {
        data.remove_temp::<Vec<String>>(egui::Id::unique("font-download-requested-families"))
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_font_retry_waits_for_the_active_batch_without_losing_the_request() {
        let mut service = FontService::default();
        service.requested = false;
        service.running = true;
        service.generation = 2;
        service.statuses[0] = Status::Downloading(50);
        service.statuses[1] = Status::Failed("offline".into());
        service.statuses[2] = Status::Ready;
        service.retry();
        service.retry();
        assert!(service.requested);
        assert!(service.running);
        assert_eq!(service.generation, 2);
        service.complete(Message {
            generation: 2,
            custom_fonts: None,
            update: Update::Stopped,
        });
        assert!(!service.running);
        assert!(service.requested);
        assert!(!service.settled());
    }
    #[test]
    fn retries_coalesce_and_old_completions_cannot_replace_current_fonts() {
        let mut service = FontService::default();
        service.requested = false;
        service.running = true;
        service.generation = 2;
        service.retry();
        assert!(!service.requested);
        assert!(!service.complete(Message {
            generation: 1,
            custom_fonts: None,
            update: Update::Stopped
        }));
        assert!(service.running);
        assert!(!service.complete(Message {
            generation: 1,
            custom_fonts: None,
            update: Update::Progress(0, 90)
        }));
        assert_eq!(service.statuses[0], Status::Pending);
        assert!(service.complete(Message {
            generation: 2,
            custom_fonts: None,
            update: Update::Loaded(vec![false; catalog().fonts.len()])
        }));
        assert!(service.initialized);
        service.complete(Message {
            generation: 2,
            custom_fonts: None,
            update: Update::Finished(0, Err("offline".into())),
        });
        service.complete(Message {
            generation: 2,
            custom_fonts: None,
            update: Update::Stopped,
        });
        assert!(service.settled());
        assert!(matches!(service.statuses[0], Status::Failed(_)));
        service.retry();
        service.retry();
        assert!(service.requested);
        assert!(!service.settled());
    }
}
