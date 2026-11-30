use super::{
    reconcile::{Focus, FocusWatch, sessions_from_snapshot},
    transport::{EVENT_WAIT, SOCKET_TIMEOUT, Subscription, request},
};
use crate::{
    broker::{LiveStatus, Shared, State, publish},
    model::*,
};
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(2);
const EVENT_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const MIN_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(300);

fn set_focus(state: &State, live: &mut LiveStatus, focus: Option<Focus>) -> Result<()> {
    if live.herdr_focus != focus {
        state.store.touch()?;
        live.herdr_focus = focus;
    }
    Ok(())
}

pub(crate) fn is_socket(path: &Path) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|metadata| metadata.file_type().is_socket())
}

fn discover_sockets(root: &Path) -> (HashSet<PathBuf>, HashSet<PathBuf>) {
    let mut configured = Vec::new();
    let mut named = HashSet::new();
    if let Some(path) = std::env::var_os("HERDR_SOCKET_PATH") {
        configured.push(path.into());
    }
    if let Some(home) = dirs::home_dir() {
        let config = home.join(".config/herdr");
        configured.push(config.join("herdr.sock"));
        if let Ok(entries) = std::fs::read_dir(config.join("sessions")) {
            for entry in entries.flatten() {
                let socket = entry.path().join("herdr.sock");
                if is_socket(&socket) {
                    named.insert(canonical_socket(&socket));
                }
            }
        }
    }
    if let Ok(bytes) = std::fs::read(root.join("herdr-sockets.json"))
        && let Ok(config) = serde_json::from_slice::<Vec<PathBuf>>(&bytes)
    {
        configured.extend(config);
    }
    (
        configured
            .into_iter()
            .filter(|p| p.is_absolute())
            .map(|p| canonical_socket(&p))
            .collect(),
        named,
    )
}

pub fn discover(root: &Path) -> Vec<PathBuf> {
    let (configured, named) = discover_sockets(root);
    let mut sockets: Vec<_> = configured.union(&named).cloned().collect();
    sockets.sort();
    sockets
}

type RefreshResult = std::result::Result<(), String>;
type Waiters = Vec<mpsc::Sender<RefreshResult>>;

#[derive(Default)]
struct RefreshState {
    requests: HashMap<PathBuf, Waiters>,
    supervisor: Option<thread::Thread>,
    workers: HashMap<PathBuf, thread::Thread>,
}

#[derive(Clone, Default)]
pub(crate) struct RefreshQueue(Arc<Mutex<RefreshState>>);

impl RefreshQueue {
    pub(crate) fn request(&self, socket: PathBuf, reply: Option<mpsc::Sender<RefreshResult>>) {
        let (supervisor, worker) = {
            let Ok(mut state) = self.0.lock() else {
                return;
            };
            state
                .requests
                .entry(socket.clone())
                .or_default()
                .extend(reply);
            (
                state.supervisor.clone(),
                state.workers.get(&socket).cloned(),
            )
        };
        if let Some(worker) = worker {
            worker.unpark();
        }
        if let Some(supervisor) = supervisor {
            supervisor.unpark();
        }
    }

    fn register_supervisor(&self, thread: Option<thread::Thread>) {
        if let Ok(mut state) = self.0.lock() {
            state.supervisor = thread;
        }
    }

    fn register_worker(&self, socket: &Path, thread: Option<thread::Thread>) {
        if let Ok(mut state) = self.0.lock() {
            match thread {
                Some(thread) => {
                    state.workers.insert(socket.to_path_buf(), thread);
                }
                None => {
                    state.workers.remove(socket);
                }
            }
        }
    }

