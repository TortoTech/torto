use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rebook_formats::{BookFormat, open_bytes};
use rebook_publication::TocEntry;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

use crate::persistence::{write_bytes_atomic, write_json_atomic};

const LIBRARY_VERSION: u32 = 1;
const MANIFEST_FILE: &str = "library.json";
const BOOKS_DIRECTORY: &str = "books";
const COVERS_DIRECTORY: &str = "covers";

pub type LibraryResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
pub struct LibraryBook {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub file_name: String,
    pub path: PathBuf,
    /// Only the file reference travels with book lists and metadata snapshots.
    /// Read the encoded cover on the worker that consumes it.
    pub cover_path: Option<PathBuf>,
    pub cached_toc: Option<Arc<[TocEntry]>>,
    pub added_at: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub imported: usize,
    pub duplicates: usize,
}

#[derive(Clone, Debug)]
pub struct RemoteLibraryBook {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub file_name: String,
    pub content_sha256: String,
    pub added_at: u64,
    pub content: Vec<u8>,
    pub cover: Option<Vec<u8>>,
}

pub struct LocalLibrary {
    root: PathBuf,
    books: Vec<LibraryBook>,
}

#[derive(Debug, thiserror::Error)]
#[error("Book parser encountered an unexpected error")]
pub struct ImportPanic;

// Only isolate the staging of a single book. The library and its manifest
// are still unchanged here. Never resume after a panic in the commit phase.
fn isolate_book<T>(stage: impl FnOnce() -> LibraryResult<T>) -> LibraryResult<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(stage))
        .unwrap_or_else(|_| Err(Box::new(ImportPanic)))
}

/// Preparation may overlap other library writers. Only finish() needs exclusive
/// access, and it always merges into the latest committed manifest.
pub struct LibraryImportBatch {
    library: LocalLibrary,
    original_len: usize,
    staging: Option<tempfile::TempDir>,
}

impl LibraryImportBatch {
    fn staging_root(&mut self) -> LibraryResult<&Path> {
        if self.staging.is_none() {
            self.staging = Some(
                tempfile::Builder::new()
                    .prefix(".import-")
                    .tempdir_in(&self.library.root)?,
            );
        }
        Ok(self.staging.as_ref().unwrap().path())
    }

    pub fn add(&mut self, source: &Path) -> LibraryResult<bool> {
        self.add_cancellable(source, || false)
    }

    pub fn add_cancellable(
        &mut self,
        source: &Path,
        cancelled: impl Fn() -> bool,
    ) -> LibraryResult<bool> {
        let root = self.staging_root()?.to_owned();
        let (book, added) = isolate_book(|| self.library.stage_local(source, &root, cancelled))?;
        if added {
            self.library.books.push(book);
        }
        Ok(added)
    }

    /// Prepare a downloaded book on the sync worker. Only metadata and paths
    /// cross the UI queue, even if a large local import is about to commit.
    pub fn from_remote(root: &Path, remote: RemoteLibraryBook) -> LibraryResult<Self> {
        let mut batch = Self {
            library: LocalLibrary {
                root: root.to_owned(),
                books: Vec::new(),
            },
            original_len: 0,
            staging: None,
        };
        let book = LocalLibrary::stage_remote(batch.staging_root()?, root, remote)?;
        batch.library.books.push(book);
        Ok(batch)
    }

    pub fn staged_books(&self) -> &[LibraryBook] {
        &self.library.books[self.original_len..]
    }

    /// Commit completed books even when cancelled. The caller serializes this
    /// short step with other writers, never the scan, network or parsing.
    pub fn finish(mut self) -> LibraryResult<Vec<LibraryBook>> {
        if self.staged_books().is_empty() {
            return Ok(Vec::new());
        }
        let mut added = self.library.books.split_off(self.original_len);
        // Discard the scan's lookup snapshot before loading the current manifest.
        drop(self.library.books);
        let root = &self.library.root;
        let mut manifest = read_manifest(root)?;
        let existing: std::collections::HashSet<_> =
            manifest.books.iter().map(|book| book.id.as_str()).collect();
        added.retain(|book| !existing.contains(book.id.as_str()));
        if added.is_empty() {
            return Ok(added);
        }

        let mut published = PublishedAssets::default();
        for book in &mut added {
            published.promote(&mut book.path, &root.join(BOOKS_DIRECTORY))?;
            if let Some(path) = &mut book.cover_path {
                published.promote(path, &root.join(COVERS_DIRECTORY))?;
            }
        }
        manifest.books.extend(added.iter().map(StoredBook::from));
        write_json_atomic(&root.join(MANIFEST_FILE), &manifest)?;
        published.0.clear();
        Ok(added)
    }
}

/// Drop rolls back only files promoted by this commit. Duplicate books remain
/// in their private temporary directory and never touch another writer's files.
#[derive(Default)]
struct PublishedAssets(Vec<PathBuf>);

impl PublishedAssets {
    fn promote(&mut self, path: &mut PathBuf, directory: &Path) -> io::Result<()> {
        let target = directory.join(path.file_name().expect("staged asset name"));
        fs::rename(&*path, &target)?;
        self.0.push(target.clone());
        *path = target;
        Ok(())
    }
}

impl Drop for PublishedAssets {
    fn drop(&mut self) {
        for path in &self.0 {
            remove_if_exists_warn(path);
        }
    }
}

pub struct LibraryMetadataUpdate {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct StoredLibrary {
    version: u32,
    #[serde(default)]
    books: Vec<StoredBook>,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredBook {
    id: String,
    title: String,
    #[serde(default)]
    authors: Vec<String>,
    file_name: String,
    storage_name: String,
    cover_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cached_toc: Option<Vec<TocEntry>>,
    added_at: u64,
}

impl From<&LibraryBook> for StoredBook {
    fn from(book: &LibraryBook) -> Self {
        Self {
            cached_toc: book.cached_toc.as_ref().map(|toc| toc.to_vec()),
            id: book.id.clone(),
            title: book.title.clone(),
            authors: book.authors.clone(),
            file_name: book.file_name.clone(),
            storage_name: book
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned(),
            cover_name: book
                .cover_path
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .map(str::to_owned),
            added_at: book.added_at,
        }
    }
}

fn read_manifest(root: &Path) -> LibraryResult<StoredLibrary> {
    let manifest_path = root.join(MANIFEST_FILE);
    let stored = if manifest_path.try_exists().inspect_err(|_| {
        crate::diagnostics::startup::file_error("library.index.stat", &manifest_path)
    })? {
        let bytes = fs::read(&manifest_path).inspect_err(|_| {
            crate::diagnostics::startup::file_error("library.index.read", &manifest_path)
        })?;
        let stored: StoredLibrary = serde_json::from_slice(&bytes).inspect_err(|_| {
            crate::diagnostics::startup::file_error("library.index.decode", &manifest_path)
        })?;
        if stored.version != LIBRARY_VERSION {
            crate::diagnostics::startup::file_error("library.index.version", &manifest_path);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("不支持的本地书架版本：{}", stored.version),
            )
            .into());
        }
        stored
    } else {
        StoredLibrary {
            version: LIBRARY_VERSION,
            books: Vec::new(),
        }
    };
    Ok(stored)
}

