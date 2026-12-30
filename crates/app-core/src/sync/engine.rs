use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::library::RemoteLibraryBook;

use super::SyncResult;
use super::derived::prepare_derived_data;
use super::protocol::{
    BookManifest, DeviceBookState, DeviceLibrary, PROTOCOL_VERSION, ProtocolDocument,
};
use super::settings::SyncSettings;
use super::store::SyncStore;
use super::webdav::WebDavClient;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SyncMode {
    Reading,
    Current,
    Derived,
    Statistics,
    Full { force_statistics: bool },
}

#[derive(Clone, Debug)]
pub struct LocalSyncBook {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub file_name: String,
    pub path: PathBuf,
    pub cover_path: Option<PathBuf>,
    pub added_at: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SyncReport {
    pub uploaded_books: usize,
    pub downloaded_books: usize,
    pub merged_annotations: usize,
    pub updated_progress: usize,
    pub derived_operations: usize,
    pub statistics_error: Option<String>,
    pub statistics_rate_limit: Option<std::time::Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncStage {
    Books,
    Preparing,
    Checking,
    Uploading,
    UploadingBooks,
    Discovering,
    PreparingDownload,
    Downloading,
    DerivedUploading,
    DerivedDownloading,
    ReadingData,
    ReadingApplied,
    CheckingDerivedData,
    Statistics,
}

#[derive(Clone, Debug)]
pub enum SyncProgress {
    Stage {
        stage: SyncStage,
        completed: u64,
        total: u64,
    },
    Downloaded {
        book: Box<RemoteLibraryBook>,
        books_completed: u64,
        books_total: u64,
        cache_path: PathBuf,
        completed: u64,
        total: u64,
    },
    CoverDownloaded {
        book_id: String,
        bytes: Vec<u8>,
    },
}

const DOWNLOAD_BATCH_SIZE: usize = 8;
struct DownloadContext<'a> {
    store: &'a SyncStore,
    settings: &'a SyncSettings,
    plan: &'a super::changes::Plan,
    offset: u64,
    total: u64,
}

async fn download_in_batches(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    local: &BTreeMap<String, LocalSyncBook>,
    remote: &BTreeSet<String>,
    cache: &Path,
    plan: &super::changes::Plan,
    report: &mut SyncReport,
    progress: &mut impl FnMut(SyncProgress),
) -> SyncResult<()> {
    let mut missing = Vec::new();
    let mut present = 0;
    for id in remote {
        if store.is_locally_removed(id)? {
            continue;
        }
        if local.contains_key(id) {
            present += 1;
        } else {
            missing.push(id.clone());
        }
    }
    let activity = store.progress_activity_times()?;
    let active = store.wake().snapshot().active;
    missing.sort_by(|a, b| {
        let key = |id: &String| {
            let remote = plan.recent.get(id).copied().unwrap_or_default();
            (
                active.as_ref() == Some(id),
                activity.get(id).copied().unwrap_or(0).max(remote.0),
                remote.1,
            )
        };
        key(b).cmp(&key(a)).then(a.cmp(b))
    });
    let total = present + missing.len() as u64;
    progress(SyncProgress::Stage {
        stage: SyncStage::Books,
        completed: present,
        total,
    });
    for id in local.keys() {
        fs::remove_file(partial_download_path(cache, id)).ok();
    }
    for (index, batch) in missing.chunks(DOWNLOAD_BATCH_SIZE).enumerate() {
        let ids = batch.iter().cloned().collect();
        let mut manifests =
            prepare_downloads(webdav, store, &BTreeMap::new(), &ids, cache, progress).await?;
        // Manifest discovery uses a set; restore reading priority before transfer.
        manifests.sort_by_key(|(id, _)| {
            batch
                .iter()
                .position(|book| book == id)
                .unwrap_or(usize::MAX)
        });
        let bytes = manifests.iter().map(|(_, m)| m.content_length).sum();
        let context = DownloadContext {
            store,
            settings,
            plan,
            offset: present + (index * DOWNLOAD_BATCH_SIZE) as u64,
            total,
        };
        download_books(
            webdav,
            manifests,
            cache,
            bytes,
            Some(&context),
            report,
            progress,
        )
        .await?;
    }
    Ok(())
}

fn pending_cover_key(id: &str) -> String {
    format!("pending-cover:{id}")
}

pub fn acknowledge_downloaded_cover(settings: &SyncSettings, id: &str) -> SyncResult<()> {
    SyncStore::open_default(settings.device_id.clone())?
        .cache_remove(&super::account_key(settings), &pending_cover_key(id))
}

async fn download_pending_covers(
    webdav: &WebDavClient,
    books: &BTreeSet<String>,
    progress: &mut impl FnMut(SyncProgress),
) -> SyncResult<()> {
    for id in books {
        let Some(path) = webdav.cache_get(&pending_cover_key(id))? else {
            continue;
        };
        let path = String::from_utf8(path)?;
        // Pending paths originated in a validated immutable book manifest.
        if path != format!("books/{id}/cover.bin") {
            return Err(io::Error::other("Invalid pending cover path").into());
        }
        let object = match webdav.cached_object(&path)? {
            Some(object) => Some(object),
            None => webdav.get_optional(&path).await?,
        };
        if let Some(object) = object {
            progress(SyncProgress::CoverDownloaded {
                book_id: id.clone(),
                bytes: object.bytes,
            });
        } else {
            webdav.cache_remove(&pending_cover_key(id))?;
        }
    }
    Ok(())
}

pub async fn run_sync<F>(
    settings: SyncSettings,
    password: String,
    local_books: Vec<LocalSyncBook>,
    mode: SyncMode,
    progress: F,
) -> SyncResult<SyncReport>
where
    F: FnMut(SyncProgress) + Send,
{
    if !matches!(mode, SyncMode::Full { .. } | SyncMode::Derived) {
        return run_sync_inner(settings, password, local_books, mode, progress).await;
    }
    let store = SyncStore::open_default(settings.device_id.clone())?;
    let sink = std::sync::Mutex::new(progress);
    let main = run_sync_inner(
        settings.clone(),
        password.clone(),
        local_books,
        mode,
        |event| {
            if let Ok(mut sink) = sink.lock() {
                sink(event);
            }
        },
    );
    let webdav = WebDavClient::new(&settings, password)?
        .with_store(store.clone(), super::account_key(&settings));
    prioritize_reading(&settings, store, webdav, main, &sink).await
}

async fn prioritize_reading<F>(
    settings: &SyncSettings,
    store: SyncStore,
    webdav: WebDavClient,
    main: impl std::future::Future<Output = SyncResult<SyncReport>>,
    sink: &std::sync::Mutex<F>,
) -> SyncResult<SyncReport>
where
    F: FnMut(SyncProgress) + Send,
{
    let wake = store.wake();
    let mut changes = wake.subscribe();
    tokio::pin!(main);
    let account = super::account_key(&settings);
    let mut due: Option<Instant> = None;
    let mut pending_since: Option<Instant> = None;
    let mut check_current = Instant::now() + std::time::Duration::from_secs(60);
    let mut urgent = SyncReport::default();
    let mut activation = changes.borrow().activation;
    let mut active_book = changes.borrow().active.clone();
    let mut flush = changes.borrow().flush;
    let mut last_current_check = Instant::now();
    loop {
        let deadline = due.unwrap_or(check_current).min(check_current);
        let event = {
            let pulse = async {
                webdav.wait_for_control().await;
                let changed = std::pin::pin!(changes.changed());
                let timer = std::pin::pin!(tokio::time::sleep_until(deadline.into()));
                match futures_util::future::select(changed, timer).await {
                    futures_util::future::Either::Left((result, _)) => Some(result.is_ok()),
                    futures_util::future::Either::Right(_) => None,
                }
            };
            let pulse = std::pin::pin!(pulse);
            match futures_util::future::select(main.as_mut(), pulse).await {
                futures_util::future::Either::Left((result, _)) => Ok(result),
                futures_util::future::Either::Right((event, _)) => Err(event),
            }
        };
        match event {
            Ok(result) => {
                let mut report = result?;
                report.updated_progress += urgent.updated_progress;
                report.merged_annotations += urgent.merged_annotations;
                return Ok(report);
            }
            Err(Some(changed)) => {
                if !changed {
                    return main.await;
                }
                let signal = changes.borrow_and_update().clone();
                if signal.activation != activation {
                    activation = signal.activation;
                    if signal.active.is_some()
                        && (signal.active != active_book
                            || last_current_check.elapsed() >= std::time::Duration::from_secs(10))
                    {
                        check_current = Instant::now();
                    }
                    active_book = signal.active.clone();
                }
                let (store, account) = (store.clone(), account.clone());
                let pending = tokio::task::spawn_blocking(move || -> SyncResult<_> {
                    Ok((
                        store
                            .pending_reading(&account)?
                            .into_iter()
                            .map(|(_, _, at)| at)
                            .max(),
                        store.pending_annotation_time(&account)?,
                    ))
                })
                .await??;
                let now = Instant::now();
                let wall = super::rate_limit::now_ms();
                due = pending.0.map(|last| {
                    let since = *pending_since.get_or_insert(now);
                    let quiet = if pending.1.is_some() {
                        3000u64
                    } else {
                        15000u64
                    };
                    let at = pending.1.unwrap_or(last);
                    (now + std::time::Duration::from_millis(
                        quiet.saturating_sub(wall.saturating_sub(at)),
                    ))
                    .min(since + std::time::Duration::from_secs(60))
                });
                if signal.flush != flush {
                    flush = signal.flush;
                    due = Some(now);
                }
                if due.is_none() {
                    pending_since = None;
                }
            }
            Err(None) => {
                if webdav.control_busy() {
                    continue;
                }
                let current = Instant::now() >= check_current;
                let report = if current {
                    sync_current_reading(&webdav, &store, &settings, &mut |_| {}).await?
                } else {
                    sync_changed_reading(&webdav, &store, &settings, &mut |_| {}).await?
                };
                super::changes::publish(&webdav, false).await?;
                if report.updated_progress > 0 || report.merged_annotations > 0 {
                    if let Ok(mut sink) = sink.lock() {
                        sink(SyncProgress::Stage {
                            stage: SyncStage::ReadingApplied,
                            completed: report.updated_progress as u64,
                            total: report.merged_annotations as u64,
                        });
                    }
                }
                urgent.updated_progress += report.updated_progress;
                urgent.merged_annotations += report.merged_annotations;
                if current {
                    last_current_check = Instant::now();
                    check_current = last_current_check + std::time::Duration::from_secs(60);
                } else {
                    due = None;
                    pending_since = None;
                }
            }
        }
    }
}

async fn run_sync_inner<F>(
    settings: SyncSettings,
    password: String,
    local_books: Vec<LocalSyncBook>,
    mode: SyncMode,
    mut progress: F,
) -> SyncResult<SyncReport>
where
    F: FnMut(SyncProgress),
{
    let store = SyncStore::open_default(settings.device_id.clone())?;
    let cache_dir = download_cache_dir()?;
    let webdav = WebDavClient::new(&settings, password)?
        .with_store(store.clone(), super::account_key(&settings));
    if crate::environment::portable_machine().is_some() && mode != SyncMode::Statistics {
        let config = crate::environment::paths()
            .ok_or_else(|| io::Error::other("Missing portable configuration"))?
            .config;
        let previous = super::portable::previous_devices(&config, &settings.device_id)?;
        sync_portable_previous_devices(&webdav, &store, &settings, previous).await?;
    }
    let device = settings.device_id.clone();
    if mode == SyncMode::Current {
        let report = sync_current_reading(&webdav, &store, &settings, &mut progress).await?;
        super::changes::publish(&webdav, false).await?;
        return Ok(report);
    }
    if mode == SyncMode::Statistics {
        progress(SyncProgress::Stage {
            stage: SyncStage::Statistics,
            completed: 0,
            total: 0,
        });
        crate::statistics::sync(&webdav, &device).await?;
        return Ok(SyncReport::default());
    }
    if mode == SyncMode::Reading {
        let report = sync_changed_reading(&webdav, &store, &settings, &mut progress).await?;
        super::changes::publish(&webdav, false).await?;
        return Ok(report);
    }
    if mode == SyncMode::Derived {
        let mut report = sync_changed_reading(&webdav, &store, &settings, &mut progress).await?;
        super::changes::publish(&webdav, false).await?;
        let ids = local_books
            .into_iter()
            .map(|book| book.id)
            .collect::<Vec<_>>();
        let client = webdav.clone();
        let ids =
            tokio::task::spawn_blocking(move || super::derived::pending_book_ids(&client, ids))
                .await??;
        if ids.is_empty() {
            super::changes::publish(&webdav, false).await?;
            return Ok(report);
        }
        let directory = cache_dir.join("derived");
        let mut data = prepare_derived_data(&webdav, ids, &directory, |stage, completed, total| {
            progress(SyncProgress::Stage {
                stage,
                completed,
                total,
            });
        })
        .await?;
        report.derived_operations = data.operation_count();
        let uploads = data.upload_bytes();
        let downloads = data.download_bytes();
        data.execute(
            &webdav,
            &directory,
            SyncStage::Uploading,
            0,
            uploads,
            &mut progress,
        )
        .await?;
        super::changes::publish(&webdav, false).await?;
        data.execute(
            &webdav,
            &directory,
            SyncStage::Downloading,
            0,
            downloads,
            &mut progress,
        )
        .await?;
        super::changes::publish(&webdav, false).await?;
        return Ok(report);
    }
    let mut report = run_sync_with_client(
        settings,
        local_books,
        store,
        cache_dir,
        webdav.clone(),
        &mut progress,
    )
    .await?;
    let statistics = async {
        if crate::statistics::sync_due(
            &webdav,
            matches!(
                mode,
                SyncMode::Full {
                    force_statistics: true
                }
            ),
        )? {
            progress(SyncProgress::Stage {
                stage: SyncStage::Statistics,
                completed: 0,
                total: 0,
            });
            crate::statistics::sync(&webdav, &device).await?;
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    }
    .await;
    if let Err(error) = statistics {
        report.statistics_rate_limit = error
            .downcast_ref::<super::RateLimited>()
            .map(|limit| limit.retry_after);
        report.statistics_error = Some(super::format_error_chain(error.as_ref()));
    }
    Ok(report)
}

/// Flush pending changes under their original actor, with their original HLC
/// and vector clocks. Moving a profile must not turn old notes into new edits.
async fn sync_portable_previous_devices(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    previous: Vec<String>,
) -> SyncResult<()> {
    for device in previous {
        let previous_store = SyncStore::open_at(store.path().into(), device.clone())?;
        let mut previous_settings = settings.clone();
        previous_settings.device_id = device;
        let account = super::account_key(&previous_settings);
        for (book, _, _) in previous_store.pending_reading(&account)? {
            validate_book_id(&book)?;
            let revision =
                push_reading_state(webdav, &previous_store, &previous_settings, &book).await?;
            previous_store.acknowledge_reading(&account, &book, revision)?;
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
async fn run_sync_with_store<F>(
    settings: SyncSettings,
    password: String,
    local_books: Vec<LocalSyncBook>,
    store: SyncStore,
    download_cache_dir: PathBuf,
    progress: F,
) -> SyncResult<SyncReport>
where
    F: FnMut(SyncProgress),
{
    let webdav = WebDavClient::new(&settings, password)?
        .with_store(store.clone(), super::account_key(&settings));
    run_sync_with_client(
        settings,
        local_books,
        store,
        download_cache_dir,
        webdav,
        progress,
    )
    .await
}

async fn run_sync_with_client<F>(
    settings: SyncSettings,
    local_books: Vec<LocalSyncBook>,
    store: SyncStore,
    download_cache_dir: PathBuf,
    webdav: WebDavClient,
    mut progress: F,
) -> SyncResult<SyncReport>
where
    F: FnMut(SyncProgress),
{
    settings.validate()?;
    progress(SyncProgress::Stage {
        stage: SyncStage::Preparing,
        completed: 0,
        total: 0,
    });
    // Reading changes are small and must not wait behind an OCR archive or library scan.
    let mut report = sync_current_reading(&webdav, &store, &settings, &mut progress).await?;
    let pending = sync_changed_reading(&webdav, &store, &settings, &mut progress).await?;
    report.updated_progress += pending.updated_progress;
    report.merged_annotations += pending.merged_annotations;
    super::changes::publish(&webdav, false).await?;
    webdav.ensure_base_layout().await?;
    if webdav.get_optional("protocol.json").await?.is_none() {
        webdav
            .put_immutable(
                "protocol.json",
                serde_json::to_vec_pretty(&ProtocolDocument {
                    version: PROTOCOL_VERSION,
                    protocol: "rebook-webdav".into(),
                })?,
                "application/json",
            )
            .await?;
    }

    let (local_by_id, pending_uploads) =
        prepare_local_books(&webdav, &store, local_books, &mut progress).await?;
    progress(SyncProgress::Stage {
        stage: SyncStage::Discovering,
        completed: 0,
        total: 0,
    });
    let (remote_book_ids, mut devices, remote_groups, remote_assignments, remote_to_read) =
        discover_remote_books(&webdav).await?;
    store.merge_remote_book_groups(&remote_groups, &remote_assignments)?;
    store.merge_remote_to_read(&remote_to_read)?;
    devices.insert(settings.device_id.clone());
    let mut all_book_ids = remote_book_ids.clone();
    all_book_ids.extend(local_by_id.keys().cloned());
    let mut change_plan = super::changes::Plan::prepare(&webdav, devices, &all_book_ids).await?;
    change_plan.derived.extend(super::derived::pending_book_ids(
        &webdav,
        all_book_ids.iter().cloned().collect(),
    )?);
    // Make original books useful before scanning OCR/PDF archives for the
    // whole library. Immutable manifests and per-book checkpoints survive retries.
    let activity = store.progress_activity_times()?;
    let active = store.wake().snapshot().active;
    let mut pending_uploads = pending_uploads;
    pending_uploads.sort_by_key(|(_, book)| {
        std::cmp::Reverse((
            active.as_ref() == Some(&book.id),
            activity.get(&book.id).copied().unwrap_or(0),
            book.added_at,
        ))
    });
    super::changes::update_priorities(&webdav, &local_by_id)?;
    store.merge_activity_times(
        &change_plan
            .recent
            .iter()
            .map(|(book, (at, _))| (book.clone(), *at))
            .collect(),
    )?;
    let upload_total = pending_uploads.iter().map(|(size, _)| *size).sum();
    upload_books(
        &webdav,
        pending_uploads,
        upload_total,
        &mut report,
        &mut progress,
    )
    .await?;
    super::changes::publish(&webdav, false).await?;
    publish_device_library(&webdav, &store, &settings, &local_by_id).await?;
    download_in_batches(
        &webdav,
        &store,
        &settings,
        &local_by_id,
        &remote_book_ids,
        &download_cache_dir,
        &change_plan,
        &mut report,
        &mut progress,
    )
    .await?;
    sync_reading_data(
        &webdav,
        &store,
        &settings,
        change_plan.reading.clone(),
        Some(&change_plan),
        &mut report,
        &mut progress,
    )
    .await?;
    for book_id in &change_plan.derived {
        let mut derived = prepare_derived_data(
            &webdav,
            std::iter::once(book_id.clone()),
            &download_cache_dir.join("derived"),
            |stage, completed, total| {
                progress(SyncProgress::Stage {
                    stage,
                    completed,
                    total,
                });
            },
        )
        .await?;
        report.derived_operations += derived.operation_count();
        let cache = download_cache_dir.join("derived");
        derived
            .execute(
                &webdav,
                &cache,
                SyncStage::Uploading,
                0,
                derived.upload_bytes(),
                &mut progress,
            )
            .await?;
        derived
            .execute(
                &webdav,
                &cache,
                SyncStage::Downloading,
                0,
                derived.download_bytes(),
                &mut progress,
            )
            .await?;
        change_plan.checkpoint(&webdav, book_id, true)?;
    }
    download_pending_covers(&webdav, &all_book_ids, &mut progress).await?;
    super::changes::publish(&webdav, true).await?;
    change_plan.acknowledge(&webdav)?;

    Ok(report)
}

async fn prepare_local_books<F>(
    webdav: &WebDavClient,
    store: &SyncStore,
    local_books: Vec<LocalSyncBook>,
    progress: &mut F,
) -> SyncResult<(BTreeMap<String, LocalSyncBook>, Vec<(u64, LocalSyncBook)>)>
where
    F: FnMut(SyncProgress),
{
    let mut local_by_id = BTreeMap::new();
    let books_with_lengths = local_books
        .into_iter()
        .map(|book| Ok((fs::metadata(&book.path)?.len(), book)))
        .collect::<io::Result<Vec<_>>>()?;
    let total = books_with_lengths.len() as u64;
    progress(SyncProgress::Stage {
        stage: SyncStage::Checking,
        completed: 0,
        total,
    });
    let mut completed = 0_u64;
    let mut pending_uploads = Vec::new();
    for (content_length, book) in books_with_lengths {
        validate_book_id(&book.id)?;
        if store.is_locally_removed(&book.id)? {
            completed += 1;
            progress(SyncProgress::Stage {
                stage: SyncStage::Checking,
                completed,
                total,
            });
            continue;
        }
        store.register_book_if_missing(&book.id)?;
        if !remote_book_exists(webdav, &book, content_length).await? {
            pending_uploads.push((content_length, book.clone()));
        }
        completed += 1;
        local_by_id.insert(book.id.clone(), book);
        progress(SyncProgress::Stage {
            stage: SyncStage::Checking,
            completed,
            total,
        });
    }
    Ok((local_by_id, pending_uploads))
}

async fn upload_books(
    webdav: &WebDavClient,
    pending_uploads: Vec<(u64, LocalSyncBook)>,
    upload_total: u64,
    report: &mut SyncReport,
    progress: &mut impl FnMut(SyncProgress),
) -> SyncResult<()> {
    if upload_total > 0 {
        let books_total = pending_uploads.len() as u64;
        progress(SyncProgress::Stage {
            stage: SyncStage::UploadingBooks,
            completed: 0,
            total: books_total,
        });
        progress(SyncProgress::Stage {
            stage: SyncStage::Uploading,
            completed: 0,
            total: upload_total,
        });
        let mut uploaded_bytes = 0_u64;
        for (index, (content_length, book)) in pending_uploads.into_iter().enumerate() {
            if upload_new_book(webdav, &book, content_length, |sent| {
                progress(SyncProgress::Stage {
                    stage: SyncStage::Uploading,
                    completed: uploaded_bytes
                        .saturating_add(sent.min(content_length.saturating_sub(1))),
                    total: upload_total,
                });
            })
            .await?
            {
                report.uploaded_books += 1;
            }
            uploaded_bytes = uploaded_bytes.saturating_add(content_length);
            progress(SyncProgress::Stage {
                stage: SyncStage::Uploading,
                completed: uploaded_bytes,
                total: upload_total,
            });
            progress(SyncProgress::Stage {
                stage: SyncStage::UploadingBooks,
                completed: index as u64 + 1,
                total: books_total,
            });
        }
    }
    Ok(())
}

async fn publish_device_library(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    local_by_id: &BTreeMap<String, LocalSyncBook>,
) -> SyncResult<()> {
    let local_ids = local_by_id.keys().cloned().collect::<Vec<_>>();
    let path = format!("library/devices/{}.json", settings.device_id);
    let books = store.membership_entries(&local_ids)?;
    let groups = store.all_book_group_states()?;
    let book_groups = store.book_group_assignments()?;
    let to_read = store.to_read_states()?;
    if let Some(remote) = webdav.get_optional(&path).await? {
        let previous: DeviceLibrary = serde_json::from_slice(&remote.bytes)?;
        if previous.version == PROTOCOL_VERSION
            && previous.device_id == settings.device_id
            && previous.device_name == settings.device_name
            && previous.books == books
            && previous.groups == groups
            && previous.book_groups == book_groups
            && previous.to_read == to_read
        {
            return Ok(());
        }
    }
    let library = DeviceLibrary {
        version: PROTOCOL_VERSION,
        device_id: settings.device_id.clone(),
        device_name: settings.device_name.clone(),
        updated_at: store.tick()?,
        books,
        groups,
        book_groups,
        to_read,
    };
    webdav.put_mutable_json(&path, &library).await
}

async fn prepare_downloads<F>(
    webdav: &WebDavClient,
    store: &SyncStore,
    local_by_id: &BTreeMap<String, LocalSyncBook>,
    remote_book_ids: &BTreeSet<String>,
    cache_dir: &Path,
    progress: &mut F,
) -> SyncResult<Vec<(String, BookManifest)>>
where
    F: FnMut(SyncProgress),
{
    fs::create_dir_all(cache_dir)?;
    for book_id in local_by_id.keys() {
        fs::remove_file(partial_download_path(cache_dir, book_id)).ok();
    }
    let mut missing = Vec::new();
    for book_id in remote_book_ids {
        if !local_by_id.contains_key(book_id) && !store.is_locally_removed(book_id)? {
            missing.push(book_id.clone());
        }
    }
    let mut manifests = Vec::with_capacity(missing.len());
    let manifest_total = missing.len() as u64;
    progress(SyncProgress::Stage {
        stage: SyncStage::PreparingDownload,
        completed: 0,
        total: manifest_total,
    });
    for book_id in missing {
        manifests.push((book_id.clone(), download_manifest(webdav, &book_id).await?));
        progress(SyncProgress::Stage {
            stage: SyncStage::PreparingDownload,
            completed: manifests.len() as u64,
            total: manifest_total,
        });
    }

    Ok(manifests)
}

async fn download_books(
    webdav: &WebDavClient,
    manifests: Vec<(String, BookManifest)>,
    cache_dir: &Path,
    total: u64,
    context: Option<&DownloadContext<'_>>,
    report: &mut SyncReport,
    progress: &mut impl FnMut(SyncProgress),
) -> SyncResult<()> {
    let book_count = manifests.len() as u64;
    let mut partial_lengths = BTreeMap::new();
    let mut completed = 0_u64;
    for (book_id, manifest) in &manifests {
        let path = partial_download_path(cache_dir, book_id);
        let length = valid_partial_length(&path, manifest.content_length)?
            .min(manifest.content_length.saturating_sub(1));
        completed = completed.saturating_add(length);
        partial_lengths.insert(book_id.clone(), length);
    }
    progress(SyncProgress::Stage {
        stage: SyncStage::Downloading,
        completed,
        total,
    });
    for (index, (book_id, manifest)) in manifests.into_iter().enumerate() {
        let content_length = manifest.content_length;
        let cache_path = partial_download_path(cache_dir, &book_id);
        let mut current_length = partial_lengths.get(&book_id).copied().unwrap_or_default();
        let book = download_book(webdav, &book_id, manifest, &cache_path, |downloaded| {
            let downloaded = downloaded.min(content_length.saturating_sub(1));
            completed = completed
                .saturating_sub(current_length)
                .saturating_add(downloaded);
            current_length = downloaded;
            progress(SyncProgress::Stage {
                stage: SyncStage::Downloading,
                completed,
                total,
            });
        })
        .await?;
        completed = completed
            .saturating_sub(current_length)
            .saturating_add(content_length);
        if let Some(ctx) = context {
            if ctx.plan.reading.contains(&book_id)
                && !ctx.plan.completed(webdav, &book_id, false)?
            {
                sync_reading_data(
                    webdav,
                    ctx.store,
                    ctx.settings,
                    BTreeSet::from([book_id.clone()]),
                    Some(ctx.plan),
                    report,
                    progress,
                )
                .await?;
            }
        }
        report.downloaded_books += 1;
        let books_completed = context.map_or(index as u64 + 1, |ctx| ctx.offset + index as u64 + 1);
        let books_total = context.map_or(book_count, |ctx| ctx.total);
        progress(SyncProgress::Downloaded {
            book: Box::new(book),
            books_completed,
            books_total,
            cache_path,
            completed,
            total,
        });
    }
    Ok(())
}

async fn push_reading_state(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    book_id: &str,
) -> SyncResult<u64> {
    let _transaction = webdav.control_transaction();
    let (revision, state) = store.reading_snapshot(book_id)?;
    webdav
        .put_mutable_json(
            &format!("state/{book_id}/devices/{}.json", settings.device_id),
            &state,
        )
        .await?;
    super::changes::record(webdav, book_id, false)?;
    Ok(revision)
}

async fn merge_remote_reading(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    book_id: &str,
    files: Vec<String>,
    report: &mut SyncReport,
) -> SyncResult<()> {
    for file in files {
        if file == format!("{}.json", settings.device_id) {
            continue;
        }
        let path = format!("state/{book_id}/devices/{file}");
        let Some(object) = webdav.get_optional(&path).await? else {
            continue;
        };
        let digest = format!("{:x}", Sha256::digest(&object.bytes));
        let key = format!("applied:{path}");
        if webdav.cache_get(&key)?.as_deref() == Some(digest.as_bytes()) {
            continue;
        }
        let remote: DeviceBookState = serde_json::from_slice(&object.bytes)?;
        validate_state(&remote, book_id)?;
        if let Some(progress) = &remote.progress
            && store.merge_progress(progress)?
        {
            report.updated_progress += 1;
        }
        report.merged_annotations += store.merge_annotations(&remote.annotations)?;
        webdav.cache_set(&key, digest.as_bytes())?;
    }
    Ok(())
}

async fn sync_current_reading(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    progress: &mut impl FnMut(SyncProgress),
) -> SyncResult<SyncReport> {
    let mut report = SyncReport::default();
    let Some(book) = store.wake().snapshot().active else {
        return Ok(report);
    };
    validate_book_id(&book)?;
    let files = webdav
        .list_json_files(&format!("state/{book}/devices/"))
        .await?;
    merge_remote_reading(webdav, store, settings, &book, files, &mut report).await?;
    if store
        .pending_reading(&super::account_key(settings))?
        .iter()
        .any(|(id, _, _)| id == &book)
    {
        let revision = push_reading_state(webdav, store, settings, &book).await?;
        store.acknowledge_reading(&super::account_key(settings), &book, revision)?;
    }
    progress(SyncProgress::Stage {
        stage: SyncStage::ReadingData,
        completed: 1,
        total: 1,
    });
    notify_reading_applied(&report, progress);
    Ok(report)
}

fn notify_reading_applied(report: &SyncReport, progress: &mut impl FnMut(SyncProgress)) {
    if report.updated_progress > 0 || report.merged_annotations > 0 {
        progress(SyncProgress::Stage {
            stage: SyncStage::ReadingApplied,
            completed: report.updated_progress as u64,
            total: report.merged_annotations as u64,
        });
    }
}

async fn sync_changed_reading(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    progress: &mut impl FnMut(SyncProgress),
) -> SyncResult<SyncReport> {
    let pending = store.pending_reading(&super::account_key(settings))?;
    let mut report = SyncReport::default();
    let total = pending.len() as u64;
    if total > 0 {
        progress(SyncProgress::Stage {
            stage: SyncStage::ReadingData,
            completed: 0,
            total,
        });
    }
    for (index, (book_id, _, _)) in pending.into_iter().enumerate() {
        validate_book_id(&book_id)?;
        let files = webdav
            .list_json_files(&format!("state/{book_id}/devices/"))
            .await?;
        merge_remote_reading(webdav, store, settings, &book_id, files, &mut report).await?;
        let revision = push_reading_state(webdav, store, settings, &book_id).await?;
        store.acknowledge_reading(&super::account_key(settings), &book_id, revision)?;
        progress(SyncProgress::Stage {
            stage: SyncStage::ReadingData,
            completed: (index + 1) as u64,
            total,
        });
    }
    notify_reading_applied(&report, progress);
    Ok(report)
}

async fn sync_reading_data<F>(
    webdav: &WebDavClient,
    store: &SyncStore,
    settings: &SyncSettings,
    all_book_ids: BTreeSet<String>,
    plan: Option<&super::changes::Plan>,
    report: &mut SyncReport,
    progress: &mut F,
) -> SyncResult<()>
where
    F: FnMut(SyncProgress),
{
    let pending = store
        .pending_reading(&super::account_key(settings))?
        .into_iter()
        .map(|(id, _, _)| id)
        .collect::<BTreeSet<_>>();
    let total = all_book_ids.len() as u64;
    progress(SyncProgress::Stage {
        stage: SyncStage::ReadingData,
        completed: 0,
        total,
    });
    for (index, book_id) in all_book_ids.into_iter().enumerate() {
        validate_book_id(&book_id)?;
        if !pending.contains(&book_id)
            && let Some(plan) = plan
            && plan.completed(webdav, &book_id, false)?
        {
            continue;
        }
        let files = webdav
            .list_json_files(&format!("state/{book_id}/devices/"))
            .await?;
        let own_file = format!("{}.json", settings.device_id);
        let missing = !files.contains(&own_file);
        if missing {
            webdav.invalidate_object(&format!("state/{book_id}/devices/{own_file}"))?;
        }
        let repair_local = if missing && !pending.contains(&book_id) {
            let (_, snapshot) = store.reading_snapshot(&book_id)?;
            snapshot.progress.is_some() || !snapshot.annotations.is_empty()
        } else {
            false
        };
        let uploaded = if pending.contains(&book_id) || repair_local {
            Some(push_reading_state(webdav, store, settings, &book_id).await?)
        } else {
            None
        };
        merge_remote_reading(webdav, store, settings, &book_id, files, report).await?;
        if let Some(revision) = uploaded {
            store.acknowledge_reading(&super::account_key(settings), &book_id, revision)?;
        }
        if let Some(plan) = plan {
            plan.checkpoint(webdav, &book_id, false)?;
        }
        progress(SyncProgress::Stage {
            stage: SyncStage::ReadingData,
            completed: (index + 1) as u64,
            total,
        });
    }
    Ok(())
}

async fn remote_book_exists(
    webdav: &WebDavClient,
    book: &LocalSyncBook,
    content_length: u64,
) -> SyncResult<bool> {
    let directory = format!("books/{}/", book.id);
    webdav.ensure_collection(&directory).await?;
    let manifest_path = format!("{directory}manifest.json");
    let key = format!("manifest-verified:{manifest_path}");
    let cached = if super::changes::fresh(webdav, &key)? {
        webdav.cached_object(&manifest_path)?
    } else {
        None
    };
    let fetched = cached.is_none();
    let object = match cached {
        Some(object) => Some(object),
        None => webdav.get_optional(&manifest_path).await?,
    };
    if let Some(object) = object {
        let manifest: BookManifest = serde_json::from_slice(&object.bytes)?;
        validate_manifest(&manifest, &book.id)?;
        if manifest.content_length != content_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("远端书籍清单与本地文件大小不一致：{}", book.file_name),
            )
            .into());
        }
        if fetched {
            webdav.cache_set(&key, &super::rate_limit::now_ms().to_le_bytes())?;
        }
        return Ok(true);
    }
    Ok(false)
}

async fn upload_new_book(
    webdav: &WebDavClient,
    book: &LocalSyncBook,
    content_length: u64,
    progress: impl FnMut(u64),
) -> SyncResult<bool> {
    let extension = storage_extension(&book.path, &book.file_name)?;
    let directory = format!("books/{}/", book.id);
    let content_path = format!("{directory}content.{extension}");
    let manifest_path = format!("{directory}manifest.json");
    let content = fs::read(&book.path)?;
    let digest = format!("{:x}", Sha256::digest(&content));
    if digest != book.id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("本地书籍内容校验失败：{}", book.file_name),
        )
        .into());
    }
    let uploaded = webdav
        .put_immutable_with_progress(&content_path, content, "application/octet-stream", progress)
        .await?;
    let cover_path = if let Some(local_cover) = &book.cover_path {
        let path = format!("{directory}cover.bin");
        webdav
            .put_immutable(&path, fs::read(local_cover)?, "application/octet-stream")
            .await?;
        Some(path)
    } else {
        None
    };
    let manifest = BookManifest {
        version: PROTOCOL_VERSION,
        book_id: book.id.clone(),
        title: book.title.clone(),
        authors: book.authors.clone(),
        file_name: book.file_name.clone(),
        content_path,
        content_sha256: book.id.clone(),
        content_length,
        cover_path,
        added_at: book.added_at,
    };
    webdav
        .put_immutable(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest)?,
            "application/json",
        )
        .await?;
    Ok(uploaded)
}

