//! Desktop and mobile readers opt in at open. Scope every worker, including cache hits,
//! to the generation it started with. A late task cannot discover the new path.
use crate::environment::AppPaths;
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
};

// A bad marker must never resurrect generation zero or prevent reading the book.
const UNAVAILABLE: u64 = u64::MAX;

struct State {
    paths: AppPaths,
    book: String,
    root: PathBuf,
    marker: PathBuf,
    generation: AtomicU64,
    batch: AtomicU64,
    deleting: AtomicBool,
    present: AtomicBool,
    legacy_hits: Mutex<HashSet<PathBuf>>,
    publish: Mutex<()>,
    ready: Condvar,
}
#[derive(Clone)]
pub struct BookCache(Arc<State>);

#[derive(Clone)]
pub struct Ticket {
    book: BookCache,
    generation: u64,
    batch: u64,
}
pub struct Deletion(BookCache);

tokio::task_local! {static ACTIVE:Ticket;}
pub async fn scoped<T>(ticket: Option<Ticket>, future: impl Future<Output = T>) -> T {
    match ticket {
        Some(t) => ACTIVE.scope(t, future).await,
        None => future.await,
    }
}
pub fn current() -> Option<Ticket> {
    ACTIVE.try_with(Clone::clone).ok()
}
pub fn check() -> Result<(), String> {
    if current().is_some_and(|t| !t.valid()) {
        Err("已停止处理".into())
    } else {
        Ok(())
    }
}

fn remove(path: &Path, directory: bool) {
    let result = if directory {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    if let Err(e) = result
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%e,"obsolete reading cache cleanup failed");
    }
}
impl BookCache {
    /// Only use from a book-opening worker. A closing window can still own a deletion.
    pub fn open(book: &str) -> io::Result<Self> {
        Self::open_at(
            crate::environment::paths()
                .ok_or_else(|| io::Error::other("cache paths unavailable"))?,
            book,
        )
    }
    fn open_at(paths: AppPaths, book: &str) -> io::Result<Self> {
        type Registry = Mutex<HashMap<PathBuf, Weak<State>>>;
        static OPEN: OnceLock<Registry> = OnceLock::new();
        let id = blake3::hash(book.as_bytes()).to_hex().to_string();
        let root = paths.cache.join("reading-ai-v2").join(&id);
        let marker = paths
            .data
            .join("reading-cache-generations")
            .join(format!("{id}.json"));
        let mut open = OPEN.get_or_init(Default::default).lock().unwrap();
        open.retain(|_, s| s.strong_count() != 0);
        if let Some(state) = open.get(&marker).and_then(Weak::upgrade) {
            drop(open);
            let guard = state.publish.lock().unwrap();
            drop(
                state
                    .ready
                    .wait_while(guard, |_| state.deleting.load(Acquire))
                    .unwrap(),
            );
            return Ok(Self(state));
        }
        let generation: u64 = match fs::read(&marker) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(UNAVAILABLE),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(_) => UNAVAILABLE,
        };
        if generation == UNAVAILABLE {
            tracing::warn!(
                "Reading cache marker unreadable. Bypassing cached AI content for this book."
            );
        }
        let folder = root.join(generation.to_string());
        let present = folder.join("legacy-hit").is_file()
            || fs::read_dir(folder.join("layout")).is_ok_and(|mut i| {
                i.any(|e| e.is_ok_and(|f| f.path().extension().is_some_and(|v| v == "json")))
            });
        let state = Arc::new(State {
            paths,
            root,
            marker: marker.clone(),
            book: book.into(),
            generation: generation.into(),
            batch: 0.into(),
            deleting: false.into(),
            present: present.into(),
            legacy_hits: Mutex::default(),
            publish: Mutex::new(()),
            ready: Condvar::new(),
        });
        open.insert(marker, Arc::downgrade(&state));
        drop(open);
        if generation > 0 && generation != UNAVAILABLE {
            state.cleanup(generation)
        }
        Ok(Self(state))
    }
    pub fn ticket(&self) -> Ticket {
        Ticket {
            book: self.clone(),
            generation: self.0.generation.load(Acquire),
            batch: self.0.batch.load(Acquire),
        }
    }
    pub fn available(&self) -> bool {
        self.0.generation.load(Acquire) != UNAVAILABLE
    }
    pub fn has_layout(&self) -> bool {
        self.0.present.load(Acquire)
    }
    pub fn deleting(&self) -> bool {
        self.0.deleting.load(Acquire)
    }
    pub fn begin_delete(&self, expected: u64) -> Option<Deletion> {
        if expected == UNAVAILABLE || self.0.generation.load(Acquire) != expected {
            return None;
        }
        if self
            .0
            .deleting
            .compare_exchange(false, true, AcqRel, Acquire)
            .is_err()
        {
            return None;
        }
        let deletion = Deletion(self.clone());
        if self.0.generation.load(Acquire) != expected {
            return None;
        }
        self.0.batch.fetch_add(1, AcqRel);
        Some(deletion)
    }
}
impl State {
    fn cleanup(&self, generation: u64) {
        // Only paths proven by a book-specific v1 key. Formula keys are shared.
        for path in self.legacy_hits.lock().unwrap().drain() {
            remove(&path, false);
        }
        if let Ok(files) = fs::read_dir(&self.root) {
            for file in files.flatten() {
                if file
                    .file_name()
                    .to_str()
                    .and_then(|v| v.parse::<u64>().ok())
                    .is_some_and(|n| n < generation)
                {
                    remove(&file.path(), true);
                }
            }
        }
        // The "-toc" directory and glossary are independent of body layout.
        let safe = crate::persistence::safe_book_id(&self.book);
        if !safe.is_empty() {
            remove(&self.paths.cache.join("translations/v1").join(safe), true);
        }
    }

