use crate::manager::{ManagerError, PtyBroadcast, SessionManager};
use interprocess::local_socket::{
    tokio::{prelude::*, Listener, Stream},
    ListenerOptions, Name,
};
#[cfg(unix)]
use interprocess::local_socket::{GenericFilePath, ToFsName};
#[cfg(windows)]
use interprocess::local_socket::{GenericNamespaced, ToNsName};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use termon_core::protocol::{
    default_ipc_endpoint_name, encode_daemon_message, encode_frame, try_decode_frame, DaemonEvent,
    DaemonMessage, DaemonResponse, Frame,
};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, watch, Notify};

const DEFAULT_IDLE_GRACE: Duration = Duration::from_secs(2);
const CLIENT_OUTBOX_CAPACITY: usize = 1024;
const LAG_RESYNC_COALESCE: Duration = Duration::from_millis(150);
const LAG_RESYNC_MAX_DELAY: Duration = Duration::from_millis(500);

/// Errors returned while binding or running [`DaemonServer`].
#[derive(Debug, Error)]
pub enum ServerError {
    #[error("daemon already running at IPC endpoint `{0}`")]
    AlreadyRunning(String),
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("session manager error: {0}")]
    Manager(#[from] ManagerError),
}

/// Return the OS-standard local IPC endpoint shared between `termond` and `termon`.
pub fn default_ipc_endpoint() -> String {
    default_ipc_endpoint_name()
}

/// Convert a string IPC endpoint into an `interprocess` [`Name`] (`GenericFilePath` on Unix,
/// `GenericNamespaced` on Windows).
pub fn to_local_socket_name(endpoint: &str) -> std::io::Result<Name<'_>> {
    #[cfg(unix)]
    {
        endpoint.to_fs_name::<GenericFilePath>()
    }
    #[cfg(windows)]
    {
        endpoint.to_ns_name::<GenericNamespaced>()
    }
}

/// Connect a local IPC client stream to `endpoint` across Linux, macOS, and Windows.
pub async fn connect_ipc(endpoint: &str) -> std::io::Result<Stream> {
    let name = to_local_socket_name(endpoint)?;
    Stream::connect(name).await
}

/// Cloneable handle that triggers a clean shutdown of a running [`DaemonServer`].
#[derive(Clone)]
pub struct ShutdownHandle {
    tx: watch::Sender<bool>,
}

impl ShutdownHandle {
    /// Signal the [`DaemonServer`] to stop accepting new clients, checkpoint state, and exit.
    pub fn shutdown(&self) {
        let _ = self.tx.send(true);
    }
}

/// Cross-platform local IPC server hosting [`SessionManager`] over Unix Domain Sockets (Linux /
/// macOS) or Windows Named Pipes (`\\.\pipe\...`).
pub struct DaemonServer {
    endpoint: String,
    listener: Listener,
    manager: Arc<SessionManager>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    idle_grace: Option<Duration>,
}

