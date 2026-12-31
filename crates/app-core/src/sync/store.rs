use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use rebook_publication::{LocatorV1, SourceRange};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::highlights::{HighlightRepository, HighlightResult, StoredHighlight};

use super::SyncResult;
use super::protocol::{
    AnnotationState, BookGroupAssignment, BookGroupState, ClockOrder, DeviceBookEntry, ToReadState,
    DeviceBookState, HybridTimestamp, PROTOCOL_VERSION, ProgressState, compare_clocks,
};

mod annotation_merge;
mod selection_highlights;

const DATABASE_FILE: &str = "sync-v1.sqlite3";
const DATABASE_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug)]
pub struct SyncStore {
    path: PathBuf,
    device_id: String,
    access: Arc<Mutex<()>>,
    wake: Arc<super::SyncWake>,
}

// Coordinate the complete connection lifetime, including the final WAL
// checkpoint/close. BEGIN IMMEDIATE prevents snapshot upgrades, but SQLite's
// busy timeout is not a fair queue and can still expire under local contention.
// Like the existing blocking SQLite API, use this from persistence/sync workers.
// No guard escapes a store operation or spans unrelated I/O.
struct StoreConnection<'a> {
    // Fields drop in declaration order: close SQLite before releasing access.
    connection: Connection,
    _access: MutexGuard<'a, ()>,
}

impl std::ops::Deref for StoreConnection<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl std::ops::DerefMut for StoreConnection<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}

fn database_access(path: &std::path::Path) -> SyncResult<Arc<Mutex<()>>> {
    static ACCESS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    // Resolve aliases before entering the registry lock. A new database can
    // still be keyed by its already-created, canonical parent directory.
    let key = std::fs::canonicalize(path).or_else(|_| {
        let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        Ok::<_, io::Error>(
            std::fs::canonicalize(parent)?.join(path.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "同步数据库路径无效")
            })?),
        )
    })?;
    let mut registry = ACCESS
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| io::Error::other("同步数据库访问注册表已损坏"))?;
    registry.retain(|_, access| access.strong_count() > 0);
    if let Some(access) = registry.get(&key).and_then(Weak::upgrade) {
        return Ok(access);
    }
    let access = Arc::new(Mutex::new(()));
    registry.insert(key, Arc::downgrade(&access));
    Ok(access)
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StoredProgress {
    pub locator: LocatorV1,
    pub updated_at: HybridTimestamp,
}

/// A movement and its locator travel together, even when a worker is delayed
/// by another SQLite transaction or the book is closed and opened again.
#[derive(Clone)]
pub struct ProgressSave {
    store: SyncStore,
    book_id: String,
    locator: LocatorV1,
    ticket: u64,
}

impl ProgressSave {
    pub fn save(&self) -> SyncResult<()> {
        // Avoid opening SQLite for a superseded or already flushed movement.
        if self.store.wake.progress_ticket(&self.book_id) != Some(self.ticket) {
            return Ok(());
        }
        self.store.write_progress(&self.book_id, &self.locator, Some(self.ticket))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResumeOffer {
    pub book_id: String,
    pub baseline: LocatorV1,
    pub remote: StoredProgress,
}

impl SyncStore {
    pub fn open_default(device_id: impl Into<String>) -> SyncResult<Self> {
        let project = crate::environment::paths()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法确定同步数据库目录"))?;
        Self::open_at(project.data_local_dir().join(DATABASE_FILE), device_id)
    }

    pub fn open_at(path: PathBuf, device_id: impl Into<String>) -> SyncResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let access = database_access(&path)?;
        let store = Self {
            wake: super::SyncWake::for_path(&path),
            path,
            device_id: device_id.into(),
            access,
        };
        store.initialize()?;
        Ok(store)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
    pub fn wake(&self) -> Arc<super::SyncWake> {
        self.wake.clone()
    }

    pub fn create_annotation(
        &self,
        id: String,
        book_id: String,
        ranges: Vec<SourceRange>,
        quote: String,
        note: Option<String>,
        created_at: u64,
    ) -> SyncResult<AnnotationState> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let annotation = AnnotationState {
            id,
            book_id,
            ranges,
            quote,
            note,
            created_at,
            updated_at,
            clock: BTreeMap::from([(self.device_id.clone(), 1)]),
            deleted_at: None,
            origin_device: self.device_id.clone(),
            conflict_of: None,
        };
        write_annotation(&transaction, &annotation)?;
        mark_annotation_changed(&transaction, &self.device_id, &annotation.book_id)?;
        transaction.commit()?;
        self.wake.changed(super::SyncChange::Annotations);
        Ok(annotation)
    }

    pub fn annotations_for_book(&self, book_id: &str) -> SyncResult<Vec<AnnotationState>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT id, book_id, ranges_json, quote, note, created_at, updated_hlc, clock_json, \
             deleted_hlc, origin_device, conflict_of FROM annotations \
             WHERE book_id = ?1 AND deleted_hlc IS NULL ORDER BY created_at DESC",
        )?;
        let rows = statement.query_map([book_id], read_annotation_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    #[cfg(test)]
    pub fn annotations_for_device_book(&self, book_id: &str) -> SyncResult<Vec<AnnotationState>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT id, book_id, ranges_json, quote, note, created_at, updated_hlc, clock_json, \
             deleted_hlc, origin_device, conflict_of FROM annotations \
             WHERE book_id = ?1 AND origin_device = ?2 ORDER BY id",
        )?;
        let rows = statement.query_map(params![book_id, self.device_id], read_annotation_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_annotation(&self, id: &str) -> SyncResult<bool> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let Some(mut annotation) = read_annotation(&transaction, id)? else {
            return Ok(false);
        };
        if annotation.deleted_at.is_some() {
            return Ok(false);
        }
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let counter = annotation.clock.entry(self.device_id.clone()).or_default();
        *counter = counter.saturating_add(1);
        annotation.updated_at = updated_at.clone();
        annotation.deleted_at = Some(updated_at);
        annotation.origin_device.clone_from(&self.device_id);
        write_annotation(&transaction, &annotation)?;
        mark_annotation_changed(&transaction, &self.device_id, &annotation.book_id)?;
        transaction.commit()?;
        self.wake.changed(super::SyncChange::Annotations);
        Ok(true)
    }