    fn pending(&self) -> Vec<PathBuf> {
        self.0
            .lock()
            .map(|state| state.requests.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn take(&self, socket: &Path, allow_background: bool) -> Option<Waiters> {
        let mut state = self.0.lock().ok()?;
        let has_waiter = state
            .requests
            .get(socket)
            .is_some_and(|waiters| !waiters.is_empty());
        if has_waiter || allow_background {
            state.requests.remove(socket)
        } else {
            None
        }
    }
}

struct Worker {
    stopping: Arc<AtomicBool>,
    handle: thread::JoinHandle<()>,
    absent_since: Option<Instant>,
}

pub(crate) fn start(
    shared: Shared,
    root: PathBuf,
    stopping: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let Ok(state) = shared.writer.lock() else {
            return;
        };
        let refresh = shared.herdr_refresh.clone();
        refresh.register_supervisor(Some(thread::current()));
        let previous = state.store.sessions().unwrap_or_default();
        drop(state);
        for socket in previous
            .into_iter()
            .filter(|session| session.context.is_local())
            .filter_map(|session| session.context.herdr_socket.map(PathBuf::from))
            .filter(|socket| is_socket(socket))
        {
            refresh.request(canonical_socket(&socket), None);
        }
        let mut workers = HashMap::<PathBuf, Worker>::new();
        let mut configured = HashSet::new();
        let mut named = HashSet::new();
        let mut next_discovery = Instant::now();
        while !stopping.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= next_discovery {
                (configured, named) = discover_sockets(&root);
                next_discovery = now + SNAPSHOT_INTERVAL;
            }
            workers.retain(|socket, worker| {
                if worker.handle.is_finished() {
                    retire(&shared, socket);
                    return false;
                }
                if configured.contains(socket) || is_socket(socket) {
                    worker.absent_since = None;
                } else if now.duration_since(*worker.absent_since.get_or_insert(now))
                    >= SOCKET_TIMEOUT
                {
                    worker.stopping.store(true, Ordering::Release);
                }
                true
            });
            for socket in configured
                .iter()
                .chain(&named)
                .cloned()
                .chain(refresh.pending())
            {
                workers.entry(socket.clone()).or_insert_with(|| {
                    let shared = shared.clone();
                    let stopping = Arc::new(AtomicBool::new(false));
                    let stop = stopping.clone();
                    Worker {
                        handle: thread::spawn(move || watch(&shared, &socket, &stop)),
                        stopping,
                        absent_since: None,
                    }
                });
            }
            thread::park_timeout(Duration::from_millis(100));
        }
        for worker in workers.values() {
            worker.stopping.store(true, Ordering::Release);
            worker.handle.thread().unpark();
        }
        for worker in workers.into_values() {
            let _ = worker.handle.join();
        }
        refresh.register_supervisor(None);
    })
}

fn retire(shared: &Shared, socket: &Path) {
    if let Ok(mut state) = shared.writer.lock()
        && let Ok(mut live) = shared.live.write()
    {
        let socket = socket.to_string_lossy();
        if live.connections.remove(socket.as_ref()).is_some() {
            let _ = state.store.reconcile(&socket, Vec::new());
            if live
                .herdr_focus
                .as_ref()
                .is_some_and(|focus| focus.socket == socket)
            {
                let _ = set_focus(&state, &mut live, None);
            }
            let _ = state.store.touch();
            publish(shared, &state);
        }
    }
}

fn status(
    state: &mut State,
    live: &mut LiveStatus,
    socket: &str,
    connected: bool,
    message: String,
) -> Result<()> {
    let had_record = live.connections.contains_key(socket);
    let record = live
        .connections
        .entry(socket.into())
        .or_insert_with(|| ConnectionStatus {
            socket: socket.into(),
            ..ConnectionStatus::default()
        });
    let was_connected = record.connected;
    let changed = !had_record || was_connected != connected || record.message != message;
    if connected {
        if !was_connected && record.last_sync_at.is_some() {
            record.reconnect_count += 1;
        }
        record.last_sync_at = Some(now());
    }
    record.connected = connected;
    record.message = message;
    if changed {
        state.store.touch()?;
    }
    if !connected && (was_connected || !had_record) {
        if live
            .herdr_focus
            .as_ref()
            .is_some_and(|f| f.socket == socket)
        {
            set_focus(state, live, None)?;
        }
        state.store.reconcile(socket, vec![])?;
    }
    Ok(())
}
pub(crate) fn refresh(shared: &Shared, socket: &Path) -> Result<()> {
    let socket = canonical_socket(socket);
    let (reply, receiver) = mpsc::channel();
    shared.herdr_refresh.request(socket, Some(reply));
    receiver
        .recv_timeout(SOCKET_TIMEOUT + Duration::from_secs(2))?
        .map_err(anyhow::Error::msg)
}