impl DaemonServer {
    /// Bind the local IPC listener at `endpoint` (cleaning stale Unix socket files on startup)
    /// and initialize [`SessionManager`] with `db_path` and `config_path`.
    pub async fn bind(
        endpoint: impl Into<String>,
        db_path: impl AsRef<Path>,
        config_path: impl AsRef<Path>,
    ) -> Result<Self, ServerError> {
        let endpoint = endpoint.into();

        #[cfg(unix)]
        clean_stale_unix_socket(&endpoint).await?;

        let name = to_local_socket_name(&endpoint)?;
        let listener = ListenerOptions::new().name(name).create_tokio()?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                Path::new(&endpoint),
                std::fs::Permissions::from_mode(0o600),
            );
        }

        let manager = SessionManager::new(db_path, config_path).await?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        Ok(Self {
            endpoint,
            listener,
            manager,
            shutdown_tx,
            shutdown_rx,
            idle_grace: Some(DEFAULT_IDLE_GRACE),
        })
    }

    /// Override the idle auto-exit grace duration (`None` disables automatic idle exit).
    pub fn with_idle_grace(mut self, idle_grace: Option<Duration>) -> Self {
        self.idle_grace = idle_grace;
        self
    }

    /// Return the bound endpoint name/path.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Return a cloneable handle to trigger clean server shutdown.
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle {
            tx: self.shutdown_tx.clone(),
        }
    }

    /// Return a shared handle to the underlying [`SessionManager`].
    pub fn manager(&self) -> Arc<SessionManager> {
        Arc::clone(&self.manager)
    }

    /// Serve concurrent IPC clients until shutdown is signalled or the idle grace period elapses
    /// with zero connected clients and zero active Undo Grace timers.
    pub async fn run(mut self) -> Result<(), ServerError> {
        let connected_clients = Arc::new(AtomicUsize::new(0));
        let has_seen_client = Arc::new(AtomicBool::new(false));
        let client_connected = Arc::new(Notify::new());
        let client_disconnected = Arc::new(Notify::new());

        let idle_task = self.idle_grace.map(|grace| {
            let connected_clients = Arc::clone(&connected_clients);
            let has_seen_client = Arc::clone(&has_seen_client);
            let client_connected = Arc::clone(&client_connected);
            let client_disconnected = Arc::clone(&client_disconnected);
            let grace_drained = self.manager.grace_drained_notify();
            let manager = Arc::clone(&self.manager);
            let shutdown_tx = self.shutdown_tx.clone();
            let mut shutdown_rx = self.shutdown_rx.clone();

            tokio::spawn(async move {
                loop {
                    if has_seen_client.load(Ordering::SeqCst)
                        && connected_clients.load(Ordering::SeqCst) == 0
                        && manager.active_grace_count().await == 0
                    {
                        let connected_fut = client_connected.notified();
                        tokio::pin!(connected_fut);
                        connected_fut.as_mut().enable();
                        if connected_clients.load(Ordering::SeqCst) > 0 {
                            continue;
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(grace) => {
                                if connected_clients.load(Ordering::SeqCst) == 0
                                    && manager.active_grace_count().await == 0
                                {
                                    let _ = shutdown_tx.send(true);
                                    return;
                                }
                            }
                            _ = &mut connected_fut => {}
                            res = shutdown_rx.changed() => {
                                if res.is_err() || *shutdown_rx.borrow() {
                                    return;
                                }
                            }
                        }
                        continue;
                    }

                    tokio::select! {
                        _ = client_disconnected.notified() => {}
                        _ = grace_drained.notified() => {}
                        res = shutdown_rx.changed() => {
                            if res.is_err() || *shutdown_rx.borrow() {
                                return;
                            }
                        }
                    }
                }
            })
        });

        let mut client_tasks = Vec::new();
        loop {
            tokio::select! {
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            has_seen_client.store(true, Ordering::SeqCst);
                            connected_clients.fetch_add(1, Ordering::SeqCst);
                            client_connected.notify_waiters();

                            let mgr = Arc::clone(&self.manager);
                            let shutdown_rx = self.shutdown_rx.clone();
                            let clients_counter = Arc::clone(&connected_clients);
                            let disc_notify = Arc::clone(&client_disconnected);
                            let task = tokio::spawn(async move {
                                handle_client(stream, mgr, shutdown_rx).await;
                                if clients_counter.fetch_sub(1, Ordering::SeqCst) == 1 {
                                    disc_notify.notify_one();
                                }
                            });
                            client_tasks.retain(|h: &tokio::task::JoinHandle<()>| !h.is_finished());
                            client_tasks.push(task);
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "IPC accept error");
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }
                }
                res = self.shutdown_rx.changed() => {
                    if res.is_err() || *self.shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }

        if let Some(task) = idle_task {
            task.abort();
        }
        for task in client_tasks {
            task.abort();
        }

        self.manager.shutdown().await;
        drop(self.listener);

        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(Path::new(&self.endpoint));
        }

        Ok(())
    }
}