    pub fn update_annotation_note(&self, id: &str, note: Option<String>) -> SyncResult<bool> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let Some(mut annotation) = read_annotation(&transaction, id)? else {
            return Ok(false);
        };
        if annotation.deleted_at.is_some() {
            return Ok(false);
        }
        if annotation.note == note {
            return Ok(false);
        }
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let counter = annotation.clock.entry(self.device_id.clone()).or_default();
        *counter = counter.saturating_add(1);
        annotation.note = note;
        annotation.updated_at = updated_at;
        annotation.origin_device.clone_from(&self.device_id);
        write_annotation(&transaction, &annotation)?;
        mark_annotation_changed(&transaction, &self.device_id, &annotation.book_id)?;
        transaction.commit()?;
        self.wake.changed(super::SyncChange::Annotations);
        Ok(true)
    }

    pub fn merge_annotations(&self, annotations: &[AnnotationState]) -> SyncResult<usize> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let changed = annotation_merge::merge(&transaction, &self.device_id, annotations)?;
        transaction.commit()?;
        Ok(changed)
    }

    fn compact_annotation_conflicts(&self, book_id: &str) -> SyncResult<usize> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let removed = annotation_merge::compact(&transaction, &self.device_id, book_id)?;
        transaction.commit()?;
        Ok(removed)
    }

    pub fn save_progress(&self, book_id: &str, locator: &LocatorV1) -> SyncResult<()> {
        let Some(ticket) = self.wake.progress_ticket(book_id) else {
            return Ok(());
        };
        let result = self.write_progress(book_id, locator, None);
        if result.is_ok() {
            self.wake.finish_progress(book_id, ticket);
        }
        result
    }

    /// Opening a book changes its recent-reading order, never the version of its locator.
    pub fn record_reading_activity(&self, book_id: &str, locator: &LocatorV1) -> SyncResult<()> {
        locator.validate()?;
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        transaction.execute(
            "INSERT INTO reading_activity VALUES (?1,?2) ON CONFLICT(book_id)
            DO UPDATE SET at_ms=MAX(at_ms,excluded.at_ms)",
            params![book_id, unix_timestamp_millis() as i64],
        )?;
        mark_reading_changed(&transaction, &self.device_id, book_id)?;
        transaction.commit()?;
        self.wake.changed(super::SyncChange::Reading);
        Ok(())
    }
    pub fn merge_activity_times(&self, times: &BTreeMap<String, u64>) -> SyncResult<()> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        for (book, time) in times {
            transaction.execute(
                "INSERT INTO reading_activity VALUES (?1,?2) ON CONFLICT(book_id)
                DO UPDATE SET at_ms=MAX(at_ms,excluded.at_ms)",
                params![book, (*time).min(i64::MAX as u64) as i64],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
    pub fn pending_annotation_time(&self, account: &str) -> SyncResult<Option<u64>> {
        let value: Option<i64> = self.connection()?.query_row(
            "SELECT MAX(n.changed_ms) FROM annotation_changes n
            LEFT JOIN reading_ack a ON a.account=?1 AND a.book_id=n.book_id
            WHERE n.device_id=?2 AND n.revision>COALESCE(a.revision,0)",
            params![account, self.device_id],
            |r| r.get(0),
        )?;
        Ok(value.map(|v| v.max(0) as u64))
    }

    /// Capture the movement that produced this locator before handing the
    /// database work to a worker. Only protected, actively read books qualify.
    pub fn prepare_progress_save(
        &self,
        book_id: &str,
        locator: LocatorV1,
    ) -> Option<ProgressSave> {
        let ticket = self.wake.progress_ticket(book_id).filter(|ticket| *ticket != 0)?;
        Some(ProgressSave {
            store: self.clone(),
            book_id: book_id.to_owned(),
            locator,
            ticket,
        })
    }

    pub fn prepare_scroll_save(
        &self,
        book_id: &str,
        locator: LocatorV1,
    ) -> Option<impl FnOnce() -> SyncResult<()> + Send + 'static> {
        let save = self.prepare_progress_save(book_id, locator)?;
        Some(move || save.save())
    }

    fn write_progress(
        &self,
        book_id: &str,
        locator: &LocatorV1,
        expected_ticket: Option<u64>,
    ) -> SyncResult<()> {
        locator.validate()?;
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        // Check under the SQLite writer lock so that a delayed worker cannot
        // overtake navigation, a more recent scroll, or a shutdown flush.
        if expected_ticket.is_some() && self.wake.progress_ticket(book_id) != expected_ticket {
            return Ok(());
        }
        {
            let current: Option<String> = transaction
                .query_row(
                    "SELECT locator_json FROM progress WHERE book_id = ?1",
                    [book_id],
                    |row| row.get(0),
                )
                .optional()?;
            if current
                .as_deref()
                .and_then(|json| serde_json::from_str::<LocatorV1>(json).ok())
                .is_some_and(|current| same_progress_location(&current, locator))
            {
                if let Some(ticket) = expected_ticket {
                    self.wake.finish_progress(book_id, ticket);
                }
                return Ok(());
            }
        }
        let locator_json = serde_json::to_string(locator)?;
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let sql = "INSERT INTO progress(book_id, locator_json, updated_hlc) VALUES (?1, ?2, ?3) \
             ON CONFLICT(book_id) DO UPDATE SET locator_json = excluded.locator_json, \
             updated_hlc = excluded.updated_hlc";
        transaction.execute(
            sql,
            params![book_id, locator_json, serde_json::to_string(&updated_at)?],
        )?;
        mark_reading_changed(&transaction, &self.device_id, book_id)?;
        transaction.commit()?;
        // Retire the ticket before releasing the connection guard. A pending
        // close and the idle timer may both have captured the same movement.
        if let Some(ticket) = expected_ticket {
            self.wake.finish_progress(book_id, ticket);
        }
        self.wake.changed(super::SyncChange::Reading);
        Ok(())
    }

    pub fn load_progress(&self, book_id: &str) -> SyncResult<Option<StoredProgress>> {
        let connection = self.connection()?;
        connection
            .query_row(
                "SELECT locator_json, updated_hlc FROM progress WHERE book_id = ?1",
                [book_id],
                |row| {
                    let locator: String = row.get(0)?;
                    let updated_at: String = row.get(1)?;
                    Ok((locator, updated_at))
                },
            )
            .optional()?
            .map(|(locator, updated_at)| {
                Ok(StoredProgress {
                    locator: serde_json::from_str(&locator)?,
                    updated_at: HybridTimestamp::parse(&updated_at)?,
                })
            })
            .transpose()
    }

    pub fn resume_offer(
        &self,
        book: &str,
        baseline: &LocatorV1,
    ) -> SyncResult<Option<ResumeOffer>> {
        let Some(remote) = self.load_progress(book)? else {
            return Ok(None);
        };
        if remote.updated_at.device_id == self.device_id || remote.locator == *baseline {
            return Ok(None);
        }
        if baseline.source.is_some()
            && baseline.source == remote.locator.source
            && baseline.href == remote.locator.href
        {
            return Ok(None);
        }
        Ok(Some(ResumeOffer {
            book_id: book.to_owned(),
            baseline: baseline.clone(),
            remote,
        }))
    }
    pub fn resume_offer_current(
        &self,
        offer: &ResumeOffer,
        baseline: &LocatorV1,
    ) -> SyncResult<bool> {
        Ok(offer.baseline == *baseline
            && self
                .load_progress(&offer.book_id)?
                .is_some_and(|p| p == offer.remote))
    }
    pub fn reading_activity_time(&self, book: &str) -> SyncResult<u64> {
        let connection = self.connection()?;
        let activity: Option<i64> = connection
            .query_row(
                "SELECT at_ms FROM reading_activity WHERE book_id=?1",
                [book],
                |r| r.get(0),
            )
            .optional()?;
        let legacy: Option<String> = connection
            .query_row(
                "SELECT updated_hlc FROM progress WHERE book_id=?1",
                [book],
                |r| r.get(0),
            )
            .optional()?;
        Ok((activity.unwrap_or(0).max(0) as u64).max(
            legacy
                .and_then(|value| HybridTimestamp::parse(&value).ok())
                .map_or(0, |value| value.wall_time_ms),
        ))
    }
    pub fn progress_activity_times(&self) -> SyncResult<HashMap<String, u64>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare("SELECT book_id, updated_hlc FROM progress")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut activity_times = HashMap::new();
        for row in rows {
            let (book_id, updated_at) = row?;
            // One unreadable row must not hide every other book's activity:
            // a failure here aborts the whole shelf snapshot upstream.
            match HybridTimestamp::parse(&updated_at) {
                Ok(timestamp) => {
                    activity_times.insert(book_id, timestamp.wall_time_ms);
                }
                Err(error) => {
                    tracing::warn!(%error, %book_id, "skipping unreadable progress activity row");
                }
            }
        }
        let mut activity = connection.prepare("SELECT book_id,at_ms FROM reading_activity")?;
        for row in activity.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (book, time) = row?;
            let at = activity_times.entry(book).or_default();
            *at = (*at).max(time.max(0) as u64);
        }
        Ok(activity_times)
    }

    pub fn merge_progress(&self, progress: &ProgressState) -> SyncResult<bool> {
        progress.locator.validate()?;
        let book_id = progress.locator.publication_id.as_str();
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        tick(
            &transaction,
            &self.device_id,
            Some(progress.updated_at.wall_time_ms),
        )?;
        let current = transaction
            .query_row(
                "SELECT updated_hlc FROM progress WHERE book_id = ?1",
                [book_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            // An unreadable current timestamp compares as absent, so the
            // incoming value overwrites the row and heals it.
            .map(|value| HybridTimestamp::parse(&value).ok())
            .flatten();
        if current
            .as_ref()
            .is_some_and(|value| value >= &progress.updated_at)
        {
            transaction.commit()?;
            return Ok(false);
        }
        transaction.execute(
            "INSERT INTO progress(book_id, locator_json, updated_hlc) VALUES (?1, ?2, ?3) \
             ON CONFLICT(book_id) DO UPDATE SET locator_json = excluded.locator_json, \
             updated_hlc = excluded.updated_hlc",
            params![
                book_id,
                serde_json::to_string(&progress.locator)?,
                serde_json::to_string(&progress.updated_at)?
            ],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    pub fn set_book_present(&self, book_id: &str, present: bool) -> SyncResult<()> {
        self.set_books_present([book_id], present)
    }

    /// A folder publishes one manifest. Register its membership in one write
    /// transaction so sync doesn't wake up for every book in the folder.
    pub fn set_books_present<'a>(
        &self,
        book_ids: impl IntoIterator<Item = &'a str>,
        present: bool,
    ) -> SyncResult<()> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let mut changed = false;
        for book_id in book_ids {
            let current = transaction
                .query_row(
                    "SELECT present FROM book_membership WHERE book_id = ?1",
                    [book_id],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?;
            if current == Some(present) {
                continue;
            }
            let changed_at = tick(&transaction, &self.device_id, None)?;
            transaction.execute(
                "INSERT INTO book_membership(book_id, present, changed_hlc) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(book_id) DO UPDATE SET present = excluded.present, \
                 changed_hlc = excluded.changed_hlc",
                params![book_id, present, serde_json::to_string(&changed_at)?],
            )?;
            changed = true;
        }
        transaction.commit()?;
        if changed {
            self.wake.changed(super::SyncChange::Library);
        }
        Ok(())
    }

    pub fn membership_entries(
        &self,
        local_book_ids: &[String],
    ) -> SyncResult<Vec<DeviceBookEntry>> {
        for book_id in local_book_ids {
            self.register_book_if_missing(book_id)?;
        }
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT book_id, present, changed_hlc FROM book_membership ORDER BY book_id",
        )?;
        let rows = statement.query_map([], |row| {
            let changed_at: String = row.get(2)?;
            Ok((row.get(0)?, row.get(1)?, changed_at))
        })?;
        rows.map(|row| {
            let (book_id, present, changed_at) = row?;
            Ok(DeviceBookEntry {
                book_id,
                present,
                changed_at: HybridTimestamp::parse(&changed_at)?,
            })
        })
        .filter(|entry: &SyncResult<DeviceBookEntry>| {
            entry.as_ref().map_or(true, |entry| {
                !entry.present || local_book_ids.contains(&entry.book_id)
            })
        })
        .collect()
    }

    pub fn is_locally_removed(&self, book_id: &str) -> SyncResult<bool> {
        let connection = self.connection()?;
        Ok(connection
            .query_row(
                "SELECT present FROM book_membership WHERE book_id = ?1",
                [book_id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            == Some(false))
    }

    pub fn register_book_if_missing(&self, book_id: &str) -> SyncResult<()> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM book_membership WHERE book_id = ?1)",
            [book_id],
            |row| row.get(0),
        )?;
        if !exists {
            let timestamp = tick(&transaction, &self.device_id, None)?;
            // Registration and its timestamp share one write transaction. An
            // existing removal must never be resurrected by an old snapshot.
            transaction.execute("INSERT OR IGNORE INTO book_membership(book_id,present,changed_hlc) VALUES (?1,1,?2)",
                params![book_id, serde_json::to_string(&timestamp)?])?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn tick(&self) -> SyncResult<HybridTimestamp> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let timestamp = tick(&transaction, &self.device_id, None)?;
        transaction.commit()?;
        Ok(timestamp)
    }

    pub fn pending_reading(&self, account: &str) -> SyncResult<Vec<(String, u64, u64)>> {
        let connection = self.connection()?;
        let mut query = connection.prepare(
            "SELECT c.book_id, c.revision, c.changed_ms FROM reading_changes c
             LEFT JOIN reading_ack a ON a.account = ?1 AND a.book_id = c.book_id
             WHERE c.device_id = ?2 AND c.revision > COALESCE(a.revision, 0)
             ORDER BY c.changed_ms DESC, c.book_id",
        )?;
        Ok(query
            .query_map(params![account, self.device_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, i64>(1)?.max(0) as u64,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?)
    }

    pub fn acknowledge_reading(
        &self,
        account: &str,
        book_id: &str,
        revision: u64,
    ) -> SyncResult<()> {
        self.connection()?.execute(
            "INSERT INTO reading_ack(account, book_id, revision) VALUES (?1, ?2, ?3)
             ON CONFLICT(account, book_id) DO UPDATE SET revision = MAX(revision, excluded.revision)",
            params![account, book_id, i64::try_from(revision)?])?;
        Ok(())
    }

    pub fn reading_snapshot(&self, book_id: &str) -> SyncResult<(u64, DeviceBookState)> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let revision = transaction
            .query_row(
                "SELECT revision FROM reading_changes WHERE device_id = ?1 AND book_id = ?2",
                params![self.device_id, book_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0)
            .max(0) as u64;
        let progress = transaction
            .query_row(
                "SELECT locator_json, updated_hlc FROM progress WHERE book_id = ?1",
                [book_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .map(|(locator, timestamp)| -> SyncResult<ProgressState> {
                Ok(ProgressState {
                    locator: serde_json::from_str(&locator)?,
                    updated_at: serde_json::from_str(&timestamp)?,
                })
            })
            .transpose()?
            .filter(|value| value.updated_at.device_id == self.device_id);
        let annotations = {
            let mut query = transaction.prepare(
                "SELECT id, book_id, ranges_json, quote, note, created_at, updated_hlc, clock_json,
                 deleted_hlc, origin_device, conflict_of FROM annotations
                 WHERE book_id = ?1 AND origin_device = ?2 ORDER BY id",
            )?;
            query
                .query_map(params![book_id, self.device_id], read_annotation_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        let state = DeviceBookState {
            version: PROTOCOL_VERSION,
            device_id: self.device_id.clone(),
            book_id: book_id.to_owned(),
            updated_at: tick(&transaction, &self.device_id, None)?,
            progress,
            annotations,
        };
        transaction.commit()?;
        Ok((revision, state))
    }

    pub fn cache_get(&self, account: &str, key: &str) -> SyncResult<Option<Vec<u8>>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT value FROM transfer_cache WHERE account = ?1 AND key = ?2",
                params![account, key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn cache_set(&self, account: &str, key: &str, value: &[u8]) -> SyncResult<()> {
        self.connection()?.execute(
            "INSERT INTO transfer_cache(account,key,value) VALUES (?1,?2,?3)
            ON CONFLICT(account,key) DO UPDATE SET value = excluded.value",
            params![account, key, value],
        )?;
        Ok(())
    }

    pub fn cache_remove(&self, account: &str, key: &str) -> SyncResult<()> {
        self.connection()?.execute(
            "DELETE FROM transfer_cache WHERE account = ?1 AND key = ?2",
            params![account, key],
        )?;
        Ok(())
    }

    pub fn list_book_groups(&self) -> SyncResult<Vec<BookGroupState>> {
        let mut groups = self
            .all_book_group_states()?
            .into_iter()
            .filter(|group| group.deleted_at.is_none())
            .collect::<Vec<_>>();
        groups.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        Ok(groups)
    }

    pub fn all_book_group_states(&self) -> SyncResult<Vec<BookGroupState>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT id, name, updated_hlc, deleted_hlc FROM book_groups ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            let id: String = row.get(0)?;
            let name: String = row.get(1)?;
            let updated_json: String = row.get(2)?;
            let deleted_json: Option<String> = row.get(3)?;
            Ok((id, name, updated_json, deleted_json))
        })?;
        let mut groups = Vec::new();
        for row in rows {
            let (id, name, updated_json, deleted_json) = row?;
            let updated_at = HybridTimestamp::parse(&updated_json)?;
            let deleted_at = deleted_json
                .as_deref()
                .map(HybridTimestamp::parse)
                .transpose()?;
            groups.push(BookGroupState {
                id,
                name,
                updated_at,
                deleted_at,
            });
        }
        Ok(groups)
    }

    pub fn book_group_assignments(&self) -> SyncResult<Vec<BookGroupAssignment>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT book_id, group_id, updated_hlc FROM book_group_assignments ORDER BY book_id",
        )?;
        let rows = statement.query_map([], |row| {
            let book_id: String = row.get(0)?;
            let group_id: Option<String> = row.get(1)?;
            let updated_json: String = row.get(2)?;
            Ok((book_id, group_id, updated_json))
        })?;
        let mut assignments = Vec::new();
        for row in rows {
            let (book_id, group_id, updated_json) = row?;
            let updated_at = HybridTimestamp::parse(&updated_json)?;
            assignments.push(BookGroupAssignment {
                book_id,
                group_id,
                updated_at,
            });
        }
        Ok(assignments)
    }

    pub fn book_group_map(&self) -> SyncResult<HashMap<String, String>> {
        let active_ids: std::collections::HashSet<String> = self
            .list_book_groups()?
            .into_iter()
            .map(|group| group.id)
            .collect();
        let mut map = HashMap::new();
        for assignment in self.book_group_assignments()? {
            if let Some(group_id) = assignment.group_id
                && active_ids.contains(&group_id)
            {
                map.insert(assignment.book_id, group_id);
            }
        }
        Ok(map)
    }

    pub fn to_read_states(&self) -> SyncResult<Vec<ToReadState>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT book_id, enabled, updated_hlc FROM shelf_to_read ORDER BY book_id",
        )?;
        let mut rows = statement.query([])?;
        let mut states = Vec::new();
        while let Some(row) = rows.next()? {
            states.push(ToReadState {
                book_id: row.get(0)?,
                enabled: row.get(1)?,
                updated_at: HybridTimestamp::parse(&row.get::<_, String>(2)?)?,
            });
        }
        Ok(states)
    }

    pub fn set_to_read(&self, book_ids: &[String], enabled: bool) -> SyncResult<()> {
        self.write_to_read(book_ids, enabled, false)
    }

    pub fn migrate_to_read(&self, book_ids: &[String]) -> SyncResult<()> {
        self.write_to_read(book_ids, true, true)
    }

    fn write_to_read(&self, book_ids: &[String], enabled: bool, seed: bool) -> SyncResult<()> {
        if book_ids.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let clock = if seed {
            // Imported preferences predate explicit edits on either device.
            HybridTimestamp { wall_time_ms: 0, counter: 0, device_id: self.device_id.clone() }
        } else {
            tick(&transaction, &self.device_id, None)?
        };
        let clock = serde_json::to_string(&clock)?;
        let sql = if seed {
            "INSERT OR IGNORE INTO shelf_to_read VALUES (?1, ?2, ?3)"
        } else {
            "INSERT INTO shelf_to_read VALUES (?1, ?2, ?3)
             ON CONFLICT(book_id) DO UPDATE SET enabled = excluded.enabled,
             updated_hlc = excluded.updated_hlc"
        };
        let mut changed = 0;
        for id in book_ids {
            changed += transaction.execute(sql, params![id, enabled, clock])?;
        }
        transaction.commit()?;
        if changed > 0 {
            self.wake.changed(super::SyncChange::Library);
        }
        Ok(())
    }

    pub(super) fn merge_remote_to_read(&self, states: &[ToReadState]) -> SyncResult<()> {
        if states.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        for state in states {
            let current: Option<String> = transaction.query_row(
                "SELECT updated_hlc FROM shelf_to_read WHERE book_id = ?1",
                [&state.book_id], |row| row.get(0),
            ).optional()?;
            if let Some(current) = current
                && HybridTimestamp::parse(&current)? >= state.updated_at
            {
                continue;
            }
            observe_hlc(&transaction, &self.device_id, &state.updated_at)?;
            transaction.execute(
                "INSERT INTO shelf_to_read VALUES (?1, ?2, ?3)
                 ON CONFLICT(book_id) DO UPDATE SET enabled = excluded.enabled,
                 updated_hlc = excluded.updated_hlc",
                params![state.book_id, state.enabled, serde_json::to_string(&state.updated_at)?],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn create_book_group(&self, name: &str) -> SyncResult<BookGroupState> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "分组名称不能为空").into());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let id = format!(
            "grp-{}-{}-{}",
            updated_at.wall_time_ms, updated_at.counter, self.device_id
        );
        let updated_json = serde_json::to_string(&updated_at)?;
        transaction.execute(
            "INSERT INTO book_groups(id, name, updated_hlc, deleted_hlc) VALUES (?1, ?2, ?3, NULL)",
            params![id, trimmed, updated_json],
        )?;
        transaction.commit()?;
        self.wake.changed(super::SyncChange::Library);
        Ok(BookGroupState {
            id,
            name: trimmed.to_owned(),
            updated_at,
            deleted_at: None,
        })
    }

    pub fn rename_book_group(&self, id: &str, name: &str) -> SyncResult<bool> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "分组名称不能为空").into());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let updated_json = serde_json::to_string(&updated_at)?;
        let changed = transaction.execute(
            "UPDATE book_groups SET name = ?2, updated_hlc = ?3, deleted_hlc = NULL WHERE id = ?1",
            params![id, trimmed, updated_json],
        )?;
        transaction.commit()?;
        if changed > 0 {
            self.wake.changed(super::SyncChange::Library);
        }
        Ok(changed > 0)
    }

    pub fn delete_book_group(&self, id: &str) -> SyncResult<bool> {
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let updated_json = serde_json::to_string(&updated_at)?;
        let changed = transaction.execute(
            "UPDATE book_groups SET updated_hlc = ?2, deleted_hlc = ?2 WHERE id = ?1",
            params![id, updated_json],
        )?;
        transaction.execute(
            "UPDATE book_group_assignments SET group_id = NULL, updated_hlc = ?2 WHERE group_id = ?1",
            params![id, updated_json],
        )?;
        transaction.commit()?;
        if changed > 0 {
            self.wake.changed(super::SyncChange::Library);
        }
        Ok(changed > 0)
    }

    pub fn set_books_group(&self, book_ids: &[String], group_id: Option<&str>) -> SyncResult<()> {
        if book_ids.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        if let Some(id) = group_id {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM book_groups WHERE id = ?1 AND deleted_hlc IS NULL)",
                [id],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(io::Error::new(io::ErrorKind::NotFound, "Book group no longer exists").into());
            }
        }
        let updated_at = tick(&transaction, &self.device_id, None)?;
        let updated_json = serde_json::to_string(&updated_at)?;
        for book_id in book_ids {
            transaction.execute(
                "INSERT INTO book_group_assignments(book_id, group_id, updated_hlc)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(book_id) DO UPDATE SET group_id = excluded.group_id, updated_hlc = excluded.updated_hlc",
                params![book_id, group_id, updated_json],
            )?;
        }
        transaction.commit()?;
        self.wake.changed(super::SyncChange::Library);
        Ok(())
    }

    pub fn merge_remote_book_groups(
        &self,
        groups: &[BookGroupState],
        assignments: &[BookGroupAssignment],
    ) -> SyncResult<bool> {
        if groups.is_empty() && assignments.is_empty() {
            return Ok(false);
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let mut changed = false;
        for remote in groups {
            let local_hlc: Option<String> = transaction
                .query_row(
                    "SELECT updated_hlc FROM book_groups WHERE id = ?1",
                    [&remote.id],
                    |row| row.get(0),
                )
                .optional()?;
            let should_apply = match local_hlc {
                None => true,
                Some(text) => remote.updated_at > HybridTimestamp::parse(&text)?,
            };
            if should_apply {
                observe_hlc(&transaction, &self.device_id, &remote.updated_at)?;
                let updated_json = serde_json::to_string(&remote.updated_at)?;
                let deleted_json = remote
                    .deleted_at
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;
                transaction.execute(
                    "INSERT INTO book_groups(id, name, updated_hlc, deleted_hlc)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET
                        name = excluded.name,
                        updated_hlc = excluded.updated_hlc,
                        deleted_hlc = excluded.deleted_hlc",
                    params![remote.id, remote.name, updated_json, deleted_json],
                )?;
                changed = true;
            }
        }
        for remote in assignments {
            let local_hlc: Option<String> = transaction
                .query_row(
                    "SELECT updated_hlc FROM book_group_assignments WHERE book_id = ?1",
                    [&remote.book_id],
                    |row| row.get(0),
                )
                .optional()?;
            let should_apply = match local_hlc {
                None => true,
                Some(text) => remote.updated_at > HybridTimestamp::parse(&text)?,
            };
            if should_apply {
                observe_hlc(&transaction, &self.device_id, &remote.updated_at)?;
                let updated_json = serde_json::to_string(&remote.updated_at)?;
                transaction.execute(
                    "INSERT INTO book_group_assignments(book_id, group_id, updated_hlc)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(book_id) DO UPDATE SET
                        group_id = excluded.group_id,
                        updated_hlc = excluded.updated_hlc",
                    params![remote.book_id, remote.group_id, updated_json],
                )?;
                changed = true;
            }
        }
        transaction.commit()?;
        Ok(changed)
    }

    fn initialize(&self) -> SyncResult<()> {
        let connection = self.connection()?;
        let had_change_table: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'reading_changes')",
            [], |row| row.get(0))?;
        let schema_version =
            connection.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?;
        if schema_version != DATABASE_SCHEMA_VERSION {
            connection.execute_batch(
                "DROP TABLE IF EXISTS sync_meta;
                 DROP TABLE IF EXISTS progress;
                 DROP TABLE IF EXISTS annotations;
                 DROP TABLE IF EXISTS book_membership;",
            )?;
        }
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS sync_meta(
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS progress(
                book_id TEXT PRIMARY KEY,
                locator_json TEXT NOT NULL,
                updated_hlc TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS annotations(
                id TEXT PRIMARY KEY,
                book_id TEXT NOT NULL,
                ranges_json TEXT NOT NULL,
                quote TEXT NOT NULL,
                note TEXT,
                created_at INTEGER NOT NULL,
                updated_hlc TEXT NOT NULL,
                clock_json TEXT NOT NULL,
                deleted_hlc TEXT,
                origin_device TEXT NOT NULL,
                conflict_of TEXT
             );
             CREATE TABLE IF NOT EXISTS annotation_range_checks(
                annotation_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS annotations_book_id ON annotations(book_id);
             CREATE INDEX IF NOT EXISTS annotations_origin ON annotations(origin_device, book_id);
             CREATE TABLE IF NOT EXISTS book_membership(
                book_id TEXT PRIMARY KEY,
                present INTEGER NOT NULL,
                changed_hlc TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS reading_changes(
                device_id TEXT NOT NULL, book_id TEXT NOT NULL, revision INTEGER NOT NULL,
                changed_ms INTEGER NOT NULL, PRIMARY KEY(device_id, book_id));
             CREATE TABLE IF NOT EXISTS reading_activity(book_id TEXT PRIMARY KEY, at_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS annotation_changes(device_id TEXT NOT NULL, book_id TEXT NOT NULL,
                revision INTEGER NOT NULL, changed_ms INTEGER NOT NULL, PRIMARY KEY(device_id,book_id));
             CREATE TABLE IF NOT EXISTS reading_ack(
                account TEXT NOT NULL, book_id TEXT NOT NULL, revision INTEGER NOT NULL,
                PRIMARY KEY(account, book_id));
             CREATE TABLE IF NOT EXISTS transfer_cache(
                account TEXT NOT NULL, key TEXT NOT NULL, value BLOB NOT NULL,
                PRIMARY KEY(account, key));
             CREATE TABLE IF NOT EXISTS book_groups(
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                updated_hlc TEXT NOT NULL,
                deleted_hlc TEXT
             );
             CREATE TABLE IF NOT EXISTS shelf_to_read(
                book_id TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL,
                updated_hlc TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS book_group_assignments(
                book_id TEXT PRIMARY KEY,
                group_id TEXT,
                updated_hlc TEXT NOT NULL
             );",
        )?;
        // Additive migration: retain existing progress and annotations, and publish them once per account.
        let seed_key = format!("reading-change-seed:{}", self.device_id);
        let seeded: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_meta WHERE key = ?1)",
            [&seed_key],
            |row| row.get(0),
        )?;
        if !had_change_table || !seeded {
            connection.execute("INSERT OR IGNORE INTO reading_changes(device_id,book_id,revision,changed_ms)
            SELECT ?1, book_id, 1, 0 FROM progress WHERE json_extract(updated_hlc, '$.device_id') = ?1
            UNION SELECT ?1, book_id, 1, 0 FROM annotations WHERE origin_device = ?1", [&self.device_id])?;
            connection.execute(
                "INSERT OR REPLACE INTO sync_meta(key,value) VALUES (?1,'1')",
                [&seed_key],
            )?;
        }
        connection.pragma_update(None, "user_version", DATABASE_SCHEMA_VERSION)?;
        Ok(())
    }

    fn connection(&self) -> SyncResult<StoreConnection<'_>> {
        let access = self
            .access
            .lock()
            .map_err(|_| io::Error::other("同步数据库访问锁已损坏"))?;
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(StoreConnection {
            connection,
            _access: access,
        })
    }
}

// A read-then-write DEFERRED transaction can fail immediately with BUSY or
// BUSY_SNAPSHOT under WAL, even with busy_timeout. Reserve the single writer
// before taking a snapshot so normal contention waits at BEGIN instead. Never
// hold one of these short transactions across filesystem or network work.
fn write_transaction(connection: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
}

fn mark_reading_changed(
    transaction: &Transaction<'_>,
    device: &str,
    book_id: &str,
) -> SyncResult<()> {
    transaction.execute("INSERT INTO reading_changes(device_id,book_id,revision,changed_ms) VALUES (?1,?2,1,?3)
        ON CONFLICT(device_id,book_id) DO UPDATE SET revision = revision + 1, changed_ms = excluded.changed_ms",
        params![device, book_id, i64::try_from(unix_timestamp_millis())?])?;
    Ok(())
}

fn mark_annotation_changed(
    transaction: &Transaction<'_>,
    device: &str,
    book: &str,
) -> SyncResult<()> {
    mark_reading_changed(transaction, device, book)?;
    transaction.execute("INSERT INTO annotation_changes(device_id,book_id,revision,changed_ms)
        SELECT device_id,book_id,revision,changed_ms FROM reading_changes WHERE device_id=?1 AND book_id=?2
        ON CONFLICT(device_id,book_id) DO UPDATE SET revision=excluded.revision,changed_ms=excluded.changed_ms",
        params![device,book])?;
    Ok(())
}

impl HighlightRepository for SyncStore {
    fn apply_selection_edit(&self, book: &str, expected: &[StoredHighlight], removed: &[String], replacement: Option<&StoredHighlight>) -> HighlightResult<bool> {
        selection_highlights::apply(self, book, expected, removed, replacement)
    }

    fn compact_conflicts(&self, book_id: &str) -> HighlightResult<usize> {
        self.compact_annotation_conflicts(book_id)
    }

    fn highlights_for_book(&self, book_id: &str) -> HighlightResult<Vec<StoredHighlight>> {
        self.annotations_for_book(book_id).map(|annotations| {
            annotations
                .into_iter()
                .map(|annotation| StoredHighlight {
                    id: annotation.id,
                    book_id: annotation.book_id,
                    ranges: annotation.ranges,
                    quote: annotation.quote,
                    note: annotation.note,
                    created_at: annotation.created_at,
                })
                .collect()
        })
    }

    fn insert_highlight(&self, highlight: &StoredHighlight) -> HighlightResult<()> {
        self.create_annotation(
            highlight.id.clone(),
            highlight.book_id.clone(),
            highlight.ranges.clone(),
            highlight.quote.clone(),
            highlight.note.clone(),
            highlight.created_at,
        )?;
        Ok(())
    }

    fn update_highlight(&self, highlight: &StoredHighlight) -> HighlightResult<bool> {
        self.update_annotation_note(&highlight.id, highlight.note.clone())
    }

    fn range_checks(&self, book_id: &str) -> HighlightResult<HashMap<String, String>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT c.annotation_id, c.fingerprint FROM annotation_range_checks c
             JOIN annotations a ON a.id = c.annotation_id
             WHERE a.book_id = ?1 AND a.deleted_hlc IS NULL",
        )?;
        let rows = statement.query_map([book_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn save_range_checks(&self, checks: &[(StoredHighlight, String)]) -> HighlightResult<()> {
        if checks.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        for (expected, fingerprint) in checks {
            // A sync or edit may have replaced the annotation since it was read.
            transaction.execute(
                "INSERT OR REPLACE INTO annotation_range_checks(annotation_id, fingerprint)
                 SELECT id, ?1 FROM annotations WHERE id = ?2 AND book_id = ?3
                 AND ranges_json = ?4 AND quote = ?5 AND deleted_hlc IS NULL",
                params![
                    fingerprint,
                    expected.id,
                    expected.book_id,
                    serde_json::to_string(&expected.ranges)?,
                    expected.quote
                ],
            )?;
        }
        transaction.execute(
            "DELETE FROM annotation_range_checks WHERE annotation_id NOT IN
             (SELECT id FROM annotations WHERE deleted_hlc IS NULL)",
            [],
        )?;
        transaction.commit()?;
        Ok(())
    }

    fn repair_ranges(
        &self,
        expected: &StoredHighlight,
        ranges: &[SourceRange],
    ) -> HighlightResult<bool> {
        Ok(self.repair_ranges_batch(&[(expected.clone(), ranges.to_vec())])?[0])
    }

    fn repair_ranges_batch(
        &self,
        repairs: &[(StoredHighlight, Vec<SourceRange>)],
    ) -> HighlightResult<Vec<bool>> {
        if repairs.is_empty() {
            return Ok(Vec::new());
        }
        let mut connection = self.connection()?;
        let transaction = write_transaction(&mut connection)?;
        let mut repaired = Vec::with_capacity(repairs.len());
        for (expected, ranges) in repairs {
            let Some(mut annotation) = read_annotation(&transaction, &expected.id)? else {
                repaired.push(false);
                continue;
            };
            if annotation.deleted_at.is_some()
                || annotation.book_id != expected.book_id
                || annotation.ranges != expected.ranges
                || annotation.quote != expected.quote
                || annotation.ranges == *ranges
            {
                repaired.push(false);
                continue;
            }
            // Repair only ranges: retain concurrently edited notes and sync history.
            if ranges.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "range repair requires a source range",
                )
                .into());
            }
            annotation.ranges.clone_from(ranges);
            incoming_ranges_are_valid(&annotation)?;
            annotation.updated_at = tick(&transaction, &self.device_id, None)?;
            let counter = annotation.clock.entry(self.device_id.clone()).or_default();
            *counter = counter.saturating_add(1);
            annotation.origin_device.clone_from(&self.device_id);
            write_annotation(&transaction, &annotation)?;
            mark_annotation_changed(&transaction, &self.device_id, &annotation.book_id)?;
            repaired.push(true);
        }
        transaction.commit()?;
        if repaired.iter().any(|value| *value) {
            self.wake.changed(super::SyncChange::Annotations);
        }
        Ok(repaired)
    }

    fn remove_highlight(&self, id: &str) -> HighlightResult<bool> {
        self.delete_annotation(id)
    }
}