async fn discover_remote_books(
    webdav: &WebDavClient,
) -> SyncResult<(
    BTreeSet<String>,
    BTreeSet<String>,
    Vec<super::protocol::BookGroupState>,
    Vec<super::protocol::BookGroupAssignment>,
    Vec<super::protocol::ToReadState>,
)> {
    let mut books = BTreeSet::new();
    let mut devices = BTreeSet::new();
    let mut groups = Vec::new();
    let mut assignments = Vec::new();
    let mut to_read = Vec::new();
    for file_name in webdav.list_json_files("library/devices/").await? {
        let Some(object) = webdav
            .get_optional(&format!("library/devices/{file_name}"))
            .await?
        else {
            continue;
        };
        let library: DeviceLibrary = serde_json::from_slice(&object.bytes)?;
        if library.version != PROTOCOL_VERSION || library.device_id.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "远端书架清单版本或设备标识无效",
            )
            .into());
        }
        devices.insert(library.device_id);
        for entry in library.books {
            validate_book_id(&entry.book_id)?;
            if entry.present {
                books.insert(entry.book_id);
            }
        }
        groups.extend(library.groups);
        assignments.extend(library.book_groups);
        to_read.extend(library.to_read);
    }
    Ok((books, devices, groups, assignments, to_read))
}

