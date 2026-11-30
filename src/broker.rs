use crate::{
    herdr,
    model::*,
    store::{Publication, Store, desktop},
};
use anyhow::{Context as _, Result, bail, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_MESSAGE: u64 = 1_048_576;

pub(crate) fn connect_local(path: &Path, timeout: Duration) -> std::io::Result<UnixStream> {
    use socket2::{Domain, SockAddr, Socket, Type};

    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.connect_timeout(&SockAddr::unix(path)?, timeout)?;
    Ok(socket.into())
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
    pub socket: PathBuf,
}
impl Paths {
    pub fn new(root: Option<PathBuf>) -> Result<Self> {
        let root = root.unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("feedr")
        });
        let root = if root.is_absolute() {
            root
        } else {
            std::env::current_dir()?.join(root)
        };
        let socket = root.join("feedr.sock");
        ensure!(
            socket.as_os_str().len() < 100,
            "Data directory path is too long for a Unix socket; use --data-dir with a shorter path"
        );
        Ok(Self { root, socket })
    }
    pub fn prepare(&self) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
}

pub(crate) struct State {
    pub(crate) store: Store,
}

#[derive(Default)]
pub(crate) struct LiveStatus {
    pub(crate) connections: HashMap<String, ConnectionStatus>,
    pub(crate) herdr_focus: Option<herdr::Focus>,
    pub(crate) discovery_error: Option<String>,
}

pub(crate) struct SharedState {
    pub(crate) writer: Mutex<State>,
    pub(crate) changed: Condvar,
    pub(crate) updates: tokio::sync::watch::Sender<Cursor>,
    pub(crate) live: RwLock<LiveStatus>,
    pub(crate) desktop: Mutex<desktop::Cache>,
    pub(crate) herdr_refresh: herdr::RefreshQueue,
}
pub(crate) type Shared = Arc<SharedState>;

impl SharedState {
    pub(crate) fn new(store: Store) -> Result<Shared> {
        let sequence = store.sequence()?;
        Ok(Arc::new(Self {
            writer: Mutex::new(State { store }),
            changed: Condvar::new(),
            updates: tokio::sync::watch::Sender::new(Cursor {
                sequence,
                desktop_generation: 0,
            }),
            live: RwLock::default(),
            desktop: Mutex::default(),
            herdr_refresh: herdr::RefreshQueue::default(),
        }))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub sequence: i64,
    #[serde(default)]
    pub desktop_generation: u64,
}

pub(crate) fn publish(shared: &Shared, state: &State) {
    if let Ok(sequence) = state.store.sequence()
        && shared.updates.send_if_modified(|current| {
            let changed = sequence > current.sequence;
            current.sequence = current.sequence.max(sequence);
            changed
        })
    {
        shared.changed.notify_all();
    }
}

pub(crate) fn publish_generation(shared: &Shared, generation: u64) {
    if shared.updates.send_if_modified(|current| {
        let changed = generation > current.desktop_generation;
        current.desktop_generation = current.desktop_generation.max(generation);
        changed
    }) {
        shared.changed.notify_all();
    }
}

mod protocol;
mod transport;
pub(crate) use protocol::{Call, Get, Mention, Scoped};
use protocol::{Reply, Request};

static BROKER_LOG: OnceLock<Mutex<PathBuf>> = OnceLock::new();
static BROKER_START: OnceLock<Instant> = OnceLock::new();
const LOG_LIMIT: u64 = 5 * 1024 * 1024;

fn rotate_log(path: &Path, incoming: usize) -> std::io::Result<()> {
    if fs::metadata(path).is_ok_and(|info| info.len() + incoming as u64 > LOG_LIMIT) {
        fs::rename(path, path.with_extension("log.1"))?;
    }
    Ok(())
}

pub(crate) fn log(message: std::fmt::Arguments<'_>) {
    let line = format!("{message}\n");
    let result = (|| -> Option<()> {
        let path = BROKER_LOG.get()?.lock().ok()?;
        rotate_log(&path, line.len()).ok()?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&*path)
            .ok()?
            .write_all(line.as_bytes())
            .ok()
    })();
    if result.is_none() {
        eprint!("{line}");
    }
}