    // Early desktop previews stored these two directories inside the active
    // generation. Move each as a unit before retiring it. On failure the marker
    // stays unchanged and both locations remain readable on retry.
    fn detach_translation_metadata(&self) -> io::Result<()> {
        let current = self.root.join(self.generation.load(Acquire).to_string());
        for group in ["toc", "terms"] {
            let old = current.join(group);
            if old.try_exists()? {
                fs::rename(old, self.root.join(group))?;
            }
        }
        Ok(())
    }
}
impl Deletion {
    /// Background only. The durable pointer controls layout and body translations.
    pub fn commit(self, reset: impl FnOnce()) -> io::Result<()> {
        let state = &self.0.0;
        let guard = state.publish.lock().unwrap();
        let next = state
            .generation
            .load(Acquire)
            .checked_add(1)
            .filter(|&n| n != UNAVAILABLE)
            .ok_or_else(|| io::Error::other("generation overflow"))?;
        state.detach_translation_metadata()?;
        crate::persistence::write_json_atomic(&state.marker, &next)?;
        state.generation.store(next, Release);
        state.present.store(false, Release);
        drop(guard);
        reset();
        state.cleanup(next);
        Ok(())
    }
}
impl Drop for Deletion {
    fn drop(&mut self) {
        let s = &self.0.0;
        let _guard = s.publish.lock().unwrap();
        s.deleting.store(false, Release);
        s.ready.notify_all()
    }
}
impl Ticket {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn valid(&self) -> bool {
        let s = &self.book.0;
        self.generation != UNAVAILABLE
            && self.batch == s.batch.load(Acquire)
            && self.generation == s.generation.load(Acquire)
            && !s.deleting.load(Acquire)
    }
    pub fn sync<T>(&self, f: impl FnOnce() -> T) -> T {
        ACTIVE.sync_scope(self.clone(), f)
    }
    pub(crate) fn path(&self, group: &str, name: impl AsRef<Path>) -> PathBuf {
        let directory = self.book.0.root.join(self.generation.to_string()).join(group);
        // An empty name requests the directory itself, without a trailing separator.
        if name.as_ref().as_os_str().is_empty() {
            directory
        } else {
            directory.join(name)
        }
    }
    pub(crate) fn paths(&self) -> &AppPaths {
        &self.book.0.paths
    }
    /// Retained data has a stable location. Existing preview data stays in
    /// place until the next successful detach. Stale tasks still cannot publish.
    pub(crate) fn retained_path(&self, group: &str, name: impl AsRef<Path>) -> PathBuf {
        debug_assert!(matches!(group, "toc" | "terms"));
        let previous = self.path(group, "");
        if previous.is_dir() {
            previous.join(name)
        } else {
            self.book.0.root.join(group).join(name)
        }
    }
    pub(crate) fn publish<T>(&self, write: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let _guard = self.book.0.publish.lock().unwrap();
        if !self.valid() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "stale reading task",
            ));
        }
        write()
    }
    fn remember_legacy_layout(&self, path: &Path) {
        if let Ok(mut hits) = self.book.0.legacy_hits.try_lock()
            && self.legacy()
        {
            hits.insert(path.to_owned());
        }
    }
    pub(crate) fn legacy(&self) -> bool {
        self.generation == 0 && self.valid()
    }
}