fn refresh_sessions(
    shared: &Shared,
    socket: &Path,
    focus_watch: &mut Option<FocusWatch>,
    events_ready: bool,
) -> Result<()> {
    let reply = request(socket, "session.snapshot")?;
    let snapshot = &reply["result"]["snapshot"];
    ensure!(
        snapshot["panes"].is_array(),
        "Herdr does not provide session.snapshot"
    );
    let key = socket.to_string_lossy().into_owned();
    let mut state = shared
        .writer
        .lock()
        .map_err(|_| anyhow::anyhow!("State lock failed"))?;
    let before = state.store.sequence()?;
    let mut live = shared
        .live
        .write()
        .map_err(|_| anyhow::anyhow!("Herdr status lock failed"))?;
    let sessions = sessions_from_snapshot(&key, snapshot, &state.store.sessions()?);
    if let Some(focus) = FocusWatch::observe(
        focus_watch,
        &key,
        snapshot,
        &sessions,
        events_ready,
        live.herdr_focus.as_ref(),
    ) {
        set_focus(&state, &mut live, focus)?;
    }
    state.store.reconcile(&key, sessions)?;
    status(
        &mut state,
        &mut live,
        &key,
        true,
        format!(
            "herdr {} · protocol {}",
            snapshot["version"].as_str().unwrap_or("unknown"),
            snapshot["protocol"]
        ),
    )?;
    if state.store.sequence()? != before {
        publish(shared, &state);
    }
    Ok(())
}
fn disconnected(error: &anyhow::Error, failures: u8) -> bool {
    failures >= 3
        || error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                )
            })
        })
}

fn event_status(shared: &Shared, socket: &str, active: bool, last_event: Option<i64>) {
    if let Ok(live) = shared.live.read() {
        let Some(record) = live.connections.get(socket) else {
            return;
        };
        if record.subscription_active == active
            && last_event.is_none_or(|at| record.last_event_at.is_some_and(|old| old >= at))
        {
            return;
        }
    }
    if let Ok(state) = shared.writer.lock()
        && let Ok(mut live) = shared.live.write()
        && let Some(record) = live.connections.get_mut(socket)
    {
        let changed = record.subscription_active != active;
        record.subscription_active = active;
        record.last_event_at = record.last_event_at.max(last_event);
        if changed && state.store.touch().is_ok() {
            publish(shared, &state);
        }
    }
}

struct WorkerRegistration {
    queue: RefreshQueue,
    socket: PathBuf,
}

impl Drop for WorkerRegistration {
    fn drop(&mut self) {
        self.queue.register_worker(&self.socket, None);
    }
}