pub fn bounded_line(reader: impl Read) -> Result<String> {
    bounded_line_limit(reader, MAX_MESSAGE)
}
fn bounded_line_limit(reader: impl Read, limit: u64) -> Result<String> {
    let mut line = String::new();
    let mut reader = BufReader::new(reader.take(limit + 1));
    reader.read_line(&mut line)?;
    ensure!(
        line.len() as u64 <= limit,
        "Protocol message exceeds size limit"
    );
    if !line.ends_with('\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Incomplete protocol message",
        )
        .into());
    }
    Ok(line)
}

pub fn serve(paths: Paths) -> Result<()> {
    paths.prepare()?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths.root.join("broker.lock"))?;
    lock.try_lock_exclusive()
        .context("Feedr broker is already running")?;
    BROKER_LOG.get_or_init(|| Mutex::new(paths.root.join("broker.log")));
    BROKER_START.get_or_init(Instant::now);
    if paths.socket.exists() {
        fs::remove_file(&paths.socket)?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let standard_listener = std::os::unix::net::UnixListener::bind(&paths.socket)?;
    standard_listener.set_nonblocking(true)?;
    fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
    let path = paths.root.join("feedr.sqlite3");
    let mut store = Store::open(&path)?;
    store.prune_expired(now())?;
    let state = SharedState::new(store)?;
    let stopping = Arc::new(AtomicBool::new(false));
    let workers = [
        herdr::start(state.clone(), paths.root.clone(), stopping.clone()),
        crate::discovery::start(state.clone(), stopping.clone()),
        desktop::start(state.clone(), path, stopping.clone()),
        schedule_retention(state.clone(), stopping.clone()),
    ];
    crate::telemetry::start(&paths.root, false);
    log(format_args!(
        "Feedr broker listening on {}",
        paths.socket.display()
    ));
    let socket = paths.socket.clone();
    let result = runtime.block_on(transport::listen(standard_listener, state.clone(), paths));
    stopping.store(true, Ordering::Release);
    for worker in &workers {
        worker.thread().unpark();
    }
    state.changed.notify_all();
    let deadline = Instant::now() + Duration::from_secs(2);
    while workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    for worker in workers.into_iter().filter(thread::JoinHandle::is_finished) {
        let _ = worker.join();
    }
    runtime.shutdown_timeout(Duration::from_secs(2));
    crate::telemetry::persist();
    let _ = fs::remove_file(socket);
    result
}
fn handle(mut stream: UnixStream, call: Call, shared: &Shared, paths: &Paths) -> Result<bool> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(Duration::from_secs(8)))?;
    let shutdown = matches!(call, Call::Shutdown);
    let result = dispatch(call, shared, paths);
    write_reply(&mut stream, result)?;
    Ok(shutdown)
}