fn open_import_snapshot(
    name: &str,
    bytes: &Arc<Vec<u8>>,
    id: &str,
    library: &Path,
) -> Result<rebook_formats::OpenedPublication, rebook_formats::FormatError> {
    match BookFormat::from_file_name(name) {
        Some(format @ (BookFormat::Mobi | BookFormat::Azw | BookFormat::Azw3)) => {
            rebook_formats::open_kindle_for_import(name, format, Arc::clone(bytes), id, library)
        }
        _ => open_bytes(bytes.as_slice(), name),
    }
}

impl LocalLibrary {
    pub fn load_from(root: PathBuf) -> LibraryResult<Self> {
        for (directory, stage) in [
            (BOOKS_DIRECTORY, "library.books.create"),
            (COVERS_DIRECTORY, "library.covers.create"),
        ] {
            let path = root.join(directory);
            fs::create_dir_all(&path).inspect_err(|_| {
                crate::diagnostics::startup::file_error(stage, &path)
            })?;
        }
        let stored = read_manifest(&root)?;

        let mut books = stored
            .books
            .into_iter()
            .map(|book| {
                let cover_path = book
                    .cover_name
                    .as_deref()
                    .filter(|name| Path::new(name).file_name().and_then(|n| n.to_str()) == Some(*name))
                    .map(|name| root.join(COVERS_DIRECTORY).join(name))
                    .filter(|path| path.is_file());
                let cached_toc =
                    load_toc_metadata(&root, &book.id).or_else(|| book.cached_toc.map(Arc::from));
                LibraryBook {
                    cached_toc,
                    id: book.id,
                    title: book.title,
                    authors: book.authors,
                    file_name: book.file_name,
                    path: root.join(BOOKS_DIRECTORY).join(book.storage_name),
                    cover_path,
                    added_at: book.added_at,
                }
            })
            .collect::<Vec<_>>();
        books.sort_by_key(|book| std::cmp::Reverse(book.added_at));
        Ok(Self { root, books })
    }

    /// Fetch only the requested cover for virtualized/mobile shelves.
    pub fn load_cover_from(root: &Path, id: &str) -> LibraryResult<Option<Vec<u8>>> {
        let book = read_manifest(root)?
            .books
            .into_iter()
            .find(|book| book.id == id);
        Ok(book
            .and_then(|book| book.cover_name)
            .and_then(|name| fs::read(root.join(COVERS_DIRECTORY).join(name)).ok()))
    }

    /// Locate one source without loading the covers or TOCs of the whole library.
    pub fn cover_source_from(root: &Path, id: &str) -> LibraryResult<Option<PathBuf>> {
        Ok(read_manifest(root)?
            .books
            .into_iter()
            .find(|book| book.id == id)
            .map(|book| root.join(BOOKS_DIRECTORY).join(book.storage_name)))
    }

    /// Commit a worker's extracted cover against the latest manifest. The caller must
    /// serialize this short commit with imports/removals, after parsing outside the lock.
    pub fn store_missing_cover_from(
        root: &Path,
        id: &str,
        bytes: &[u8],
    ) -> LibraryResult<Option<Vec<u8>>> {
        let mut stored = read_manifest(root)?;
        let Some(book) = stored.books.iter_mut().find(|book| book.id == id) else {
            return Ok(None);
        };
        if let Some(existing) = book
            .cover_name
            .as_ref()
            .and_then(|name| fs::read(root.join(COVERS_DIRECTORY).join(name)).ok())
        {
            return Ok(Some(existing));
        }
        let name = format!("{id}.cover");
        write_bytes_atomic(&root.join(COVERS_DIRECTORY).join(&name), bytes)?;
        book.cover_name = Some(name);
        write_json_atomic(&root.join(MANIFEST_FILE), &stored)?;
        Ok(Some(bytes.to_vec()))
    }

    pub fn adopt_cover(&mut self, id: &str) {
        if let Some(book) = self
            .books
            .iter_mut()
            .find(|book| book.id == id && book.cover_path.is_none())
        {
            book.cover_path = Some(self.root.join(COVERS_DIRECTORY).join(format!("{id}.cover")));
        }
    }