pub(crate) fn watch(shared: &Shared, socket: &Path, stopping: &AtomicBool) {
    let socket = canonical_socket(socket);
    let socket = socket.as_path();
    let key = socket.to_string_lossy();
    let refresh = shared.herdr_refresh.clone();
    refresh.register_worker(socket, Some(thread::current()));
    let _registration = WorkerRegistration {
        queue: refresh.clone(),
        socket: socket.to_path_buf(),
    };
    let mut focus_watch = None;
    let mut subscription = None;
    let mut legacy_events = false;
    let mut retry_events_at = Instant::now();
    let mut next_snapshot = Instant::now();
    let mut last_snapshot = next_snapshot;
    let mut failures = 0_u8;
    while !stopping.load(Ordering::Acquire) {
        if subscription.is_none() && Instant::now() >= retry_events_at {
            subscription = Subscription::open(socket, legacy_events).ok();
            retry_events_at = Instant::now() + EVENT_RETRY_INTERVAL;
        }
        let waiters = refresh.take(socket, last_snapshot.elapsed() >= MIN_SNAPSHOT_INTERVAL);
        if waiters.is_some() || Instant::now() >= next_snapshot {
            let events_ready = subscription.as_ref().is_some_and(|s| s.acknowledged);
            let result = refresh_sessions(shared, socket, &mut focus_watch, events_ready);
            match &result {
                Ok(()) => failures = 0,
                Err(error) => {
                    failures = failures.saturating_add(1);
                    if failures == 1 {
                        crate::broker::log(format_args!(
                            "herdr snapshot socket={key:?} error={error:#}"
                        ));
                    }
                    if disconnected(error, failures) {
                        let message = format!("{error:#}");
                        let needs_update = shared.live.read().ok().is_none_or(|live| {
                            live.connections
                                .get(key.as_ref())
                                .is_none_or(|c| c.connected || c.message != message)
                        });
                        if needs_update
                            && let Ok(mut state) = shared.writer.lock()
                            && let Ok(mut live) = shared.live.write()
                        {
                            let before = state.store.sequence().ok();
                            let _ = status(&mut state, &mut live, &key, false, message);
                            if state.store.sequence().ok() != before {
                                publish(shared, &state);
                            }
                        }
                        focus_watch = None;
                        subscription = None;
                        event_status(shared, &key, false, None);
                    }
                }
            }
            if let Some(waiters) = waiters {
                let result = result.map_err(|error| format!("{error:#}"));
                for reply in waiters {
                    let _ = reply.send(result.clone());
                }
            }
            last_snapshot = Instant::now();
            next_snapshot = last_snapshot + SNAPSHOT_INTERVAL;
        }
        let Some(events) = subscription.as_mut() else {
            thread::park_timeout(EVENT_WAIT);
            continue;
        };
        match events.drain() {
            Ok((count, focused)) => {
                event_status(shared, &key, events.acknowledged, (count > 0).then(now));
                if count > 0 {
                    next_snapshot = next_snapshot.min(last_snapshot + MIN_SNAPSHOT_INTERVAL);
                }
                if focus_watch.as_ref().is_some_and(|watch| watch.live_events)
                    && let Some(pane) = focused
                    && let Ok(state) = shared.writer.lock()
                    && let Ok(mut live) = shared.live.write()
                {
                    let focus = Some(Focus::new(&key, &pane));
                    if live.herdr_focus != focus && set_focus(&state, &mut live, focus).is_ok() {
                        publish(shared, &state);
                    }
                }
            }
            Err(error) => {
                let rejected =
                    !events.acknowledged && error.to_string().starts_with("Herdr subscription: ");
                crate::broker::log(format_args!(
                    "herdr subscription socket={key:?} error={error:#}"
                ));
                event_status(shared, &key, false, None);
                next_snapshot = next_snapshot.min(last_snapshot + MIN_SNAPSHOT_INTERVAL);
                subscription = None;
                if rejected && !legacy_events {
                    legacy_events = true;
                    retry_events_at = Instant::now();
                } else {
                    retry_events_at = Instant::now() + EVENT_RETRY_INTERVAL;
                }
            }
        }
    }
}
#[cfg(test)]
mod focus_tests {
    use super::*;
    use crate::{
        broker::{SharedState, bounded_line},
        store::Store,
    };
    use serde_json::{Value, json};
    use std::{
        io::Write,
        os::unix::net::UnixListener,
        sync::{Arc, mpsc},
    };

    #[test]
    fn timeouts_only_disconnect_after_consecutive_failures() {
        let timeout = std::io::Error::from(std::io::ErrorKind::TimedOut).into();
        assert!(!disconnected(&timeout, 1));
        assert!(!disconnected(&timeout, 2));
        assert!(disconnected(&timeout, 3));
        let refused: anyhow::Error =
            std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into();
        let wrapped = refused.context("Connect to Herdr");
        assert!(disconnected(&wrapped, 1));
    }

    #[test]
    fn repeated_offline_status_does_not_re_bump_sequence_and_waiters_bypass_throttle() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let snapshot = json!({"panes":[{"pane_id":"w:p1","agent":"codex"}]});
        store
            .reconcile(
                "/synthetic/herdr.sock",
                sessions_from_snapshot("/synthetic/herdr.sock", &snapshot, &[]),
            )
            .unwrap();
        let mut state = State { store };
        let mut live = LiveStatus::default();
        let before = state.store.sequence().unwrap();
        status(
            &mut state,
            &mut live,
            "/synthetic/herdr.sock",
            false,
            "offline".into(),
        )
        .unwrap();
        let after_first = state.store.sequence().unwrap();
        assert!(after_first > before);
        assert!(!state.store.sessions().unwrap()[0].online);
        status(
            &mut state,
            &mut live,
            "/synthetic/herdr.sock",
            false,
            "offline".into(),
        )
        .unwrap();
        assert_eq!(state.store.sequence().unwrap(), after_first);