fn dispatch(call: Call, shared: &Shared, paths: &Paths) -> Result<Value> {
    let read_store = || Store::reader(&paths.root.join("feedr.sqlite3"));
    match call {
        Call::Shutdown => Ok(json!({"stopping":true})),
        Call::DesktopSnapshot(query) => Ok(serde_json::to_value(desktop_snapshot(
            shared, paths, query,
        )?)?),
        Call::ClipboardIngest(copy) => Ok(json!(ingest_clipboard(shared, paths, copy)?)),
        Call::Shared(query) => Ok(json!(read_store()?.is_shared(&query)?)),
        Call::Get(Scoped {
            input,
            include_clipboard,
        }) => {
            let post = read_store()?.get(&input.id)?;
            ensure!(
                include_clipboard || post.clipboard.is_none(),
                "Post not found"
            );
            Ok(serde_json::to_value(post)?)
        }
        Call::Sessions => Ok(serde_json::to_value(read_store()?.sessions()?)?),
        Call::Post(input) => Ok(serde_json::to_value(post(shared, *input)?)?),
        Call::Snapshot(Scoped {
            input,
            include_clipboard,
        }) => {
            let reader = read_store()?;
            reader.db.execute_batch("BEGIN")?;
            let mut snapshot = reader.snapshot_scoped(&input, !include_clipboard)?;
            reader.db.execute_batch("COMMIT")?;
            session_status(shared, &mut snapshot)?;
            Ok(serde_json::to_value(snapshot)?)
        }
        Call::Wait(_) | Call::Subscribe => bail!("Streaming call must be handled by the transport"),
        call => dispatch_writer(call, shared),
    }
}

fn post(shared: &Shared, mut input: PostInput) -> Result<Post> {
    let lock = || {
        shared
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("Broker state lock failed"))
    };
    let socket = input
        .context
        .as_mut()
        .filter(|context| context.is_local())
        .and_then(|context| {
            let canonical = canonical_socket(Path::new(context.herdr_socket.as_deref()?));
            context.herdr_socket = Some(canonical.to_string_lossy().into_owned());
            (input.session_id.is_none() && context.pane_id.is_some() && canonical.is_absolute())
                .then_some(canonical)
        });
    let pending = {
        if let Some(socket) = socket {
            shared.herdr_refresh.request(socket, None);
        }
        let mut state = lock()?;
        let publication = state.store.prepare_post(input);
        publish(shared, &state);
        match publication? {
            Publication::Existing(post) => return Ok(*post),
            Publication::Pending(post) => post,
        }
    };
    let (post, idem) = pending.resolve()?;
    let mut state = lock()?;
    let (post, created) = state.store.commit_post(post, idem)?;
    publish(shared, &state);
    drop(state);
    if created {
        crate::telemetry::record_post(&post);
    }
    Ok(post)
}

fn dispatch_writer(call: Call, shared: &Shared) -> Result<Value> {
    let mut state = shared
        .writer
        .lock()
        .map_err(|_| anyhow::anyhow!("Broker state lock failed"))?;
    let result = match call {
        Call::DiscoveryConfig => serde_json::to_value(state.store.discovery_config()?)?,
        Call::ClipboardConfigure(setting) => {
            state.store.set_clipboard_sync(setting)?;
            json!(setting)
        }
        Call::Retention(policy) => {
            let deleted = state.store.set_retention(policy, now())?;
            json!({"retention":policy,"deleted":deleted})
        }
        Call::DiscoveryConfigure(config) => {
            state.store.set_discovery_config(&config)?;
            serde_json::to_value(config)?
        }
        Call::DiscoveryIngest(input) => serde_json::to_value(state.store.ingest(&input)?)?,
        Call::DiscoveryKeep(mention) => serde_json::to_value(
            state
                .store
                .keep_discovery(&mention.id, mention.expected_revision)?,
        )?,
        Call::Doctor => {
            let latest = desktop::change_sequence(&state.store.db)?;
            let desktop = shared
                .desktop
                .lock()
                .map_err(|_| anyhow::anyhow!("Desktop cache lock failed"))?;
            let index = desktop.index.as_ref().map(|index| index.sequence());
            let live = shared
                .live
                .read()
                .map_err(|_| anyhow::anyhow!("Herdr status lock failed"))?;
            json!({
                "pid":std::process::id(),
                "version":env!("CARGO_PKG_VERSION"),
                "uptime_seconds":BROKER_START.get().map(|at| at.elapsed().as_secs()),
                "desktop":{"generation":desktop.generation,"sequence":index,"committed_sequence":latest,"lag":index.map(|sequence| (latest - sequence).max(0))},
                "herdr":live.connections,
            })
        }
        Call::Ping => {
            json!({"version":env!("CARGO_PKG_VERSION"),"protocol":1,"sequence":state.store.sequence()?})
        }
        Call::Update(Scoped {
            input,
            include_clipboard,
        }) => serde_json::to_value(state.store.update_scoped(input, !include_clipboard)?)?,
        _ => bail!("Unsupported broker writer call"),
    };
    publish(shared, &state);
    Ok(result)
}

