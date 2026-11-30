use super::{Call, Cursor, MAX_MESSAGE, Paths, Reply, Request, Shared, handle};
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Semaphore, watch},
    task::JoinSet,
    time::timeout,
};

const IO_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) async fn listen(
    listener: std::os::unix::net::UnixListener,
    shared: Shared,
    paths: Paths,
) -> Result<()> {
    let listener = UnixListener::from_std(listener)?;
    let permits = Arc::new(Semaphore::new(64));
    let subscriptions = Arc::new(Semaphore::new(16));
    let (stop, mut stopping) = watch::channel(false);
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = stopping.changed() => break,
            finished = clients.join_next(), if !clients.is_empty() => {
                if let Some(Err(error)) = finished {
                    crate::broker::log(format_args!("Feedr client task: {error}"));
                }
            },
            incoming = listener.accept() => {
                let (stream, _) = incoming?;
                let Ok(permit) = permits.clone().try_acquire_owned() else { continue };
                let shared = shared.clone();
                let paths = paths.clone();
                let stop = stop.clone();
                let subscriptions = subscriptions.clone();
                clients.spawn(async move {
                    let _permit = permit;
                    if let Err(error) = client(stream, shared, paths, stop, subscriptions).await {
                        crate::broker::log(format_args!("Feedr client: {error:#}"));
                    }
                });
            }
        }
    }
    drop(listener);
    let _ = timeout(IO_TIMEOUT, async {
        while clients.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

async fn client(
    mut stream: UnixStream,
    shared: Shared,
    paths: Paths,
    stop: watch::Sender<bool>,
    subscriptions: Arc<Semaphore>,
) -> Result<()> {
    let mut stopping = stop.subscribe();
    let request = tokio::select! {
        request = read_request(&mut stream) => request,
        _ = stopping.wait_for(|stop| *stop) => return Ok(()),
    };
    let call = match request.and_then(Call::decode) {
        Ok(request) => request,
        Err(error) => return send(&mut stream, Reply::<Value>::from_result(Err(error))).await,
    };
    let mut changes = shared.updates.subscribe();
    match call {
        Call::Wait(wait) => {
            tokio::select! {
                _ = stopping.wait_for(|stop| *stop) => {},
                _ = timeout(Duration::from_millis(wait.timeout_ms), changes.wait_for(|current| {
                    match wait.generation {
                        Some(generation) => current.sequence != wait.after || current.desktop_generation != generation,
                        None => current.sequence > wait.after,
                    }
                })) => {},
            }
            let cursor = *changes.borrow();
            send(&mut stream, Reply::from_result(Ok(cursor))).await
        }
        Call::Subscribe => {
            let Ok(_permit) = subscriptions.try_acquire_owned() else {
                return send(
                    &mut stream,
                    Reply::<Value>::from_result(Err(anyhow::anyhow!(
                        "Desktop subscription limit reached"
                    ))),
                )
                .await;
            };
            subscribe(stream, changes, stopping).await
        }
        call => {
            let stream = stream.into_std()?;
            if tokio::task::spawn_blocking(move || handle(stream, call, &shared, &paths)).await?? {
                stop.send_replace(true);
            }
            Ok(())
        }
    }
}

async fn read_request(stream: &mut UnixStream) -> Result<Request> {
    let mut buffer = Vec::new();
    timeout(
        IO_TIMEOUT,
        BufReader::new(stream.take(MAX_MESSAGE + 1)).read_until(b'\n', &mut buffer),
    )
    .await??;
    ensure!(
        buffer.len() as u64 <= MAX_MESSAGE,
        "Protocol message exceeds size limit"
    );
    ensure!(buffer.ends_with(b"\n"), "Incomplete protocol message");
    let request: Request = serde_json::from_slice(&buffer)?;
    ensure!(request.version == 1, "Unsupported Feedr protocol version");
    Ok(request)
}

async fn subscribe(
    mut stream: UnixStream,
    mut changes: watch::Receiver<Cursor>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let (mut reader, mut writer) = stream.split();
    let mut input = [0];
    loop {
        let cursor = *changes.borrow_and_update();
        send(&mut writer, Reply::from_result(Ok(cursor))).await?;
        tokio::select! {
            _ = stop.wait_for(|stop| *stop) => return Ok(()),
            result = reader.read(&mut input) => {
                return if result? == 0 { Ok(()) } else { anyhow::bail!("Unexpected subscription input") };
            },
            result = timeout(Duration::from_secs(2), changes.changed()) => {
                if matches!(result, Ok(Err(_))) {
                    return Ok(());
                }
            }
        }
    }
}

async fn send<T: Serialize>(
    stream: &mut (impl AsyncWriteExt + Unpin),
    reply: Reply<T>,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(&reply)?;
    bytes.push(b'\n');
    timeout(IO_TIMEOUT, stream.write_all(&bytes)).await??;
    Ok(())
}