        let queue = RefreshQueue::default();
        let socket = PathBuf::from("/synthetic/herdr.sock");
        queue.request(socket.clone(), None);
        assert!(queue.take(&socket, false).is_none());
        let (tx, _rx) = mpsc::channel();
        queue.request(socket.clone(), Some(tx));
        assert_eq!(queue.take(&socket, false).unwrap().len(), 1);
    }

    #[test]
    fn subscribed_split_pane_focus_wins_over_the_server_default() {
        // Newer herdr can report a client whose selection differs from the
        // server's default. The periodic snapshot must preserve that choice.
        check_split_focus("0.9.1", &[(1, 0, 1), (0, 0, 0)]);
    }

    #[test]
    fn older_herdr_follows_current_focus_without_replaying_old_selections() {
        check_split_focus("0.8.2", &[(1, 0, 0), (1, 1, 1), (0, 0, 0)]);
    }

    fn check_split_focus(version: &'static str, steps: &'static [(usize, usize, usize)]) {
        let dir = tempfile::Builder::new()
            .prefix("fdr-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let snapshot = json!({
            "version": version,
            "workspaces": [{"workspace_id": "w", "label": "Project"}],
            "panes": [
                {"pane_id": "w:p1", "workspace_id": "w", "tab_id": "t", "agent": "codex"},
                {"pane_id": "w:p2", "workspace_id": "w", "tab_id": "t", "agent": "codex"}
            ]
        });
        let canonical = canonical_socket(&socket);
        let key = canonical.to_str().unwrap();
        let panes = sessions_from_snapshot(key, &snapshot, &[]);
        assert_ne!(panes[0].id, panes[1].id);
        let mut store = Store::open(&dir.path().join("db")).unwrap();
        let other = dir.path().join("other.sock");
        let other_key = other.to_str().unwrap();
        store
            .reconcile(other_key, sessions_from_snapshot(other_key, &snapshot, &[]))
            .unwrap();
        let shared = SharedState::new(store).unwrap();
        let (focus_pane, focus_requests) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut events, _) = listener.accept().unwrap();
            let subscribe: Value =
                serde_json::from_str(&bounded_line(events.try_clone().unwrap()).unwrap()).unwrap();
            assert_eq!(subscribe["method"], "events.subscribe");
            assert!(
                subscribe["params"]["subscriptions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"type":"pane.focused"}))
            );
            writeln!(
                events,
                "{}",
                json!({"result":{"type":"subscription_started"}})
            )
            .unwrap();
            let send_snapshot = |protocol, pane| {
                let (mut stream, _) = listener.accept().unwrap();
                let request: Value =
                    serde_json::from_str(&bounded_line(stream.try_clone().unwrap()).unwrap())
                        .unwrap();
                assert_eq!(request["method"], "session.snapshot");
                let mut snapshot = snapshot.clone();
                snapshot["protocol"] = json!(protocol);
                snapshot["focused_pane_id"] = snapshot["panes"][pane]["pane_id"].clone();
                writeln!(stream, "{}", json!({"result":{"snapshot":snapshot}})).unwrap();
            };
            send_snapshot(0, 0usize);
            for (index, &(event_pane, snapshot_pane, _)) in steps.iter().enumerate() {
                focus_requests.recv_timeout(Duration::from_secs(3)).unwrap();
                writeln!(
                    events,
                    "{}",
                    json!({"event":"pane_focused","data":{
                        "pane_id":snapshot["panes"][event_pane]["pane_id"],"workspace_id":"w"
                    }})
                )
                .unwrap();
                send_snapshot(index + 1, snapshot_pane);
            }
            focus_requests.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let watcher = {
            let shared = shared.clone();
            let socket = socket.clone();
            let stopping = stopping.clone();
            thread::spawn(move || watch(&shared, &socket, &stopping))
        };
        let wait_for_focus = |id: &str, after, protocol| {
            let message = format!("herdr {version} · protocol {protocol}");
            let (state, timeout) = shared
                .changed
                .wait_timeout_while(
                    shared.writer.lock().unwrap(),
                    Duration::from_secs(3),
                    |state| {
                        let sessions = state.store.sessions().unwrap();
                        let live = shared.live.read().unwrap();
                        state.store.sequence().unwrap() <= after
                            || live
                                .connections
                                .get(key)
                                .is_none_or(|status| status.message != message)
                            || live
                                .herdr_focus
                                .as_ref()
                                .and_then(|focus| focus.session_id(&sessions))
                                != Some(id)
                    },
                )
                .unwrap();
            let live = shared.live.read().unwrap();
            assert!(
                !timeout.timed_out(),
                "expected focus on {id} at {message}, got {:?} with {:?}",
                live.herdr_focus.as_ref().map(|focus| &focus.pane_id),
                live.connections.get(key)
            );
            state.store.sequence().unwrap()
        };
        let mut sequence = wait_for_focus(&panes[0].id, -1, 0);
        for (index, &(_, _, expected)) in steps.iter().enumerate() {
            focus_pane.send(()).unwrap();
            sequence = wait_for_focus(&panes[expected].id, sequence, index + 1);
        }
        stopping.store(true, Ordering::Relaxed);
        focus_pane.send(()).unwrap();
        server.join().unwrap();
        watcher.join().unwrap();
    }

    #[test]
    fn watchdog_updates_claude_and_codex_while_subscription_is_stuck() {
        let dir = tempfile::Builder::new()
            .prefix("fdr-watch-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let shared = SharedState::new(Store::open(&dir.path().join("db")).unwrap()).unwrap();
        let (done, wait) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut events, _) = listener.accept().unwrap();
            let subscription: Value =
                serde_json::from_str(&bounded_line(events.try_clone().unwrap()).unwrap()).unwrap();
            assert_eq!(subscription["method"], "events.subscribe");
            // Leave the first message incomplete while snapshots still work.
            events.write_all(b"{\"result\":").unwrap();
            for (codex, claude) in [("working", "idle"), ("done", "working")] {
                let (mut stream, _) = listener.accept().unwrap();
                let request: Value =
                    serde_json::from_str(&bounded_line(stream.try_clone().unwrap()).unwrap())
                        .unwrap();
                assert_eq!(request["method"], "session.snapshot");
                writeln!(
                    stream,
                    "{}",
                    json!({"result":{"snapshot":{
                        "version":"0.9.5", "protocol":22, "panes":[
                            {"pane_id":"w:p1","agent":"codex","agent_status":codex},
                            {"pane_id":"w:p2","agent":"claude","agent_status":claude}
                        ]
                    }}})
                )
                .unwrap();
            }
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let worker = {
            let socket = socket.clone();
            let shared = shared.clone();
            let stopping = stopping.clone();
            thread::spawn(move || watch(&shared, &socket, &stopping))
        };
        let canonical = canonical_socket(&socket);
        let key = canonical.to_str().unwrap();
        let last_sync = |codex, claude| {
            let (_state, timeout) = shared
                .changed
                .wait_timeout_while(
                    shared.writer.lock().unwrap(),
                    Duration::from_secs(4),
                    |state| {
                        let sessions = state.store.sessions().unwrap();
                        let live = shared.live.read().unwrap();
                        ![("codex", codex), ("claude", claude)].into_iter().all(
                            |(agent, status)| {
                                sessions.iter().any(|s| {
                                    s.context.agent == agent && s.status == status && s.online
                                })
                            },
                        ) || !live.connections.get(key).is_some_and(|c| c.connected)
                    },
                )
                .unwrap();
            assert!(
                !timeout.timed_out(),
                "agent session snapshots stopped advancing"
            );
            shared.live.read().unwrap().connections[key]
                .last_sync_at
                .unwrap()
        };
        let initial = last_sync("working", "idle");
        assert!(last_sync("done", "working") > initial);
        stopping.store(true, Ordering::Relaxed);
        done.send(()).unwrap();
        worker.join().unwrap();
        server.join().unwrap();
    }
}