fn ingest_clipboard(shared: &Shared, paths: &Paths, mut copy: HerdrCopy) -> Result<bool> {
    let lock = || {
        shared
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("Broker state lock failed"))
    };
    if !lock()?.store.clipboard_sync()?.0 {
        return Ok(false);
    }
    ensure!(
        !copy.text.is_empty() && copy.text.len() <= CLIPBOARD_LIMIT,
        "Clipboard text must be nonempty and at most 64 KiB"
    );
    copy.socket = canonical_socket(&copy.socket);
    ensure!(
        herdr::discover(&paths.root).contains(&copy.socket) || herdr::is_socket(&copy.socket),
        "Herdr socket is not connected to Feedr"
    );
    herdr::refresh(shared, &copy.socket).context("Cannot identify the source Herdr pane")?;
    let mut state = lock()?;
    let posted = state.store.ingest_clipboard(copy)?;
    if posted {
        publish(shared, &state);
    }
    Ok(posted)
}

fn session_status(shared: &Shared, snapshot: &mut Snapshot) -> Result<()> {
    let live = shared
        .live
        .read()
        .map_err(|_| anyhow::anyhow!("Herdr status lock failed"))?;
    snapshot.connections = live.connections.values().cloned().collect();
    snapshot.connections.sort_by(|a, b| a.socket.cmp(&b.socket));
    snapshot.discovery_error = live.discovery_error.clone();
    snapshot.herdr_focused_session = live
        .herdr_focus
        .as_ref()
        .and_then(|focus| focus.session_id(&snapshot.sessions))
        .map(str::to_owned);
    Ok(())
}

fn desktop_snapshot(
    shared: &Shared,
    paths: &Paths,
    query: desktop::BatchQuery,
) -> Result<desktop::Batch> {
    ensure!(
        query.columns.len() <= desktop::MAX_COLUMNS,
        "Feed batch exceeds column limit"
    );
    let reader = Store::reader(&paths.root.join("feedr.sqlite3"))?;
    reader.db.execute_batch("BEGIN")?;
    let mut snapshot = reader.snapshot_metadata(reader.discovery_config()?)?;
    let sequence = desktop::change_sequence(&reader.db)?;
    reader.db.execute_batch("COMMIT")?;
    session_status(shared, &mut snapshot)?;
    let (index, generation) = {
        let mut desktop = shared
            .desktop
            .lock()
            .map_err(|_| anyhow::anyhow!("Desktop cache lock failed"))?;
        if query.filters.archived {
            desktop.archived_requested = Some(Instant::now());
        }
        (desktop.index.clone(), desktop.generation)
    };
    if query.columns.is_empty() {
        return Ok(desktop::Batch {
            snapshot,
            generation,
            pages: Vec::new(),
        });
    }
    if let Some(index) = index.as_ref().filter(|index| index.includes(sequence)) {
        return index.select(snapshot, generation, query);
    }
    let mut latest = desktop::Index::latest(index.as_deref(), reader)?;
    let (index, generation) = {
        let mut desktop = shared
            .desktop
            .lock()
            .map_err(|_| anyhow::anyhow!("Desktop cache lock failed"))?;
        if let Some(current) = desktop.index.as_ref()
            && current.sequence() < latest.sequence()
        {
            latest.preserve_checks(current);
        }
        if desktop
            .index
            .as_ref()
            .is_none_or(|current| current.sequence() < latest.sequence())
        {
            desktop.index = Some(Arc::new(latest));
            desktop.generation += 1;
            publish_generation(shared, desktop.generation);
        }
        (
            desktop.index.clone().context("Feed index unavailable")?,
            desktop.generation,
        )
    };
    index.select(snapshot, generation, query)
}

