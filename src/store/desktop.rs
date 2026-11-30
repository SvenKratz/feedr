//! One immutable view of the feed and file availability for all desktop columns.
use super::Store;
use crate::{
    broker::{Shared, publish_generation},
    model::*,
};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const SCAN_INTERVAL: Duration = Duration::from_secs(2);
const FILE_WORKERS: usize = 4;
const RESPONSE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_COLUMNS: usize = 256;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct ColumnQuery {
    pub session_id: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct BatchQuery {
    pub filters: FeedQuery,
    pub columns: Vec<ColumnQuery>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Page {
    pub total: usize,
    pub unread: usize,
    pub posts: Vec<usize>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Batch {
    pub snapshot: Snapshot,
    pub generation: u64,
    pub pages: Vec<Page>,
}

#[derive(Default)]
pub(crate) struct Cache {
    pub index: Option<Arc<Index>>,
    pub generation: u64,
    pub archived_requested: Option<Instant>,
}

pub(crate) struct Index {
    catalog: Arc<Catalog>,
    checks: Arc<HashMap<String, bool>>,
}

#[derive(Clone, Default)]
struct Catalog {
    sequence: i64,
    posts: BTreeMap<(i64, String), Arc<Row>>,
    ids: HashMap<String, i64>,
}

struct Row {
    json: String,
    session: String,
    searchable: String,
    archived: bool,
    pinned: bool,
    unread: bool,
    discovery_type: Option<String>,
    types: u16,
    inline_types: u16,
    resources: Vec<(u16, Location)>,
}

enum Location {
    Link,
    Local(String),
    Unavailable,
}

struct Available {
    types: u16,
    resources: u32,
}

fn type_bit(kind: &str) -> u16 {
    match kind {
        "Markdown" => 1 << 0,
        "Image" => 1 << 1,
        "PDF" => 1 << 2,
        "Video" => 1 << 3,
        "Audio" => 1 << 4,
        "Web" => 1 << 5,
        "Folder" => 1 << 6,
        "App" => 1 << 7,
        "File" => 1 << 8,
        CLIPBOARD_TYPE => 1 << 9,
        _ => 0,
    }
}

// Read only the attachment portion of each JSON document when indexing, while
// retaining its original bytes for an internally consistent paginated reply.
#[derive(Deserialize)]
struct Attachments {
    context: AttachmentContext,
    resources: Vec<Resource>,
    #[serde(default)]
    clipboard: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct AttachmentContext {
    #[serde(default = "local_host")]
    host: String,
}

// Keep the protocol and user_version unchanged. Older brokers can still write
// posts, and the triggers record those changes if a build is rolled back.
pub(super) fn prepare_changes(db: &Connection) -> Result<()> {
    db.execute_batch("BEGIN;
        INSERT OR IGNORE INTO state VALUES('desktop_sequence', 0);
        CREATE TABLE IF NOT EXISTS desktop_changes (id TEXT PRIMARY KEY, sequence INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS desktop_changes_sequence ON desktop_changes(sequence);
        DROP TRIGGER IF EXISTS desktop_insert;
        DROP TRIGGER IF EXISTS desktop_update;
        DROP TRIGGER IF EXISTS desktop_delete;
        CREATE TRIGGER desktop_insert AFTER INSERT ON posts BEGIN
            UPDATE state SET value=value+1 WHERE key='desktop_sequence';
            INSERT INTO desktop_changes VALUES (NEW.id, (SELECT value FROM state WHERE key='desktop_sequence'))
                ON CONFLICT(id) DO UPDATE SET sequence=excluded.sequence;
        END;
        CREATE TRIGGER desktop_update AFTER UPDATE ON posts BEGIN
            UPDATE state SET value=value+1 WHERE key='desktop_sequence';
            INSERT INTO desktop_changes VALUES (NEW.id, (SELECT value FROM state WHERE key='desktop_sequence'))
                ON CONFLICT(id) DO UPDATE SET sequence=excluded.sequence;
        END;
        CREATE TRIGGER desktop_delete AFTER DELETE ON posts BEGIN
            UPDATE state SET value=value+1 WHERE key='desktop_sequence';
            INSERT INTO desktop_changes VALUES (OLD.id, (SELECT value FROM state WHERE key='desktop_sequence'))
                ON CONFLICT(id) DO UPDATE SET sequence=excluded.sequence;
        END;
        DELETE FROM desktop_changes;
        COMMIT;")?;
    Ok(())
}

pub(crate) fn change_sequence(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT value FROM state WHERE key='desktop_sequence'",
        [],
        |row| row.get(0),
    )?)
}

impl Catalog {
    fn refresh(previous: Option<&Self>, db: &mut Connection, host: &str) -> Result<Option<Self>> {
        let tx = db.transaction()?;
        let sequence = change_sequence(&tx)?;
        if previous.is_some_and(|catalog| catalog.sequence == sequence) {
            return Ok(None);
        }
        let mut catalog = previous.cloned().unwrap_or_default();
        let fields = "posts.created_at,posts.json,posts.session_id,posts.searchable,posts.archived,posts.pinned,posts.unread,posts.discovery_type";
        let (sql, after) = if let Some(previous) = previous {
            (
                format!(
                    "SELECT desktop_changes.id,{fields} FROM desktop_changes LEFT JOIN posts ON posts.id=desktop_changes.id WHERE desktop_changes.sequence > ?1"
                ),
                Some(previous.sequence),
            )
        } else {
            (format!("SELECT posts.id,{fields} FROM posts"), None)
        };
        {
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(after))?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                if let Some(created_at) = catalog.ids.remove(&id) {
                    catalog.posts.remove(&(created_at, id.clone()));
                }
                let Some(created_at) = row.get::<_, Option<i64>>(1)? else {
                    continue;
                };
                let json: String = row.get(2)?;
                let attachments: Attachments = serde_json::from_str(&json)?;
                let inline_types = if attachments.clipboard.is_some() {
                    type_bit(CLIPBOARD_TYPE)
                } else {
                    0
                };
                let mut types = inline_types;
                let mut resources = Vec::with_capacity(attachments.resources.len());
                for resource in attachments.resources {
                    let bit = type_bit(resource.file_type());
                    types |= bit;
                    let location = if resource.kind == ResourceKind::Url {
                        Location::Link
                    } else if attachments.context.host == host
                        && Path::new(&resource.target).is_absolute()
                    {
                        Location::Local(resource.target)
                    } else {
                        Location::Unavailable
                    };
                    resources.push((bit, location));
                }
                catalog.ids.insert(id.clone(), created_at);
                catalog.posts.insert(
                    (created_at, id),
                    Arc::new(Row {
                        json,
                        session: row.get(3)?,
                        searchable: row.get(4)?,
                        archived: row.get(5)?,
                        pinned: row.get(6)?,
                        unread: row.get(7)?,
                        discovery_type: row.get(8)?,
                        types,
                        inline_types,
                        resources,
                    }),
                );
            }
        }
        tx.commit()?;
        catalog.sequence = sequence;
        Ok(Some(catalog))
    }

    fn paths(&self, archived: bool) -> impl Iterator<Item = &str> {
        self.posts
            .values()
            .rev()
            .filter(move |row| !row.archived || archived)
            .flat_map(|row| &row.resources)
            .filter_map(|(_, location)| match location {
                Location::Local(path) => Some(path.as_str()),
                _ => None,
            })
    }
}

impl Row {
    fn availability(&self, checks: &HashMap<String, bool>) -> Available {
        let mut available = Available {
            types: self.inline_types,
            resources: 0,
        };
        for (index, &(kind, ref location)) in self.resources.iter().enumerate() {
            let present = match location {
                Location::Link => true,
                // A first check may be queued or stalled on an unavailable
                // volume. Render the card optimistically until it completes.
                Location::Local(path) => checks.get(path).copied().unwrap_or(true),
                Location::Unavailable => false,
            };
            if present && let Some(bit) = 1u32.checked_shl(index as u32) {
                available.resources |= bit;
                available.types |= kind;
            }
        }
        available
    }
}

impl Index {
    pub(crate) fn includes(&self, sequence: i64) -> bool {
        self.catalog.sequence >= sequence
    }

    pub(crate) fn sequence(&self) -> i64 {
        self.catalog.sequence
    }

    pub(crate) fn latest(previous: Option<&Self>, mut reader: Store) -> Result<Self> {
        let catalog = previous.map(|index| &index.catalog);
        let latest = Catalog::refresh(catalog.map(Arc::as_ref), &mut reader.db, &local_host())?;
        Ok(Self {
            catalog: latest
                .map(Arc::new)
                .or_else(|| catalog.cloned())
                .unwrap_or_default(),
            checks: previous
                .map(|index| index.checks.clone())
                .unwrap_or_default(),
        })
    }

    pub(crate) fn preserve_checks(&mut self, previous: &Self) {
        self.checks.clone_from(&previous.checks);
    }

    pub fn select(
        &self,
        mut snapshot: Snapshot,
        generation: u64,
        query: BatchQuery,
    ) -> Result<Batch> {
        let filter = query.filters;
        let search = filter.search.to_lowercase();
        let mut selected = filter.selected_types().peekable();
        let kinds = if selected.peek().is_none() {
            u16::MAX
        } else {
            selected.fold(0, |bits, kind| bits | type_bit(kind))
        };
        let allowed = snapshot.discovery.type_filter();
        let mut pages: Vec<Page> = (0..query.columns.len()).map(|_| Page::default()).collect();
        let mut columns = HashMap::new();
        let mut limits = Vec::new();
        let mut page_bytes = vec![0; pages.len()];
        for (index, column) in query.columns.iter().enumerate() {
            ensure!(
                columns
                    .insert(column.session_id.as_deref(), index)
                    .is_none(),
                "Duplicate feed column"
            );
            limits.push(
                FeedQuery {
                    limit: column.limit,
                    ..FeedQuery::default()
                }
                .page_limit(),
            );
        }
        let all = columns.get(&None).copied();
        let mut payload_bytes = 0;
        if !pages.is_empty() {
            for row in self.catalog.posts.values().rev() {
                let available = row.availability(&self.checks);
                let session = columns.get(&Some(row.session.as_str())).copied();
                let types = if filter.available_only {
                    available.types
                } else {
                    row.types
                };
                if (all.is_none() && session.is_none())
                    || types & kinds == 0
                    || row.archived != filter.archived
                    || filter.pinned_only && !row.pinned
                    || !row.searchable.contains(&search)
                    || !filter.archived
                        && row
                            .discovery_type
                            .as_ref()
                            .is_some_and(|kind| !allowed.contains(&format!("|{kind}|")))
                {
                    continue;
                }
                let mut selected_for_page = false;
                for index in [all, session].into_iter().flatten() {
                    let page = &mut pages[index];
                    page.total += 1;
                    page.unread += usize::from(row.unread);
                    if page.posts.len() < limits[index]
                        && page_bytes[index] + row.json.len() <= RESPONSE_BYTES
                    {
                        selected_for_page = true;
                        page_bytes[index] += row.json.len();
                        page.posts.push(snapshot.posts.len());
                    } else if !filter.available_only
                        && page_bytes[index] + row.json.len() > RESPONSE_BYTES
                    {
                        // The legacy history query stops at the first oversized page row.
                        limits[index] = 0;
                    }
                }
                if selected_for_page {
                    payload_bytes += row.json.len();
                    ensure!(
                        payload_bytes <= RESPONSE_BYTES,
                        "Feed batch exceeds response limit"
                    );
                    let mut post: Post = serde_json::from_str(&row.json)?;
                    if filter.available_only {
                        let mut index = 0;
                        post.resources.retain(|_| {
                            let present = 1u32
                                .checked_shl(index)
                                .is_some_and(|bit| bit & available.resources != 0);
                            index += 1;
                            present
                        });
                    }
                    snapshot.posts.push(post);
                }
            }
        }
        Ok(Batch {
            snapshot,
            generation,
            pages,
        })
    }
}

pub(crate) fn start(
    shared: Shared,
    path: PathBuf,
    stopping: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let workers = FileChecks::new();
        while let Err(error) = refresh_loop(&shared, &path, &stopping, &workers) {
            crate::broker::log(format_args!("Desktop feed index: {error:#}"));
            if stopping.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
    })
}

struct FileChecks {
    jobs: mpsc::SyncSender<String>,
    results: mpsc::Receiver<(String, bool)>,
}

impl FileChecks {
    fn new() -> Self {
        let (jobs, queue) = mpsc::sync_channel::<String>(FILE_WORKERS);
        let (completed, results) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..FILE_WORKERS {
            let queue = queue.clone();
            let completed = completed.clone();
            thread::spawn(move || {
                loop {
                    let job = {
                        let Ok(guard) = queue.lock() else {
                            break;
                        };
                        guard.recv()
                    };
                    let Ok(path) = job else { break };
                    let present = std::fs::metadata(&path)
                        .is_ok_and(|entry| entry.is_file() || entry.is_dir());
                    if completed.send((path, present)).is_err() {
                        break;
                    }
                }
            });
        }
        Self { jobs, results }
    }
}

fn refresh_loop(
    shared: &Shared,
    path: &Path,
    stopping: &AtomicBool,
    files: &FileChecks,
) -> Result<()> {
    let mut db = Store::reader(path)?.db;
    let host = local_host();
    let mut catalog: Option<Arc<Catalog>> = None;
    let mut checks = Arc::new(HashMap::new());
    let mut in_flight = HashSet::new();
    let mut checked_at: HashMap<String, Instant> = HashMap::new();
    let mut pending = VecDeque::new();
    let mut next_scan = Instant::now();
    let mut include_archive = false;
    while !stopping.load(Ordering::Acquire) {
        let mut new_catalog = false;
        if let Some(next) = Catalog::refresh(catalog.as_deref(), &mut db, &host)? {
            catalog = Some(Arc::new(next));
            new_catalog = true;
        }
        let mut checks_changed = false;
        let catalog = catalog.as_ref().expect("catalog is initialized");
        for (path, present) in files.results.try_iter() {
            in_flight.remove(&path);
            checked_at.insert(path.clone(), Instant::now());
            if checks.get(&path).copied() != Some(present) {
                Arc::make_mut(&mut checks).insert(path, present);
                checks_changed = true;
            }
        }
        let archived = {
            let mut desktop = shared
                .desktop
                .lock()
                .map_err(|_| anyhow::anyhow!("Desktop cache lock failed"))?;
            let should_publish = match desktop.index.as_ref() {
                None => true,
                Some(index) if index.sequence() < catalog.sequence => true,
                Some(index) if index.sequence() == catalog.sequence => {
                    checks_changed || !Arc::ptr_eq(&index.checks, &checks)
                }
                Some(_) => false,
            };
            if should_publish {
                desktop.index = Some(Arc::new(Index {
                    catalog: catalog.clone(),
                    checks: checks.clone(),
                }));
                desktop.generation += 1;
                publish_generation(shared, desktop.generation);
            }
            desktop
                .archived_requested
                .is_some_and(|at| at.elapsed() < SCAN_INTERVAL * 2)
        };
        if new_catalog || include_archive != archived || Instant::now() >= next_scan {
            next_scan = Instant::now() + SCAN_INTERVAL;
            include_archive = archived;
            if new_catalog {
                let live: HashSet<_> = catalog.paths(true).collect();
                checked_at.retain(|path, _| live.contains(path.as_str()));
                if checks.keys().any(|path| !live.contains(path.as_str())) {
                    Arc::make_mut(&mut checks).retain(|path, _| live.contains(path.as_str()));
                }
            }
            // Queue new paths before periodic checks, while limiting work in
            // flight so a slow volume never stalls the catalog publisher.
            let mut unique = HashSet::new();
            pending = catalog
                .paths(archived)
                .filter(|path| !checked_at.contains_key(*path))
                .chain(catalog.paths(archived).filter(|path| {
                    checked_at
                        .get(*path)
                        .is_some_and(|at| at.elapsed() >= SCAN_INTERVAL)
                }))
                .filter(|path| !in_flight.contains(*path) && unique.insert(*path))
                .map(str::to_owned)
                .collect();
        }
        while let Some(path) = pending.pop_front() {
            match files.jobs.try_send(path.clone()) {
                Ok(()) => {
                    in_flight.insert(path);
                }
                Err(mpsc::TrySendError::Full(_)) => {
                    pending.push_front(path);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => break,
            }
        }
        thread::park_timeout(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{SharedState, publish};
    use serde_json::json;

    #[test]
    fn saturated_file_checks_do_not_delay_catalog_updates_or_deletion() {
        let folder = tempfile::tempdir().unwrap();
        let db = folder.path().join("feedr.sqlite3");
        let store = Store::open(&db).unwrap();
        let shared = SharedState::new(store).unwrap();
        let stopping = Arc::new(AtomicBool::new(false));
        let (jobs, stalled) = mpsc::sync_channel(1);
        let (_results, received) = mpsc::channel();
        let checks = FileChecks {
            jobs,
            results: received,
        };
        let worker = {
            let state = shared.clone();
            let stop = stopping.clone();
            let path = db.clone();
            thread::spawn(move || refresh_loop(&state, &path, &stop, &checks))
        };
        let query = || BatchQuery {
            filters: FeedQuery {
                available_only: true,
                ..Default::default()
            },
            columns: vec![ColumnQuery::default()],
        };
        let mut posts = Vec::new();
        for i in 0..16 {
            let input: PostInput = serde_json::from_value(json!({
                "title": format!("Post {i}"),
                "resources": [{"uri": format!("/synthetic-volume/file-{i}.pdf")}]
            }))
            .unwrap();
            let mut state = shared.writer.lock().unwrap();
            posts.push(state.store.post(input).unwrap());
            publish(&shared, &state);
        }
        // Let the queue fill and leave the submitted stat work unfinished.
        stalled.recv_timeout(Duration::from_secs(2)).unwrap();
        let reader = Store::reader(&db).unwrap();
        let mut index = Index::latest(None, reader).unwrap();
        assert_eq!(
            index.select(Snapshot::default(), 0, query()).unwrap().pages[0].total,
            16
        );
        {
            let state = shared.writer.lock().unwrap();
            state
                .store
                .db
                .execute("DELETE FROM posts WHERE id=?1", [&posts[0].id])
                .unwrap();
            publish(&shared, &state);
        }
        index = Index::latest(Some(&index), Store::reader(&db).unwrap()).unwrap();
        assert_eq!(
            index.select(Snapshot::default(), 0, query()).unwrap().pages[0].total,
            15
        );
        stopping.store(true, Ordering::Release);
        worker.join().unwrap().unwrap();
    }

    #[test]
    fn refresh_loop_does_not_bump_generation_when_index_already_matches_catalog() {
        let folder = tempfile::tempdir().unwrap();
        let db = folder.path().join("feedr.sqlite3");
        let store = Store::open(&db).unwrap();
        let shared = SharedState::new(store).unwrap();
        let index = Arc::new(Index::latest(None, Store::reader(&db).unwrap()).unwrap());
        {
            let mut desktop = shared.desktop.lock().unwrap();
            desktop.index = Some(index.clone());
            desktop.generation = 7;
        }
        let stopping = Arc::new(AtomicBool::new(false));
        let (jobs, _rx) = mpsc::sync_channel(1);
        let (_tx, results) = mpsc::channel();
        let checks = FileChecks { jobs, results };
        let worker = {
            let state = shared.clone();
            let stop = stopping.clone();
            let path = db.clone();
            thread::spawn(move || refresh_loop(&state, &path, &stop, &checks))
        };
        thread::sleep(Duration::from_millis(160));
        stopping.store(true, Ordering::Release);
        worker.join().unwrap().unwrap();
        // A pre-populated empty index has a distinct Arc<HashMap>, so at most one
        // handoff to the worker's checks map occurs; subsequent ticks stay silent.
        let generation = shared.desktop.lock().unwrap().generation;
        assert!(generation <= 8, "unexpected generation churn: {generation}");
    }
}