fn tick(
    transaction: &Transaction<'_>,
    device_id: &str,
    observed_wall_time: Option<u64>,
) -> SyncResult<HybridTimestamp> {
    let previous = transaction
        .query_row("SELECT value FROM sync_meta WHERE key = 'hlc'", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .map(|value| HybridTimestamp::parse(&value))
        .transpose()?;
    let now = unix_timestamp_millis();
    let previous_wall = previous.as_ref().map_or(0, |value| value.wall_time_ms);
    let wall_time_ms = now.max(previous_wall).max(observed_wall_time.unwrap_or(0));
    let counter = if wall_time_ms == previous_wall {
        previous
            .as_ref()
            .map_or(0, |value| value.counter.saturating_add(1))
    } else {
        0
    };
    let timestamp = HybridTimestamp {
        wall_time_ms,
        counter,
        device_id: device_id.to_owned(),
    };
    transaction.execute(
        "INSERT INTO sync_meta(key, value) VALUES ('hlc', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [serde_json::to_string(&timestamp)?],
    )?;
    Ok(timestamp)
}

fn observe_hlc(
    transaction: &Transaction<'_>,
    device_id: &str,
    remote: &HybridTimestamp,
) -> SyncResult<()> {
    let previous = transaction
        .query_row("SELECT value FROM sync_meta WHERE key = 'hlc'", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .map(|value| HybridTimestamp::parse(&value))
        .transpose()?;
    let now = unix_timestamp_millis();
    let prev_wall = previous.as_ref().map_or(0, |v| v.wall_time_ms);
    let prev_counter = previous.as_ref().map_or(0, |v| v.counter);
    let wall_time_ms = now.max(prev_wall).max(remote.wall_time_ms);
    let counter = if wall_time_ms == prev_wall && wall_time_ms == remote.wall_time_ms {
        prev_counter.max(remote.counter).saturating_add(1)
    } else if wall_time_ms == prev_wall {
        prev_counter.saturating_add(1)
    } else if wall_time_ms == remote.wall_time_ms {
        remote.counter.saturating_add(1)
    } else {
        0
    };
    let merged = HybridTimestamp {
        wall_time_ms,
        counter,
        device_id: device_id.to_owned(),
    };
    transaction.execute(
        "INSERT INTO sync_meta(key, value) VALUES ('hlc', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [serde_json::to_string(&merged)?],
    )?;
    Ok(())
}

fn read_annotation(transaction: &Transaction<'_>, id: &str) -> SyncResult<Option<AnnotationState>> {
    transaction
        .query_row(
            "SELECT id, book_id, ranges_json, quote, note, created_at, updated_hlc, clock_json, \
             deleted_hlc, origin_device, conflict_of FROM annotations WHERE id = ?1",
            [id],
            read_annotation_row,
        )
        .optional()
        .map_err(Into::into)
}

fn read_annotation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AnnotationState> {
    let ranges: String = row.get(2)?;
    let updated_at: String = row.get(6)?;
    let clock: String = row.get(7)?;
    let deleted_at: Option<String> = row.get(8)?;
    Ok(AnnotationState {
        id: row.get(0)?,
        book_id: row.get(1)?,
        ranges: serde_json::from_str(&ranges).map_err(json_error)?,
        quote: row.get(3)?,
        note: row.get(4)?,
        created_at: u64::try_from(row.get::<_, i64>(5)?).unwrap_or_default(),
        updated_at: HybridTimestamp::parse(&updated_at).map_err(json_error)?,
        clock: serde_json::from_str(&clock).map_err(json_error)?,
        deleted_at: deleted_at
            .map(|value| HybridTimestamp::parse(&value).map_err(json_error))
            .transpose()?,
        origin_device: row.get(9)?,
        conflict_of: row.get(10)?,
    })
}

fn json_error(error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
}

fn write_annotation(transaction: &Transaction<'_>, annotation: &AnnotationState) -> SyncResult<()> {
    transaction.execute(
        "INSERT INTO annotations(id, book_id, ranges_json, quote, note, created_at, updated_hlc, \
         clock_json, deleted_hlc, origin_device, conflict_of) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
         ON CONFLICT(id) DO UPDATE SET book_id = excluded.book_id, \
         ranges_json = excluded.ranges_json, quote = excluded.quote, note = excluded.note, \
         created_at = excluded.created_at, updated_hlc = excluded.updated_hlc, \
         clock_json = excluded.clock_json, deleted_hlc = excluded.deleted_hlc, \
         origin_device = excluded.origin_device, conflict_of = excluded.conflict_of",
        params![
            annotation.id,
            annotation.book_id,
            serde_json::to_string(&annotation.ranges)?,
            annotation.quote,
            annotation.note,
            i64::try_from(annotation.created_at).unwrap_or(i64::MAX),
            serde_json::to_string(&annotation.updated_at)?,
            serde_json::to_string(&annotation.clock)?,
            annotation
                .deleted_at
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            annotation.origin_device,
            annotation.conflict_of,
        ],
    )?;
    Ok(())
}

fn incoming_ranges_are_valid(annotation: &AnnotationState) -> SyncResult<()> {
    if annotation.id.trim().is_empty()
        || annotation.book_id.trim().is_empty()
        || annotation.origin_device.trim().is_empty()
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "远端批注标识无效").into());
    }
    Ok(())
}