fn schedule_retention(shared: Shared, stopping: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !stopping.load(Ordering::Relaxed) {
            thread::park_timeout(Duration::from_secs(3600));
            if stopping.load(Ordering::Relaxed) {
                return;
            }
            let Ok(mut state) = shared.writer.lock() else {
                return;
            };
            match state.store.prune_expired(now()) {
                Ok(0) => (),
                Ok(_) => {
                    publish(&shared, &state);
                }
                Err(error) => log(format_args!("Feed retention: {error:#}")),
            }
        }
    })
}

impl<T> Reply<T> {
    fn from_result(result: Result<T>) -> Self {
        match result {
            Ok(result) => Self {
                version: 1,
                ok: true,
                result: Some(result),
                error: None,
            },
            Err(error) => Self {
                version: 1,
                ok: false,
                result: None,
                error: Some(format!("{error:#}")),
            },
        }
    }
}

impl<T: serde::de::DeserializeOwned> Reply<T> {
    fn into_result(self) -> Result<T> {
        ensure!(self.version == 1, "Incompatible broker protocol");
        if !self.ok {
            bail!(
                "{}",
                self.error.unwrap_or_else(|| "Broker request failed".into())
            );
        }
        match self.result {
            Some(result) => Ok(result),
            None => Ok(serde_json::from_value(Value::Null)?),
        }
    }
}

fn write_reply<T: Serialize>(stream: &mut UnixStream, result: Result<T>) -> Result<()> {
    let mut writer = BufWriter::with_capacity(64 * 1024, stream);
    serde_json::to_writer(&mut writer, &Reply::from_result(result))?;
    writer.write_all(b"\n")?;
    writer.flush().map_err(Into::into)
}

pub(crate) struct ChangeStream(BufReader<UnixStream>);

impl ChangeStream {
    pub(crate) fn next(&mut self) -> Result<Cursor> {
        let mut frame = String::new();
        Read::take(&mut self.0, 4097).read_line(&mut frame)?;
        ensure!(
            frame.len() <= 4096 && frame.ends_with('\n'),
            "Incomplete Feedr subscription message"
        );
        let reply: Reply<Cursor> = serde_json::from_str(&frame)?;
        reply.into_result()
    }
}

#[derive(Clone)]
pub struct Client {
    pub paths: Paths,
}

#[derive(Debug)]
struct ConnectFailure(PathBuf);

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Connect to Feedr at {}", self.0.display())
    }
}

fn write_request(stream: &mut UnixStream, method: &str, params: Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(&Request {
        version: 1,
        method: method.into(),
        params,
    })?;
    ensure!((bytes.len() as u64) < MAX_MESSAGE, "Request exceeds 1 MiB");
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    Ok(())
}

fn broker_version_warning(ping: &Value) -> Option<String> {
    let expected = env!("CARGO_PKG_VERSION");
    let current = ping["version"].as_str().unwrap_or("unknown");
    (current != expected)
        .then(|| format!("Feedr broker version {current} differs from client version {expected}"))
}