    /// In-memory adoption only; metadata I/O is performed by the opening worker.
    pub fn adopt_cached_toc(&mut self, id: &str, toc: Arc<[TocEntry]>) {
        if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
            book.cached_toc = Some(toc);
        }
    }

    pub fn books(&self) -> &[LibraryBook] {
        &self.books
    }

    pub fn import_files(&mut self, paths: &[PathBuf]) -> LibraryResult<ImportSummary> {
        let mut summary = ImportSummary::default();
        for path in paths {
            if self.import_file(path)? {
                summary.imported += 1;
            } else {
                summary.duplicates += 1;
            }
        }
        Ok(summary)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn begin_import_batch(&self) -> LibraryImportBatch {
        LibraryImportBatch {
            library: Self {
                root: self.root.clone(),
                books: self.books.clone(),
            },
            original_len: self.books.len(),
            staging: None,
        }
    }

    pub fn adopt_imports(&mut self, added: Vec<LibraryBook>) {
        self.books.extend(added);
        self.books
            .sort_by_key(|book| std::cmp::Reverse(book.added_at));
    }

    pub fn import_for_open(&mut self, source_path: &Path) -> LibraryResult<(LibraryBook, bool)> {
        let (book, added) = isolate_book(|| self.stage_local(source_path, &self.root, || false))?;
        if added {
            self.commit_staged(&book)?;
        }
        Ok((book, added))
    }

    fn stage_local(
        &self,
        source_path: &Path,
        root: &Path,
        cancelled: impl Fn() -> bool,
    ) -> LibraryResult<(LibraryBook, bool)> {
        if let Some(book) = self.books.iter().find(|book| book.path == source_path) {
            return Ok((book.clone(), false));
        }

        let file_name = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "书籍文件名不是有效 Unicode")
            })?
            .to_owned();
        // EPUBs opened from Finder go through import before reaching the reader.
        // Reuse the file-backed parser and its content ID instead of retaining
        // the input and a second copy while extracting the cover.
        let mut packed = None;
        let (publication, id, content) =
            if BookFormat::from_file_name(&file_name) == Some(BookFormat::Epub) {
                if source_path.is_dir() {
                    let directory = root.join(BOOKS_DIRECTORY);
                    fs::create_dir_all(&directory)?;
                    let mut file = tempfile::Builder::new().suffix(".epub").tempfile_in(directory)?;
                    rebook_formats::pack_epub_directory(source_path, file.as_file_mut(), &cancelled)?;
                    packed = Some(file.into_temp_path());
                }
                let input: &Path = packed.as_deref().unwrap_or(source_path);
                let publication = rebook_formats::open_file(input)?;
                let id = publication.book().id.to_string();
                if let Some(book) = self.books.iter().find(|book| book.id == id) {
                    return Ok((book.clone(), false));
                }
                (publication, id, None)
            } else {
                let bytes = if BookFormat::from_file_name(&file_name).is_some_and(|f| f.is_markdown()) {
                    rebook_formats::read_markdown_for_import(source_path, &cancelled)?
                } else {
                    fs::read(source_path)?
                };
                let id = format!("{:x}", Sha256::digest(&bytes));
                if let Some(book) = self.books.iter().find(|book| book.id == id) {
                    return Ok((book.clone(), false));
                }
                let bytes = Arc::new(bytes);
                let publication = open_import_snapshot(&file_name, &bytes, &id, &self.root)?;
                (publication, id, Some(bytes))
            };
        let metadata = &publication.book().metadata;
        let title = if metadata.title.trim().is_empty() {
            title_from_file_name(source_path)
        } else {
            metadata.title.trim().to_owned()
        };
        let format = publication.format();
        let storage_name = format!("{id}.{}", format.storage_extension());
        let cover = publication.cover_bytes();
        let cover_path = cover.map(|_| root.join(COVERS_DIRECTORY).join(format!("{id}.cover")));
        let book = LibraryBook {
            cached_toc: Some(publication.book().table_of_contents.clone().into()),
            id,
            title,
            authors: metadata.authors.clone(),
            file_name,
            path: root.join(BOOKS_DIRECTORY).join(storage_name),
            cover_path,
            added_at: unix_timestamp_millis(),
        };
        if cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        Self::write_assets(&book, cover, |path| match (packed, content) {
            (Some(file), _) => file.persist(path).map_err(|e| e.error),
            (_, Some(bytes)) => write_bytes_atomic(path, &bytes),
            (None, None) => copy_epub_atomic(source_path, path, &book.id),
        })?;
        Ok((book, true))
    }

    pub fn import_remote(&mut self, remote: RemoteLibraryBook) -> LibraryResult<bool> {
        if self.books.iter().any(|book| book.id == remote.id) {
            return Ok(false);
        }
        let book = Self::stage_remote(&self.root, &self.root, remote)?;
        self.commit_staged(&book)?;
        Ok(true)
    }

    fn stage_remote(root: &Path, library: &Path, remote: RemoteLibraryBook) -> LibraryResult<LibraryBook> {
        let digest = format!("{:x}", Sha256::digest(&remote.content));
        if digest != remote.id || digest != remote.content_sha256 {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "远端书籍内容哈希与清单不一致").into(),
            );
        }
        let bytes = Arc::new(remote.content);
        let publication = open_import_snapshot(&remote.file_name, &bytes, &remote.id, library)?;
        let metadata = &publication.book().metadata;
        let title = if remote.title.trim().is_empty() {
            metadata.title.trim().to_owned()
        } else {
            remote.title.trim().to_owned()
        };
        let authors = if remote.authors.is_empty() {
            metadata.authors.clone()
        } else {
            remote.authors.clone()
        };
        let storage_name = format!("{}.{}", remote.id, publication.format().storage_extension());
        let cover = remote
            .cover
            .as_deref()
            .or_else(|| publication.cover_bytes());
        let cover_path = cover.map(|_| {
            root.join(COVERS_DIRECTORY)
                .join(format!("{}.cover", remote.id))
        });
        let book = LibraryBook {
            cached_toc: Some(publication.book().table_of_contents.clone().into()),
            id: remote.id,
            title,
            authors,
            file_name: remote.file_name,
            path: root.join(BOOKS_DIRECTORY).join(storage_name),
            cover_path,
            added_at: remote.added_at,
        };
        Self::write_assets(&book, cover, |path| {
            write_bytes_atomic(path, &bytes)
        })?;
        Ok(book)
    }

    fn import_file(&mut self, source_path: &Path) -> LibraryResult<bool> {
        self.import_for_open(source_path)
            .map(|(_, imported)| imported)
    }

    pub fn remove(&mut self, id: &str) -> LibraryResult<bool> {
        let Some(index) = self.books.iter().position(|book| book.id == id) else {
            return Ok(false);
        };
        let book = self.books[index].clone();
        let mut books = self.books.clone();
        books.remove(index);
        self.persist_books(&books)?;
        self.books = books;
        self.cleanup_book_files(&book);
        Ok(true)
    }

    pub fn update_metadata(
        &mut self,
        id: &str,
        title: &str,
        authors: &[String],
    ) -> LibraryResult<bool> {
        self.update_metadata_batch(&[LibraryMetadataUpdate {
            id: id.to_owned(),
            title: title.to_owned(),
            authors: authors.to_vec(),
        }])
    }

    pub fn update_metadata_batch(
        &mut self,
        updates: &[LibraryMetadataUpdate],
    ) -> LibraryResult<bool> {
        let mut changed_books: Option<Vec<LibraryBook>> = None;
        for update in updates {
            let current = changed_books.as_ref().unwrap_or(&self.books);
            let Some(index) = current.iter().position(|book| book.id == update.id) else {
                continue;
            };
            let title = update.title.trim();
            let mut authors = update
                .authors
                .iter()
                .map(|author| author.trim().to_owned())
                .filter(|author| !author.is_empty())
                .collect::<Vec<_>>();
            authors.dedup();
            let title_changed = !title.is_empty() && current[index].title != title;
            let authors_changed = !authors.is_empty() && current[index].authors != authors;
            if !title_changed && !authors_changed {
                continue;
            }
            // Compare before cloning covers; one changed batch needs only one clone and one commit.
            let books = changed_books.get_or_insert_with(|| self.books.clone());
            if title_changed {
                title.clone_into(&mut books[index].title);
            }
            if authors_changed {
                books[index].authors = authors;
            }
        }
        let Some(books) = changed_books else {
            return Ok(false);
        };
        self.persist_books(&books)?;
        self.books = books;
        Ok(true)
    }

    #[cfg(test)]
    fn persist(&self) -> LibraryResult<()> {
        self.persist_books(&self.books)
    }

    /// Persist background-generated covers only for books still present and missing one.
    pub fn update_missing_covers(&mut self, covers: &[(String, Vec<u8>)]) -> LibraryResult<()> {
        if covers.is_empty() {
            return Ok(());
        }
        let mut books = self.books.clone();
        let mut changed = false;
        for (id, bytes) in covers {
            let Some(book) = books
                .iter_mut()
                .find(|book| &book.id == id && book.cover_path.is_none())
            else {
                continue;
            };
            let path = self.root.join(COVERS_DIRECTORY).join(format!("{id}.cover"));
            write_bytes_atomic(&path, bytes)?;
            book.cover_path = Some(path);
            changed = true;
        }
        if changed {
            self.persist_books(&books)?;
            self.books = books;
        }
        Ok(())
    }

    fn persist_books(&self, books: &[LibraryBook]) -> LibraryResult<()> {
        let stored = StoredLibrary {
            version: LIBRARY_VERSION,
            books: books.iter().map(StoredBook::from).collect(),
        };
        write_json_atomic(&self.root.join(MANIFEST_FILE), &stored)?;
        Ok(())
    }

    fn write_assets(
        book: &LibraryBook,
        cover: Option<&[u8]>,
        write_book: impl FnOnce(&Path) -> io::Result<()>,
    ) -> LibraryResult<()> {
        write_book(&book.path)?;
        if let (Some(path), Some(cover)) = (&book.cover_path, cover)
            && let Err(error) = write_bytes_atomic(path, cover)
        {
            remove_if_exists_warn(&book.path);
            return Err(error.into());
        }

        Ok(())
    }

    fn commit_staged(&mut self, book: &LibraryBook) -> LibraryResult<()> {
        let mut books = self.books.clone();
        books.push(book.clone());
        books.sort_by_key(|entry| std::cmp::Reverse(entry.added_at));
        if let Err(error) = self.persist_books(&books) {
            remove_if_exists_warn(&book.path);
            if let Some(path) = &book.cover_path {
                remove_if_exists_warn(path);
            }
            return Err(error);
        }
        self.books = books;
        Ok(())
    }

    fn cleanup_book_files(&self, book: &LibraryBook) {
        remove_if_exists_warn(&toc_metadata_path(&self.root, &book.id));
        remove_if_exists_warn(&book.path);
        remove_if_exists_warn(
            &self
                .root
                .join(COVERS_DIRECTORY)
                .join(format!("{}.cover", book.id)),
        );
    }
}

