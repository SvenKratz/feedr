use crate::{broker::connect_local, model::*};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

pub(super) const SOCKET_TIMEOUT: Duration = Duration::from_secs(6);
pub(super) const EVENT_WAIT: Duration = Duration::from_millis(250);
const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn request(socket: &Path, method: &str) -> Result<Value> {
    request_params(socket, method, json!({}))
}
fn request_params(socket: &Path, method: &str, params: Value) -> Result<Value> {
    let mut stream = connect_local(socket, SOCKET_TIMEOUT)
        .with_context(|| format!("Connect to Herdr at {}", socket.display()))?;
    // Set timeouts before sending the request. A short-lived peer can return
    // an entire reply and close before macOS accepts another socket option.
    stream
        .set_read_timeout(Some(EVENT_WAIT))
        .context("Set Herdr read timeout")?;
    stream
        .set_write_timeout(Some(SOCKET_TIMEOUT))
        .context("Set Herdr write timeout")?;
    writeln!(
        stream,
        "{}",
        json!({"id":"feedr","method":method,"params":params})
    )
    .context("Write Herdr request")?;
    let deadline = Instant::now() + SOCKET_TIMEOUT;
    let mut reader = BufReader::new(stream);
    let mut pending = Vec::new();
    loop {
        ensure!(Instant::now() < deadline, "Herdr {method} timed out");
        if let Some(reply) = read_event(&mut reader, &mut pending, 8 * 1024 * 1024)? {
            ensure!(reply.get("error").is_none(), "Herdr: {}", reply["error"]);
            return Ok(reply);
        }
    }
}
pub(crate) fn pane_text(session: &Session) -> Result<String> {
    let socket = session
        .context
        .herdr_socket
        .as_deref()
        .context("Session has no herdr socket")?;
    let pane = session
        .context
        .pane_id
        .as_deref()
        .context("Session has no pane")?;
    let reply = request_params(
        Path::new(socket),
        "pane.read",
        // Recent-history reads can make herdr scroll alternate-screen agents
        // to harvest their private history. Background discovery must never
        // request that traversal or fall back to it when a read fails.
        json!({"pane_id":pane,"source":"visible","format":"text","strip_ansi":true}),
    )?;
    reply["result"]["read"]["text"]
        .as_str()
        .or_else(|| reply["result"]["text"].as_str())
        .map(|text| {
            let mut end = text.len().min(64 * 1024);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].to_string()
        })
        .context("Herdr returned no readable pane text")
}

pub(super) struct Subscription {
    reader: BufReader<UnixStream>,
    pending: Vec<u8>,
    acknowledge_by: Instant,
    pub(super) acknowledged: bool,
}

impl Subscription {
    pub(super) fn open(socket: &Path, legacy: bool) -> Result<Self> {
        let mut stream = connect_local(socket, EVENT_WAIT)?;
        stream.set_read_timeout(Some(EVENT_WAIT))?;
        stream.set_write_timeout(Some(EVENT_WAIT))?;
        let mut events = vec![
            "workspace.created",
            "workspace.renamed",
            "workspace.closed",
            "pane.created",
            "pane.updated",
            "pane.focused",
            "pane.closed",
            "pane.exited",
            "pane.agent_detected",
        ];
        if !legacy {
            events.extend([
                "tab.created",
                "tab.closed",
                "tab.renamed",
                "tab.moved",
                "workspace.moved",
                "workspace.reordered",
                "pane.moved",
            ]);
        }
        writeln!(
            stream,
            "{}",
            json!({"id":"feedr-events","method":"events.subscribe","params":{"subscriptions":events.into_iter().map(|s|json!({"type":s})).collect::<Vec<_>>()}})
        )?;
        Ok(Self {
            reader: BufReader::new(stream),
            pending: Vec::new(),
            acknowledge_by: Instant::now() + SUBSCRIPTION_TIMEOUT,
            acknowledged: false,
        })
    }