impl Client {
    pub fn new(paths: Paths) -> Self {
        Self { paths }
    }
    pub fn call<T: serde::de::DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        self.call_with_timeout(method, params, Duration::from_secs(8))
    }
    pub fn call_with_timeout<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<T> {
        let mut stream = connect_local(&self.paths.socket, timeout)
            .with_context(|| ConnectFailure(self.paths.socket.clone()))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout.min(Duration::from_secs(5))))?;
        write_request(&mut stream, method, params)?;
        let reply: Reply<T> = serde_json::from_str(&bounded_line_limit(stream, 64 * 1024 * 1024)?)?;
        reply.into_result()
    }

    pub(crate) fn subscribe_changes(&self) -> Result<ChangeStream> {
        let timeout = Duration::from_secs(4);
        let mut stream = connect_local(&self.paths.socket, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        write_request(&mut stream, "desktop.subscribe", json!({}))?;
        Ok(ChangeStream(BufReader::new(stream)))
    }

    pub(crate) fn rpc<T: serde::de::DeserializeOwned>(&self, call: Call) -> Result<T> {
        let wire = call.encode()?;
        self.call(&wire.method, wire.params)
    }

    pub(crate) fn retry_rpc(&self, call: Call) -> Result<Value> {
        let wire = call.encode()?;
        self.call_with_retry(&wire.method, wire.params)
    }

    fn call_with_retry(&self, method: &str, params: Value) -> Result<Value> {
        use std::io::ErrorKind::*;

        for attempt in 0..3 {
            match self.call(method, params.clone()) {
                Ok(value) => return Ok(value),
                Err(error) => {
                    let kind = error
                        .downcast_ref::<std::io::Error>()
                        .map(std::io::Error::kind);
                    let before_send = error.is::<ConnectFailure>();
                    let replayable = matches!(method, "snapshot" | "get" | "sessions")
                        || (method == "post" && params["idempotency_key"].is_string());
                    if attempt == 2
                        || !(before_send || replayable)
                        || !matches!(
                            kind,
                            Some(
                                NotFound
                                    | ConnectionRefused
                                    | ConnectionReset
                                    | ConnectionAborted
                                    | BrokenPipe
                                    | UnexpectedEof
                                    | TimedOut
                                    | WouldBlock
                            )
                        )
                    {
                        return Err(error);
                    }
                    if before_send && matches!(kind, Some(NotFound | ConnectionRefused)) {
                        self.ensure_running()?;
                    }
                    thread::sleep(Duration::from_millis(50 * (attempt + 1)));
                }
            }
        }
        unreachable!("The final broker attempt returns")
    }

    fn ping(&self) -> Result<()> {
        let ping: Value = self.call_with_timeout("ping", json!({}), Duration::from_millis(500))?;
        ensure!(ping["protocol"] == 1, "Incompatible broker protocol");
        if let Some(warning) = broker_version_warning(&ping) {
            // The installer owns restart and rollback. A compatible broker
            // can finish in-flight requests even when its version differs.
            eprintln!("{warning}");
        }
        Ok(())
    }

    pub fn ensure_running(&self) -> Result<()> {
        let _update_guard = installation_lock(&self.paths, false)?;
        if self.ping().is_ok() {
            return Ok(());
        }
        self.paths.prepare()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let broker_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.paths.root.join("broker.lock"))?;
        let mut child = None;
        while Instant::now() < deadline {
            if self.ping().is_ok() {
                return Ok(());
            }
            if let Some(process) = child.as_mut()
                && std::process::Child::try_wait(process)?.is_some()
            {
                child = None;
            }
            if child.is_none() && broker_lock.try_lock_exclusive().is_ok() {
                FileExt::unlock(&broker_lock)?;
                child = Some(self.spawn_service()?);
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!(
            "Broker did not start; inspect {} and {}",
            self.paths.root.join("broker.log").display(),
            self.paths.root.join("broker-startup.log").display()
        )
    }

    fn spawn_service(&self) -> Result<std::process::Child> {
        let startup_log = self.paths.root.join("broker-startup.log");
        rotate_log(&startup_log, 1)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(startup_log)?;
        Ok(Command::new(self.service_executable()?)
            .process_group(0)
            .arg("--data-dir")
            .arg(&self.paths.root)
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()?)
    }

    fn service_executable(&self) -> Result<PathBuf> {
        let preferred = fs::read(self.paths.root.join("updates/executable.json"))
            .ok()
            .filter(|bytes| bytes.len() < 64 * 1024)
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(record) = preferred
            && let (Some(path), Some(version)) =
                (record["path"].as_str(), record["version"].as_str())
            && let Ok(version) = semver::Version::parse(version)
            && version >= semver::Version::parse(env!("CARGO_PKG_VERSION"))?
            && Path::new(path).is_absolute()
            && Path::new(path).is_file()
        {
            return Ok(path.into());
        }
        Ok(std::env::current_exe()?)
    }
    pub fn post(&self, input: PostInput) -> Result<Post> {
        self.rpc(Call::Post(Box::new(input)))
    }

    pub fn get_post(&self, id: String) -> Result<Post> {
        self.rpc(Call::Get(Scoped {
            input: Get { id },
            include_clipboard: true,
        }))
    }

    pub fn sessions(&self) -> Result<Vec<Session>> {
        self.rpc(Call::Sessions)
    }

    pub fn snapshot(&self, q: &FeedQuery) -> Result<Snapshot> {
        self.rpc(Call::Snapshot(Scoped {
            input: q.clone(),
            include_clipboard: true,
        }))
    }
    pub fn update_post(&self, update: UpdateInput) -> Result<Post> {
        self.rpc(Call::Update(Scoped {
            input: update,
            include_clipboard: true,
        }))
    }
}

pub(crate) fn installation_lock(paths: &Paths, exclusive: bool) -> Result<fs::File> {
    paths.prepare()?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths.root.join("update.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let result = if exclusive {
            fs2::FileExt::try_lock_exclusive(&file)
        } else {
            fs2::FileExt::try_lock_shared(&file)
        };
        match result {
            Ok(()) => return Ok(file),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                ensure!(
                    Instant::now() < deadline,
                    "Feedr is installing an update; try again shortly"
                );
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

pub fn add_socket(paths: &Paths, socket: &Path) -> Result<()> {
    paths.prepare()?;
    ensure!(socket.is_absolute(), "Herdr socket path must be absolute");
    let file = paths.root.join("herdr-sockets.json");
    let mut sockets: Vec<String> = if file.exists() {
        serde_json::from_slice(&fs::read(&file)?)?
    } else {
        vec![]
    };
    let s = socket.to_string_lossy().into_owned();
    if !sockets.contains(&s) {
        sockets.push(s);
    }
    let tmp = file.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(&sockets)?)?;
    fs::rename(tmp, file)?;
    Ok(())
}

#[cfg(test)]
mod update_tests {
    use super::*;
    #[test]
    fn compatible_version_mismatches_are_detected_without_restarting() {
        assert!(broker_version_warning(&json!({"version":env!("CARGO_PKG_VERSION")})).is_none());
        let warning = broker_version_warning(&json!({"version":"0.0.1"})).unwrap();
        assert!(warning.contains("0.0.1"));
        assert!(warning.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn installation_excludes_service_startups_and_keeps_the_installed_executable_preferred() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(Some(root.path().into())).unwrap();
        let reader = installation_lock(&paths, false).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let other = paths.clone();
        let worker = thread::spawn(move || {
            let guard = installation_lock(&other, true).unwrap();
            tx.send(()).unwrap();
            drop(guard);
        });
        assert!(rx.recv_timeout(Duration::from_millis(80)).is_err());
        drop(reader);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        fs::create_dir(root.path().join("updates")).unwrap();
        let preferred = root.path().join("installed-feedr");
        fs::write(&preferred, b"executable fixture").unwrap();
        let config = root.path().join("updates/executable.json");
        fs::write(
            &config,
            json!({"path":preferred,"version":"999.0.0"}).to_string(),
        )
        .unwrap();
        let client = Client::new(paths);
        assert_eq!(client.service_executable().unwrap(), preferred);
        fs::write(
            &config,
            json!({"path":preferred,"version":"0.0.0"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            client.service_executable().unwrap(),
            std::env::current_exe().unwrap()
        );
    }
}
