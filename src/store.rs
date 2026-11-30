use crate::model::*;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::HashMap, path::Path};

mod clipboard;
pub(crate) mod desktop;
mod retention;

const RESOURCE_TYPES_VERSION: i64 = 3;

pub struct Store {
    pub(crate) db: Connection,
}
pub(crate) enum Publication {
    Existing(Box<Post>),
    Pending(Box<PendingPost>),
}

pub(crate) struct PendingPost {
    session_id: String,
    context: Context,
    input: PostInput,
    idem: Option<String>,
}

impl PendingPost {
    pub(crate) fn resolve(mut self) -> Result<(Post, Option<String>)> {
        let resources = std::mem::take(&mut self.input.resources)
            .into_iter()
            .map(|r| Resource::resolve(r, &self.context))
            .collect::<Result<Vec<_>>>()?;
        Ok((
            Post {
                discovery: None,
                clipboard: None,
                id: new_id(),
                session_id: self.session_id,
                title: self.input.title.trim().into(),
                body: self.input.body,
                resources,
                context: self.context,
                readiness: self.input.readiness,
                revision: 1,
                created_at: 0,
                updated_at: 0,
                pinned: false,
                archived: false,
                read: false,
            },
            self.idem,
        ))
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(
            version <= 4,
            "This database was created by a newer Feedr version"
        );
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, json TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS posts(id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), title TEXT NOT NULL, searchable TEXT NOT NULL, json TEXT NOT NULL, created_at INTEGER NOT NULL, pinned INTEGER NOT NULL, archived INTEGER NOT NULL, unread INTEGER NOT NULL, idem TEXT UNIQUE);
        CREATE INDEX IF NOT EXISTS posts_feed ON posts(archived,created_at DESC);
        CREATE INDEX IF NOT EXISTS posts_session ON posts(session_id,created_at DESC);
        CREATE TABLE IF NOT EXISTS state(key TEXT PRIMARY KEY,value INTEGER NOT NULL);
        INSERT OR IGNORE INTO state VALUES('sequence',0);
        INSERT OR IGNORE INTO state VALUES('post_sequence',0);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,json TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS discovery_mentions(key TEXT PRIMARY KEY,post_id TEXT NOT NULL REFERENCES posts(id),source TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS post_keys(key TEXT PRIMARY KEY,post_id TEXT NOT NULL REFERENCES posts(id));
        ")?;
        let has_types: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('posts') WHERE name='types')",
            [],
            |r| r.get(0),
        )?;
        if !has_types {
            db.execute_batch("ALTER TABLE posts ADD COLUMN types TEXT NOT NULL DEFAULT ''; ")?;
        }
        let has_discovery_type: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('posts') WHERE name='discovery_type')",
            [],
            |row| row.get(0),
        )?;
        if !has_discovery_type {
            db.execute_batch("ALTER TABLE posts ADD COLUMN discovery_type TEXT;")?;
        }
        // Classification can expand without changing post JSON or the schema.
        // Rebuild the feed and discovery filter caches together, keeping
        // user_version compatible so an updater rollback can still read history.
        let types_version: Option<i64> = db
            .query_row(
                "SELECT value FROM state WHERE key='resource_types_version'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if !has_types
            || !has_discovery_type
            || version < 4
            || types_version.unwrap_or_default() < RESOURCE_TYPES_VERSION
        {
            let tx = db.transaction()?;
            let rows: Vec<(String, String)> = tx
                .prepare("SELECT id,json FROM posts")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            let mut changed = 0;
            for (id, json) in rows {
                let p: Post = serde_json::from_str(&json)?;
                changed += tx.execute(
                    "UPDATE posts SET types=?1,discovery_type=?2 WHERE id=?3 AND (types!=?1 OR discovery_type IS NOT ?2)",
                    params![Self::types(&p), Self::discovery_type(&p), id],
                )?;
            }
            tx.execute("INSERT INTO state VALUES('resource_types_version',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [RESOURCE_TYPES_VERSION])?;
            if changed > 0 {
                Self::bump(&tx)?;
            }
            tx.commit()?;
        }
        db.pragma_update(None, "user_version", 4)?;
        desktop::prepare_changes(&db)?;
        // A previous broker may have stopped without a disconnect event.
        let mut s = Self { db };
        for mut session in s.sessions()? {
            if session.online {
                session.online = false;
                s.save_session(&session)?;
            }
        }
        Ok(s)
    }
    pub(crate) fn reader(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        Ok(Self { db })
    }

    pub fn sequence(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("SELECT value FROM state WHERE key='sequence'", [], |r| {
                r.get(0)
            })?)
    }
    pub fn touch(&self) -> Result<()> {
        Self::bump(&self.db)
    }
    pub(crate) fn bump(db: &Connection) -> Result<()> {
        db.execute("UPDATE state SET value=value+1 WHERE key='sequence'", [])?;
        Ok(())
    }
    fn bump_posts(db: &Connection) -> Result<()> {
        db.execute(
            "UPDATE state SET value=value+1 WHERE key='post_sequence'",
            [],
        )?;
        Ok(())
    }
    pub fn sessions(&self) -> Result<Vec<Session>> {
        // Backfill legacy sessions from durable publications without inventing
        // an activity time for sessions first discovered during this startup.
        let mut stmt = self.db.prepare(
            "SELECT sessions.json, (SELECT MAX(posts.created_at) FROM posts
             WHERE posts.session_id=sessions.id) FROM sessions ORDER BY sessions.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
        })?;
        rows.map(|r| {
            let (json, published) = r?;
            let mut session: Session = serde_json::from_str(&json)?;
            session.last_activity_at = session.last_activity_at.max(published);
            session.has_posts = published.is_some();
            Ok(session)
        })
        .collect()
    }
    pub fn save_session(&mut self, s: &Session) -> Result<()> {
        let tx = self.db.transaction()?;
        if Self::write_session(&tx, s)? {
            Self::bump(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
    fn write_session(db: &Connection, s: &Session) -> Result<bool> {
        let mut s = s.clone();
        s.has_posts = false;
        let json = serde_json::to_string(&s)?;
        Ok(db.execute(
            "INSERT INTO sessions VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET json=excluded.json WHERE sessions.json != excluded.json",
            params![s.id, json],
        )? != 0)
    }
    fn bind(&mut self, mut c: Context, explicit: Option<&str>) -> Result<Session> {
        let sessions = self.sessions()?;
        if let Some(id) = explicit {
            return sessions
                .into_iter()
                .find(|s| s.id == id)
                .ok_or_else(|| anyhow::anyhow!("Unknown session ID; call feedr.sessions first"));
        }
        if c.cwd.is_empty() {
            c.cwd = std::env::current_dir()?.to_string_lossy().into_owned();
        }
        if c.is_local() {
            c.herdr_socket = c.herdr_socket.map(|socket| {
                canonical_socket(Path::new(&socket))
                    .to_string_lossy()
                    .into_owned()
            });
        }
        let terminal_id = if let (Some(socket), Some(pane)) = (&c.herdr_socket, &c.pane_id) {
            let previous = sessions
                .into_iter()
                .filter(|s| {
                    s.context.host == c.host
                        && s.context.pane_id.as_ref() == Some(pane)
                        && s.context.herdr_socket.as_ref().is_some_and(|old| {
                            old == socket
                                || (c.is_local()
                                    && canonical_socket(Path::new(old)) == Path::new(socket))
                        })
                        && c.native_session_id.as_ref().is_none_or(|id| {
                            s.context
                                .native_session_id
                                .as_ref()
                                .is_none_or(|old| old == id)
                        })
                })
                .max_by_key(|s| {
                    (
                        c.native_session_id.is_some()
                            && s.context.native_session_id == c.native_session_id,
                        s.online,
                        agent_key(&s.context.agent) == agent_key(&c.agent),
                        s.last_activity_at,
                    )
                });
            if let Some(mut s) = previous {
                if s.context.native_session_id.is_none() && c.native_session_id.is_some() {
                    s.context.native_session_id = c.native_session_id;
                    if s.context.agent == "Shell" || s.context.agent == "Agent" {
                        s.context.agent = c.agent;
                    }
                    self.save_session(&s)?;
                }
                return Ok(s);
            }
            format!("provisional:{pane}")
        } else {
            let agent = agent_key(&c.agent);
            let previous = sessions
                .into_iter()
                .filter(|s| {
                    s.terminal_id.starts_with("manual:")
                        && s.context.host == c.host
                        && s.context.herdr_socket == c.herdr_socket
                        && s.context.pane_id == c.pane_id
                        && agent_key(&s.context.agent) == agent
                        && match &c.native_session_id {
                            Some(native) => s.context.native_session_id.as_ref() == Some(native),
                            None => {
                                s.context.native_session_id.is_none()
                                    && s.context.label == c.label
                                    && s.context.cwd == c.cwd
                            }
                        }
                })
                .max_by_key(|s| s.last_activity_at);
            if let Some(s) = previous {
                return Ok(s);
            }
            format!("manual:{}:{}:{}", c.host, agent, c.label)
        };
        let s = Session {
            id: if terminal_id.starts_with("provisional:") {
                crate::herdr::provisional_id(&c)
            } else {
                new_id()
            },
            context: c,
            status: "posted".into(),
            online: false,
            terminal_id,
            workspace_label: None,
            workspace_order: 0,
            pane_order: 0,
            state_change_seq: 0,
            display_name: None,
            display_agent: None,
            last_activity_at: None,
            has_posts: false,
        };
        self.save_session(&s)?;
        Ok(s)
    }
    pub fn post(&mut self, input: PostInput) -> Result<Post> {
        match self.prepare_post(input)? {
            Publication::Existing(post) => Ok(*post),
            Publication::Pending(post) => {
                let (post, idem) = post.resolve()?;
                self.commit_post(post, idem).map(|(post, _)| post)
            }
        }
    }

    pub(crate) fn prepare_post(&mut self, mut input: PostInput) -> Result<Publication> {
        validate_post(
            &input.title,
            &input.body,
            input.resources.len(),
            &input.readiness,
        )?;
        if let Some(k) = &input.idempotency_key {
            ensure!(!k.is_empty() && k.len() <= 512, "Invalid idempotency key");
        }
        let supplied = input.context.take().unwrap_or_default();
        let session = self.bind(supplied.clone(), input.session_id.as_deref())?;
        let idem = input
            .idempotency_key
            .take()
            .map(|k| format!("{}:{k}", session.id));
        if let Some(previous) = self.idempotent_post(idem.as_deref())? {
            return Ok(Publication::Existing(Box::new(previous)));
        }
        // Resolve relative paths from the publisher's captured directory.
        let mut context = session.context;
        if !supplied.cwd.is_empty() {
            context.cwd = supplied.cwd;
        }
        Ok(Publication::Pending(Box::new(PendingPost {
            session_id: session.id,
            context,
            input,
            idem,
        })))
    }

    fn idempotent_post(&self, key: Option<&str>) -> Result<Option<Post>> {
        let Some(key) = key else { return Ok(None) };
        let old: Option<String> = self.db.query_row(
            "SELECT json FROM posts WHERE idem=?1 OR id IN (SELECT post_id FROM post_keys WHERE key=?1) LIMIT 1",
            [key], |row| row.get(0),
        ).optional()?;
        old.map(|json| serde_json::from_str(&json).map_err(Into::into))
            .transpose()
    }

    pub(crate) fn commit_post(
        &mut self,
        mut p: Post,
        idem: Option<String>,
    ) -> Result<(Post, bool)> {
        // Another identical request may have committed while the paths were
        // resolved outside the writer lock.
        if let Some(previous) = self.idempotent_post(idem.as_deref())? {
            return Ok((previous, false));
        }
        let published_at = now();
        p.created_at = published_at;
        p.updated_at = published_at;
        if let Some(old) = self
            .discovered_session_posts(&p.session_id)?
            .into_iter()
            .find(|old| {
                old.discovery.is_some()
                    && old.context.host == p.context.host
                    && old.resources.len() == p.resources.len()
                    && old
                        .resources
                        .iter()
                        .zip(&p.resources)
                        .all(|(a, b)| a.target == b.target && a.kind == b.kind)
            })
        {
            p.id = old.id;
            p.created_at = old.created_at;
            p.pinned = old.pinned;
            p.revision = old.revision + 1;
            p.discovery = old.discovery.map(|mut origin| {
                origin.accepted = true;
                origin
            });
        }
        let tx = self.db.transaction()?;
        Self::write_post(&tx, &p, idem.as_deref())?;
        Self::write_activity(&tx, &p.session_id, p.updated_at)?;
        if let Some(key) = &idem {
            tx.execute(
                "INSERT OR IGNORE INTO post_keys VALUES(?1,?2)",
                params![key, p.id],
            )?;
        }
        Self::bump(&tx)?;
        tx.commit()?;
        Ok((p, true))
    }
    pub(crate) fn write_post(db: &Connection, p: &Post, idem: Option<&str>) -> Result<()> {
        let searchable = format!(
            "{} {} {}",
            p.title,
            p.clipboard.as_deref().unwrap_or(&p.body),
            p.resources
                .iter()
                .map(|r| r.target.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        )
        .to_lowercase();
        db.execute("INSERT INTO posts(id,session_id,title,searchable,json,created_at,pinned,archived,unread,idem,types,discovery_type) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) ON CONFLICT(id) DO UPDATE SET title=excluded.title,searchable=excluded.searchable,json=excluded.json,pinned=excluded.pinned,archived=excluded.archived,unread=excluded.unread,types=excluded.types,discovery_type=excluded.discovery_type",params![p.id,p.session_id,p.title,searchable,serde_json::to_string(p)?,p.created_at,p.pinned,p.archived,!p.read,idem,Self::types(p),Self::discovery_type(p)])?;
        Self::bump_posts(db)
    }
    pub(crate) fn is_shared(&self, query: &SharedResourceQuery) -> Result<bool> {
        let context = &query.context;
        let socket = context.herdr_socket.as_deref().map(|socket| {
            canonical_socket(Path::new(socket))
                .to_string_lossy()
                .into_owned()
        });
        let mut sessions = self
            .db
            .prepare("SELECT json FROM sessions WHERE json_extract(json,'$.context.host')=?1")?;
        let mut rows = sessions.query([&context.host])?;
        let mut shared = self.db.prepare(
            "SELECT EXISTS(SELECT 1 FROM posts
            WHERE session_id=?1 AND archived=0 AND json_extract(json,'$.discovery') IS NULL
            AND (?3 IS NULL OR json_extract(json,'$.updated_at') >= ?3 - 1000)
            AND EXISTS (SELECT 1 FROM json_each(posts.json,'$.resources')
                WHERE json_extract(value,'$.target')=?2))",
        )?;
        while let Some(row) = rows.next()? {
            let session: Session = serde_json::from_str(&row.get::<_, String>(0)?)?;
            let producer = &session.context;
            let matches = if let (Some(socket), Some(pane)) = (&socket, &context.pane_id) {
                producer.pane_id.as_ref() == Some(pane)
                    && producer.herdr_socket.as_ref().is_some_and(|path| {
                        path == socket || canonical_socket(Path::new(path)) == Path::new(socket)
                    })
                    && context.native_session_id.as_ref().is_none_or(|id| {
                        producer
                            .native_session_id
                            .as_ref()
                            .is_none_or(|native| native == id)
                    })
            } else if let Some(native) = &context.native_session_id {
                producer.native_session_id.as_ref() == Some(native)
                    && agent_key(&producer.agent) == agent_key(&context.agent)
            } else {
                agent_key(&producer.agent) == agent_key(&context.agent)
            };
            if matches
                && shared.query_row(
                    params![session.id, query.target, query.modified_at],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn get(&self, id: &str) -> Result<Post> {
        let json: String = self
            .db
            .query_row("SELECT json FROM posts WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("Post not found"))?;
        Ok(serde_json::from_str(&json)?)
    }
    pub fn update(&mut self, u: UpdateInput) -> Result<Post> {
        self.update_scoped(u, false)
    }
    pub(crate) fn update_scoped(&mut self, u: UpdateInput, agent_only: bool) -> Result<Post> {
        let publication =
            u.title.is_some() || u.body.is_some() || u.resources.is_some() || u.readiness.is_some();
        let mut p = self.get(&u.id)?;
        ensure!(!agent_only || p.clipboard.is_none(), "Post not found");
        ensure!(
            p.clipboard.is_none() || !publication,
            "Clipboard text cannot be edited"
        );
        ensure!(
            p.revision == u.expected_revision,
            "Revision conflict: current revision is {}",
            p.revision
        );
        if let Some(t) = u.title {
            p.title = t.trim().into();
        }
        if let Some(b) = u.body {
            p.body = b;
        }
        if let Some(r) = u.resources {
            p.resources = r
                .into_iter()
                .map(|r| Resource::resolve(r, &p.context))
                .collect::<Result<_>>()?;
        }
        if let Some(r) = u.readiness {
            p.readiness = r;
        }
        if let Some(v) = u.pinned {
            p.pinned = v;
        }
        if let Some(v) = u.archived {
            p.archived = v;
        }
        if let Some(v) = u.read {
            p.read = v;
        }
        if p.clipboard.is_none() {
            validate_post(&p.title, &p.body, p.resources.len(), &p.readiness)?;
        }
        p.revision += 1;
        p.updated_at = now();
        let tx = self.db.transaction()?;
        Self::write_post(&tx, &p, None)?;
        if publication {
            Self::write_activity(&tx, &p.session_id, p.updated_at)?;
        }
        Self::bump(&tx)?;
        tx.commit()?;
        Ok(p)
    }
    pub(crate) fn write_activity(db: &Connection, id: &str, timestamp: i64) -> Result<()> {
        let json: String =
            db.query_row("SELECT json FROM sessions WHERE id=?1", [id], |r| r.get(0))?;
        let mut session: Session = serde_json::from_str(&json)?;
        session.last_activity_at = session.last_activity_at.max(Some(timestamp));
        db.execute(
            "UPDATE sessions SET json=?1 WHERE id=?2",
            params![serde_json::to_string(&session)?, id],
        )?;
        Ok(())
    }
    fn types(p: &Post) -> String {
        if p.clipboard.is_some() {
            return format!("|{CLIPBOARD_TYPE}|");
        }
        format!(
            "|{}|",
            p.resources
                .iter()
                .map(Resource::file_type)
                .collect::<Vec<_>>()
                .join("|")
        )
    }
    fn discovery_type(post: &Post) -> Option<&'static str> {
        if post.pinned || post.discovery.as_ref().is_none_or(|origin| origin.accepted) {
            return None;
        }
        post.resources
            .first()
            .map(|resource| crate::discovery::FileType::of(resource).key())
    }
    pub fn snapshot(&self, q: &FeedQuery) -> Result<Snapshot> {
        self.snapshot_scoped(q, false)
    }
    pub(crate) fn snapshot_scoped(&self, q: &FeedQuery, agent_only: bool) -> Result<Snapshot> {
        let limit = q.page_limit();
        let discovery = self.discovery_config()?;
        let allowed = discovery.type_filter();
        let selected_types: Vec<_> = q.selected_types().collect();
        let types = if selected_types.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&selected_types)?)
        };
        let filter = "archived=?1 AND (?2 IS NULL OR session_id=?2) AND (?3=0 OR pinned=1) AND instr(searchable,?4)>0 AND (?5 IS NULL OR EXISTS (SELECT 1 FROM json_each(?5) AS wanted WHERE instr(posts.types,'|'||wanted.value||'|')>0)) AND (?1=1 OR discovery_type IS NULL OR instr(?6,'|'||discovery_type||'|')>0) AND (?7=0 OR types!='|Clipboard|')";
        let search = q.search.to_lowercase();
        let (mut total, mut unread): (usize, usize) = if q.available_only {
            (0, 0)
        } else {
            self.db.query_row(
                &format!("SELECT count(*),coalesce(sum(unread),0) FROM posts WHERE {filter}"),
                params![
                    q.archived,
                    q.session_id,
                    q.pinned_only,
                    search,
                    types,
                    allowed,
                    agent_only,
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        };
        let mut stmt = self.db.prepare(&format!(
            "SELECT json FROM posts WHERE {filter} ORDER BY created_at DESC,id DESC LIMIT ?8"
        ))?;
        let rows = stmt.query_map(
            params![
                q.archived,
                q.session_id,
                q.pinned_only,
                search,
                types,
                allowed,
                agent_only,
                if q.available_only {
                    -1_i64
                } else {
                    limit as i64
                }
            ],
            |r| r.get::<_, String>(0),
        )?;
        let mut posts = Vec::new();
        let mut bytes = 0;
        let mut availability = HashMap::new();
        for row in rows {
            let json = row?;
            let mut post: Post = serde_json::from_str(&json)?;
            if q.available_only && post.clipboard.is_none() {
                let context = &post.context;
                post.resources.retain(|resource| {
                    *availability
                        .entry((context.host.clone(), resource.target.clone()))
                        .or_insert_with(|| {
                            if resource.kind == ResourceKind::Url {
                                return true;
                            }
                            if !context.is_local() || !Path::new(&resource.target).is_absolute() {
                                return false;
                            }
                            std::fs::metadata(&resource.target)
                                .is_ok_and(|metadata| metadata.is_file() || metadata.is_dir())
                        })
                });
                if post.resources.is_empty()
                    || !post.resources.iter().any(|r| q.matches_type(r.file_type()))
                {
                    continue;
                }
            }
            if q.available_only {
                total += 1;
                unread += usize::from(!post.read);
            }
            // Inspect every matching post for accurate counts, while bounding
            // the returned page and preserving the complete durable post JSON.
            if posts.len() >= limit {
                continue;
            }
            if bytes + json.len() > 32 * 1024 * 1024 {
                if q.available_only { continue } else { break }
            }
            bytes += json.len();
            posts.push(post);
        }
        Ok(Snapshot {
            posts,
            total,
            unread,
            ..self.snapshot_metadata(discovery)?
        })
    }

    pub(crate) fn snapshot_metadata(
        &self,
        discovery: crate::discovery::Config,
    ) -> Result<Snapshot> {
        Ok(Snapshot {
            sequence: self.sequence()?,
            sessions: self.sessions()?,
            retention: self.retention()?,
            clipboard_sync: self.clipboard_sync()?,
            discovery,
            ..Snapshot::default()
        })
    }
    pub fn reconcile(&mut self, socket: &str, incoming: Vec<Session>) -> Result<()> {
        let mut existing: HashMap<_, _> = self
            .sessions()?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        let tx = self.db.transaction()?;
        let mut changed = false;
        for s in &incoming {
            existing.remove(&s.id);
            changed |= Self::write_session(&tx, s)?;
        }
        for (_, mut s) in existing {
            if s.online
                && s.context.is_local()
                && s.context.herdr_socket.as_deref().is_some_and(|old| {
                    old == socket || canonical_socket(Path::new(old)) == Path::new(socket)
                })
            {
                s.online = false;
                changed |= Self::write_session(&tx, &s)?;
            }
        }
        if changed {
            Self::bump(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
}