async fn download_manifest(webdav: &WebDavClient, book_id: &str) -> SyncResult<BookManifest> {
    validate_book_id(book_id)?;
    let manifest_path = format!("books/{book_id}/manifest.json");
    let cached = webdav.cached_object(&manifest_path)?;
    let fetched = cached.is_none();
    let manifest_object = match cached {
        Some(object) => object,
        None => webdav
            .get_optional(&manifest_path)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, manifest_path.clone()))?,
    };
    let manifest: BookManifest = serde_json::from_slice(&manifest_object.bytes)?;
    validate_manifest(&manifest, book_id)?;
    if fetched {
        webdav.cache_set(
            &format!("manifest-verified:{manifest_path}"),
            &super::rate_limit::now_ms().to_le_bytes(),
        )?;
    }
    Ok(manifest)
}

async fn download_book(
    webdav: &WebDavClient,
    book_id: &str,
    manifest: BookManifest,
    cache_path: &Path,
    progress: impl FnMut(u64),
) -> SyncResult<RemoteLibraryBook> {
    if !webdav
        .download_to_file(
            &manifest.content_path,
            cache_path,
            manifest.content_length,
            progress,
        )
        .await?
    {
        return Err(io::Error::new(io::ErrorKind::NotFound, manifest.content_path.clone()).into());
    }
    let content = fs::read(cache_path)?;
    if u64::try_from(content.len()).unwrap_or(u64::MAX) != manifest.content_length
        || format!("{:x}", Sha256::digest(&content)) != manifest.content_sha256
    {
        fs::remove_file(cache_path).ok();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("远端书籍内容校验失败：{book_id}"),
        )
        .into());
    }
    let cover = if let Some(path) = &manifest.cover_path {
        let cached = webdav.cached_object(path)?.map(|object| object.bytes);
        let intrinsic = || {
            rebook_formats::open_bytes(content.clone(), &manifest.file_name)
                .ok()
                .and_then(|book| book.cover_bytes().map(<[u8]>::to_vec))
        };
        let cover = cached.or_else(intrinsic);
        if cover.is_none() {
            webdav.cache_set(&pending_cover_key(book_id), path.as_bytes())?;
        }
        cover
    } else {
        None
    };
    Ok(RemoteLibraryBook {
        id: manifest.book_id,
        title: manifest.title,
        authors: manifest.authors,
        file_name: manifest.file_name,
        content_sha256: manifest.content_sha256,
        added_at: manifest.added_at,
        content,
        cover,
    })
}

