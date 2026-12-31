//! Mobile file providers expose one temporary path at a time. Copy each book
//! into the library's staging area before the provider releases that path.
use crate::{
    BookGroupsSnapshot, MobileCore, Result, cloud, error, load_book_groups_snapshot, services, work,
};
use rebook_app_core::library::{LibraryImportBatch, LocalLibrary};
use rebook_app_core::shelf::ImportDestination;
use std::sync::{Arc, Mutex};

#[uniffi::remote(Enum)]
pub enum ImportDestination {
    ToRead,
    Finished,
    Group { id: String, name: String },
}

#[derive(uniffi::Object)]
pub struct MobileFolderImport {
    core: Arc<MobileCore>,
    batch: Mutex<Option<LibraryImportBatch>>,
}

#[derive(uniffi::Record)]
pub struct FolderImportResult {
    pub added_ids: Vec<String>,
    pub group_failed: bool,
}

#[derive(uniffi::Record)]
pub struct CreatedBookGroup {
    pub id: String,
    pub shelf: BookGroupsSnapshot,
}

#[uniffi::export]
impl MobileCore {
    pub async fn begin_folder_import(self: Arc<Self>) -> Result<Arc<MobileFolderImport>> {
        work(move || {
            let batch = LocalLibrary::load_from(self.root.join("library"))
                .map_err(error)?
                .begin_import_batch();
            Ok(Arc::new(MobileFolderImport {
                core: self,
                batch: Mutex::new(Some(batch)),
            }))
        })
        .await
    }

    // Names need not be unique. Return the actual ID assigned by the store.
    pub async fn create_import_group(self: Arc<Self>, name: String) -> Result<CreatedBookGroup> {
        work(move || {
            let group = services::store()?.create_book_group(&name).map_err(error)?;
            cloud::library_changed(&self)?;
            Ok(CreatedBookGroup {
                id: group.id,
                shelf: load_book_groups_snapshot()?,
            })
        })
        .await
    }
}

#[uniffi::export]
impl MobileFolderImport {
    pub async fn stage_book(self: Arc<Self>, path: String) -> Result<bool> {
        work(move || {
            let path = std::path::Path::new(&path);
            if std::fs::metadata(path).map_err(error)?.len() > 256 * 1024 * 1024 {
                return Err(error("Book exceeds 256 MiB import limit"));
            }
            self.batch
                .lock()
                .map_err(error)?
                .as_mut()
                .ok_or_else(|| error("Import already finished"))?
                .add(path)
                .map_err(error)
        })
        .await
    }

    // Cancellation stops staging. Commit previously completed books exactly
    // once, deduplicating against the latest manifest under the writer lock.
    pub async fn finish(
        self: Arc<Self>,
        destination: Option<ImportDestination>,
    ) -> Result<FolderImportResult> {
        work(move || {
            let batch = self
                .batch
                .lock()
                .map_err(error)?
                .take()
                .ok_or_else(|| error("Import already finished"))?;
            let _guard = self.core.library_lock.lock().map_err(error)?;
            let added_ids: Vec<_> = batch
                .finish()
                .map_err(error)?
                .into_iter()
                .map(|book| book.id)
                .collect();
            let mut group_failed = false;
            if !added_ids.is_empty() {
                // Once published, a grouping error cannot roll back the books.
                let store = match services::store() {
                    Ok(store) => {
                        if let Err(e) =
                            store.set_books_present(added_ids.iter().map(String::as_str), true)
                        {
                            tracing::warn!(%e, "failed to register imported book membership");
                        }
                        Some(store)
                    }
                    Err(e) => {
                        tracing::warn!(%e, "could not update imported book metadata");
                        None
                    }
                };
                if let Some(target) = &destination
                    && let Err(e) = target.apply(store.as_ref(), &added_ids)
                {
                    tracing::warn!(%e, "failed to apply import destination");
                    group_failed = true;
                }
                let sync = if !group_failed && matches!(destination, Some(ImportDestination::Finished)) {
                    cloud::reading_status_changed(&self.core)
                } else {
                    cloud::library_changed(&self.core)
                };
                if let Err(e) = sync {
                    tracing::warn!(%e, "failed to schedule library sync after import");
                }
            }
            Ok(FolderImportResult {
                added_ids,
                group_failed,
            })
        })
        .await
    }
}