async fn handle_client(
    stream: Stream,
    manager: Arc<SessionManager>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let stream = Arc::new(stream);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(CLIENT_OUTBOX_CAPACITY);

    let write_stream = Arc::clone(&stream);
    let writer_task = tokio::spawn(async move {
        let mut write_half = &*write_stream;
        while let Some(wire) = out_rx.recv().await {
            if write_half.write_all(&wire).await.is_err() {
                break;
            }
        }
    });

    let mut event_rx = manager.subscribe_events();
    let mut pty_rx = manager.subscribe_pty();
    let broadcast_tx = out_tx.clone();
    let forwarder_task = tokio::spawn(async move {
        let mut pending_lag_skipped: u64 = 0;
        let mut lag_deadline: Option<tokio::time::Instant> = None;
        let mut lag_first_at: Option<tokio::time::Instant> = None;

        loop {
            let sleep_fut = async {
                if let Some(deadline) = lag_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                biased;
                ev_res = event_rx.recv() => match ev_res {
                    Ok(ev) => {
                        if let Ok(wire) = encode_daemon_message(&DaemonMessage::Event(ev)) {
                            if broadcast_tx.send(wire).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "IPC client control-event receiver lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                () = sleep_fut, if lag_deadline.is_some() => {
                    let skipped_frames = std::mem::take(&mut pending_lag_skipped);
                    lag_deadline = None;
                    lag_first_at = None;
                    if skipped_frames > 0 {
                        if let Ok(wire) = encode_daemon_message(&DaemonMessage::Event(
                            DaemonEvent::PtyOutputLagged { skipped_frames },
                        )) {
                            if broadcast_tx.send(wire).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                pty_res = pty_rx.recv() => match pty_res {
                    Ok(PtyBroadcast { pane_id, data }) => {
                        if let Ok(wire) = encode_frame(&Frame::PtyData { pane_id, data }) {
                            if broadcast_tx.send(wire).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(skipped, "IPC client PTY output receiver lagged");
                        let now = tokio::time::Instant::now();
                        let first = *lag_first_at.get_or_insert(now);
                        pending_lag_skipped = pending_lag_skipped.saturating_add(skipped);
                        lag_deadline = Some((now + LAG_RESYNC_COALESCE).min(first + LAG_RESYNC_MAX_DELAY));
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    });

    let mut read_half = &*stream;
    let mut buf = Vec::with_capacity(16 * 1024);
    let mut chunk = [0u8; 8192];
    'conn: loop {
        let read_res = tokio::select! {
            res = read_half.read(&mut chunk) => res,
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
        };

        let n = match read_res {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);

        loop {
            match try_decode_frame(&buf) {
                Ok(Some((frame, consumed))) => {
                    buf.drain(..consumed);
                    match frame {
                        Frame::Control(_) => match frame.decode_client_message() {
                            Ok(client_msg) => {
                                let result = manager.handle_request(client_msg.request).await;
                                let resp = DaemonMessage::Response {
                                    request_id: client_msg.request_id,
                                    result,
                                };
                                if let Ok(wire) = encode_daemon_message(&resp) {
                                    if out_tx.send(wire).await.is_err() {
                                        break 'conn;
                                    }
                                }
                            }
                            Err(err) => {
                                let resp = DaemonMessage::Response {
                                    request_id: 0,
                                    result: DaemonResponse::Error {
                                        code: "invalid_request".to_string(),
                                        message: err.to_string(),
                                    },
                                };
                                if let Ok(wire) = encode_daemon_message(&resp) {
                                    if out_tx.send(wire).await.is_err() {
                                        break 'conn;
                                    }
                                }
                            }
                        },
                        Frame::PtyData { pane_id, data } => {
                            if let Err(err) = manager.write_pty(&pane_id, &data).await {
                                tracing::debug!(pane_id, error = %err, "PTY write failed");
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(error = %err, "malformed IPC frame; closing client connection");
                    forwarder_task.abort();
                    drop(out_tx);
                    writer_task.abort();
                    return;
                }
            }
        }
    }

    forwarder_task.abort();
    drop(out_tx);
    let _ = writer_task.await;
}

#[cfg(unix)]
async fn clean_stale_unix_socket(endpoint: &str) -> Result<(), ServerError> {
    let path = Path::new(endpoint);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    if path.symlink_metadata().is_ok() {
        let probe_name = to_local_socket_name(endpoint)?;
        match tokio::time::timeout(Duration::from_millis(250), Stream::connect(probe_name)).await {
            Ok(Ok(_live_stream)) => {
                return Err(ServerError::AlreadyRunning(endpoint.to_string()));
            }
            _ => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(())
}