fn download_cache_dir() -> SyncResult<PathBuf> {
    let project = crate::environment::paths().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Unable to determine the WebDAV download cache directory",
        )
    })?;
    Ok(project.cache_dir().join("sync-downloads-v1"))
}

fn partial_download_path(cache_dir: &Path, book_id: &str) -> PathBuf {
    cache_dir.join(format!("{book_id}.part"))
}

fn valid_partial_length(path: &Path, expected_length: u64) -> io::Result<u64> {
    let length = fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    if length <= expected_length {
        return Ok(length);
    }
    fs::remove_file(path)?;
    Ok(0)
}

fn validate_manifest(manifest: &BookManifest, expected_book_id: &str) -> SyncResult<()> {
    validate_book_id(&manifest.book_id)?;
    if manifest.version != PROTOCOL_VERSION
        || manifest.book_id != expected_book_id
        || manifest.content_sha256 != expected_book_id
    {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "远端书籍清单与内容标识不一致").into(),
        );
    }
    let content_prefix = format!("books/{expected_book_id}/content.");
    if !manifest.content_path.starts_with(&content_prefix)
        || manifest.content_path[content_prefix.len()..]
            .chars()
            .any(|character| !character.is_ascii_alphanumeric())
        || manifest
            .cover_path
            .as_ref()
            .is_some_and(|path| path != &format!("books/{expected_book_id}/cover.bin"))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "远端书籍清单包含非法路径").into());
    }
    Ok(())
}

fn validate_state(state: &DeviceBookState, expected_book_id: &str) -> SyncResult<()> {
    if state.version != PROTOCOL_VERSION
        || state.book_id != expected_book_id
        || state.device_id.trim().is_empty()
        || state
            .progress
            .as_ref()
            .is_some_and(|progress| progress.locator.publication_id.as_str() != expected_book_id)
        || state
            .annotations
            .iter()
            .any(|annotation| annotation.book_id != expected_book_id)
    {
        return Err(
            io::Error::new(io::ErrorKind::InvalidData, "远端阅读状态与书籍标识不一致").into(),
        );
    }
    Ok(())
}

pub(super) fn validate_book_id(book_id: &str) -> SyncResult<()> {
    if book_id.len() != 64
        || book_id
            .bytes()
            .any(|byte| !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "书籍内容哈希无效").into());
    }
    Ok(())
}