    pub(super) fn drain(&mut self) -> Result<(usize, Option<String>)> {
        let mut count = 0;
        let mut focused = None;
        let mut consume = |event: Value| {
            count += 1;
            if event["event"] == "pane_focused" {
                focused = event["data"]["pane_id"].as_str().map(str::to_owned);
            }
        };
        if let Some(event) = self.poll()? {
            consume(event);
        }
        self.reader.get_ref().set_nonblocking(true)?;
        let mut result = Ok(());
        // Bound one drain so a continuous producer cannot starve snapshots.
        for _ in 0..512 {
            match self.poll() {
                Ok(Some(event)) => consume(event),
                Ok(None) if !self.reader.buffer().is_empty() => continue,
                Ok(None) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        self.reader.get_ref().set_nonblocking(false)?;
        result?;
        Ok((count, focused))
    }

    fn poll(&mut self) -> Result<Option<Value>> {
        ensure!(
            self.acknowledged || Instant::now() < self.acknowledge_by,
            "Herdr subscription timed out"
        );
        let Some(event) = read_event(&mut self.reader, &mut self.pending, 1024 * 1024)? else {
            return Ok(None);
        };
        ensure!(
            event.get("error").is_none(),
            "Herdr subscription: {}",
            event["error"]
        );
        if self.acknowledged {
            Ok(Some(event))
        } else {
            self.acknowledged = event["result"]["type"] == "subscription_started";
            Ok(None)
        }
    }
}

fn read_event(
    reader: &mut BufReader<UnixStream>,
    pending: &mut Vec<u8>,
    limit: usize,
) -> Result<Option<Value>> {
    // Read one chunk per call so a peer sending a partial line cannot keep
    // the watchdog from checking its snapshot and subscription deadlines.
    let buffer = match reader.fill_buf() {
        Ok([]) => anyhow::bail!("Herdr disconnected"),
        Ok(buffer) => buffer,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    let newline = buffer.iter().position(|&byte| byte == b'\n');
    let count = newline.map_or(buffer.len(), |index| index + 1);
    ensure!(pending.len() + count <= limit, "Oversized Herdr message");
    pending.extend_from_slice(&buffer[..count]);
    reader.consume(count);
    if newline.is_some() {
        let value = serde_json::from_slice(pending)?;
        pending.clear();
        Ok(Some(value))
    } else {
        Ok(None)
    }
}
#[cfg(test)]
mod passive_read_tests {
    use super::*;
    use crate::broker::bounded_line;
    use crate::herdr::sessions_from_snapshot;
    use std::{io::ErrorKind, os::unix::net::UnixListener, sync::mpsc, thread};

    #[test]
    fn failed_visible_reads_never_fall_back_to_interactive_history() {
        let dir = tempfile::Builder::new()
            .prefix("fdr-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let session = sessions_from_snapshot(
            socket.to_str().unwrap(),
            &json!({"panes":[{"pane_id":"test","agent":"codex"}]}),
            &[],
        )
        .remove(0);
        let (done, finished) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request: Value =
                serde_json::from_str(&bounded_line(stream.try_clone().unwrap()).unwrap()).unwrap();
            assert_eq!(request["method"], "pane.read");
            assert_eq!(request["params"]["source"], "visible");
            writeln!(
                stream,
                "{}",
                json!({"error":{"code":"unsupported","message":"Visible snapshots unavailable"}})
            )
            .unwrap();
            drop(stream);
            // Keep the listener alive until the client returns. Any attempted
            // fallback connection remains queued and fails the assertion below.
            finished.recv_timeout(Duration::from_secs(4)).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        });
        let result = pane_text(&session);
        done.send(()).unwrap();
        server.join().unwrap();
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains("Visible snapshots unavailable"),
            "{error:#}"
        );
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;
    use crate::broker::bounded_line;
    use std::{os::unix::net::UnixListener, thread};

    #[test]
    fn snapshot_accepts_herdr_responses_slower_than_two_seconds() {
        let dir = tempfile::Builder::new()
            .prefix("fdr-")
            .tempdir_in("/tmp")
            .unwrap();
        let path = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = bounded_line(&stream).unwrap();
            assert!(request.contains("session.snapshot"));
            thread::sleep(Duration::from_secs(3));
            stream
                .write_all(b"{\"result\":{\"snapshot\":{\"panes\":[]}}}\n")
                .unwrap();
        });
        let reply = request(&path, "session.snapshot").unwrap();
        assert!(reply["result"]["snapshot"]["panes"].is_array());
        server.join().unwrap();
    }
}