/// Verify the exact bytes committed to the library. A replacement between
/// metadata extraction and the copy must not be stored under the old ID.
fn copy_epub_atomic(source: &Path, destination: &Path, id: &str) -> io::Result<()> {
    use std::io::{Read, Write};

    crate::persistence::write_file_atomic(destination, |output| {
        let mut input = fs::File::open(source)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 128 * 1024];
        let mut remaining = input.metadata()?.len();
        while remaining > 0 {
            let len = remaining.min(buf.len() as u64) as usize;
            input.read_exact(&mut buf[..len])?;
            hash.update(&buf[..len]);
            output.write_all(&buf[..len])?;
            remaining -= len as u64;
        }
        if input.read(&mut buf[..1])? != 0 || format!("{:x}", hash.finalize()) != id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "EPUB changed during import",
            ));
        }
        Ok(())
    })
}

fn title_from_file_name(path: &Path) -> String {
    path.file_stem()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("未命名书籍")
        .to_owned()
}

fn unix_timestamp_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_if_exists_warn(path: &Path) {
    if let Err(error) = remove_if_exists(path) {
        tracing::warn!(%error, path = %path.display(), "failed to clean unreferenced library file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    #[test]
    fn one_parser_panic_does_not_discard_other_staged_books() {
        let root = tempfile::tempdir().unwrap();
        let library = LocalLibrary::load_from(root.path().join("library")).unwrap();
        let mut batch = library.begin_import_batch();
        let source = root.path().join("sample.txt");
        std::fs::write(&source, "First chapter").unwrap();
        assert!(batch.add(&source).unwrap());
        std::fs::write(&source, "Second chapter").unwrap();
        let error = batch.add_cancellable(&source, || panic!("simulated parser panic")).unwrap_err();
        assert!(error.is::<ImportPanic>());
        assert!(batch.add(&source).unwrap());
        assert_eq!(batch.finish().unwrap().len(), 2);
        assert_eq!(LocalLibrary::load_from(root.path().join("library")).unwrap().books().len(), 2);
    }

    #[test]
    fn visible_cover_backfill_rechecks_latest_metadata_and_removal() {
        let root = test_directory("visible-cover-backfill");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        library.books.push(LibraryBook {
            cached_toc: None,
            id: "missing".into(),
            title: "Original title".into(),
            authors: Vec::new(),
            file_name: "source.epub".into(),
            path: root.join(BOOKS_DIRECTORY).join("missing.epub"),
            cover_path: None,
            added_at: 1,
        });
        library.persist().unwrap();
        assert_eq!(LocalLibrary::cover_source_from(&root, "missing").unwrap(),
            Some(root.join(BOOKS_DIRECTORY).join("missing.epub")));
        // A sync/import can update the manifest while the worker extracts the image.
        library.books[0].title = "Updated by sync".into();
        library.persist().unwrap();
        assert_eq!(LocalLibrary::store_missing_cover_from(&root, "missing", b"generated").unwrap(),
            Some(b"generated".to_vec()));
        assert_eq!(LocalLibrary::load_from(root.clone()).unwrap().books()[0].title, "Updated by sync");
        assert_eq!(LocalLibrary::store_missing_cover_from(&root, "missing", b"stale").unwrap(),
            Some(b"generated".to_vec()));
        // Recover a manifest entry whose named image file went missing as well.
        fs::remove_file(root.join(COVERS_DIRECTORY).join("missing.cover")).unwrap();
        assert_eq!(LocalLibrary::store_missing_cover_from(&root, "missing", b"recovered").unwrap(),
            Some(b"recovered".to_vec()));
        LocalLibrary::load_from(root.clone()).unwrap().remove("missing").unwrap();
        assert!(LocalLibrary::store_missing_cover_from(&root, "missing", b"orphan").unwrap().is_none());
        assert!(!root.join(COVERS_DIRECTORY).join("missing.cover").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_cover_backfill_persists_without_overwriting_existing_covers() {
        let root = test_directory("cover-backfill");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        for (id, has_cover) in [("missing", false), ("existing", true)] {
            library.books.push(LibraryBook {
                cached_toc: None,
                id: id.into(),
                title: id.into(),
                authors: Vec::new(),
                file_name: format!("{id}.epub"),
                path: root.join(BOOKS_DIRECTORY).join(format!("{id}.epub")),
                cover_path: has_cover.then(|| root.join(COVERS_DIRECTORY).join(format!("{id}.cover"))),
                added_at: 1,
            });
        }
        fs::write(
            root.join(COVERS_DIRECTORY).join("existing.cover"),
            b"original",
        )
        .unwrap();
        library.persist().unwrap();
        library
            .update_missing_covers(&[
                ("missing".into(), b"generated".to_vec()),
                ("existing".into(), b"replacement".to_vec()),
                ("removed".into(), b"orphan".to_vec()),
            ])
            .unwrap();
        let loaded = LocalLibrary::load_from(root.clone()).unwrap();
        for (id, expected) in [("missing", "generated"), ("existing", "original")] {
            let book = loaded.books.iter().find(|b| b.id == id).unwrap();
            let path = book.cover_path.as_ref().unwrap();
            assert_eq!(fs::read(path).unwrap(), expected.as_bytes());
        }
        assert!(!root.join(COVERS_DIRECTORY).join("removed.cover").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metadata_batch_skips_unchanged_writes_and_commits_atomically() {
        let root = test_directory("metadata-batch");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        for id in ["first", "second"] {
            library.books.push(LibraryBook {
                cached_toc: None,
                id: id.into(),
                title: id.into(),
                authors: Vec::new(),
                file_name: format!("{id}.pdf"),
                path: root.join(BOOKS_DIRECTORY).join(format!("{id}.pdf")),
                cover_path: None,
                added_at: 1,
            });
        }
        fs::create_dir(root.join(MANIFEST_FILE)).unwrap();
        assert!(
            !library
                .update_metadata_batch(&[LibraryMetadataUpdate {
                    id: "first".into(),
                    title: "first".into(),
                    authors: Vec::new(),
                }])
                .unwrap()
        );
        let updates = ["first", "second"].map(|id| LibraryMetadataUpdate {
            id: id.into(),
            title: format!("Updated {id}"),
            authors: vec![" Author ".into()],
        });
        assert!(library.update_metadata_batch(&updates).is_err());
        assert_eq!(library.books[0].title, "first");
        assert_eq!(library.books[1].title, "second");
        fs::remove_dir(root.join(MANIFEST_FILE)).unwrap();
        assert!(library.update_metadata_batch(&updates).unwrap());
        let restored = LocalLibrary::load_from(root.clone()).unwrap();
        assert!(
            restored
                .books
                .iter()
                .all(|book| book.title.starts_with("Updated ") && book.authors == ["Author"])
        );
        fs::remove_file(root.join(MANIFEST_FILE)).unwrap();
        fs::remove_dir(root.join(BOOKS_DIRECTORY)).unwrap();
        fs::remove_dir(root.join(COVERS_DIRECTORY)).unwrap();
        fs::remove_dir(root).unwrap();
    }

    const FIXTURE_ENTRIES: [&str; 5] = [
        "META-INF/container.xml",
        "OPS/package.opf",
        "OPS/nav.xhtml",
        "OPS/Styles/book.css",
        "OPS/Text/chapter.xhtml",
    ];

    #[test]
    fn manifest_round_trip_preserves_book_order_and_metadata() {
        let root = test_directory("manifest-round-trip");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        let managed_path = root.join(BOOKS_DIRECTORY).join("first.epub");
        fs::write(&managed_path, b"fixture").unwrap();
        library.books.push(LibraryBook {
            cached_toc: None,
            id: "first".into(),
            title: "第一本书".into(),
            authors: vec!["作者".into()],
            file_name: "source.epub".into(),
            path: managed_path,
            cover_path: None,
            added_at: 42,
        });
        library.persist().unwrap();

        let loaded = LocalLibrary::load_from(root.clone()).unwrap();
        assert_eq!(loaded.books.len(), 1);
        assert_eq!(loaded.books[0].title, "第一本书");
        assert_eq!(loaded.books[0].authors, ["作者"]);
        assert_eq!(loaded.books[0].file_name, "source.epub");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remove_deletes_only_the_managed_book() {
        let root = test_directory("remove-managed-book");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        let managed_path = root.join(BOOKS_DIRECTORY).join("managed.epub");
        fs::write(&managed_path, b"fixture").unwrap();
        library.books.push(LibraryBook {
            cached_toc: None,
            id: "managed".into(),
            title: "Managed".into(),
            authors: Vec::new(),
            file_name: "original.epub".into(),
            path: managed_path.clone(),
            cover_path: None,
            added_at: 1,
        });
        library.persist().unwrap();

        assert!(library.remove("managed").unwrap());
        assert!(!managed_path.exists());
        assert!(library.books.is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_epub_is_normalized_once_without_personal_sidecars() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("book.epub");
        let original = root.path().join("source.epub");
        build_fixture(&original);
        zip::ZipArchive::new(fs::File::open(&original).unwrap())
            .unwrap()
            .extract(&source)
            .unwrap();
        let apple = source.join("iTunesMetadata.plist");
        fs::write(&apple, "private").unwrap();
        fs::write(source.join("iTunesMetadata-original.plist"), "private").unwrap();
        fs::write(source.join("META-INF/iTunesMetadata.plist"), "resource").unwrap();
        fs::write(
            source.join("META-INF/com.apple.ibooks.display-options.xml"),
            "<display_options/>",
        )
        .unwrap();
        let mut library = LocalLibrary::load_from(root.path().join("data")).unwrap();
        assert!(
            library
                .begin_import_batch()
                .add_cancellable(&source, || true)
                .is_err()
        );
        let (book, added) = library.import_for_open(&source).unwrap();
        assert!(added && book.path.is_file());
        assert_eq!(book.file_name, "book.epub");
        let mut archive = zip::ZipArchive::new(fs::File::open(&book.path).unwrap()).unwrap();
        assert_eq!(archive.by_index(0).unwrap().name().unwrap(), "mimetype");
        assert_eq!(
            archive.by_index(0).unwrap().compression(),
            CompressionMethod::Stored
        );
        assert!(archive.by_name("iTunesMetadata.plist").is_err());
        assert!(archive.by_name("iTunesMetadata-original.plist").is_err());
        assert!(archive.by_name("META-INF/iTunesMetadata.plist").is_ok());
        assert!(
            archive
                .by_name("META-INF/com.apple.ibooks.display-options.xml")
                .is_ok()
        );
        assert_eq!(fs::read_to_string(&apple).unwrap(), "private");
        fs::write(&apple, "changed").unwrap();
        assert!(!library.begin_import_batch().add(&source).unwrap());
        assert_eq!(library.books().len(), 1);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&original, source.join("link")).unwrap();
            assert!(library.import_for_open(&source).is_err());
        }
    }

    #[test]
    fn mismatched_epub_does_not_replace_the_managed_copy() {
        let root = test_directory("epub-copy");
        let source = root.join("source.epub");
        let dest = root.join("managed.epub");
        let data = vec![0x53; 256 * 1024 + 1];
        fs::write(&source, &data).unwrap();
        fs::write(&dest, b"original").unwrap();
        assert!(super::copy_epub_atomic(&source, &dest, "wrong").is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        let id = format!("{:x}", Sha256::digest(&data));
        super::copy_epub_atomic(&source, &dest, &id).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), data);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_extracts_metadata_copies_content_and_skips_duplicates() {
        let root = test_directory("import-epub");
        let source = root.join("source.epub");
        build_fixture(&source);
        let mut library = LocalLibrary::load_from(root.join("data")).unwrap();

        let first = library.import_files(std::slice::from_ref(&source)).unwrap();
        assert_eq!(first.imported, 1);
        assert_eq!(first.duplicates, 0);
        assert_eq!(library.books[0].title, "Rebook 原生渲染样板");
        assert_eq!(library.books[0].authors, ["Rebook"]);
        assert!(library.books[0].path.exists());
        assert_ne!(library.books[0].path, source);
        let publication = open_bytes(fs::read(&source).unwrap(), "source.epub").unwrap();
        assert_eq!(publication.book().id.as_str(), library.books[0].id);

        let second = library.import_files(std::slice::from_ref(&source)).unwrap();
        assert_eq!(second.imported, 0);
        assert_eq!(second.duplicates, 1);
        assert_eq!(library.books.len(), 1);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metadata_update_is_persisted_without_replacing_values_with_empty_fields() {
        let root = test_directory("metadata-update");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        let managed_path = root.join(BOOKS_DIRECTORY).join("book.pdf");
        fs::write(&managed_path, b"fixture").unwrap();
        library.books.push(LibraryBook {
            cached_toc: None,
            id: "book".into(),
            title: "filename".into(),
            authors: Vec::new(),
            file_name: "book.pdf".into(),
            path: managed_path,
            cover_path: None,
            added_at: 1,
        });
        library.persist().unwrap();

        assert!(
            library
                .update_metadata("book", "Recognized title", &[" Author ".into()])
                .unwrap()
        );
        assert!(
            !library
                .update_metadata("book", "", &Vec::<String>::new())
                .unwrap()
        );

        let loaded = LocalLibrary::load_from(root.clone()).unwrap();
        assert_eq!(loaded.books[0].title, "Recognized title");
        assert_eq!(loaded.books[0].authors, ["Author"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn opening_an_external_book_imports_once_and_returns_the_managed_copy() {
        let root = test_directory("open-import-epub");
        let source = root.join("source.epub");
        build_fixture(&source);
        let mut library = LocalLibrary::load_from(root.join("data")).unwrap();

        let (imported, was_imported) = library.import_for_open(&source).unwrap();
        assert!(was_imported);
        assert_ne!(imported.path, source);
        assert!(imported.path.exists());
        assert_eq!(library.books().len(), 1);

        let (duplicate, was_imported) = library.import_for_open(&source).unwrap();
        assert!(!was_imported);
        assert_eq!(duplicate.id, imported.id);
        assert_eq!(duplicate.path, imported.path);
        assert_eq!(library.books().len(), 1);

        let (managed, was_imported) = library.import_for_open(&imported.path).unwrap();
        assert!(!was_imported);
        assert_eq!(managed.id, imported.id);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn batch_import_deduplicates_and_rolls_back_uncommitted_assets() {
        let root = test_directory("import-batch");
        let source = root.join("source.epub");
        build_fixture(&source);
        let data = root.join("data");
        let mut library = LocalLibrary::load_from(data.clone()).unwrap();
        let mut batch = library.begin_import_batch();
        assert!(batch.add(&source).unwrap());
        assert!(!batch.add(&source).unwrap());
        fs::create_dir(data.join(MANIFEST_FILE)).unwrap();
        assert!(batch.finish().is_err());
        assert_eq!(fs::read_dir(data.join(BOOKS_DIRECTORY)).unwrap().count(), 0);
        assert_eq!(fs::read_dir(data.join(COVERS_DIRECTORY)).unwrap().count(), 0);
        fs::remove_dir(data.join(MANIFEST_FILE)).unwrap();
        let mut batch = library.begin_import_batch();
        assert!(batch.add(&source).unwrap());
        library.adopt_imports(batch.finish().unwrap());
        assert_eq!(library.books().len(), 1);
        assert_eq!(LocalLibrary::load_from(data).unwrap().books().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn markdown_snapshots_only_references_and_survives_cloud_transfer() {
        use rebook_publication::PublicationUrl;
        let root = test_directory("markdown-images");
        let source = root.join("notes.markdown");
        let dir = root.join("images");
        fs::create_dir_all(&dir).unwrap();
        let body = "# Notes\n\n![map](images/my%20map.png)";
        fs::write(&source, body).unwrap();
        fs::write(dir.join("my map.png"), b"image data").unwrap();
        fs::write(dir.join("irrelevant.png"), b"other").unwrap();
        let mut library = LocalLibrary::load_from(root.join("local")).unwrap();
        let (first, added) = library.import_for_open(&source).unwrap();
        assert!(added);
        assert_eq!(first.path.extension().unwrap(), "mdz");
        assert_eq!(first.file_name, "notes.markdown");
        let bytes = fs::read(&first.path).unwrap();
        assert_eq!(zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap().len(), 2);
        fs::write(dir.join("irrelevant.png"), b"modified").unwrap();
        assert!(!library.import_for_open(&source).unwrap().1);
        fs::write(dir.join("my map.png"), b"updated").unwrap();
        assert_ne!(library.import_for_open(&source).unwrap().0.id, first.id);
        fs::remove_dir_all(dir).unwrap();
        fs::remove_file(source).unwrap();

        let mut remote = remote_fixture(bytes);
        remote.file_name = first.file_name;
        remote.cover = None;
        let mut receiving = LocalLibrary::load_from(root.join("receiver")).unwrap();
        assert!(receiving.import_remote(remote).unwrap());
        let copy = &receiving.books()[0];
        assert_eq!(copy.id, first.id);
        {
            let publication = rebook_formats::open_file_for_reading(&copy.path, Some(&copy.id)).unwrap();
            assert_eq!(publication.format(), BookFormat::MarkdownZip);
            let reader = publication.source();
            assert!(!reader.parse_section(0).unwrap().blocks.is_empty());
            let image = reader.resource(&PublicationUrl::parse("Text/image-1.png").unwrap()).unwrap();
            assert_eq!(image.bytes.as_ref(), b"image data");
        }
        fs::remove_dir_all(root).unwrap();
    }

    fn remote_fixture(content: Vec<u8>) -> RemoteLibraryBook {
        let id = format!("{:x}", Sha256::digest(&content));
        RemoteLibraryBook {
            id: id.clone(),
            content_sha256: id,
            title: "Cloud title".into(),
            authors: vec!["Cloud author".into()],
            file_name: "download.epub".into(),
            content,
            added_at: 123,
            cover: Some(b"original cover".to_vec()),
        }
    }

    #[test]
    fn overlapping_imports_merge_latest_manifest_and_preserve_metadata() {
        let root = tempfile::tempdir().unwrap();
        let epub = root.path().join("source.epub");
        build_fixture(&epub);
        let txt = root.path().join("another.txt");
        fs::write(&txt, "Another book").unwrap();
        let data = root.path().join("library");
        let mut library = LocalLibrary::load_from(data.clone()).unwrap();
        let mut batch = library.begin_import_batch();
        assert!(batch.add(&epub).unwrap());
        assert!(batch.add(&txt).unwrap());
        let remote = remote_fixture(fs::read(&epub).unwrap());
        let cloud = LibraryImportBatch::from_remote(&data, remote.clone()).unwrap();
        assert_eq!(fs::read_dir(data.join(BOOKS_DIRECTORY)).unwrap().count(), 0);
        library.adopt_imports(cloud.finish().unwrap());
        library
            .update_metadata(&remote.id, "Edited", &["Author".into()])
            .unwrap();

        let added = batch.finish().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].file_name, "another.txt");
        let loaded = LocalLibrary::load_from(data.clone()).unwrap();
        assert_eq!(loaded.books.len(), 2);
        let book = loaded
            .books
            .iter()
            .find(|book| book.id == remote.id)
            .unwrap();
        assert_eq!(book.title, "Edited");
        assert_eq!(book.authors, ["Author"]);
        assert_eq!(book.added_at, 123);
        assert_eq!(fs::read(&book.path).unwrap(), remote.content);
        assert_eq!(
            fs::read(book.cover_path.as_ref().unwrap()).unwrap(),
            b"original cover"
        );
        assert!(book.cached_toc.is_some());
        assert_eq!(fs::read_dir(data.join(BOOKS_DIRECTORY)).unwrap().count(), 2);
    }

    #[test]
    fn dropping_or_failing_a_staged_import_never_removes_the_other_writer_assets() {
        let root = tempfile::tempdir().unwrap();
        let epub = root.path().join("source.epub");
        build_fixture(&epub);
        let data = root.path().join("library");
        let library = LocalLibrary::load_from(data.clone()).unwrap();
        let remote = remote_fixture(fs::read(&epub).unwrap());
        let abandoned = LibraryImportBatch::from_remote(&data, remote.clone()).unwrap();
        let mut local = library.begin_import_batch();
        local.add(&epub).unwrap();
        let mut extra = Vec::new();
        for n in 0..2 {
            let path = root.path().join(format!("extra{n}.txt"));
            fs::write(&path, format!("Extra book {n}")).unwrap();
            extra.push(path);
        }
        let mut failed = library.begin_import_batch();
        for path in [&epub, &extra[0], &extra[1]] {
            assert!(failed.add(path).unwrap());
        }
        let winner = local.finish().unwrap().pop().unwrap();
        drop(abandoned);
        // Force an error after the first additional file has been promoted.
        fs::remove_file(&failed.library.books.last().unwrap().path).unwrap();
        assert!(failed.finish().is_err());
        assert!(
            LibraryImportBatch::from_remote(&data, remote.clone())
                .unwrap()
                .finish()
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read(winner.path).unwrap(), remote.content);
        assert_eq!(fs::read_dir(data.join(BOOKS_DIRECTORY)).unwrap().count(), 1);
        assert_eq!(
            LocalLibrary::load_from(data.clone()).unwrap().books.len(),
            1
        );
        assert!(fs::read_dir(data).unwrap().all(|e| {
            !e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".import-")
        }));
    }

    #[test]
    fn failed_manifest_commit_rolls_back_imported_files_and_memory() {
        let root = test_directory("import-rollback");
        let source = root.join("source.epub");
        build_fixture(&source);
        let data_root = root.join("data");
        let mut library = LocalLibrary::load_from(data_root.clone()).unwrap();
        fs::create_dir(data_root.join(MANIFEST_FILE)).unwrap();

        assert!(library.import_files(&[source]).is_err());
        assert!(library.books().is_empty());
        assert_eq!(
            fs::read_dir(data_root.join(BOOKS_DIRECTORY))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            fs::read_dir(data_root.join(COVERS_DIRECTORY))
                .unwrap()
                .count(),
            0
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_remove_commit_keeps_book_and_managed_file() {
        let root = test_directory("remove-rollback");
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        let managed_path = root.join(BOOKS_DIRECTORY).join("managed.epub");
        fs::write(&managed_path, b"fixture").unwrap();
        library.books.push(LibraryBook {
            cached_toc: None,
            id: "managed".into(),
            title: "Managed".into(),
            authors: Vec::new(),
            file_name: "original.epub".into(),
            path: managed_path.clone(),
            cover_path: None,
            added_at: 1,
        });
        library.persist().unwrap();
        fs::remove_file(root.join(MANIFEST_FILE)).unwrap();
        fs::create_dir(root.join(MANIFEST_FILE)).unwrap();

        assert!(library.remove("managed").is_err());
        assert_eq!(library.books().len(), 1);
        assert!(managed_path.exists());

        fs::remove_dir_all(root).unwrap();
    }

    fn build_fixture(output: &Path) {
        let fixture_root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-data/minimal-epub");
        let mut archive = ZipWriter::new(fs::File::create(output).unwrap());
        archive
            .start_file(
                "mimetype",
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .unwrap();
        archive.write_all(b"application/epub+zip").unwrap();
        for entry in FIXTURE_ENTRIES {
            archive
                .start_file(
                    entry,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
                )
                .unwrap();
            archive
                .write_all(&fs::read(fixture_root.join(entry)).unwrap())
                .unwrap();
        }
        archive.finish().unwrap();
    }

    fn test_directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "rebook-desktop-{name}-{}-{}",
            std::process::id(),
            unix_timestamp_millis()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }
}

// Per-book library metadata avoids racing background cache updates against
// library.json imports/removals/sync. Normal manifest commits also retain TOCs.
#[derive(Serialize, Deserialize)]
struct TocMetadata {
    version: u32,
    book_id: String,
    entries: Vec<TocEntry>,
}

fn toc_metadata_path(root: &Path, id: &str) -> PathBuf {
    let key = format!("{:x}", Sha256::digest(id.as_bytes()));
    root.join("metadata").join(format!("{key}.toc.json"))
}

fn load_toc_metadata(root: &Path, id: &str) -> Option<Arc<[TocEntry]>> {
    let path = toc_metadata_path(root, id);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(%error, "failed to read library TOC cache");
            return None;
        }
    };
    match serde_json::from_slice::<TocMetadata>(&bytes) {
        Ok(cache) if cache.version == 1 && cache.book_id == id => Some(cache.entries.into()),
        _ => {
            tracing::warn!("ignoring invalid library TOC cache");
            None
        }
    }
}

pub fn cache_book_toc(book: &LibraryBook, entries: &[TocEntry]) -> LibraryResult<()> {
    let Some(root) = book.path.parent().and_then(Path::parent) else {
        return Ok(());
    };
    if !book.path.is_file() {
        return Ok(());
    }
    let path = toc_metadata_path(root, &book.id);
    fs::create_dir_all(path.parent().expect("metadata parent"))?;
    write_json_atomic(
        &path,
        &TocMetadata {
            version: 1,
            book_id: book.id.clone(),
            entries: entries.to_vec(),
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod toc_cache_tests {
    use super::*;
    fn entry(label: &str) -> TocEntry {
        TocEntry {
            label: label.into(),
            href: Some(rebook_publication::PublicationUrl::parse("chapter.xhtml#part").unwrap()),
            children: vec![TocEntry {
                label: "Child".into(),
                href: None,
                children: vec![],
            }],
        }
    }
    #[test]
    fn old_manifest_loads_and_toc_cache_round_trips_without_replacing_library_metadata() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tmp")
            .join(format!("toc-cache-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let manifest = serde_json::json!({ "version": 1, "books": [{
            "id": "immutable-book", "title": "Title", "authors": [], "file_name": "book.epub",
            "storage_name": "immutable-book.epub", "cover_name": null, "added_at": 1
        }] });
        fs::write(root.join(MANIFEST_FILE), manifest.to_string()).unwrap();
        let mut library = LocalLibrary::load_from(root.clone()).unwrap();
        assert!(library.books()[0].cached_toc.is_none());
        fs::write(&library.books()[0].path, b"fixture").unwrap();
        let before = fs::read(root.join(MANIFEST_FILE)).unwrap();
        let entries = vec![entry("Chapter")];
        cache_book_toc(&library.books()[0], &entries).unwrap();
        assert_eq!(before, fs::read(root.join(MANIFEST_FILE)).unwrap());
        let loaded = LocalLibrary::load_from(root.clone()).unwrap();
        assert_eq!(
            loaded.books()[0].cached_toc.as_deref(),
            Some(entries.as_slice())
        );
        library.adopt_cached_toc("immutable-book", entries.clone().into());
        library.persist().unwrap();
        let stored: StoredLibrary =
            serde_json::from_slice(&fs::read(root.join(MANIFEST_FILE)).unwrap()).unwrap();
        assert_eq!(stored.books[0].cached_toc, Some(entries));
        assert_eq!(stored.books[0].title, "Title");
        // A damaged optional cache must not make the shelf or book unreadable.
        fs::write(toc_metadata_path(&root, "immutable-book"), b"{broken}").unwrap();
        assert!(
            LocalLibrary::load_from(root).unwrap().books()[0]
                .cached_toc
                .is_some()
        );
    }

    #[test]
    fn toc_metadata_cannot_be_applied_to_another_book_or_future_version() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tmp")
            .join(format!("toc-identity-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("metadata")).unwrap();
        let file = toc_metadata_path(&root, "book");
        for (version, id) in [(1, "other"), (2, "book")] {
            write_json_atomic(
                &file,
                &TocMetadata {
                    version,
                    book_id: id.into(),
                    entries: vec![entry("Wrong")],
                },
            )
            .unwrap();
            assert!(load_toc_metadata(&root, "book").is_none());
        }
    }
}