fn conflict_id(annotation: &AnnotationState) -> String {
    format!(
        "{}~conflict~{}~{}-{}",
        annotation.id,
        annotation.origin_device,
        annotation.updated_at.wall_time_ms,
        annotation.updated_at.counter
    )
}

fn unix_timestamp_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

// Keep the stored fractions lossless: fallback navigation uses floor(), so
// rounding a value at a segment boundary can restore the previous segment.
fn same_progress_location(a: &LocatorV1, b: &LocatorV1) -> bool {
    // The reader currently restores precise source anchors, but does not use
    // CFI/position alone before falling back to fractions.
    let precise = a.source.is_some();
    let same_fraction = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => a == b || (precise && (a - b).abs() <= 8.0 * f64::EPSILON),
        (None, None) => true,
        _ => false,
    };
    a.version == b.version
        && a.publication_id == b.publication_id
        && a.href == b.href
        && a.position == b.position
        && a.source == b.source
        && a.partial_cfi == b.partial_cfi
        && a.text == b.text
        && same_fraction(a.progression, b.progression)
        && same_fraction(a.total_progression, b.total_progression)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_local_writer_does_not_exhaust_another_handles_sqlite_busy_timeout() {
        let store = test_store("delayed-local-writer");
        let alias = store
            .path
            .parent()
            .unwrap()
            .join(".")
            .join(store.path.file_name().unwrap());
        let other = SyncStore::open_at(alias, "other-device").unwrap();
        let unrelated = test_store("unrelated-writer");
        let mut connection = store.connection().unwrap();
        let transaction = write_transaction(&mut connection).unwrap();
        let first = tick(&transaction, "device-a", None).unwrap();
        // The uncoordinated connection reproduces SQLITE_BUSY under the same
        // short budget. The coordinated local handle below must still succeed.
        let mut raw = Connection::open(store.path()).unwrap();
        raw.busy_timeout(std::time::Duration::from_millis(20))
            .unwrap();
        assert!(
            matches!(write_transaction(&mut raw), Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::DatabaseBusy)
        );
        drop(raw);
        let (started, waiting) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            started.send(()).unwrap();
            let mut connection = other.connection()?;
            // Model a slow local commit lasting longer than SQLite's wait
            // budget without adding a five-second sleep to every test run.
            connection.busy_timeout(std::time::Duration::from_millis(20))?;
            let transaction = write_transaction(&mut connection)?;
            let next = tick(&transaction, "other-device", None)?;
            transaction.commit()?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(next)
        });
        waiting.recv().unwrap();
        // A different database remains independent while this one is busy.
        let (done, received) = std::sync::mpsc::channel();
        let independent = std::thread::spawn(move || {
            unrelated
                .save_progress("independent", &locator("independent", 0.7))
                .unwrap();
            done.send(()).unwrap();
            unrelated
        });
        received
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(120));
        transaction.commit().unwrap();
        drop(connection);
        let next = handle
            .join()
            .unwrap()
            .expect("local contention must wait before opening SQLite");
        assert!(next > first);
        assert_eq!(store.tick().unwrap().device_id, "device-a");
        let unrelated = independent.join().unwrap();
        assert_eq!(
            unrelated
                .load_progress("independent")
                .unwrap()
                .unwrap()
                .locator
                .total_progression,
            Some(0.7)
        );
        cleanup(&unrelated);
        cleanup(&store);
    }

    #[test]
    fn reading_navigation_snapshot_annotation_and_cloud_writers_share_the_database() {
        let store = test_store("concurrent-reading-writers");
        store.save_progress("book", &locator("book", 0.0)).unwrap();
        store
            .create_annotation(
                "note".into(),
                "book".into(),
                vec![source_range()],
                "Quote".into(),
                None,
                0,
            )
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let results = std::thread::scope(|scope| {
            let handles = (0..4)
                .map(|worker| {
                    let store = if worker % 2 == 0 {
                        store.clone()
                    } else {
                        SyncStore::open_at(store.path.clone(), store.device_id.clone()).unwrap()
                    };
                    let barrier = barrier.clone();
                    scope.spawn(move || {
                        barrier.wait();
                        let mut errors = Vec::new();
                        for i in 1..=100 {
                            let result = match worker {
                                0 => store
                                    .save_progress("book", &locator("book", f64::from(i) / 100.0)),
                                1 => store.reading_snapshot("book").map(|_| ()),
                                2 => store
                                    .update_annotation_note("note", Some(format!("Note {i}")))
                                    .map(|_| ()),
                                _ => store
                                    .merge_progress(&ProgressState {
                                        locator: locator("remote-book", f64::from(i) / 100.0),
                                        updated_at: HybridTimestamp {
                                            wall_time_ms: i as u64,
                                            counter: 0,
                                            device_id: "other-device".into(),
                                        },
                                    })
                                    .map(|_| ()),
                            };
                            if let Err(error) = result {
                                errors.push(format!("worker {worker}, operation {i}: {error:?}"));
                            }
                        }
                        errors
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(
            results.is_empty(),
            "concurrent operations failed ({}): {:?}",
            results.len(),
            results.first()
        );
        assert_eq!(
            store
                .load_progress("book")
                .unwrap()
                .unwrap()
                .locator
                .total_progression,
            Some(1.0)
        );
        assert_eq!(
            store.annotations_for_book("book").unwrap()[0]
                .note
                .as_deref(),
            Some("Note 100")
        );
        assert_eq!(
            store
                .load_progress("remote-book")
                .unwrap()
                .unwrap()
                .locator
                .total_progression,
            Some(1.0)
        );
        let (revision, snapshot) = store.reading_snapshot("book").unwrap();
        assert_eq!(
            revision, 202,
            "every progress and annotation change remains in the sync revision"
        );
        assert_eq!(
            snapshot.progress.unwrap().locator.total_progression,
            Some(1.0)
        );
        cleanup(&store);
    }

    #[test]
    fn sync_library_snapshot_preserves_removals_and_defers_new_unuploaded_books() {
        let store = test_store("membership-snapshot");
        store.set_book_present("old", true).unwrap();
        let captured = vec!["old".to_owned()];
        store.set_book_present("old", false).unwrap();
        store.set_book_present("new", true).unwrap();
        let entries = store.membership_entries(&captured).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].book_id, "old");
        assert!(!entries[0].present);
        assert!(store.is_locally_removed("old").unwrap());
        let next = store.membership_entries(&["new".into()]).unwrap();
        assert!(
            next.iter()
                .any(|entry| entry.book_id == "new" && entry.present)
        );
        cleanup(&store);
    }

    #[test]
    fn sync_acknowledges_only_uploaded_revision_and_survives_reopen() {
        let store = test_store("incremental-revisions");
        store.save_progress("book", &locator("book", 0.2)).unwrap();
        let (uploaded_revision, snapshot) = store.reading_snapshot("book").unwrap();
        assert_eq!(
            snapshot.progress.unwrap().locator.total_progression,
            Some(0.2)
        );
        store.save_progress("book", &locator("book", 0.3)).unwrap();
        store
            .acknowledge_reading("account-a", "book", uploaded_revision)
            .unwrap();
        let reopened = SyncStore::open_at(store.path.clone(), store.device_id.clone()).unwrap();
        let pending = reopened.pending_reading("account-a").unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].1 > uploaded_revision);
        reopened
            .acknowledge_reading("account-a", "book", pending[0].1)
            .unwrap();
        reopened
            .save_progress("book", &locator("book", 0.3))
            .unwrap();
        assert!(reopened.pending_reading("account-a").unwrap().is_empty());
        assert_eq!(reopened.pending_reading("account-b").unwrap().len(), 1);
        // A late completion can never replace a newer acknowledgement.
        reopened
            .acknowledge_reading("account-a", "book", uploaded_revision)
            .unwrap();
        assert!(reopened.pending_reading("account-a").unwrap().is_empty());
        cleanup(&store);
    }

    #[test]
    fn sync_cache_is_isolated_by_account_and_additive_migration_preserves_progress() {
        let store = test_store("incremental-migration");
        store.save_progress("book", &locator("book", 0.7)).unwrap();
        let original = store.load_progress("book").unwrap();
        store
            .connection()
            .unwrap()
            .execute_batch(
                "DROP TABLE reading_changes; DROP TABLE reading_ack; DROP TABLE transfer_cache;",
            )
            .unwrap();
        let reopened = SyncStore::open_at(store.path.clone(), store.device_id.clone()).unwrap();
        assert_eq!(reopened.load_progress("book").unwrap(), original);
        assert_eq!(reopened.pending_reading("account-a").unwrap().len(), 1);
        reopened
            .cache_set("account-a", "object:file", b"first")
            .unwrap();
        reopened
            .cache_set("account-b", "object:file", b"second")
            .unwrap();
        assert_eq!(
            reopened
                .cache_get("account-a", "object:file")
                .unwrap()
                .as_deref(),
            Some(b"first".as_slice())
        );
        assert_eq!(
            reopened
                .cache_get("account-b", "object:file")
                .unwrap()
                .as_deref(),
            Some(b"second".as_slice())
        );
        cleanup(&store);
    }

    #[test]
    fn sync_tracks_annotation_edits_and_deletions_in_the_same_snapshot() {
        let store = test_store("incremental-notes");
        store
            .create_annotation(
                "note".into(),
                "book".into(),
                vec![source_range()],
                "quote".into(),
                None,
                1,
            )
            .unwrap();
        let (first, _) = store.reading_snapshot("book").unwrap();
        store.acknowledge_reading("account", "book", first).unwrap();
        store
            .update_annotation_note("note", Some("edited".into()))
            .unwrap();
        let (edited, snapshot) = store.reading_snapshot("book").unwrap();
        assert!(edited > first);
        assert_eq!(snapshot.annotations[0].note.as_deref(), Some("edited"));
        store.delete_annotation("note").unwrap();
        store
            .acknowledge_reading("account", "book", edited)
            .unwrap();
        let (_, snapshot) = store.reading_snapshot("book").unwrap();
        assert!(snapshot.annotations[0].deleted_at.is_some());
        assert_eq!(store.pending_reading("account").unwrap().len(), 1);
        cleanup(&store);
    }
    use rebook_publication::{PublicationId, PublicationUrl, SourceAnchor, SpineItemId};

    #[test]
    fn progress_uses_latest_real_timestamp_instead_of_maximum_percentage() {
        let store = test_store("progress");
        let mut first = locator("book", 0.9);
        store.save_progress("book", &first).unwrap();
        first.total_progression = Some(0.2);
        store.save_progress("book", &first).unwrap();

        assert_eq!(
            store
                .load_progress("book")
                .unwrap()
                .unwrap()
                .locator
                .total_progression,
            Some(0.2)
        );
        cleanup(&store);
    }

    #[test]
    fn progress_activity_times_include_every_book_with_reading_progress() {
        let store = test_store("progress-activity-times");
        store
            .save_progress("first", &locator("first", 0.2))
            .unwrap();
        store
            .save_progress("second", &locator("second", 0.6))
            .unwrap();

        let activity_times = store.progress_activity_times().unwrap();

        assert_eq!(activity_times.len(), 2);
        assert!(activity_times.contains_key("first"));
        assert!(activity_times.contains_key("second"));
        cleanup(&store);
    }

    #[test]
    fn progress_activity_times_recovers_wrapped_and_skips_unreadable_rows() {
        let store = test_store("progress-activity-times-corrupt");
        store.save_progress("good", &locator("good", 0.2)).unwrap();
        store
            .save_progress("wrapped", &locator("wrapped", 0.4))
            .unwrap();
        store
            .save_progress("garbage", &locator("garbage", 0.6))
            .unwrap();
        let before = store.progress_activity_times().unwrap();
        let wrapped_time = before["wrapped"];
        {
            let connection = store.connection().unwrap();
            let stored = connection
                .query_row(
                    "SELECT updated_hlc FROM progress WHERE book_id = 'wrapped'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap();
            // A second encode turns the object into a quoted string.
            connection
                .execute(
                    "UPDATE progress SET updated_hlc = ?1 WHERE book_id = 'wrapped'",
                    [serde_json::to_string(&stored).unwrap()],
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE progress SET updated_hlc = 'not-json' WHERE book_id = 'garbage'",
                    [],
                )
                .unwrap();
        }

        let activity_times = store.progress_activity_times().unwrap();

        assert_eq!(activity_times.len(), 2);
        assert_eq!(activity_times["good"], before["good"]);
        assert_eq!(activity_times["wrapped"], wrapped_time);
        assert!(!activity_times.contains_key("garbage"));
        cleanup(&store);
    }

    #[test]
    fn merge_progress_heals_an_unreadable_current_timestamp() {
        let store = test_store("merge-progress-heal");
        store.save_progress("book", &locator("book", 0.2)).unwrap();
        {
            let connection = store.connection().unwrap();
            connection
                .execute(
                    "UPDATE progress SET updated_hlc = 'not-json' WHERE book_id = 'book'",
                    [],
                )
                .unwrap();
        }
        let incoming = ProgressState {
            locator: locator("book", 0.5),
            updated_at: HybridTimestamp {
                wall_time_ms: 1_000,
                counter: 0,
                device_id: "device-b".into(),
            },
        };

        assert!(store.merge_progress(&incoming).unwrap());
        let healed = store.load_progress("book").unwrap().unwrap();
        assert_eq!(healed.locator.total_progression, Some(0.5));
        assert_eq!(healed.updated_at.wall_time_ms, 1_000);
        cleanup(&store);
    }

    #[test]
    fn recording_reading_activity_advances_the_time_without_a_locator_change() {
        let store = test_store("reading-activity-refresh");
        let locator = locator("book", 0.2);
        store.save_progress("book", &locator).unwrap();
        let first = store.progress_activity_times().unwrap()["book"];

        store.save_progress("book", &locator).unwrap();
        assert_eq!(store.progress_activity_times().unwrap()["book"], first);

        std::thread::sleep(std::time::Duration::from_millis(5));
        store.record_reading_activity("book", &locator).unwrap();
        assert!(store.progress_activity_times().unwrap()["book"] > first);
        cleanup(&store);
    }

    #[test]
    fn stale_scroll_save_cannot_overtake_navigation_or_a_reopened_book() {
        let store = test_store("stale-scroll-save");
        let wake = store.wake();
        wake.protect_progress("book");
        wake.allow_progress("book");
        let old = store.prepare_scroll_save("book", locator("book", 0.1)).unwrap();
        wake.allow_progress("book");
        let moved = locator("book", 0.6);
        store.save_progress("book", &moved).unwrap();
        wake.protect_progress("book");
        wake.allow_progress("book");
        let current = store.prepare_scroll_save("book", locator("book", 0.3)).unwrap();
        old().unwrap();
        assert_eq!(store.load_progress("book").unwrap().unwrap().locator, moved);
        current().unwrap();
        assert_eq!(store.load_progress("book").unwrap().unwrap().locator, locator("book", 0.3));
    }

    #[test]
    fn progress_waiting_for_the_writer_survives_other_windows_opening() {
        let store = test_store("pending-window-progress");
        let wake = store.wake();
        wake.protect_progress("book");
        wake.allow_progress("book");
        let save = store.prepare_progress_save("book", locator("book", 0.7)).unwrap();
        for n in 0..24 {
            wake.protect_progress(&format!("book-{n}"));
        }
        save.save().unwrap();
        assert_eq!(store.load_progress("book").unwrap().unwrap().locator, locator("book", 0.7));
        // Even an older window whose idle guard expired gets a fresh ticket.
        wake.allow_progress("book-0");
        let next = store.prepare_progress_save("book-0", locator("book-0", 0.1)).unwrap();
        next.save().unwrap();
        assert!(store.load_progress("book-0").unwrap().is_some());
        cleanup(&store);
    }

    #[test]
    fn layout_and_opening_do_not_overwrite_foreign_progress_but_navigation_does() {
        let store = test_store("remote-resume-guard");
        let initial = locator("book", 0.2);
        let remote = ProgressState {
            locator: locator("book", 0.8),
            updated_at: HybridTimestamp {
                wall_time_ms: unix_timestamp_millis() as u64,
                counter: 0,
                device_id: "peer".into(),
            },
        };
        store.merge_progress(&remote).unwrap();
        store.wake().protect_progress("book");
        store.record_reading_activity("book", &initial).unwrap();
        store.save_progress("book", &initial).unwrap();
        assert_eq!(
            store.load_progress("book").unwrap().unwrap().locator,
            remote.locator
        );
        let offer = store.resume_offer("book", &initial).unwrap().unwrap();
        assert!(store.resume_offer_current(&offer, &initial).unwrap());
        let moved = locator("book", 0.3);
        assert!(!store.resume_offer_current(&offer, &moved).unwrap());
        store.wake().allow_progress("book");
        store.save_progress("book", &moved).unwrap();
        assert!(!store.resume_offer_current(&offer, &initial).unwrap());
        assert!(store.resume_offer("book", &initial).unwrap().is_none());
        // Later reflow saves still cannot turn derived positions into user edits.
        store.save_progress("book", &initial).unwrap();
        assert_eq!(store.load_progress("book").unwrap().unwrap().locator, moved);
        cleanup(&store);
    }

    #[test]
    fn delayed_reading_activity_preserves_the_complete_latest_locator() {
        let store = test_store("activity-precise-position");
        let initial = locator("book", 0.2);
        store.record_reading_activity("book", &initial).unwrap();
        assert!(store.load_progress("book").unwrap().is_none());

        let mut precise = locator("book", 0.6);
        let mut range = source_range();
        range.start.text_offset = 17;
        range.end.text_offset = 31;
        precise.source = Some(range);
        store.save_progress("book", &precise).unwrap();
        let previous_time = store.load_progress("book").unwrap().unwrap().updated_at;
        // An earlier opening finishes after the reader has already moved.
        store.record_reading_activity("book", &initial).unwrap();
        let saved = store.load_progress("book").unwrap().unwrap();
        assert_eq!(saved.locator, precise);
        assert_eq!(saved.updated_at, previous_time);
        cleanup(&store);
    }

    #[test]
    fn progress_float_noise_is_ignored_only_with_matching_precise_anchors() {
        let store = test_store("progress-float-noise");
        let mut initial = locator("book", 1.0 / 3.0);
        initial.progression = Some(1.0 / 3.0);
        initial.source = Some(source_range());
        store.save_progress("book", &initial).unwrap();
        let saved = store.load_progress("book").unwrap().unwrap();
        let mut changed = initial.clone();
        changed.progression = initial.progression.map(|p| f64::from_bits(p.to_bits() + 1));
        changed.total_progression = changed.progression;
        store.save_progress("book", &changed).unwrap();
        assert_eq!(store.load_progress("book").unwrap().unwrap(), saved);

        changed.source.as_mut().unwrap().start.text_offset += 1;
        store.save_progress("book", &changed).unwrap();
        assert_eq!(
            store.load_progress("book").unwrap().unwrap().locator,
            changed
        );

        changed.source = None;
        changed.partial_cfi = Some("/4/2".into());
        store.save_progress("book", &changed).unwrap();
        changed.progression = initial.progression;
        store.save_progress("book", &changed).unwrap();
        assert_eq!(
            store.load_progress("book").unwrap().unwrap().locator,
            changed
        );
        assert_eq!((changed.progression.unwrap() * 3.0).floor(), 1.0);
        cleanup(&store);
    }

    #[test]
    fn deleting_an_annotation_keeps_a_tombstone_for_sync() {
        let store = test_store("tombstone");
        let range = source_range();
        store
            .create_annotation(
                "note".into(),
                "book".into(),
                vec![range],
                "quote".into(),
                Some("comment".into()),
                1,
            )
            .unwrap();

        assert!(store.delete_annotation("note").unwrap());
        assert!(store.annotations_for_book("book").unwrap().is_empty());
        let exported = store.annotations_for_device_book("book").unwrap();
        assert_eq!(exported.len(), 1);
        assert!(exported[0].deleted_at.is_some());
        assert_eq!(exported[0].note.as_deref(), Some("comment"));
        cleanup(&store);
    }

    #[test]
    fn updating_an_annotation_note_advances_its_sync_state() {
        let store = test_store("update-note");
        store
            .create_annotation(
                "note".into(),
                "book".into(),
                vec![source_range()],
                "quote".into(),
                Some("before".into()),
                1,
            )
            .unwrap();
        let before = store.annotations_for_book("book").unwrap().remove(0);

        assert!(
            store
                .update_annotation_note("note", Some("after".into()))
                .unwrap()
        );
        let after = store.annotations_for_book("book").unwrap().remove(0);
        assert_eq!(after.note.as_deref(), Some("after"));
        assert!(after.clock["device-a"] > before.clock["device-a"]);
        assert!(after.updated_at >= before.updated_at);
        cleanup(&store);
    }

    #[test]
    fn batch_range_repairs_commit_together_and_roll_back_invalid_input() {
        let store = test_store("batch-range-repair");
        let a =
            StoredHighlight::with_note("book".into(), vec![source_range()], "first".into(), None);
        let b =
            StoredHighlight::with_note("book".into(), vec![source_range()], "second".into(), None);
        store.insert_highlight(&a).unwrap();
        store.insert_highlight(&b).unwrap();
        let mut repaired = source_range();
        repaired.end.text_offset = 10;
        assert!(
            store
                .repair_ranges_batch(&[
                    (a.clone(), vec![repaired.clone()]),
                    (b.clone(), Vec::new()),
                ])
                .is_err()
        );
        assert!(
            store
                .highlights_for_book("book")
                .unwrap()
                .iter()
                .all(|h| h.ranges == vec![source_range()])
        );
        assert_eq!(
            store
                .repair_ranges_batch(&[
                    (a.clone(), vec![repaired.clone()]),
                    (b, vec![repaired.clone()]),
                ])
                .unwrap(),
            vec![true, true]
        );
        assert!(
            store
                .highlights_for_book("book")
                .unwrap()
                .iter()
                .all(|h| h.ranges == vec![repaired.clone()])
        );
        assert_eq!(
            store
                .repair_ranges_batch(&[(a, vec![source_range()])])
                .unwrap(),
            vec![false]
        );
        cleanup(&store);
    }

    #[test]
    fn range_repair_preserves_new_notes_and_rejects_stale_ranges_and_checks() {
        let store = test_store("range-repair");
        let old =
            StoredHighlight::with_note("book".into(), vec![source_range()], "quote".into(), None);
        store.insert_highlight(&old).unwrap();
        store
            .update_annotation_note(&old.id, Some("new note".into()))
            .unwrap();
        let before = store.annotations_for_book("book").unwrap().remove(0);
        let mut repaired = source_range();
        repaired.end.text_offset = 10;
        assert!(store.repair_ranges(&old, &[repaired.clone()]).unwrap());
        let after = store.annotations_for_book("book").unwrap().remove(0);
        assert_eq!(after.note.as_deref(), Some("new note"));
        assert_eq!(after.ranges, vec![repaired]);
        assert!(after.clock["device-a"] > before.clock["device-a"]);
        assert!(!store.repair_ranges(&old, &[source_range()]).unwrap());
        store
            .save_range_checks(&[(old.clone(), "stale".into())])
            .unwrap();
        assert!(store.range_checks("book").unwrap().is_empty());
        let current = store.highlights_for_book("book").unwrap().remove(0);
        store
            .save_range_checks(&[(current.clone(), "current".into())])
            .unwrap();
        let reopened = SyncStore::open_at(store.path.clone(), "device-a").unwrap();
        assert_eq!(reopened.range_checks("book").unwrap()[&old.id], "current");
        store.delete_annotation(&old.id).unwrap();
        assert!(!store.repair_ranges(&current, &[source_range()]).unwrap());
        assert!(store.range_checks("book").unwrap().is_empty());
        cleanup(&store);
    }

    fn locator(book_id: &str, progress: f64) -> LocatorV1 {
        let mut locator = LocatorV1::at_start(
            PublicationId::new(book_id).unwrap(),
            PublicationUrl::parse("chapter.xhtml").unwrap(),
        );
        locator.total_progression = Some(progress);
        locator
    }

    fn source_range() -> SourceRange {
        SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "p".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "p".into(),
                text_offset: 5,
            },
        }
    }

    #[test]
    fn bundled_sqlite_keeps_persistent_wal_transactions_without_unused_extensions() {
        let store = test_store("sqlite-build");
        {
            let mut connection = store.connection().unwrap();
            for option in [
                "ENABLE_FTS3",
                "ENABLE_FTS4",
                "ENABLE_FTS5",
                "ENABLE_RTREE",
                "ENABLE_DBSTAT_VTAB",
            ] {
                let enabled: bool = connection
                    .query_row("SELECT sqlite_compileoption_used(?1)", [option], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert!(!enabled, "unused SQLite extension is enabled: {option}");
            }
            let journal: String = connection
                .pragma_query_value(None, "journal_mode", |row| row.get(0))
                .unwrap();
            assert_eq!(journal, "wal");
            assert!(
                connection
                    .pragma_query_value::<bool, _>(None, "foreign_keys", |row| row.get(0))
                    .unwrap()
            );
            connection
                .execute_batch(
                    "CREATE TABLE build_parent(id TEXT PRIMARY KEY);
                 CREATE TABLE build_child(parent TEXT REFERENCES build_parent(id));",
                )
                .unwrap();
            assert!(
                connection
                    .execute("INSERT INTO build_child VALUES ('missing')", [])
                    .is_err()
            );
            let transaction = connection.transaction().unwrap();
            transaction
                .execute("INSERT INTO build_parent VALUES ('committed')", [])
                .unwrap();
            transaction.commit().unwrap();
            let transaction = connection.transaction().unwrap();
            transaction
                .execute("INSERT INTO build_parent VALUES ('rolled-back')", [])
                .unwrap();
            transaction.rollback().unwrap();
        }
        {
            let connection = store.connection().unwrap();
            let values: Vec<String> = connection
                .prepare("SELECT id FROM build_parent ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert_eq!(values, ["committed"]);
            let integrity: String = connection
                .pragma_query_value(None, "integrity_check", |row| row.get(0))
                .unwrap();
            assert_eq!(integrity, "ok");
        }
        cleanup(&store);
    }

    fn test_store(name: &str) -> SyncStore {
        let path = std::env::temp_dir().join(format!(
            "rebook-sync-{name}-{}-{}.sqlite3",
            std::process::id(),
            unix_timestamp_millis()
        ));
        SyncStore::open_at(path, "device-a").unwrap()
    }

    fn cleanup(store: &SyncStore) {
        let _ = std::fs::remove_file(store.path());
        let _ = std::fs::remove_file(store.path().with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(store.path().with_extension("sqlite3-shm"));
    }
}