pub(crate) fn layout_read_path(path: &Path) -> PathBuf {
    if let Some(t) = current()
        && t.legacy()
        && !path.exists()
        && let Some(name) = path.file_name()
    {
        let old = t.book.0.paths.cache.join("semantic-layout-v1").join(name);
        if old.is_file() {
            if !name.to_string_lossy().starts_with("formula-") {
                t.remember_legacy_layout(&old);
            }
            if !t.book.0.present.load(Acquire) {
                enqueue(move || {
                    let _ = t.publish(|| {
                        if !t.book.0.present.swap(true, AcqRel) {
                            crate::persistence::write_bytes_atomic(
                                &t.path("", "legacy-hit"),
                                b"1",
                            )?;
                        }
                        Ok(())
                    });
                });
            }
            return old;
        }
    }
    path.to_owned()
}
pub(crate) fn write_layout<T: serde::Serialize>(path: &Path, data: &T) -> io::Result<()> {
    if let Some(t) = current() {
        t.publish(|| {
            crate::persistence::write_json_atomic(path, data)?;
            t.book.0.present.store(true, Release);
            Ok(())
        })
    } else {
        crate::persistence::write_json_atomic(path, data)
    }
}
// Displayed scopes are installed on the UI thread. Preserve ordering off-thread.
fn enqueue(job: impl FnOnce() + Send + 'static) {
    type Work = Box<dyn FnOnce() + Send>;
    static WORK: OnceLock<std::sync::mpsc::Sender<Work>> = OnceLock::new();
    let tx = WORK.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Work>();
        std::thread::spawn(move || {
            for task in rx {
                task()
            }
        });
        tx
    });
    let _ = tx.send(Box::new(job));
}
pub(crate) fn save_scope<T: serde::Serialize + Send + 'static>(path: PathBuf, data: T) {
    if let Some(t) = current() {
        enqueue(move || {
            t.sync(|| {
                if let Err(e) = write_layout(&path, &data)
                    && t.valid()
                {
                    tracing::warn!(%e,"scope persistence failed")
                }
            })
        });
    } else if let Err(e) = write_layout(&path, &data) {
        tracing::warn!(%e,"scope persistence failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        plugins::{BlockTranslation, PluginSettings, TranslationBlockInput, glossary},
        translation_cache::TranslationCache,
    };
    struct Temp(AppPaths);
    impl Temp {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("torto-reading-cache-{}", uuid::Uuid::new_v4()));
            Self(AppPaths {
                cache: path.join("cache"),
                config: path.join("config"),
                data: path.join("data"),
                roaming: path.join("roaming"),
            })
        }
        fn book(&self, id: &str) -> BookCache {
            BookCache::open_at(self.0.clone(), id).unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.data.parent().unwrap());
        }
    }
    #[test]
    fn deletion_keeps_toc_and_terms_and_rejects_late_writes_even_after_resume() {
        let root = Temp::new();
        let book = root.book("book");
        let id = book.ticket();
        let settings = PluginSettings::default();
        let input = [TranslationBlockInput {
            block_index: 0,
            segment_index: None,
            text: "The input method editor uses entropy.".into(),
        }];
        let batch = [BlockTranslation {
            block_index: 0,
            segment_index: None,
            text: "输入法编辑器使用熵。".into(),
        }];
        let open = || TranslationCache::open_blocks("book", 0, &settings, &input).unwrap();
        let toc = || TranslationCache::open_text_inputs("book-toc", &settings, &input).unwrap();
        let terms = || glossary::Context::new("book", "English", Some(0));
        let merge = |c: &glossary::Context| {
            c.merge(
                r#"{"g":[{"s":"input method editor","t":"输入法编辑器"}]}"#,
                &input,
                &[batch[0].text.clone()],
            )
        };
        let (mut body, mut titles, glossary) = id.sync(|| {
            let mut body = open();
            body.store(&batch).unwrap();
            let mut titles = toc();
            titles.store(&batch).unwrap();
            let glossary = terms();
            merge(&glossary);
            assert_eq!(glossary.prompt(&input).1, 1);
            assert_eq!(open().load().len(), 1);
            assert_eq!(toc().load().len(), 1);
            write_layout(&id.path("layout", "scope.json"), &42).unwrap();
            (body, titles, glossary)
        });
        assert!(book.has_layout());
        let delete = book.begin_delete(0).unwrap();
        assert!(book.begin_delete(0).is_none());
        assert!(!id.valid());
        assert!(body.store(&batch).is_err());
        delete.commit(|| {}).unwrap();
        assert!(!book.has_layout());
        assert!(book.begin_delete(0).is_none());
        let mut late = batch.clone();
        late[0].text = "late title".into();
        assert!(titles.store(&late).is_err());
        let result = glossary.merge(
            r#"{"g":[{"s":"entropy","t":"信息熵"}]}"#,
            &input,
            &["输入法编辑器使用信息熵。".into()],
        );
        assert!(result["storage_error"].is_string());
        assert!(!id.path("layout", "scope.json").exists());
        let retained = || {
            assert!(open().load().is_empty());
            let labels = toc().load();
            assert_eq!(labels.len(), 1);
            assert_eq!(labels[0].text, batch[0].text);
            let (prompt, count) = terms().prompt(&input);
            assert_eq!(count, 1);
            assert!(prompt.contains("输入法编辑器"));
        };
        book.ticket().sync(|| {
            retained();
            open().store(&batch).unwrap();
            assert!(body.store(&late).is_err());
            assert_eq!(open().load()[0].text, batch[0].text);
        });
        book.begin_delete(1).unwrap().commit(|| {}).unwrap();
        drop((book, id, glossary, body, titles));
        let reopened = root.book("book");
        assert_eq!(reopened.ticket().generation(), 2);
        reopened.ticket().sync(retained);
    }

    #[test]
    fn old_toc_and_glossary_remain_readable_after_delete_and_restart() {
        for v1 in [true, false] {
            let root = Temp::new();
            let book = root.book("old");
            let id = book.ticket();
            let input = [TranslationBlockInput {
                block_index: 0,
                segment_index: None,
                text: "Global warming".into(),
            }];
            let settings = PluginSettings::default();
            let toc = || TranslationCache::open_text_inputs("old-toc", &settings, &input).unwrap();
            let terms = || glossary::Context::new("old", "Français", None);
            if !v1 {
                // With existing generation directories, retained_path writes
                // the preview format directly. Deletion must migrate it.
                for group in ["toc", "terms"] {
                    let dir = book.0.root.join("0").join(group);
                    assert_eq!(id.path(group, "").as_os_str(), dir.as_os_str());
                    fs::create_dir_all(dir).unwrap();
                }
            }
            id.sync(|| {
                toc()
                    .store(&[BlockTranslation {
                        block_index: 0,
                        segment_index: None,
                        text: "Réchauffement climatique".into(),
                    }])
                    .unwrap();
                terms().merge(
                    r#"{"g":[{"s":"Global warming","t":"Réchauffement climatique"}]}"#,
                    &input,
                    &["Réchauffement climatique".into()],
                );
            });
            if v1 {
                // Recreate the legacy file layout without renaming directories
                // across cache roots (not supported on all Windows filesystems).
                for (group, dest) in [
                    ("toc", root.0.cache.join("translations").join("v1").join("old-toc")),
                    ("terms", root.0.data_dir().join("translation-glossary-v1")),
                ] {
                    let source = book.0.root.join(group);
                    fs::create_dir_all(&dest).unwrap();
                    for file in fs::read_dir(&source).unwrap() {
                        let file = file.unwrap();
                        fs::copy(file.path(), dest.join(file.file_name())).unwrap();
                    }
                    fs::remove_dir_all(source).unwrap();
                }
            }
            let verify = || {
                assert_eq!(toc().load()[0].text, "Réchauffement climatique");
                assert_eq!(terms().prompt(&input).1, 1);
            };
            id.sync(verify);
            book.begin_delete(0).unwrap().commit(|| {}).unwrap();
            drop((id, book));
            root.book("old").ticket().sync(verify);
        }
    }

    #[test]
    fn legacy_formula_stays_available_only_to_undeleted_book_after_restart() {
        let temp = Temp::new();
        let old = temp.0.cache.join("semantic-layout-v1/formula-xyz.json");
        crate::persistence::write_json_atomic(&old, &1).unwrap();
        let hit = |cache: &BookCache| {
            let t = cache.ticket();
            t.sync(|| layout_read_path(&t.path("layout", "formula-xyz.json")) == old)
        };
        let a = temp.book("A");
        let b = temp.book("B");
        assert!(hit(&a) && hit(&b));
        let owned = temp.0.cache.join("semantic-layout-v1/book-specific.json");
        crate::persistence::write_json_atomic(&owned, &1).unwrap();
        let ticket = a.ticket();
        assert_eq!(
            ticket.sync(|| layout_read_path(&ticket.path("layout", "book-specific.json"))),
            owned
        );
        for name in ["A", "A-toc", "A-copy", "B"] {
            crate::persistence::write_json_atomic(
                &temp
                    .0
                    .cache
                    .join("translations/v1")
                    .join(name)
                    .join("test.json"),
                &1,
            )
            .unwrap()
        }
        for lang in ["English", "简体中文", "Français"] {
            crate::persistence::write_json_atomic(
                &temp
                    .0
                    .data_dir()
                    .join("translation-glossary-v1")
                    .join(glossary::file_name("A", lang)),
                &1,
            )
            .unwrap()
        }
        a.begin_delete(0).unwrap().commit(|| {}).unwrap();
        drop((ticket, a));
        let again = temp.book("A");
        assert!(!hit(&again));
        assert!(hit(&b));
        assert!(old.exists());
        assert!(!owned.exists());
        assert_eq!(again.ticket().generation(), 1);
        assert!(!temp.0.cache.join("translations/v1/A").exists());
        assert!(
            temp.0
                .cache
                .join("translations/v1/A-toc/test.json")
                .is_file()
        );
        assert!(temp.0.cache.join("translations/v1/A-copy").exists());
        assert!(temp.0.cache.join("translations/v1/B").exists());
        assert_eq!(
            fs::read_dir(temp.0.data_dir().join("translation-glossary-v1"))
                .unwrap()
                .count(),
            3
        );
    }
    #[test]
    fn unreadable_marker_never_loads_legacy_or_sweeps_existing_files() {
        let temp = Temp::new();
        let book = temp.book("A");
        let old = book.ticket().path("layout", "old.json");
        crate::persistence::write_json_atomic(&old, &1).unwrap();
        crate::persistence::write_bytes_atomic(&book.0.marker, b"{").unwrap();
        drop(book);
        let again = temp.book("A");
        assert!(!again.available());
        assert!(!again.ticket().legacy() && !again.ticket().valid());
        assert!(old.exists());
        assert!(again.begin_delete(0).is_none());
    }

    #[test]
    fn failed_commit_keeps_cache_but_old_request_stays_cancelled() {
        let temp = Temp::new();
        let b = temp.book("A");
        let stale = b.ticket();
        let path = stale.path("layout", "a.json");
        stale.sync(|| write_layout(&path, &9).unwrap());
        fs::write(&temp.0.data, "blocked").unwrap();
        assert!(b.begin_delete(0).unwrap().commit(|| panic!()).is_err());
        assert!(path.exists() && b.has_layout() && !b.deleting());
        assert!(!stale.valid() && b.ticket().valid());
        fs::remove_file(&temp.0.data).unwrap();
        b.begin_delete(0).unwrap().commit(|| {}).unwrap();
        assert!(!path.exists());
    }
}