fn storage_extension(path: &std::path::Path, file_name: &str) -> SyncResult<String> {
    let extension = path
        .extension()
        .or_else(|| std::path::Path::new(file_name).extension())
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|value| {
            !value.is_empty()
                && value
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "书籍扩展名无效"))?;
    Ok(extension)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;
    use uuid::Uuid;

    type FakeObjects = Arc<Mutex<HashMap<String, (Vec<u8>, String)>>>;

    #[test]
    fn portable_move_flushes_previous_actor_without_retimestamping_or_losing_failed_uploads() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let settings = test_settings(server.base_url(), "New computer");
        let old_device = Uuid::new_v4().to_string();
        let database = test_database("portable-move");
        let old = SyncStore::open_at(database.clone(), old_device.clone()).unwrap();
        let id = "c".repeat(64);
        old.save_progress(&id, &reading_locator(&id, 0.37)).unwrap();
        let start = rebook_publication::SourceAnchor {
            spine: rebook_publication::SpineItemId::new("chapter").unwrap(),
            node: "p".into(),
            text_offset: 0,
        };
        let mut end = start.clone();
        end.text_offset = 5;
        old.create_annotation(
            "note".into(),
            id.clone(),
            vec![rebook_publication::SourceRange { start, end }],
            "quote".into(),
            Some("unsent note".into()),
            1,
        )
        .unwrap();
        let (_, before) = old.reading_snapshot(&id).unwrap();
        let current = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(current.clone(), super::super::account_key(&settings));
        let mut previous_settings = settings.clone();
        previous_settings.device_id = old_device.clone();
        let account = super::super::account_key(&previous_settings);
        server.fail_next_put.store(true, Ordering::Relaxed);
        assert!(
            runtime
                .block_on(sync_portable_previous_devices(
                    &client,
                    &current,
                    &settings,
                    vec![old_device.clone()]
                ))
                .is_err()
        );
        assert_eq!(old.pending_reading(&account).unwrap().len(), 1);
        runtime
            .block_on(sync_portable_previous_devices(
                &client,
                &current,
                &settings,
                vec![old_device.clone()],
            ))
            .unwrap();
        assert!(old.pending_reading(&account).unwrap().is_empty());
        let path = format!("/dav/Rebook/v1/state/{id}/devices/{old_device}.json");
        let objects = server.objects.lock().unwrap();
        let uploaded: DeviceBookState =
            serde_json::from_slice(&objects.get(&path).unwrap().0).unwrap();
        assert_eq!(uploaded.device_id, old_device);
        assert_eq!(uploaded.progress, before.progress);
        assert_eq!(uploaded.annotations, before.annotations);
        assert!(
            !objects
                .keys()
                .any(|path| path.ends_with(&format!("{}.json", settings.device_id)))
        );
        drop(objects);
        server.stop();
        drop(old);
        drop(current);
        let _ = fs::remove_file(database);
    }

    #[test]
    fn bootstrap_prioritizes_recent_reading_before_scanning_later_batches_and_resumes_after_429() {
        let server = FakeWebDav::start();
        let settings = test_settings(server.base_url(), "Bootstrap receiver");
        let directory = test_download_cache("bootstrap-429");
        fs::create_dir_all(&directory).unwrap();
        let store = SyncStore::open_at(directory.join("state.sqlite3"), settings.device_id.clone())
            .unwrap();
        let peer = Uuid::new_v4().to_string();
        let timestamp = super::super::protocol::HybridTimestamp {
            wall_time_ms: 0,
            counter: 0,
            device_id: peer.clone(),
        };
        let mut ids = Vec::new();
        for i in 0..11 {
            let content = format!("bootstrap unique {} {i}", settings.device_id).into_bytes();
            let id = format!("{:x}", Sha256::digest(&content));
            let manifest = BookManifest {
                version: PROTOCOL_VERSION,
                book_id: id.clone(),
                title: format!("Book {i}"),
                authors: vec![],
                file_name: "book.pdf".into(),
                content_path: format!("books/{id}/content.pdf"),
                content_sha256: id.clone(),
                content_length: content.len() as u64,
                cover_path: None,
                added_at: 0,
            };
            let mut objects = server.objects.lock().unwrap();
            objects.insert(
                format!("/dav/Rebook/v1/books/{id}/manifest.json"),
                (
                    serde_json::to_vec(&manifest).unwrap(),
                    format!("\"manifest-{i}\""),
                ),
            );
            objects.insert(
                format!("/dav/Rebook/v1/{}", manifest.content_path),
                (content, format!("\"content-{i}\"")),
            );
            ids.push(id);
        }
        ids.sort();
        let catalog = DeviceLibrary {
            version: PROTOCOL_VERSION,
            device_id: peer.clone(),
            device_name: "Peer".into(),
            updated_at: timestamp.clone(),
            books: ids
                .iter()
                .map(|id| super::super::protocol::DeviceBookEntry {
                    book_id: id.clone(),
                    present: true,
                    changed_at: timestamp.clone(),
                })
                .collect(),
            groups: Vec::new(),
            book_groups: Vec::new(),
            to_read: Vec::new(),
        };
        server.objects.lock().unwrap().insert(
            format!("/dav/Rebook/v1/library/devices/{peer}.json"),
            (serde_json::to_vec(&catalog).unwrap(), "\"catalog\"".into()),
        );
        let hints=ids.iter().enumerate().map(|(i,id)|(id.clone(),serde_json::json!({
            "reading":null,"derived":null,"last_read":if i<3 {0}else{1000+i},"added_at":i
        }))).collect::<BTreeMap<_,_>>();
        let index = serde_json::json!({"version":1,"device":peer,"books":hints});
        // The currently requested book wins, followed by last reading activity;
        // never-read books use their added time instead of size or hash order.
        let active = ids.remove(0);
        store.wake().active(Some(active.clone()));
        ids.reverse();
        ids.insert(0, active);
        server.objects.lock().unwrap().insert(
            format!("/dav/Rebook/v1/library/changes/{peer}.json"),
            (serde_json::to_vec(&index).unwrap(), "\"index\"".into()),
        );
        let stopped_path = format!("books/{}/manifest.json", ids[8]);
        server.fail_get_once(stopped_path, 429);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut local = Vec::new();
        let mut visible = Vec::new();
        let mut first_request_count = 0;
        let first = runtime.block_on(run_sync_with_store(
            settings.clone(),
            "secret".into(),
            vec![],
            store.clone(),
            directory.join("downloads"),
            |event| {
                if let SyncProgress::Downloaded {
                    book,
                    books_completed,
                    books_total,
                    ..
                } = event
                {
                    if visible.is_empty() {
                        first_request_count = server
                            .requests
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|(m, p, _)| m == "GET" && p.ends_with("/manifest.json"))
                            .count();
                    }
                    assert_eq!(books_total, 11);
                    assert_eq!(books_completed, visible.len() as u64 + 1);
                    let path = directory.join(format!("{}.pdf", book.id));
                    fs::write(&path, &book.content).unwrap();
                    local.push(LocalSyncBook {
                        id: book.id.clone(),
                        title: book.title.clone(),
                        authors: book.authors.clone(),
                        file_name: book.file_name.clone(),
                        path,
                        cover_path: None,
                        added_at: book.added_at,
                    });
                    visible.push(book.id.clone());
                }
            },
        ));
        assert!(
            first
                .unwrap_err()
                .downcast_ref::<super::super::RateLimited>()
                .is_some()
        );
        assert_eq!(visible.len(), 8);
        assert_eq!(first_request_count, 8);
        assert!(
            !server
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|(m, p, _)| (m == "GET" || m == "PROPFIND") && p.contains("/derived/")),
            "auxiliary scans must not block originals"
        );
        runtime.block_on(async {
            tokio::time::sleep(Duration::from_millis(1100)).await;
        });
        server.requests.lock().unwrap().clear();
        let report = runtime
            .block_on(run_sync_with_store(
                settings,
                "secret".into(),
                local,
                store,
                directory.join("downloads"),
                |event| {
                    if let SyncProgress::Downloaded { book, .. } = event {
                        visible.push(book.id);
                    }
                },
            ))
            .unwrap();
        assert_eq!(report.downloaded_books, 3);
        assert_eq!(visible.len(), 11);
        let requests = server.requests.lock().unwrap();
        assert!(
            !requests.iter().any(|(m, p, _)| m == "GET"
                && ids[..8]
                    .iter()
                    .any(|id| p == &format!("/dav/Rebook/v1/books/{id}/manifest.json"))),
            "already validated manifests must not be fetched on resume"
        );
        assert!(
            !requests.iter().any(|(m, p, _)| m == "PROPFIND"
                && ids[1..8]
                    .iter()
                    .any(|id| p == &format!("/dav/Rebook/v1/state/{id}/devices/"))),
            "completed reading-state checks must not be repeated except for the active-book check"
        );
        assert!(
            !requests
                .iter()
                .any(|(m, p, _)| m == "PUT" && p.contains("/state/")),
            "a fresh device must not upload empty reading states"
        );
        drop(requests);
        server.stop();
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn markdown_with_images_round_trips_through_webdav_as_one_object() {
        let server = FakeWebDav::start();
        let settings = test_settings(server.base_url(), "Markdown");
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let path = root.join("notes.md");
        fs::write(&path, "# Notes\n\n![diagram](diagram.png)").unwrap();
        fs::write(root.join("diagram.png"), b"image").unwrap();
        let mut library = crate::library::LocalLibrary::load_from(root.join("first")).unwrap();
        let (book, _) = library.import_for_open(&path).unwrap();
        let local = LocalSyncBook {
            id: book.id, title: book.title, authors: book.authors, path: book.path,
            file_name: book.file_name, cover_path: None, added_at: book.added_at,
        };
        let store = SyncStore::open_at(root.join("state.sqlite3"), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into()).unwrap()
            .with_store(store, super::super::account_key(&settings));
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            assert!(!remote_book_exists(&client, &local, 0).await.unwrap());
            let size = fs::metadata(&local.path).unwrap().len();
            upload_new_book(&client, &local, size, |_| {}).await.unwrap();
            let manifest = download_manifest(&client, &local.id).await.unwrap();
            assert_eq!(manifest.file_name, "notes.md");
            assert!(manifest.content_path.ends_with("/content.mdz"));
            let remote = download_book(&client, &local.id, manifest, &root.join("original.part"), |_| {}).await.unwrap();
            assert_eq!(remote.content, fs::read(&local.path).unwrap());
            let mut receiver = crate::library::LocalLibrary::load_from(root.join("second")).unwrap();
            assert!(receiver.import_remote(remote).unwrap());
            assert_eq!(receiver.books()[0].id, local.id);
        });
    }

    #[test]
    fn missing_cover_is_deferred_and_its_rate_limit_does_not_discard_the_original() {
        let server = FakeWebDav::start();
        let settings = test_settings(server.base_url(), "Deferred cover");
        let directory = test_download_cache("deferred-cover");
        fs::create_dir_all(&directory).unwrap();
        let store = SyncStore::open_at(directory.join("state.sqlite3"), settings.device_id.clone())
            .unwrap();
        let content = b"synthetic PDF without an intrinsic cover".to_vec();
        let id = format!("{:x}", Sha256::digest(&content));
        let cover_path = format!("books/{id}/cover.bin");
        let manifest = BookManifest {
            version: PROTOCOL_VERSION,
            book_id: id.clone(),
            title: "Cover test".into(),
            authors: vec![],
            file_name: "book.pdf".into(),
            content_path: format!("books/{id}/content.pdf"),
            content_sha256: id.clone(),
            content_length: content.len() as u64,
            cover_path: Some(cover_path.clone()),
            added_at: 0,
        };
        server.objects.lock().unwrap().insert(
            format!("/dav/Rebook/v1/{}", manifest.content_path),
            (content.clone(), "\"content\"".into()),
        );
        server.objects.lock().unwrap().insert(
            format!("/dav/Rebook/v1/{cover_path}"),
            (b"cover pixels".to_vec(), "\"cover\"".into()),
        );
        server.fail_get_once(cover_path.clone(), 429);
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store, super::super::account_key(&settings));
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let book = download_book(
                &client,
                &id,
                manifest,
                &directory.join("original.part"),
                |_| {},
            )
            .await
            .unwrap();
            assert_eq!(book.content, content);
            assert!(book.cover.is_none());
            assert!(
                !server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(m, p, _)| m == "GET" && p.ends_with("/cover.bin"))
            );
            let ids = BTreeSet::from([id.clone()]);
            assert!(
                download_pending_covers(&client, &ids, &mut |_| {})
                    .await
                    .unwrap_err()
                    .downcast_ref::<super::super::RateLimited>()
                    .is_some()
            );
            assert_eq!(
                client
                    .cache_get(&pending_cover_key(&id))
                    .unwrap()
                    .as_deref(),
                Some(cover_path.as_bytes())
            );
            tokio::time::sleep(Duration::from_millis(1100)).await;
            let mut downloaded = false;
            download_pending_covers(&client, &ids, &mut |event| {
                if let SyncProgress::CoverDownloaded { book_id, bytes } = event {
                    assert_eq!(book_id, id);
                    assert_eq!(bytes, b"cover pixels");
                    downloaded = true;
                }
            })
            .await
            .unwrap();
            assert!(downloaded);
        });
        server.stop();
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn manifest_paths_are_content_addressed_and_cannot_escape_root() {
        let id = "a".repeat(64);
        let mut manifest = BookManifest {
            version: PROTOCOL_VERSION,
            book_id: id.clone(),
            title: "Book".into(),
            authors: Vec::new(),
            file_name: "book.epub".into(),
            content_path: format!("books/{id}/content.epub"),
            content_sha256: id.clone(),
            content_length: 10,
            cover_path: Some(format!("books/{id}/cover.bin")),
            added_at: 0,
        };
        validate_manifest(&manifest, &id).unwrap();

        manifest.content_path = "../secrets.txt".into();
        assert!(validate_manifest(&manifest, &id).is_err());
    }

    #[test]
    fn rejects_non_hash_book_identity() {
        assert!(validate_book_id("book-title").is_err());
        assert!(validate_book_id(&"A".repeat(64)).is_err());
        assert!(validate_book_id(&"f".repeat(64)).is_ok());
    }

    fn reading_locator(id: &str, value: f64) -> rebook_publication::LocatorV1 {
        let mut locator = rebook_publication::LocatorV1::at_start(
            rebook_publication::PublicationId::new(id).unwrap(),
            rebook_publication::PublicationUrl::parse("chapter.xhtml").unwrap(),
        );
        locator.total_progression = Some(value);
        locator
    }

    #[test]
    fn pending_reading_preempts_bulk_work_only_after_snapshot_writes_finish() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let settings = test_settings(server.base_url(), "Priority lane");
        let database = test_database("priority-lane");
        let store = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), super::super::account_key(&settings));
        let book = "f".repeat(64);
        let path = format!(
            "/dav/Rebook/v1/state/{book}/devices/{}.json",
            settings.device_id
        );
        runtime.block_on(async {
            let guard = client.control_transaction();
            let main = async {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                assert!(
                    !server.objects.lock().unwrap().contains_key(&path),
                    "never interrupt an in-flight state write"
                );
                drop(guard);
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                assert!(
                    server.objects.lock().unwrap().contains_key(&path),
                    "a progress flush must not wait for bulk work to finish"
                );
                Ok(SyncReport::default())
            };
            let edit = async {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                store
                    .save_progress(&book, &reading_locator(&book, 0.4))
                    .unwrap();
                store.wake().changed(super::super::SyncChange::Flush);
            };
            let sink = std::sync::Mutex::new(|_| {});
            let sync = prioritize_reading(&settings, store.clone(), client.clone(), main, &sink);
            let (result, _) = futures_util::future::join(sync, edit).await;
            result.unwrap();
        });
        assert!(
            store
                .pending_reading(&super::super::account_key(&settings))
                .unwrap()
                .is_empty()
        );
        server.stop();
        drop(client);
        drop(store);
        let _ = fs::remove_file(database);
    }

    #[test]
    fn current_book_check_pulls_remote_progress_without_pending_local_changes() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let settings = test_settings(server.base_url(), "Current book");
        let database = test_database("current-book");
        let store = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), super::super::account_key(&settings));
        let book = "e".repeat(64);
        let remote = DeviceBookState {
            version: PROTOCOL_VERSION,
            device_id: "peer".into(),
            book_id: book.clone(),
            updated_at: store.tick().unwrap(),
            progress: Some(super::super::protocol::ProgressState {
                locator: reading_locator(&book, 0.8),
                updated_at: super::super::protocol::HybridTimestamp {
                    wall_time_ms: super::super::rate_limit::now_ms(),
                    counter: 0,
                    device_id: "peer".into(),
                },
            }),
            annotations: Vec::new(),
        };
        server.objects.lock().unwrap().insert(
            format!("/dav/Rebook/v1/state/{book}/devices/peer.json"),
            (serde_json::to_vec(&remote).unwrap(), "\"peer\"".into()),
        );
        store.wake().active(Some(book.clone()));
        let report = runtime
            .block_on(sync_current_reading(
                &client,
                &store,
                &settings,
                &mut |_| {},
            ))
            .unwrap();
        assert_eq!(report.updated_progress, 1);
        assert_eq!(
            store.load_progress(&book).unwrap().unwrap().locator,
            remote.progress.unwrap().locator
        );
        assert!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|(_, path, _)| path.contains(&format!("/state/{book}/devices/")))
        );
        server.stop();
        drop(client);
        drop(store);
        let _ = fs::remove_file(database);
    }

    #[test]
    fn progress_only_sync_uses_two_requests_and_failed_uploads_remain_pending() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let settings = test_settings(server.base_url(), "Fast sync");
        let account = super::super::account_key(&settings);
        let database = test_database("fast-sync");
        let store = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), account.clone());
        let id = "a".repeat(64);
        // Other library entries must not add requests to the reading-only path.
        for index in 0..100 {
            store
                .set_book_present(&format!("{index:064x}"), true)
                .unwrap();
        }
        store
            .save_progress(&id, &reading_locator(&id, 0.2))
            .unwrap();
        runtime
            .block_on(sync_changed_reading(
                &client,
                &store,
                &settings,
                &mut |_| {},
            ))
            .unwrap();
        server.requests.lock().unwrap().clear();
        store
            .save_progress(&id, &reading_locator(&id, 0.21))
            .unwrap();
        runtime
            .block_on(sync_changed_reading(
                &client,
                &store,
                &settings,
                &mut |_| {},
            ))
            .unwrap();
        let requests = std::mem::take(&mut *server.requests.lock().unwrap());
        assert_eq!(
            requests.len(),
            2,
            "warm progress sync should only PUT its state and list peer states: {requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|(_, path, _)| path.starts_with(&format!("/dav/Rebook/v1/state/{id}/")))
        );
        assert_eq!(requests[0].0, "PROPFIND");
        assert_eq!(requests[1].0, "PUT");
        runtime
            .block_on(sync_changed_reading(
                &client,
                &store,
                &settings,
                &mut |_| {},
            ))
            .unwrap();
        assert!(server.requests.lock().unwrap().is_empty());
        store
            .save_progress(&id, &reading_locator(&id, 0.3))
            .unwrap();
        server.fail_next_put.store(true, Ordering::Relaxed);
        assert!(
            runtime
                .block_on(sync_changed_reading(
                    &client,
                    &store,
                    &settings,
                    &mut |_| {}
                ))
                .is_err()
        );
        assert_eq!(store.pending_reading(&account).unwrap().len(), 1);
        runtime
            .block_on(sync_changed_reading(
                &client,
                &store,
                &settings,
                &mut |_| {},
            ))
            .unwrap();
        assert!(store.pending_reading(&account).unwrap().is_empty());
        drop(client);
        drop(store);
        let _ = fs::remove_file(database);
        server.stop();
    }

    #[test]
    fn unchanged_reading_sync_lists_each_book_without_getting_peer_states_again() {
        let server = FakeWebDav::start();
        let settings = test_settings(server.base_url(), "ETag sync");
        let database = test_database("etag-reading");
        let store = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), super::super::account_key(&settings));
        let mut ids = BTreeSet::new();
        for i in 0..75 {
            let id = format!("{i:064x}");
            ids.insert(id.clone());
            for device in [
                settings.device_id.as_str(),
                "peer-a",
                "peer-b",
                "peer-c",
                "peer-d",
            ] {
                let state = DeviceBookState {
                    version: PROTOCOL_VERSION,
                    book_id: id.clone(),
                    device_id: device.into(),
                    updated_at: super::super::protocol::HybridTimestamp {
                        wall_time_ms: 0,
                        counter: 0,
                        device_id: device.into(),
                    },
                    progress: None,
                    annotations: vec![],
                };
                server.objects.lock().unwrap().insert(
                    format!("/dav/Rebook/v1/state/{id}/devices/{device}.json"),
                    (
                        serde_json::to_vec(&state).unwrap(),
                        format!("\"{i}-{device}\""),
                    ),
                );
            }
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            sync_reading_data(
                &client,
                &store,
                &settings,
                ids.clone(),
                None,
                &mut SyncReport::default(),
                &mut |_| {},
            )
            .await
            .unwrap();
            assert_eq!(server.requests.lock().unwrap().len(), 375);
            server.requests.lock().unwrap().clear();
            // A fresh client must reuse persisted objects only after fresh listing validation.
            let next = WebDavClient::new(&settings, "secret".into())
                .unwrap()
                .with_store(store.clone(), super::super::account_key(&settings));
            sync_reading_data(
                &next,
                &store,
                &settings,
                ids,
                None,
                &mut SyncReport::default(),
                &mut |_| {},
            )
            .await
            .unwrap();
        });
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(
            requests.len(),
            75,
            "75 books with 300 peer states require only 75 listings: {requests:?}"
        );
        assert!(requests.iter().all(|r| r.0 == "PROPFIND"));
        println!(
            "unchanged reading sync: 375 requests on first fetch, {} on repeat with directory validators",
            requests.len()
        );
        server.stop();
        drop(client);
        drop(store);
        fs::remove_file(database).unwrap();
    }

    #[test]
    fn remote_etag_cache_survives_client_recreation_and_detects_changes() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let settings = test_settings(server.base_url(), "ETag cache");
        let database = test_database("etag-cache");
        let store = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let account = super::super::account_key(&settings);
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), account.clone());
        server.objects.lock().unwrap().insert(
            "/dav/Rebook/v1/probe.json".into(),
            (b"first".to_vec(), "\"1\"".into()),
        );
        assert_eq!(
            runtime
                .block_on(client.get_optional("probe.json"))
                .unwrap()
                .unwrap()
                .bytes,
            b"first"
        );
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), account);
        assert_eq!(
            runtime
                .block_on(client.get_optional("probe.json"))
                .unwrap()
                .unwrap()
                .bytes,
            b"first"
        );
        assert_eq!(
            server.requests.lock().unwrap().last().unwrap().2.as_deref(),
            Some("\"1\"")
        );
        server.objects.lock().unwrap().insert(
            "/dav/Rebook/v1/probe.json".into(),
            (b"second".to_vec(), "\"2\"".into()),
        );
        assert_eq!(
            runtime
                .block_on(client.get_optional("probe.json"))
                .unwrap()
                .unwrap()
                .bytes,
            b"second"
        );
        server
            .objects
            .lock()
            .unwrap()
            .remove("/dav/Rebook/v1/probe.json");
        assert!(
            runtime
                .block_on(client.get_optional("probe.json"))
                .unwrap()
                .is_none()
        );
        assert!(client.cache_get("object:probe.json").unwrap().is_none());
        drop(client);
        drop(store);
        let _ = fs::remove_file(database);
        server.stop();
    }

    #[test]
    fn originals_are_streamed_before_separate_ocr_transfer_progress() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let content = Uuid::new_v4().to_string().into_bytes();
        let id = format!("{:x}", Sha256::digest(&content));
        let source = std::env::temp_dir().join(format!("sync-grouped-{id}.pdf"));
        fs::write(&source, &content).unwrap();
        let ocr_document = serde_json::json!({
            "version": 1, "book_id": id, "provider": "paddle-ocr", "model": "fixture",
            "view_mode": "original", "pages": [{"markdown": "A synced OCR page"}], "resources": []
        });
        crate::plugins::import_pdf_ocr_sync_data(
            &id,
            crate::plugins::PdfOcrSyncData {
                document: serde_json::to_vec(&ocr_document).unwrap(),
                resources: Vec::new(),
            },
        )
        .unwrap();
        let ocr_directory = crate::environment::paths()
            .unwrap()
            .data_local_dir()
            .join("pdf-ocr")
            .join(&id);
        let settings = test_settings(server.base_url(), "Grouped upload");
        let first_database = test_database("grouped-upload");
        let second_database = test_database("grouped-download");
        let cache = test_download_cache("grouped");
        let book = LocalSyncBook {
            id: id.clone(),
            title: "Grouped fixture".into(),
            authors: Vec::new(),
            file_name: "fixture.pdf".into(),
            path: source.clone(),
            cover_path: None,
            added_at: 0,
        };
        let store = SyncStore::open_at(first_database.clone(), settings.device_id.clone()).unwrap();
        let mut uploads = Vec::new();
        let report = runtime
            .block_on(run_sync_with_store(
                settings,
                "secret".into(),
                vec![book],
                store,
                cache.clone(),
                |event| {
                    if let SyncProgress::Stage {
                        stage: SyncStage::Uploading | SyncStage::DerivedUploading,
                        completed,
                        total,
                    } = event
                    {
                        uploads.push((completed, total));
                    }
                },
            ))
            .unwrap();
        assert_eq!(report.uploaded_books, 1);
        assert_eq!(report.derived_operations, 1);
        let ocr_length = server
            .objects
            .lock()
            .unwrap()
            .iter()
            .find(|(path, _)| path.ends_with("/ocr.zip"))
            .unwrap()
            .1
            .0
            .len() as u64;
        let total = content.len() as u64 + ocr_length;
        assert_grouped_progress(&uploads, content.len() as u64, total);

        // Remove only this test's uniquely identified OCR document to emulate another device.
        fs::remove_file(ocr_directory.join("document.json")).unwrap();
        let settings = test_settings(server.base_url(), "Grouped download");
        let store =
            SyncStore::open_at(second_database.clone(), settings.device_id.clone()).unwrap();
        let mut downloads = Vec::new();
        let report = runtime
            .block_on(run_sync_with_store(
                settings,
                "secret".into(),
                Vec::new(),
                store,
                cache.clone(),
                |event| match event {
                    SyncProgress::Stage {
                        stage: SyncStage::Downloading | SyncStage::DerivedDownloading,
                        completed,
                        total,
                    }
                    | SyncProgress::Downloaded {
                        completed, total, ..
                    } => downloads.push((completed, total)),
                    _ => {}
                },
            ))
            .unwrap();
        assert_eq!(report.downloaded_books, 1);
        assert_eq!(report.derived_operations, 1);
        assert_grouped_progress(&downloads, content.len() as u64, total);
        assert!(
            crate::plugins::export_pdf_ocr_sync_data(&id)
                .unwrap()
                .is_some()
        );
        fs::remove_file(ocr_directory.join("document.json")).unwrap();
        fs::remove_dir(ocr_directory.join("resources")).unwrap();
        fs::remove_dir(ocr_directory).unwrap();
        fs::remove_file(source).unwrap();
        fs::remove_file(partial_download_path(&cache, &id)).unwrap();
        for entry in fs::read_dir(cache.join("derived")).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
        fs::remove_dir(cache.join("derived")).unwrap();
        fs::remove_dir(cache).unwrap();
        let _ = fs::remove_file(first_database);
        let _ = fs::remove_file(second_database);
        server.stop();
    }

    fn assert_grouped_progress(updates: &[(u64, u64)], book_bytes: u64, total: u64) {
        let archive_bytes = total - book_bytes;
        assert_eq!(updates.first(), Some(&(0, book_bytes)));
        assert_eq!(updates.last(), Some(&(archive_bytes, archive_bytes)));
        assert!(updates.contains(&(book_bytes, book_bytes)));
        assert!(
            updates
                .iter()
                .all(|&(completed, denominator)| completed <= denominator)
        );
        let first_archive = updates
            .iter()
            .position(|&(_, denominator)| denominator == archive_bytes)
            .unwrap();
        assert!(updates[..first_archive].contains(&(book_bytes, book_bytes)));
    }

    #[test]
    fn cached_download_does_not_report_completion_before_checksum_validation() {
        let server = FakeWebDav::start();
        let settings = test_settings(server.base_url(), "Checksum test");
        let client = WebDavClient::new(&settings, "secret".into()).unwrap();
        let database = test_database("checksum");
        let store = SyncStore::open_at(database.clone(), settings.device_id).unwrap();
        let cache = test_download_cache("checksum");
        fs::create_dir_all(&cache).unwrap();
        let id = format!("{:x}", Sha256::digest(b"valid"));
        let manifest = BookManifest {
            version: PROTOCOL_VERSION,
            book_id: id.clone(),
            title: "Checksum fixture".into(),
            authors: Vec::new(),
            file_name: "fixture.epub".into(),
            content_path: format!("books/{id}/content.epub"),
            content_sha256: id.clone(),
            content_length: 5,
            cover_path: None,
            added_at: 0,
        };
        server.objects.lock().unwrap().insert(
            format!("/dav/Rebook/v1/books/{id}/manifest.json"),
            (
                serde_json::to_vec(&manifest).unwrap(),
                "\"manifest\"".into(),
            ),
        );
        let cached = partial_download_path(&cache, &id);
        fs::write(&cached, b"wrong").unwrap();
        let mut updates = Vec::new();
        let result = tokio::runtime::Runtime::new().unwrap().block_on(async {
            let manifests = prepare_downloads(
                &client,
                &store,
                &BTreeMap::new(),
                &BTreeSet::from([id]),
                &cache,
                &mut |event| updates.push(event),
            )
            .await?;
            download_books(
                &client,
                manifests,
                &cache,
                5,
                None,
                &mut SyncReport::default(),
                &mut |event| updates.push(event),
            )
            .await
        });
        assert!(result.unwrap_err().to_string().contains("内容校验失败"));
        assert!(!cached.exists());
        assert!(updates.iter().any(|event| matches!(
            event,
            SyncProgress::Stage {
                stage: SyncStage::Downloading,
                completed: 4,
                total: 5
            }
        )));
        for event in updates {
            match event {
                SyncProgress::Stage {
                    stage: SyncStage::Downloading,
                    completed,
                    total,
                } => assert!(completed < total),
                SyncProgress::Downloaded { .. } => panic!("corrupt download must not be imported"),
                _ => {}
            }
        }
        drop(store);
        let _ = fs::remove_file(database);
        fs::remove_dir(cache).unwrap();
        server.stop();
    }

    #[test]
    fn two_desktop_devices_exchange_a_content_addressed_book_directly() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let content = b"direct desktop webdav fixture".to_vec();
        let book_id = format!("{:x}", Sha256::digest(&content));
        let source_path = std::env::temp_dir().join(format!("{book_id}.epub"));
        fs::write(&source_path, &content).unwrap();

        let first_settings = test_settings(server.base_url(), "First desktop");
        let first_database = test_database("first");
        let download_cache = test_download_cache("exchange");
        let cover = source_path.with_extension("cover");
        let local_book = LocalSyncBook {
            id: book_id.clone(),
            title: "Fixture".into(),
            authors: vec!["Rebook".into()],
            file_name: "fixture.epub".into(),
            path: source_path.clone(),
            cover_path: Some(cover.clone()),
            added_at: 42,
        };
        // A sync snapshot carries the path, and the upload reads the file on demand.
        fs::write(&cover, b"original cover").unwrap();
        let first_store =
            SyncStore::open_at(first_database.clone(), first_settings.device_id.clone()).unwrap();
        let mut checks = Vec::new();
        let mut book_uploads = Vec::new();
        let first_report = runtime
            .block_on(run_sync_with_store(
                first_settings.clone(),
                "app-password".into(),
                vec![local_book.clone()],
                first_store,
                download_cache.clone(),
                |event| {
                    if let SyncProgress::Stage {
                        stage,
                        completed,
                        total,
                    } = event
                    {
                        if stage == SyncStage::Checking {
                            checks.push((completed, total));
                        }
                        if stage == SyncStage::UploadingBooks {
                            book_uploads.push((completed, total));
                        }
                        if stage == SyncStage::Uploading && completed == total {
                            assert!(
                                server
                                    .paths()
                                    .iter()
                                    .any(|path| path.ends_with("/manifest.json"))
                            );
                        }
                    }
                },
            ))
            .unwrap();
        assert_eq!(first_report.uploaded_books, 1);
        let cover_key = format!("/dav/Rebook/v1/books/{book_id}/cover.bin");
        assert_eq!(server.objects.lock().unwrap()[&cover_key].0, b"original cover");
        fs::remove_file(cover).unwrap();
        assert_eq!(checks, [(0, 1), (1, 1)]);
        assert_eq!(book_uploads, [(0, 1), (1, 1)]);
        let content_etag = server.etag_for_suffix("/content.epub").unwrap();

        let (repeat_report, repeat_stages) = repeat_sync(
            &runtime,
            first_settings,
            &first_database,
            local_book,
            &download_cache,
        );
        assert_eq!(repeat_report.uploaded_books, 0);
        assert!(repeat_stages.contains(&SyncStage::Checking));
        assert!(!repeat_stages.contains(&SyncStage::Uploading));
        assert_eq!(
            server.etag_for_suffix("/content.epub").as_deref(),
            Some(content_etag.as_str())
        );

        let second_settings = test_settings(server.base_url(), "Second desktop");
        let second_database = test_database("second");
        let second_store =
            SyncStore::open_at(second_database.clone(), second_settings.device_id.clone()).unwrap();
        fs::create_dir_all(&download_cache).unwrap();
        fs::write(
            partial_download_path(&download_cache, &book_id),
            &content[..8],
        )
        .unwrap();
        let mut downloaded = Vec::new();
        let mut initial_download_progress = None;
        let second_report = runtime
            .block_on(run_sync_with_store(
                second_settings,
                "app-password".into(),
                Vec::new(),
                second_store,
                download_cache.clone(),
                |progress| {
                    if let SyncProgress::Stage {
                        stage: SyncStage::Downloading,
                        completed,
                        total,
                    } = &progress
                    {
                        assert!(completed < total, "download must still await validation");
                        if initial_download_progress.is_none() {
                            initial_download_progress = Some((*completed, *total));
                        }
                    }
                    if let SyncProgress::Downloaded {
                        book,
                        completed,
                        total,
                        ..
                    } = progress
                    {
                        assert_eq!(completed, total);
                        downloaded.push(*book);
                    }
                },
            ))
            .unwrap();

        assert_eq!(second_report.downloaded_books, 1);
        assert_eq!(downloaded[0].id, book_id);
        assert_eq!(downloaded[0].content, content);
        assert_eq!(initial_download_progress, Some((8, content.len() as u64)));
        assert!(server.range_request_count() > 0);
        assert!(
            server
                .paths()
                .iter()
                .any(|path| path.ends_with("/manifest.json"))
        );

        fs::remove_file(source_path).unwrap();
        let _ = fs::remove_file(first_database);
        let _ = fs::remove_file(second_database);
        let _ = fs::remove_dir_all(download_cache);
        server.stop();
    }

    fn repeat_sync(
        runtime: &tokio::runtime::Runtime,
        settings: SyncSettings,
        database: &Path,
        local_book: LocalSyncBook,
        download_cache: &Path,
    ) -> (SyncReport, Vec<SyncStage>) {
        let store = SyncStore::open_at(database.to_owned(), settings.device_id.clone()).unwrap();
        let mut stages = Vec::new();
        let report = runtime
            .block_on(run_sync_with_store(
                settings,
                "app-password".into(),
                vec![local_book],
                store,
                download_cache.to_owned(),
                |progress| {
                    if let SyncProgress::Stage { stage, .. } = progress {
                        stages.push(stage);
                    }
                },
            ))
            .unwrap();
        (report, stages)
    }

    #[test]
    fn unchanged_full_sync_reuses_87_manifests_and_device_indexes_but_audits_deleted_payloads() {
        let server = FakeWebDav::start();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let settings = test_settings(server.base_url(), "Index audit");
        let directory = test_download_cache("87-book-index");
        fs::create_dir_all(&directory).unwrap();
        let database = directory.join("sync.sqlite3");
        let store = SyncStore::open_at(database.clone(), settings.device_id.clone()).unwrap();
        let client = WebDavClient::new(&settings, "secret".into())
            .unwrap()
            .with_store(store.clone(), super::super::account_key(&settings));
        let books = (0..87)
            .map(|index| {
                let content = format!("index audit {} {index}", settings.device_id).into_bytes();
                let id = format!("{:x}", Sha256::digest(&content));
                let path = directory.join(format!("{id}.epub"));
                fs::write(&path, &content).unwrap();
                LocalSyncBook {
                    id,
                    title: "Fixture".into(),
                    authors: vec![],
                    file_name: "fixture.epub".into(),
                    path,
                    cover_path: None,
                    added_at: 0,
                }
            })
            .collect::<Vec<_>>();
        store
            .save_progress(&books[0].id, &reading_locator(&books[0].id, 0.25))
            .unwrap();
        let sync = || {
            runtime
                .block_on(run_sync_with_store(
                    settings.clone(),
                    "secret".into(),
                    books.clone(),
                    store.clone(),
                    directory.join("downloads"),
                    |_| {},
                ))
                .unwrap()
        };
        sync();
        sync(); // Verify each uploaded immutable manifest once before reusing it.
        server.requests.lock().unwrap().clear();
        sync();
        let requests = server.requests.lock().unwrap().clone();
        assert!(requests.len() <= 5, "unchanged full sync: {requests:?}");
        assert!(
            !requests
                .iter()
                .any(|(_, path, _)| path.ends_with("/manifest.json")
                    || path.contains("/state/")
                    || path.contains("/derived/"))
        );
        println!(
            "87-book unchanged full sync: {} HTTP requests; zero manifest GETs and per-book reading/derived listings",
            requests.len()
        );
        let book = &books[0];
        let manifest = format!("books/{}/manifest.json", book.id);
        let state = format!("state/{}/devices/{}.json", book.id, settings.device_id);
        server
            .objects
            .lock()
            .unwrap()
            .remove(&format!("/dav/Rebook/v1/{manifest}"));
        server
            .objects
            .lock()
            .unwrap()
            .remove(&format!("/dav/Rebook/v1/{state}"));
        client
            .cache_set(
                &format!("manifest-verified:{manifest}"),
                &0_u64.to_le_bytes(),
            )
            .unwrap();
        client
            .cache_set("change-index:validated-v1", &0_u64.to_le_bytes())
            .unwrap();
        sync();
        assert!(
            server
                .objects
                .lock()
                .unwrap()
                .contains_key(&format!("/dav/Rebook/v1/{manifest}"))
        );
        assert!(
            server
                .objects
                .lock()
                .unwrap()
                .contains_key(&format!("/dav/Rebook/v1/{state}"))
        );
        server.stop();
    }

    #[test]
    fn shelf_metadata_round_trips_and_legacy_to_read_cannot_revive_a_remote_removal() {
        let server = FakeWebDav::start();
        let first_settings = test_settings(server.base_url(), "Desktop");
        let second_settings = test_settings(server.base_url(), "Phone");
        let directory = test_download_cache("shelf-metadata");
        fs::create_dir_all(&directory).unwrap();
        let first = SyncStore::open_at(directory.join("desktop.db"), first_settings.device_id.clone()).unwrap();
        let second = SyncStore::open_at(directory.join("phone.db"), second_settings.device_id.clone()).unwrap();
        let first_client = WebDavClient::new(&first_settings, "secret".into()).unwrap()
            .with_store(first.clone(), super::super::account_key(&first_settings));
        let second_client = WebDavClient::new(&second_settings, "secret".into()).unwrap()
            .with_store(second.clone(), super::super::account_key(&second_settings));
        let book = "a".repeat(64);
        let ids = [book.clone()];
        let group = first.create_book_group("Work").unwrap();
        first.set_books_group(&ids, Some(&group.id)).unwrap();
        first.migrate_to_read(&ids).unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            first_client.ensure_base_layout().await.unwrap();
            publish_device_library(&first_client, &first, &first_settings, &BTreeMap::new()).await.unwrap();
            let (_, _, groups, assignments, to_read) = discover_remote_books(&second_client).await.unwrap();
            second.merge_remote_book_groups(&groups, &assignments).unwrap();
            second.merge_remote_to_read(&to_read).unwrap();
            assert_eq!(second.book_group_map().unwrap()[&book], group.id);
            assert!(second.to_read_states().unwrap()[0].enabled);

            second.set_to_read(&ids, false).unwrap();
            publish_device_library(&second_client, &second, &second_settings, &BTreeMap::new()).await.unwrap();
            let (_, _, _, _, mut to_read) = discover_remote_books(&first_client).await.unwrap();
            to_read.reverse();
            first.merge_remote_to_read(&to_read).unwrap();
            first.migrate_to_read(&ids).unwrap();
            assert!(!first.to_read_states().unwrap()[0].enabled);
            assert_eq!(first.to_read_states().unwrap(), second.to_read_states().unwrap());
        });
        server.stop();
        fs::remove_dir_all(directory).unwrap();
    }

    fn test_settings(base_url: String, device_name: &str) -> SyncSettings {
        SyncSettings {
            enabled: true,
            provider: crate::sync::CloudProviderKind::Custom,
            base_url,
            username: "reader".into(),
            device_id: Uuid::new_v4().to_string(),
            device_name: device_name.into(),
        }
    }

    fn test_database(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rebook-webdav-integration-{name}-{}-{}.sqlite3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn test_download_cache(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rebook-webdav-downloads-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    pub struct FakeWebDav {
        address: std::net::SocketAddr,
        running: Arc<AtomicBool>,
        pub objects: FakeObjects,
        range_requests: Arc<AtomicU64>,
        pub requests: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
        fail_next_put: Arc<AtomicBool>,
        listing_etags: Arc<AtomicBool>,
        fault: Arc<Mutex<Option<(String, u16)>>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl FakeWebDav {
        pub fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let running = Arc::new(AtomicBool::new(true));
            let objects = Arc::new(Mutex::new(HashMap::new()));
            let thread_running = Arc::clone(&running);
            let thread_objects = Arc::clone(&objects);
            let range_requests = Arc::new(AtomicU64::new(0));
            let thread_range_requests = Arc::clone(&range_requests);
            let requests = Arc::new(Mutex::new(Vec::new()));
            let thread_requests = Arc::clone(&requests);
            let fail_next_put = Arc::new(AtomicBool::new(false));
            let thread_fail = Arc::clone(&fail_next_put);
            let listing_etags = Arc::new(AtomicBool::new(true));
            let thread_listing_etags = Arc::clone(&listing_etags);
            let fault = Arc::new(Mutex::new(None));
            let thread_fault = fault.clone();
            let handle = thread::spawn(move || {
                while thread_running.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            handle_webdav_request(
                                stream,
                                &thread_objects,
                                &thread_range_requests,
                                &thread_requests,
                                &thread_fail,
                                &thread_listing_etags,
                                &thread_fault,
                            );
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => panic!("fake WebDAV accept failed: {error}"),
                    }
                }
            });
            Self {
                address,
                running,
                objects,
                range_requests,
                requests,
                fail_next_put,
                listing_etags,
                fault,
                handle: Some(handle),
            }
        }

        pub fn base_url(&self) -> String {
            format!("http://{}/dav", self.address)
        }

        pub fn omit_listing_etags(&self) {
            self.listing_etags.store(false, Ordering::Relaxed);
        }

        pub fn fail_get_once(&self, suffix: String, status: u16) {
            *self.fault.lock().unwrap() = Some((suffix, status));
        }

        fn paths(&self) -> Vec<String> {
            self.objects.lock().unwrap().keys().cloned().collect()
        }

        fn etag_for_suffix(&self, suffix: &str) -> Option<String> {
            self.objects
                .lock()
                .unwrap()
                .iter()
                .find(|(path, _)| path.ends_with(suffix))
                .map(|(_, (_, etag))| etag.clone())
        }

        fn range_request_count(&self) -> u64 {
            self.range_requests.load(Ordering::Relaxed)
        }

        pub fn stop(mut self) {
            self.running.store(false, Ordering::Release);
            self.handle.take().unwrap().join().unwrap();
        }
    }

    fn handle_webdav_request(
        mut stream: TcpStream,
        objects: &FakeObjects,
        range_requests: &AtomicU64,
        requests: &Mutex<Vec<(String, String, Option<String>)>>,
        fail_next_put: &AtomicBool,
        listing_etags: &AtomicBool,
        fault: &Mutex<Option<(String, u16)>>,
    ) {
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        let mut chunk = [0_u8; 8_192];
        let header_end = loop {
            let count = stream.read(&mut chunk).unwrap();
            assert!(count > 0);
            request.extend_from_slice(&chunk[..count]);
            if let Some(index) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let headers = String::from_utf8(request[..header_end].to_vec()).unwrap();
        let mut lines = headers.lines();
        let request_line = lines.next().unwrap();
        let mut request_parts = request_line.split_whitespace();
        let method = request_parts.next().unwrap();
        let path = request_parts.next().unwrap().to_owned();
        let header_map = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect::<HashMap<_, _>>();
        let content_length = header_map
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or_default();
        while request.len() < header_end + content_length {
            let count = stream.read(&mut chunk).unwrap();
            request.extend_from_slice(&chunk[..count]);
        }
        let body = request[header_end..header_end + content_length].to_vec();
        requests.lock().unwrap().push((
            method.to_owned(),
            path.clone(),
            header_map.get("if-none-match").cloned(),
        ));
        let status = {
            let mut fault = fault.lock().unwrap();
            if method == "GET"
                && fault
                    .as_ref()
                    .is_some_and(|(suffix, _)| path.ends_with(suffix))
            {
                fault.take().map(|(_, status)| status)
            } else {
                None
            }
        };
        if let Some(status) = status {
            write_response(&mut stream, status, &[], None);
            return;
        }
        if method == "PUT" && fail_next_put.swap(false, Ordering::Relaxed) {
            write_response(&mut stream, 500, &[], None);
            return;
        }

        match method {
            "MKCOL" => write_response(&mut stream, 201, &[], None),
            "GET" => {
                let object = objects.lock().unwrap().get(&path).cloned();
                if let Some((bytes, etag)) = object {
                    if header_map.get("if-none-match") == Some(&etag) {
                        write_response(&mut stream, 304, &[], Some(&etag));
                        return;
                    }
                    if let Some(start) = header_map
                        .get("range")
                        .and_then(|value| value.strip_prefix("bytes="))
                        .and_then(|value| value.strip_suffix('-'))
                        .and_then(|value| value.parse::<usize>().ok())
                        .filter(|start| *start < bytes.len())
                    {
                        range_requests.fetch_add(1, Ordering::Relaxed);
                        write_partial_response(&mut stream, &bytes, start, &etag);
                    } else {
                        write_response(&mut stream, 200, &bytes, Some(&etag));
                    }
                } else {
                    write_response(&mut stream, 404, &[], None);
                }
            }
            "PUT" => {
                static NEXT_ETAG: AtomicU64 = AtomicU64::new(1);
                let mut objects = objects.lock().unwrap();
                let existing = objects.get(&path).map(|(_, etag)| etag.clone());
                let precondition_failed = header_map
                    .get("if-none-match")
                    .is_some_and(|value| value == "*" && existing.is_some())
                    || header_map
                        .get("if-match")
                        .is_some_and(|value| existing.as_ref() != Some(value));
                if precondition_failed {
                    write_response(&mut stream, 412, &[], existing.as_deref());
                } else {
                    let etag = format!("\"{}\"", NEXT_ETAG.fetch_add(1, Ordering::Relaxed));
                    objects.insert(path, (body, etag.clone()));
                    write_response(&mut stream, 201, &[], Some(&etag));
                }
            }
            "PROPFIND" => {
                let objects = objects.lock().unwrap();
                let mut hrefs = objects
                    .keys()
                    .filter(|candidate| {
                        candidate.starts_with(&path)
                            && candidate[path.len()..].trim_matches('/').split('/').count() == 1
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                hrefs.sort();
                let mut responses = String::new();
                for href in hrefs {
                    responses.push_str("<d:response><d:href>");
                    responses.push_str(&href);
                    responses.push_str("</d:href>");
                    if listing_etags.load(Ordering::Relaxed) {
                        responses.push_str("<d:propstat><d:prop><d:getetag>");
                        responses.push_str(&objects[&href].1);
                        responses.push_str("</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>");
                    }
                    responses.push_str("</d:response>");
                }
                let xml = format!(
                    "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\">{responses}</d:multistatus>"
                );
                write_response(&mut stream, 207, xml.as_bytes(), None);
            }
            _ => write_response(&mut stream, 405, &[], None),
        }
    }

    fn write_response(stream: &mut TcpStream, status: u16, body: &[u8], etag: Option<&str>) {
        let reason = match status {
            200 => "OK",
            206 => "Partial Content",
            201 => "Created",
            207 => "Multi-Status",
            404 => "Not Found",
            405 => "Method Not Allowed",
            412 => "Precondition Failed",
            _ => "Error",
        };
        let etag = etag.map_or_else(String::new, |value| format!("ETag: {value}\r\n"));
        let retry = if status == 429 {
            "Retry-After: 1\r\n"
        } else {
            ""
        };
        let header = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n{etag}{retry}Connection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
    }

    fn write_partial_response(stream: &mut TcpStream, body: &[u8], start: usize, etag: &str) {
        let partial = &body[start..];
        let end = body.len() - 1;
        let header = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nETag: {etag}\r\nConnection: close\r\n\r\n",
            partial.len(),
            body.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(partial).unwrap();
    }
}
