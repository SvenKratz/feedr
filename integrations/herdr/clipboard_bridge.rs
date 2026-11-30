//! Feedr's local transport for completed user selections. Compiled into
//! patched Herdr builds. It runs outside the terminal input/render path.
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{mpsc, OnceLock},
    thread,
    time::Duration,
};

const MAX_TEXT: usize = 64 * 1024;

pub fn copy_text(bytes: &[u8]) -> Option<&str> {
    if bytes.is_empty() || bytes.len() > MAX_TEXT {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

struct Copy {
    destination: PathBuf,
    source: PathBuf,
    pane_id: String,
    terminal_id: Option<String>,
    text: String,
}

pub fn enqueue(source: PathBuf, pane_id: String, terminal_id: Option<String>, bytes: &[u8]) {
    let Some(text) = copy_text(bytes) else {
        return;
    };
    let Some(destination) = feedr_socket() else {
        return;
    };
    static QUEUE: OnceLock<Option<mpsc::SyncSender<Copy>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Copy>(16);
        thread::Builder::new()
            .name("feedr-clipboard".into())
            .spawn(move || {
                for copy in rx {
                    let _ = deliver(copy);
                }
            })
            .ok()
            .map(|_| tx)
    });
    if let Some(queue) = queue {
        let _ = queue.try_send(Copy {
            destination,
            source,
            pane_id,
            terminal_id,
            text: text.into(),
        });
    }
}

fn feedr_socket() -> Option<PathBuf> {
    let root = std::env::var_os("FEEDR_DATA_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(default_data_dir)?;
    root.is_absolute().then(|| root.join("feedr.sock"))
}

#[cfg(target_os = "macos")]
fn default_data_dir() -> Option<PathBuf> {
    Some(Path::new(&std::env::var_os("HOME")?).join("Library/Application Support/feedr"))
}

#[cfg(not(target_os = "macos"))]
fn default_data_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(|path| Path::new(&path).join("feedr"))
        .or_else(|| Some(Path::new(&std::env::var_os("HOME")?).join(".local/share/feedr")))
}

fn deliver(copy: Copy) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(copy.destination)?;
    stream.set_write_timeout(Some(Duration::from_millis(300)))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    serde_json::to_writer(
        &mut stream,
        &serde_json::json!({
            "version": 1,
            "method": "clipboard.ingest",
            "params": {
                "socket": copy.source,
                "pane_id": copy.pane_id,
                "terminal_id": copy.terminal_id,
                "text": copy.text,
            }
        }),
    )?;
    stream.write_all(b"\n")?;
    // Give the broker time to acknowledge the request. Never print its reply
    // or retry failed copies, and never start Feedr just because text was copied.
    std::io::copy(&mut stream.take(4096), &mut std::io::sink())?;
    Ok(())
}
