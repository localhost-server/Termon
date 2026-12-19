#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use termon_core::capture::decompress_bytes;
use termon_core::db::{ClosedKind, HistoryFilter, PaneState, SessionState, Store};
use termon_core::layout::{active_pane_ids, LayoutNode, SplitDirection};
use termon_core::protocol::{
    encode_client_message, encode_frame, try_decode_frame, ClientMessage, ClientRequest,
    DaemonEvent, DaemonMessage, DaemonResponse, Frame,
};
use termond::server::{connect_ipc, DaemonServer, ShutdownHandle};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, Mutex};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        fn make_writable_recursive(dir: &Path) {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        let _ =
                            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
                        make_writable_recursive(&path);
                    } else {
                        let _ =
                            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
                    }
                }
            }
        }
        make_writable_recursive(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct PidGuard {
    pids: Vec<i32>,
}

impl PidGuard {
    fn new() -> Self {
        Self { pids: Vec::new() }
    }

    fn track(&mut self, pid: i32) {
        if pid > 1 {
            self.pids.push(pid);
        }
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        for &pid in &self.pids {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

fn is_pid_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(close_idx) = stat.rfind(')') {
            let state = stat[close_idx + 1..].trim_start().chars().next();
            if state == Some('Z') {
                return false;
            }
        }
        return true;
    }
    unsafe { libc::kill(pid, 0) == 0 }
}

type PtyOutputLog = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

struct TestClient {
    stream: Arc<interprocess::local_socket::tokio::Stream>,
    next_request_id: u64,
    responses_rx: mpsc::UnboundedReceiver<(u64, DaemonResponse)>,
    events_rx: mpsc::UnboundedReceiver<DaemonEvent>,
    pty_output: PtyOutputLog,
    reader_task: tokio::task::JoinHandle<()>,
}

impl TestClient {
    async fn connect(endpoint: &str) -> Self {
        let stream = Arc::new(connect_ipc(endpoint).await.expect("connect to daemon IPC"));
        let (responses_tx, responses_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let pty_output = Arc::new(Mutex::new(Vec::new()));

        let read_stream = Arc::clone(&stream);
        let read_pty = Arc::clone(&pty_output);
        let reader_task = tokio::spawn(async move {
            let mut buf = Vec::with_capacity(16 * 1024);
            let mut chunk = [0u8; 8192];
            loop {
                let n = match (&*read_stream).read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                loop {
                    match try_decode_frame(&buf) {
                        Ok(Some((frame, consumed))) => {
                            buf.drain(..consumed);
                            match frame {
                                Frame::Control(_) => {
                                    if let Ok(msg) = frame.decode_daemon_message() {
                                        match msg {
                                            DaemonMessage::Response { request_id, result } => {
                                                let _ = responses_tx.send((request_id, result));
                                            }
                                            DaemonMessage::Event(ev) => {
                                                let _ = events_tx.send(ev);
                                            }
                                        }
                                    }
                                }
                                Frame::PtyData { pane_id, data } => {
                                    read_pty.lock().await.push((pane_id, data));
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
            }
        });

        Self {
            stream,
            next_request_id: 1,
            responses_rx,
            events_rx,
            pty_output,
            reader_task,
        }
    }

    async fn request(&mut self, req: ClientRequest) -> DaemonResponse {
        let id = self.next_request_id;
        self.next_request_id += 1;
        let wire = encode_client_message(&ClientMessage::new(id, req)).expect("encode request");
        (&*self.stream)
            .write_all(&wire)
            .await
            .expect("write control frame");

        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some((resp_id, resp)) = self.responses_rx.recv().await {
                if resp_id == id {
                    return resp;
                }
            }
            panic!("IPC connection closed while waiting for response {id}");
        })
        .await
        .expect("timed out waiting for daemon response")
    }

    async fn send_pty(&self, pane_id: &str, data: &[u8]) {
        let frame = Frame::PtyData {
            pane_id: pane_id.to_string(),
            data: data.to_vec(),
        };
        let wire = encode_frame(&frame).expect("encode pty frame");
        (&*self.stream)
            .write_all(&wire)
            .await
            .expect("write pty frame");
    }

    async fn pty_text(&self, pane_id: &str) -> String {
        let guard = self.pty_output.lock().await;
        let mut bytes = Vec::new();
        for (pid, chunk) in guard.iter() {
            if pid == pane_id {
                bytes.extend_from_slice(chunk);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn wait_for_pty_contains(&self, pane_id: &str, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let text = self.pty_text(pane_id).await;
            if text.contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for pane {pane_id} output to contain `{needle:?}`; captured: {text:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_for_event<F>(&mut self, timeout: Duration, mut pred: F) -> DaemonEvent
    where
        F: FnMut(&DaemonEvent) -> bool,
    {
        tokio::time::timeout(timeout, async {
            while let Some(ev) = self.events_rx.recv().await {
                if pred(&ev) {
                    return ev;
                }
            }
            panic!("event stream closed before matching event arrived");
        })
        .await
        .expect("timed out waiting for daemon event")
    }
}

impl Drop for TestClient {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

struct SocketFileGuard(PathBuf);

impl Drop for SocketFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct TestDaemon {
    _dir: TempDirGuard,
    _socket_guard: SocketFileGuard,
    endpoint: String,
    db_path: PathBuf,
    shutdown: ShutdownHandle,
    server_task: tokio::task::JoinHandle<()>,
}

impl TestDaemon {
    async fn start(prefix: &str) -> Self {
        let dir = TempDirGuard::new(prefix);
        // Keep Unix domain socket path short (< 104-byte SUN_LEN limit on macOS).
        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let socket_path = PathBuf::from(format!("/tmp/tm-{short_id}.sock"));
        let endpoint = socket_path.to_string_lossy().into_owned();
        let socket_guard = SocketFileGuard(socket_path);
        let db_path = dir.path().join("termon.db");
        let config_path = dir.path().join("config.toml");

        let server = DaemonServer::bind(&endpoint, &db_path, &config_path)
            .await
            .expect("bind test DaemonServer");
        let shutdown = server.shutdown_handle();
        let server_task = tokio::spawn(async move {
            server.run().await.expect("DaemonServer exited with error");
        });

        Self {
            _dir: dir,
            _socket_guard: socket_guard,
            endpoint,
            db_path,
            shutdown,
            server_task,
        }
    }

    async fn stop(self) {
        self.shutdown.shutdown();
        tokio::time::timeout(Duration::from_secs(10), self.server_task)
            .await
            .expect("timed out waiting for daemon shutdown")
            .expect("daemon task panicked");
    }
}

async fn wait_for_prompt_ready(client: &TestClient, pane_id: &str) {
    client
        .wait_for_pty_contains(pane_id, "\x1b]133;B\x07", Duration::from_secs(10))
        .await;
}

#[tokio::test]
async fn tracks_folder_visits_commands_and_bounded_output() {
    let daemon = TestDaemon::start("termon-e2e-track").await;
    let mut client = TestClient::connect(&daemon.endpoint).await;

    let resp = client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 120,
            rows: 30,
        })
        .await;

    let (session_id, pane_id) = match resp {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    wait_for_prompt_ready(&client, &pane_id).await;

    client
        .send_pty(&pane_id, b"cd /tmp && echo hello_termon\n")
        .await;

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let DaemonResponse::SessionInspection {
            inspection: Some(insp),
        } = client
            .request(ClientRequest::InspectSession {
                session_id: session_id.clone(),
            })
            .await
        {
            let has_tmp = insp
                .folder_visits
                .iter()
                .any(|fv| fv.path == "/tmp" || fv.path == "/private/tmp");
            let found_cmd = insp.commands.iter().find(|cmd| {
                cmd.command_text.contains("echo hello_termon") && cmd.ended_at.is_some()
            });
            if has_tmp {
                if let Some(cmd) = found_cmd {
                    assert_eq!(cmd.exit_code, Some(0));
                    assert!(!cmd.output_truncated);
                    let raw = decompress_bytes(
                        cmd.output_blob
                            .as_deref()
                            .expect("expected compressed output_blob"),
                    )
                    .expect("decompress output");
                    let text = String::from_utf8_lossy(&raw);
                    assert!(
                        text.contains("hello_termon"),
                        "expected captured output to contain `hello_termon`, got: {text:?}"
                    );
                    break;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for /tmp visit and echo command persistence"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // Flood >100 KB and verify output_truncated == 1.
    client
        .send_pty(&pane_id, b"python3 -c 'print(\"X\"*120000)'\n")
        .await;

    let flood_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let DaemonResponse::SessionInspection {
            inspection: Some(insp),
        } = client
            .request(ClientRequest::InspectSession {
                session_id: session_id.clone(),
            })
            .await
        {
            if let Some(flood_cmd) = insp
                .commands
                .iter()
                .find(|cmd| cmd.command_text.contains("python3") && cmd.ended_at.is_some())
            {
                assert_eq!(flood_cmd.exit_code, Some(0));
                assert!(
                    flood_cmd.output_truncated,
                    "expected flood command output_truncated == true"
                );
                let raw = decompress_bytes(
                    flood_cmd
                        .output_blob
                        .as_deref()
                        .expect("expected flood output_blob"),
                )
                .expect("decompress flood output");
                let text = String::from_utf8_lossy(&raw);
                assert!(
                    text.contains("bytes truncated"),
                    "expected truncation marker in bounded output"
                );
                break;
            }
        }
        assert!(
            Instant::now() < flood_deadline,
            "timed out waiting for >100KB flood command completion"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn incognito_session_writes_zero_rows_to_sqlite() {
    let daemon = TestDaemon::start("termon-e2e-incognito").await;
    let db_path = daemon.db_path.clone();
    let mut client = TestClient::connect(&daemon.endpoint).await;

    let resp = client
        .request(ClientRequest::CreateSession {
            cwd: Some("/tmp".to_string()),
            shell: Some("/bin/bash".to_string()),
            incognito: true,
            cols: 80,
            rows: 24,
        })
        .await;

    let (session_id, pane_id) = match resp {
        DaemonResponse::SessionCreated { session } => {
            assert!(session.incognito);
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    wait_for_prompt_ready(&client, &pane_id).await;

    // Run two commands in incognito mode and verify they receive distinct negative command IDs
    // (so the live Command Log sidebar does not overwrite earlier commands) while persisting zero SQLite rows.
    client
        .send_pty(&pane_id, b"echo incognito_secret_marker\n")
        .await;
    let first_started_id = match client
        .wait_for_event(Duration::from_secs(10), |ev| {
            matches!(
                ev,
                DaemonEvent::CommandStarted { pane_id: p, command, .. }
                if p == &pane_id && command.command_text.contains("incognito_secret_marker")
            )
        })
        .await
    {
        DaemonEvent::CommandStarted { command, .. } => command.id,
        _ => unreachable!(),
    };
    assert!(
        first_started_id < 0,
        "incognito command ID must be negative, got {first_started_id}"
    );
    let first_finished_id = match client
        .wait_for_event(
            Duration::from_secs(10),
            |ev| matches!(ev, DaemonEvent::CommandFinished { pane_id: p, .. } if p == &pane_id),
        )
        .await
    {
        DaemonEvent::CommandFinished { command_id, .. } => command_id,
        _ => unreachable!(),
    };
    assert_eq!(first_finished_id, first_started_id);

    client
        .send_pty(&pane_id, b"echo incognito_second_marker\n")
        .await;
    let second_started_id = match client
        .wait_for_event(Duration::from_secs(10), |ev| {
            matches!(
                ev,
                DaemonEvent::CommandStarted { pane_id: p, command, .. }
                if p == &pane_id && command.command_text.contains("incognito_second_marker")
            )
        })
        .await
    {
        DaemonEvent::CommandStarted { command, .. } => command.id,
        _ => unreachable!(),
    };
    assert!(
        second_started_id < 0 && second_started_id != first_started_id,
        "second incognito command must get a distinct negative ID (first={first_started_id}, second={second_started_id})"
    );
    let second_finished_id = match client
        .wait_for_event(
            Duration::from_secs(10),
            |ev| matches!(ev, DaemonEvent::CommandFinished { pane_id: p, .. } if p == &pane_id),
        )
        .await
    {
        DaemonEvent::CommandFinished { command_id, .. } => command_id,
        _ => unreachable!(),
    };
    assert_eq!(second_finished_id, second_started_id);

    // Split incognito pane and exit the split cleanly -> must emit SessionLayoutUpdated even in incognito mode.
    let split_pane_id = match client
        .request(ClientRequest::SplitPane {
            session_id: session_id.clone(),
            target_pane_id: pane_id.clone(),
            direction: SplitDirection::Vertical,
            ratio: Some(0.5),
            cwd: Some("/tmp".to_string()),
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::PaneSplit { pane, .. } => pane.pane_id,
        other => panic!("expected PaneSplit in incognito session, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &split_pane_id).await;
    client.send_pty(&split_pane_id, b"exit\n").await;
    let layout_ev = client
        .wait_for_event(Duration::from_secs(10), |ev| {
            matches!(
                ev,
                DaemonEvent::SessionLayoutUpdated { session_id: s, layout, .. }
                if s == &session_id && active_pane_ids(layout) == vec![pane_id.clone()]
            )
        })
        .await;
    assert!(matches!(
        layout_ev,
        DaemonEvent::SessionLayoutUpdated { .. }
    ));

    let close_resp = client
        .request(ClientRequest::CloseSession {
            session_id: session_id.clone(),
            force: false,
        })
        .await;
    assert!(matches!(
        close_resp,
        DaemonResponse::CloseInitiated {
            stack_entry: None,
            undo_grace: None,
            ..
        }
    ));

    drop(client);
    daemon.stop().await;

    let store = Store::open(&db_path).expect("open sqlite store");
    assert!(store
        .list_history_sessions(&HistoryFilter::default())
        .expect("list sessions")
        .is_empty());
    assert!(store
        .inspect_session(&session_id)
        .expect("inspect session")
        .is_none());
    assert!(store.get_pane(&pane_id).expect("get pane").is_none());
    assert!(store
        .search_commands("incognito_secret_marker", 20)
        .expect("search commands")
        .is_empty());
    assert!(store
        .peek_closed_stack(20)
        .expect("peek closed stack")
        .is_empty());
    assert!(store
        .list_crashed_active_sessions()
        .expect("list crashed sessions")
        .is_empty());
}

#[tokio::test]
async fn active_pane_undo_grace_and_same_session_vs_setsid_cleanup() {
    let daemon = TestDaemon::start("termon-e2e-grace").await;
    let db_path = daemon.db_path.clone();
    let setsid_pid_file = daemon._dir.path().join("setsid.pid");
    let same_pid_file = daemon._dir.path().join("same.pid");
    let mut pid_guard = PidGuard::new();

    let mut client = TestClient::connect(&daemon.endpoint).await;
    let resp = client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 100,
            rows: 24,
        })
        .await;

    let (session_id, pane_id) = match resp {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    wait_for_prompt_ready(&client, &pane_id).await;

    let launch_cmd = format!(
        "python3 -c 'import os,sys,time; (os.fork() and os._exit(0)); os.setsid(); open(sys.argv[1],\"w\").write(str(os.getpid())); time.sleep(60)' \"{}\" </dev/null >/dev/null 2>&1 & sleep 60 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; echo JOBS_LAUNCHED\n",
        setsid_pid_file.display(),
        same_pid_file.display()
    );
    client.send_pty(&pane_id, launch_cmd.as_bytes()).await;
    client
        .wait_for_pty_contains(&pane_id, "JOBS_LAUNCHED", Duration::from_secs(10))
        .await;

    let read_pid = |path: &Path| -> Option<i32> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&pid| pid > 1)
    };

    let pid_deadline = Instant::now() + Duration::from_secs(10);
    let (setsid_pid, same_pid) = loop {
        if let (Some(sp), Some(jp)) = (read_pid(&setsid_pid_file), read_pid(&same_pid_file)) {
            if is_pid_alive(sp) && is_pid_alive(jp) {
                break (sp, jp);
            }
        }
        assert!(
            Instant::now() < pid_deadline,
            "timed out waiting for setsid and same-session sleeper PIDs"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    pid_guard.track(setsid_pid);
    pid_guard.track(same_pid);

    // Deleting an active session or active pane from history must be rejected cleanly.
    let del_active_pane = client
        .request(ClientRequest::DeleteHistory {
            target: termon_core::protocol::DeleteHistoryTarget::Pane {
                pane_id: pane_id.clone(),
            },
        })
        .await;
    assert!(
        matches!(del_active_pane, DaemonResponse::Error { ref code, .. } if code == "cannot_delete_active"),
        "expected cannot_delete_active for live pane, got {del_active_pane:?}"
    );
    let del_active_sess = client
        .request(ClientRequest::DeleteHistory {
            target: termon_core::protocol::DeleteHistoryTarget::Session {
                session_id: session_id.clone(),
            },
        })
        .await;
    assert!(
        matches!(del_active_sess, DaemonResponse::Error { ref code, .. } if code == "cannot_delete_active"),
        "expected cannot_delete_active for live session, got {del_active_sess:?}"
    );

    // Close pane -> must enter undo_grace and emit UndoGraceStarted (UndoToast).
    let close_resp = client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: pane_id.clone(),
            force: false,
        })
        .await;
    match close_resp {
        DaemonResponse::CloseInitiated {
            undo_grace: Some(grace),
            ..
        } => {
            assert_eq!(grace.pane_id, pane_id);
            assert_eq!(grace.session_id, session_id);
        }
        other => panic!("expected CloseInitiated with undo_grace, got {other:?}"),
    }

    let ev = client
        .wait_for_event(
            Duration::from_secs(5),
            |ev| matches!(ev, DaemonEvent::UndoGraceStarted { pane_id: p, .. } if p == &pane_id),
        )
        .await;
    assert!(matches!(ev, DaemonEvent::UndoGraceStarted { .. }));

    {
        let store = Store::open(&db_path).expect("open store");
        let pane_rec = store
            .get_pane(&pane_id)
            .expect("get pane")
            .expect("pane exists");
        assert_eq!(pane_rec.state, PaneState::UndoGrace);
    }

    // UndoClose -> must reattach the live PTY without killing either job.
    let undo_resp = client
        .request(ClientRequest::UndoClose { stack_id: None })
        .await;
    match undo_resp {
        DaemonResponse::UndoRestored {
            sessions,
            reattached_pane_ids,
            ..
        } => {
            assert!(reattached_pane_ids.contains(&pane_id));
            assert_eq!(sessions.len(), 1);
            assert!(sessions[0].panes[0].reattached_live);
            assert!(
                sessions[0].panes[0].restored_scrollback.is_some(),
                "live grace reattach must include in-memory scrollback inline"
            );
        }
        other => panic!("expected UndoRestored reattaching live pane, got {other:?}"),
    }

    // Active (live) panes must still reject DeleteHistory.
    let del_active_pane = client
        .request(ClientRequest::DeleteHistory {
            target: termon_core::protocol::DeleteHistoryTarget::Pane {
                pane_id: pane_id.clone(),
            },
        })
        .await;
    assert!(
        matches!(del_active_pane, DaemonResponse::Error { ref code, .. } if code == "cannot_delete_active"),
        "expected cannot_delete_active for active pane, got {del_active_pane:?}"
    );

    client
        .send_pty(&pane_id, b"echo STILL_LIVE_AFTER_UNDO\n")
        .await;
    client
        .wait_for_pty_contains(&pane_id, "STILL_LIVE_AFTER_UNDO", Duration::from_secs(10))
        .await;
    assert!(is_pid_alive(same_pid));
    assert!(is_pid_alive(setsid_pid));

    // Close again -> enters undo_grace -> KillGracePane kills same-session job while keeping setsid alive.
    let close_again = client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: pane_id.clone(),
            force: false,
        })
        .await;
    assert!(matches!(
        close_again,
        DaemonResponse::CloseInitiated {
            undo_grace: Some(_),
            ..
        }
    ));

    let kill_resp = client
        .request(ClientRequest::KillGracePane {
            pane_id: pane_id.clone(),
        })
        .await;
    assert!(matches!(kill_resp, DaemonResponse::Ack));

    let expired_ev = client
        .wait_for_event(Duration::from_secs(5), |ev| {
            matches!(ev, DaemonEvent::UndoGraceExpired { pane_id: p, killed: true, .. } if p == &pane_id)
        })
        .await;
    assert!(matches!(expired_ev, DaemonEvent::UndoGraceExpired { .. }));

    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while is_pid_alive(same_pid) {
        assert!(
            Instant::now() < exit_deadline,
            "same-session sleeper pid {same_pid} did not exit after KillGracePane"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(
        is_pid_alive(setsid_pid),
        "detached setsid sleeper pid {setsid_pid} should remain alive after KillGracePane"
    );

    drop(client);
    daemon.stop().await;
    // pid_guard drops and kills setsid_pid cleanly.
}

#[tokio::test]
async fn multi_session_window_batch_restore_and_deleted_cwd_fallback() {
    let daemon = TestDaemon::start("termon-e2e-batch").await;
    let ephemeral_dir = daemon._dir.path().join("ephemeral_workdir");
    std::fs::create_dir_all(&ephemeral_dir).expect("create ephemeral workdir");

    let mut client = TestClient::connect(&daemon.endpoint).await;

    // Create s1 in ephemeral_dir.
    let s1_resp = client
        .request(ClientRequest::CreateSession {
            cwd: Some(ephemeral_dir.to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await;
    let (s1_id, s1_pane_id) = match s1_resp {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated for s1, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &s1_pane_id).await;

    // Create s2 and split it into 2 panes.
    let s2_resp = client
        .request(ClientRequest::CreateSession {
            cwd: Some("/tmp".to_string()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await;
    let (s2_id, s2_root_pane) = match s2_resp {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated for s2, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &s2_root_pane).await;

    let split_resp = client
        .request(ClientRequest::SplitPane {
            session_id: s2_id.clone(),
            target_pane_id: s2_root_pane.clone(),
            direction: SplitDirection::Vertical,
            ratio: Some(0.6),
            cwd: Some("/tmp".to_string()),
            cols: 80,
            rows: 24,
        })
        .await;
    let s2_split_pane = match split_resp {
        DaemonResponse::PaneSplit { pane, layout, .. } => {
            assert!(matches!(layout, LayoutNode::Split { .. }));
            pane.pane_id
        }
        other => panic!("expected PaneSplit for s2, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &s2_split_pane).await;

    // Close both sessions together as a window batch.
    let batch_resp = client
        .request(ClientRequest::CloseWindowBatch {
            session_ids: vec![s1_id.clone(), s2_id.clone()],
        })
        .await;
    match batch_resp {
        DaemonResponse::WindowBatchClosed {
            stack_entry: Some(entry),
        } => {
            assert_eq!(entry.kind, ClosedKind::SessionBatch);
            assert_eq!(entry.target_ids, vec![s1_id.clone(), s2_id.clone()]);
        }
        other => panic!("expected WindowBatchClosed with stack entry, got {other:?}"),
    }

    // Delete s1's working directory before restore.
    std::fs::remove_dir_all(&ephemeral_dir).expect("delete ephemeral workdir");
    assert!(!ephemeral_dir.exists());

    // UndoClose -> must restore both s1 (with $HOME fallback notice) and s2 (with split layout).
    let undo_resp = client
        .request(ClientRequest::UndoClose { stack_id: None })
        .await;
    let restored_sessions = match undo_resp {
        DaemonResponse::UndoRestored {
            kind: Some(ClosedKind::SessionBatch),
            sessions,
            ..
        } => sessions,
        other => panic!("expected UndoRestored SessionBatch, got {other:?}"),
    };
    assert_eq!(restored_sessions.len(), 2);

    let expected_home = dirs::home_dir()
        .expect("resolve HOME dir")
        .to_string_lossy()
        .into_owned();

    let r1 = restored_sessions
        .iter()
        .find(|s| s.session.id == s1_id)
        .expect("s1 restored");
    assert_eq!(r1.panes.len(), 1);
    assert_eq!(r1.panes[0].pane.cwd, expected_home);
    assert!(
        r1.panes[0].cwd_fallback_notice.is_some(),
        "expected cwd_fallback_notice when original cwd was deleted"
    );

    // Verify s1's restored live shell actually runs in $HOME.
    let r1_pane_id = r1.panes[0].pane.pane_id.clone();
    client
        .send_pty(&r1_pane_id, b"printf 'RESTORED_PWD=%s\\n' \"$PWD\"\n")
        .await;
    client
        .wait_for_pty_contains(
            &r1_pane_id,
            &format!("RESTORED_PWD={expected_home}"),
            Duration::from_secs(10),
        )
        .await;

    let r2 = restored_sessions
        .iter()
        .find(|s| s.session.id == s2_id)
        .expect("s2 restored");
    assert!(
        matches!(
            r2.session.layout,
            LayoutNode::Split {
                direction: SplitDirection::Vertical,
                ..
            }
        ),
        "expected s2 to restore its vertical split layout, got {:?}",
        r2.session.layout
    );
    assert_eq!(active_pane_ids(&r2.session.layout).len(), 2);
    assert_eq!(r2.panes.len(), 2);

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn split_pane_reinsert_fallback_and_grace_reopen_after_session_closed() {
    let daemon = TestDaemon::start("termon-e2e-focus5").await;
    let same_pid_file = daemon._dir.path().join("focus5_same.pid");
    let mut pid_guard = PidGuard::new();
    let mut client = TestClient::connect(&daemon.endpoint).await;

    // Create session S with root pane p1, split p1 -> p2, then split p2 -> p3 (so p3's parent is p2).
    let s_resp = client
        .request(ClientRequest::CreateSession {
            cwd: Some("/tmp".to_string()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 100,
            rows: 24,
        })
        .await;
    let (session_id, p1) = match s_resp {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &p1).await;

    let p2 = match client
        .request(ClientRequest::SplitPane {
            session_id: session_id.clone(),
            target_pane_id: p1.clone(),
            direction: SplitDirection::Vertical,
            ratio: Some(0.5),
            cwd: Some("/tmp".to_string()),
            cols: 100,
            rows: 24,
        })
        .await
    {
        DaemonResponse::PaneSplit { pane, .. } => pane.pane_id,
        other => panic!("expected PaneSplit p2, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &p2).await;

    let p3 = match client
        .request(ClientRequest::SplitPane {
            session_id: session_id.clone(),
            target_pane_id: p2.clone(),
            direction: SplitDirection::Horizontal,
            ratio: Some(0.5),
            cwd: Some("/tmp".to_string()),
            cols: 100,
            rows: 24,
        })
        .await
    {
        DaemonResponse::PaneSplit { pane, .. } => pane.pane_id,
        other => panic!("expected PaneSplit p3, got {other:?}"),
    };
    wait_for_prompt_ready(&client, &p3).await;

    // Part A: Close p3, then close its parent p2; only p1 stays focused.
    let p3_stack_id = match client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: p3.clone(),
            force: false,
        })
        .await
    {
        DaemonResponse::CloseInitiated {
            stack_entry: Some(entry),
            session_closed: false,
            ..
        } => entry.id,
        other => panic!("expected CloseInitiated for p3, got {other:?}"),
    };

    let close_p2 = client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: p2.clone(),
            force: false,
        })
        .await;
    assert!(matches!(
        close_p2,
        DaemonResponse::CloseInitiated {
            session_closed: false,
            ..
        }
    ));

    // UndoClose p3 while its parent p2 is closed -> must fall back to splitting focused pane p1.
    let undo_p3 = client
        .request(ClientRequest::UndoClose {
            stack_id: Some(p3_stack_id),
        })
        .await;
    match undo_p3 {
        DaemonResponse::UndoRestored {
            kind: Some(ClosedKind::Pane),
            sessions,
            ..
        } => {
            assert_eq!(sessions.len(), 1);
            let layout = &sessions[0].session.layout;
            assert!(
                matches!(
                    layout,
                    LayoutNode::Split {
                        direction: SplitDirection::Horizontal,
                        ..
                    }
                ),
                "expected fallback Horizontal split against focused pane p1, got {layout:?}"
            );
            assert_eq!(active_pane_ids(layout), vec![p1.clone(), p3.clone()]);
        }
        other => panic!("expected UndoRestored for p3 fallback reinsert, got {other:?}"),
    }
    wait_for_prompt_ready(&client, &p3).await;

    // Part B: Launch active job in p3, close p3 into undo_grace, then close remaining pane p1 so
    // the session closes while p3 is still in grace_pool.
    let job_cmd = format!(
        "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; echo FOCUS5_JOB_UP\n",
        same_pid_file.display()
    );
    client.send_pty(&p3, job_cmd.as_bytes()).await;
    client
        .wait_for_pty_contains(&p3, "FOCUS5_JOB_UP", Duration::from_secs(10))
        .await;

    let pid_deadline = Instant::now() + Duration::from_secs(10);
    let sleeper_pid = loop {
        if let Some(pid) = std::fs::read_to_string(&same_pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&pid| pid > 1 && is_pid_alive(pid))
        {
            break pid;
        }
        assert!(
            Instant::now() < pid_deadline,
            "timed out waiting for focus5 sleeper PID"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    pid_guard.track(sleeper_pid);

    let grace_stack_id = match client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: p3.clone(),
            force: false,
        })
        .await
    {
        DaemonResponse::CloseInitiated {
            undo_grace: Some(grace),
            stack_entry: Some(entry),
            session_closed: false,
            ..
        } => {
            assert_eq!(grace.pane_id, p3);
            entry.id
        }
        other => panic!("expected CloseInitiated with undo_grace for p3, got {other:?}"),
    };

    // Repeated ClosePane on an already-grace pane must be rejected cleanly.
    let dup_close = client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: p3.clone(),
            force: false,
        })
        .await;
    assert!(matches!(
        dup_close,
        DaemonResponse::Error { ref code, .. } if code == "already_in_undo_grace"
    ));

    // Close the last remaining active pane (p1) so the session closes while p3 is still in grace.
    let close_p1 = client
        .request(ClientRequest::ClosePane {
            session_id: session_id.clone(),
            pane_id: p1.clone(),
            force: false,
        })
        .await;
    assert!(matches!(
        close_p1,
        DaemonResponse::CloseInitiated {
            session_closed: true,
            undo_grace: None,
            ..
        }
    ));

    // UndoClose p3 from live grace pool after its session was closed -> must reopen session cleanly
    // with LayoutNode::leaf(p3) and reattach the live PTY!
    let reopen_resp = client
        .request(ClientRequest::UndoClose {
            stack_id: Some(grace_stack_id),
        })
        .await;
    match reopen_resp {
        DaemonResponse::UndoRestored {
            kind: Some(ClosedKind::Pane),
            sessions,
            reattached_pane_ids,
        } => {
            assert_eq!(reattached_pane_ids, vec![p3.clone()]);
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].session.layout, LayoutNode::leaf(p3.clone()));
            assert!(sessions[0].panes[0].reattached_live);
        }
        other => panic!("expected UndoRestored reopening session with live p3, got {other:?}"),
    }

    client.send_pty(&p3, b"echo LIVE_REOPEN_OK\n").await;
    client
        .wait_for_pty_contains(&p3, "LIVE_REOPEN_OK", Duration::from_secs(10))
        .await;

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn window_batch_close_preserves_active_process_in_undo_grace_and_reattaches_live() {
    let daemon = TestDaemon::start("termon-e2e-batch-grace").await;
    let mut client = TestClient::connect(&daemon.endpoint).await;
    let dir_a = daemon._dir.path().join("proj-active");
    let dir_b = daemon._dir.path().join("proj-idle");
    let pid_file = daemon._dir.path().join("child.pid");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    // Session A: active foreground process (`sleep 30`)
    let (sess_a, pane_a) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(dir_a.to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated for A, got {other:?}"),
    };

    // Session B: idle shell
    let (sess_b, pane_b) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(dir_b.to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated for B, got {other:?}"),
    };

    wait_for_prompt_ready(&client, &pane_a).await;
    wait_for_prompt_ready(&client, &pane_b).await;

    // Start a real long-running job inside Session A and record its PID.
    // Note: keep a space after `$!` so interactive macOS bash 3.2 does not trigger `!` history expansion.
    let mut pid_guard = PidGuard::new();
    let launch_cmd = format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; echo LIVE_CHILD_READY\n",
        pid_file.display()
    );
    client.send_pty(&pane_a, launch_cmd.as_bytes()).await;
    client
        .wait_for_pty_contains(&pane_a, "LIVE_CHILD_READY", Duration::from_secs(10))
        .await;

    let pid_deadline = Instant::now() + Duration::from_secs(10);
    let child_pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&pid| pid > 1)
        {
            if is_pid_alive(pid) {
                break pid;
            }
        }
        assert!(
            Instant::now() < pid_deadline,
            "timed out waiting for live child PID"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    pid_guard.track(child_pid);

    // Ensure Session B is ready and idle.
    client.send_pty(&pane_b, b"echo IDLE_READY\n").await;
    client
        .wait_for_pty_contains(&pane_b, "IDLE_READY", Duration::from_secs(10))
        .await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Close the whole window as a batch (Close & Save).
    let batch_stack_id = match client
        .request(ClientRequest::CloseWindowBatch {
            session_ids: vec![sess_a.clone(), sess_b.clone()],
        })
        .await
    {
        DaemonResponse::WindowBatchClosed {
            stack_entry: Some(entry),
        } => {
            assert_eq!(entry.kind, ClosedKind::SessionBatch);
            assert_eq!(entry.target_ids, vec![sess_a.clone(), sess_b.clone()]);
            entry.id
        }
        other => panic!("expected WindowBatchClosed with stack entry, got {other:?}"),
    };

    // Active session A must be in UndoGrace (`Closing`) with its child process STILL ALIVE!
    assert!(
        is_pid_alive(child_pid),
        "CloseWindowBatch must keep active child PID {child_pid} alive during Undo Grace"
    );
    let insp_a = match client
        .request(ClientRequest::InspectSession {
            session_id: sess_a.clone(),
        })
        .await
    {
        DaemonResponse::SessionInspection {
            inspection: Some(i),
        } => i,
        other => panic!("expected SessionInspection for A, got {other:?}"),
    };
    assert_eq!(insp_a.session.state, SessionState::UndoGrace);
    assert_eq!(insp_a.panes[0].state, PaneState::UndoGrace);

    // Idle session B must be Closed immediately (zero wasted RAM).
    let insp_b = match client
        .request(ClientRequest::InspectSession {
            session_id: sess_b.clone(),
        })
        .await
    {
        DaemonResponse::SessionInspection {
            inspection: Some(i),
        } => i,
        other => panic!("expected SessionInspection for B, got {other:?}"),
    };
    assert_eq!(insp_b.session.state, SessionState::Closed);
    assert_eq!(insp_b.panes[0].state, PaneState::Closed);

    // Reopen Termon within the grace window -> RestoreBatch must reattach Session A LIVE
    // (same running child PID, zero interruption!) and cold-restore idle Session B.
    let restored = match client
        .request(ClientRequest::RestoreBatch {
            stack_id: Some(batch_stack_id),
            session_ids: Vec::new(),
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => sessions,
        other => panic!("expected SessionsRestored, got {other:?}"),
    };
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].session.id, sess_a);
    assert!(
        restored[0].panes[0].reattached_live,
        "Session A must reattach live from Undo Grace"
    );
    assert!(
        restored[0].panes[0]
            .restored_scrollback
            .as_deref()
            .unwrap_or("")
            .contains("LIVE_CHILD_READY"),
        "live reattached Session A must carry its in-memory scrollback"
    );
    assert!(
        is_pid_alive(child_pid),
        "child PID {child_pid} must still be running uninterrupted after RestoreBatch"
    );

    assert_eq!(restored[1].session.id, sess_b);
    assert!(
        !restored[1].panes[0].reattached_live,
        "idle Session B was closed immediately and cold-restores cleanly"
    );

    // Clean up child process before stopping daemon.
    client
        .send_pty(&pane_a, b"\x03kill $SPID 2>/dev/null; exit\n")
        .await;
    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn crash_recovery_resumes_agy_and_claude_and_reconciles_history() {
    use termon_core::db::HistoryStatusFilter;
    use termon_core::resume::ResumeKind;

    let dir = TempDirGuard::new("e2e-crash-ai-resume");
    let db_path = dir.path().join("termon.db");
    let config_path = dir.path().join("config.toml");

    // Seed two crashed sessions in SQLite as if `termond` was SIGKILLed / OOM-killed while
    // `agy` and `claude` were running (with `last_fg_cmd = None` and unfinished command rows).
    {
        let store = Store::open(&db_path).expect("open seed store");
        let now = 1_796_970_000_000_i64;
        let cwd = dir.path().to_string_lossy().into_owned();

        store
            .create_session(
                "crashed-sess-agy",
                "agy project",
                &LayoutNode::leaf("crashed-pane-agy"),
                Some("crashed-pane-agy"),
                now - 60_000,
            )
            .expect("seed agy session");
        store
            .create_pane(
                "crashed-pane-agy",
                "crashed-sess-agy",
                None,
                None,
                None,
                "/bin/sh",
                &cwd,
                now - 60_000,
            )
            .expect("seed agy pane");
        store
            .insert_command_start(
                "crashed-pane-agy",
                "crashed-sess-agy",
                &cwd,
                "cd /tmp && agy --resume 11111111-2222-3333-4444-555555555555",
                now - 30_000,
                Some(1),
            )
            .expect("seed unfinished agy command");

        store
            .create_session(
                "crashed-sess-claude",
                "claude project",
                &LayoutNode::leaf("crashed-pane-claude"),
                Some("crashed-pane-claude"),
                now - 50_000,
            )
            .expect("seed claude session");
        store
            .create_pane(
                "crashed-pane-claude",
                "crashed-sess-claude",
                None,
                None,
                None,
                "/bin/sh",
                &cwd,
                now - 50_000,
            )
            .expect("seed claude pane");
        store
            .insert_command_start(
                "crashed-pane-claude",
                "crashed-sess-claude",
                &cwd,
                "claude --resume aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                now - 20_000,
                Some(1),
            )
            .expect("seed unfinished claude command");
    }

    // Boot a fresh daemon against the crashed DB.
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let socket_path = PathBuf::from(format!("/tmp/tm-crash-{short_id}.sock"));
    let endpoint = socket_path.to_string_lossy().into_owned();
    let _socket_guard = SocketFileGuard(socket_path);

    let server = DaemonServer::bind(&endpoint, &db_path, &config_path)
        .await
        .expect("bind crash recovery daemon");
    let shutdown = server.shutdown_handle();
    let server_task = tokio::spawn(async move {
        server.run().await.expect("daemon run");
    });

    let mut client = TestClient::connect(&endpoint).await;

    // 1. CheckCrashedSessions must report both crashed sessions.
    let crashed = match client.request(ClientRequest::CheckCrashedSessions).await {
        DaemonResponse::CrashedSessions { sessions } => sessions,
        other => panic!("expected CrashedSessions, got {other:?}"),
    };
    assert_eq!(crashed.len(), 2);

    // 2. ListHistory must NOT falsely display dead crashed sessions as "Open"!
    let open_history = match client
        .request(ClientRequest::ListHistory {
            filter: HistoryFilter {
                status: HistoryStatusFilter::Open,
                ..Default::default()
            },
        })
        .await
    {
        DaemonResponse::HistoryList { sessions } => sessions,
        other => panic!("expected HistoryList, got {other:?}"),
    };
    assert!(
        open_history.is_empty(),
        "crashed non-live sessions must not show up under Open filter: {open_history:?}"
    );

    let all_history = match client
        .request(ClientRequest::ListHistory {
            filter: HistoryFilter::default(),
        })
        .await
    {
        DaemonResponse::HistoryList { sessions } => sessions,
        other => panic!("expected HistoryList, got {other:?}"),
    };
    assert_eq!(all_history.len(), 2);
    assert!(
        all_history
            .iter()
            .all(|s| s.session.state == SessionState::Closed && s.active_pane_count == 0),
        "crashed non-live sessions must be reconciled to Closed in History"
    );

    // 3. RestoreCrashedSessions for the `agy` tab must recover its exact `--resume <id>` command!
    let restored = match client
        .request(ClientRequest::RestoreCrashedSessions {
            session_ids: vec!["crashed-sess-agy".to_string()],
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => sessions,
        other => panic!("expected SessionsRestored, got {other:?}"),
    };
    assert_eq!(restored.len(), 1);
    let agy_resume = restored[0].panes[0]
        .smart_resume
        .as_ref()
        .expect("expected smart_resume for crashed agy tab");
    assert_eq!(agy_resume.command, "agy");
    assert_eq!(agy_resume.kind, ResumeKind::Relaunch);
    assert_eq!(
        agy_resume.suggested_command,
        "agy --resume 11111111-2222-3333-4444-555555555555"
    );

    // Interrupted command row must now have `ended_at` set and `was_fg_at_close == true`.
    let insp_agy = match client
        .request(ClientRequest::InspectSession {
            session_id: "crashed-sess-agy".to_string(),
        })
        .await
    {
        DaemonResponse::SessionInspection {
            inspection: Some(i),
        } => i,
        other => panic!("expected SessionInspection, got {other:?}"),
    };
    assert_eq!(insp_agy.session.state, SessionState::Active);
    let orig_cmd = insp_agy
        .commands
        .iter()
        .find(|c| {
            c.command_text
                .contains("11111111-2222-3333-4444-555555555555")
        })
        .expect("original agy command present");
    assert!(
        orig_cmd.ended_at.is_some(),
        "crashed command should be marked ended on startup recovery"
    );
    assert!(orig_cmd.was_fg_at_close);

    // 4. DismissCrashedSessions on the remaining `claude` tab clears the crash banner while
    //    preserving `last_fg_cmd`/`last_fg_argv` so reopening it later from History still auto-resumes!
    match client
        .request(ClientRequest::DismissCrashedSessions {
            session_ids: vec!["crashed-sess-claude".to_string()],
        })
        .await
    {
        DaemonResponse::Ack => {}
        other => panic!("expected Ack for DismissCrashedSessions, got {other:?}"),
    }

    let remaining_crashed = match client.request(ClientRequest::CheckCrashedSessions).await {
        DaemonResponse::CrashedSessions { sessions } => sessions,
        other => panic!("expected CrashedSessions, got {other:?}"),
    };
    assert!(remaining_crashed.is_empty());

    let reopened_claude = match client
        .request(ClientRequest::RestoreSession {
            session_id: "crashed-sess-claude".to_string(),
            cwd_override: None,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => sessions,
        other => panic!("expected SessionsRestored for claude, got {other:?}"),
    };
    let claude_resume = reopened_claude[0].panes[0]
        .smart_resume
        .as_ref()
        .expect("expected smart_resume when reopening dismissed crashed claude tab");
    assert_eq!(claude_resume.command, "claude");
    assert_eq!(
        claude_resume.suggested_command,
        "claude --resume aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
    );

    drop(client);
    shutdown.shutdown();
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("daemon shutdown")
        .expect("daemon task ok");
}

#[tokio::test]
async fn reopening_session_from_history_clears_closed_stack_and_prevents_duplicate_restore() {
    let daemon = TestDaemon::start("e2e-no-dup-restore").await;
    let mut client = TestClient::connect(&daemon.endpoint).await;

    let session_id = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("/bin/sh".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => session.session.id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    // Close the session -> creates a closed_stack entry.
    let stack_id = match client
        .request(ClientRequest::CloseSession {
            session_id: session_id.clone(),
            force: true,
        })
        .await
    {
        DaemonResponse::CloseInitiated {
            stack_entry: Some(entry),
            ..
        } => entry.id,
        other => panic!("expected CloseInitiated with stack_entry, got {other:?}"),
    };

    // Reopen directly via RestoreSession (History reopen, NOT UndoClose).
    match client
        .request(ClientRequest::RestoreSession {
            session_id: session_id.clone(),
            cwd_override: None,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => {
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].session.id, session_id);
        }
        other => panic!("expected SessionsRestored, got {other:?}"),
    }

    // PeekClosedStack must NOT still list the now-active session.
    match client
        .request(ClientRequest::PeekClosedStack { limit: 20 })
        .await
    {
        DaemonResponse::ClosedStack { entries } => {
            assert!(
                entries.is_empty(),
                "reopened session must not linger in closed_stack: {entries:?}"
            );
        }
        other => panic!("expected ClosedStack, got {other:?}"),
    }

    // UndoClose (Ctrl+Shift+T) must NOT re-return the already-open session.
    match client
        .request(ClientRequest::UndoClose { stack_id: None })
        .await
    {
        DaemonResponse::UndoRestored { sessions, .. } => {
            assert!(
                sessions.is_empty(),
                "UndoClose must not duplicate an already-open session: {sessions:?}"
            );
        }
        other => panic!("expected UndoRestored, got {other:?}"),
    }

    // RestoreBatch with the old stack_id (or explicit session_id) must NOT duplicate the live session.
    match client
        .request(ClientRequest::RestoreBatch {
            stack_id: Some(stack_id),
            session_ids: Vec::new(),
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => {
            assert!(
                sessions.is_empty(),
                "RestoreBatch must not duplicate an already-open session: {sessions:?}"
            );
        }
        other => panic!("expected SessionsRestored, got {other:?}"),
    }

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn undo_grace_timer_expiration_marks_pane_and_session_closed_and_kills_child() {
    let daemon = TestDaemon::start("e2e-grace-timer-expire").await;
    let mut client = TestClient::connect(&daemon.endpoint).await;

    // Set a short 1-second Undo Grace period so the timer expires naturally in this test.
    let mut cfg = match client.request(ClientRequest::GetConfig).await {
        DaemonResponse::Config { config } => config,
        other => panic!("expected Config, got {other:?}"),
    };
    cfg.undo_grace_secs = 1;
    match client
        .request(ClientRequest::UpdateConfig { config: cfg })
        .await
    {
        DaemonResponse::Config { .. } => {}
        other => panic!("expected Config, got {other:?}"),
    }

    let (session_id, pane_id) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    wait_for_prompt_ready(&client, &pane_id).await;

    let pid_file = daemon._dir.path().join("grace_expire_child.pid");
    let mut pids = PidGuard::new();
    client
        .send_pty(
            &pane_id,
            format!(
                "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; echo GRACE_EXP_READY\n",
                pid_file.display()
            )
            .as_bytes(),
        )
        .await;
    client
        .wait_for_pty_contains(&pane_id, "GRACE_EXP_READY", Duration::from_secs(10))
        .await;
    let child_pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("read child pid")
        .trim()
        .parse()
        .expect("parse child pid");
    pids.track(child_pid);
    assert!(is_pid_alive(child_pid));

    // Close the session -> enters 1s Undo Grace.
    match client
        .request(ClientRequest::CloseSession {
            session_id: session_id.clone(),
            force: false,
        })
        .await
    {
        DaemonResponse::CloseInitiated {
            undo_grace: Some(_),
            ..
        } => {}
        other => panic!("expected CloseInitiated with undo_grace, got {other:?}"),
    }

    // Wait for `UndoGraceExpired` emitted strictly after PTY teardown and SQLite `Closed` commit!
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(
            !rem.is_zero(),
            "timed out waiting for natural UndoGraceExpired event"
        );
        match tokio::time::timeout(rem, client.events_rx.recv()).await {
            Ok(Some(DaemonEvent::UndoGraceExpired {
                session_id: ev_sid,
                pane_id: ev_pid,
                killed,
            })) if ev_sid == session_id && ev_pid == pane_id => {
                assert!(killed, "expired grace timer should report killed=true");
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => panic!("daemon event stream closed unexpectedly"),
            Err(_) => panic!("timed out waiting for natural UndoGraceExpired event"),
        }
    }

    assert!(
        !is_pid_alive(child_pid),
        "child PID {child_pid} must be terminated when natural grace timer expires"
    );

    // Verify SQLite directly (not just in-memory reconciliation) has state='closed'.
    let store = Store::open(&daemon.db_path).expect("open db");
    let insp = store
        .inspect_session(&session_id)
        .expect("inspect db")
        .expect("session exists");
    assert_eq!(
        insp.session.state,
        SessionState::Closed,
        "DB session state must be Closed after natural grace timer expiry"
    );
    assert_eq!(
        insp.panes[0].state,
        PaneState::Closed,
        "DB pane state must be Closed after natural grace timer expiry"
    );

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn multi_container_local_sessions_undo_grace_and_independent_relaunch() {
    let daemon = TestDaemon::start("e2e-multi-container").await;
    let mut client = TestClient::connect(&daemon.endpoint).await;

    let mut cfg = match client.request(ClientRequest::GetConfig).await {
        DaemonResponse::Config { config } => config,
        other => panic!("expected Config, got {other:?}"),
    };
    cfg.undo_grace_secs = 1;
    match client
        .request(ClientRequest::UpdateConfig { config: cfg })
        .await
    {
        DaemonResponse::Config { .. } => {}
        other => panic!("expected Config, got {other:?}"),
    }

    // Create a local executable `docker` shim so we run TWO real parallel `docker exec` processes.
    let bin_dir = daemon._dir.path().join("fake-bin");
    std::fs::create_dir_all(&bin_dir).expect("create fake-bin");
    let fake_docker = bin_dir.join("docker");
    std::fs::write(&fake_docker, "#!/bin/sh\nread _\n").expect("write fake docker");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_docker, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake docker");
    }

    // Tab 1: local container `web-api`
    let (sess1_id, pane1_id) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated for Tab 1, got {other:?}"),
    };

    // Tab 2: local container `postgres-db` (stays open the entire time!)
    let (_sess2_id, pane2_id) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated for Tab 2, got {other:?}"),
    };

    wait_for_prompt_ready(&client, &pane1_id).await;
    wait_for_prompt_ready(&client, &pane2_id).await;

    let bin_str = bin_dir.to_string_lossy().into_owned();
    client
        .send_pty(
            &pane1_id,
            format!("export PATH=\"{bin_str}:$PATH\"\ndocker exec -it web-api bash\n").as_bytes(),
        )
        .await;
    client
        .send_pty(
            &pane2_id,
            format!("export PATH=\"{bin_str}:$PATH\"\ndocker exec -it postgres-db sh\n").as_bytes(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(700)).await;

    // Phase 1: Close Tab 1 -> enters Undo Grace -> UndoClose snaps the EXACT live process back!
    match client
        .request(ClientRequest::CloseSession {
            session_id: sess1_id.clone(),
            force: false,
        })
        .await
    {
        DaemonResponse::CloseInitiated {
            undo_grace: Some(_),
            ..
        } => {}
        other => panic!("expected CloseInitiated with undo_grace, got {other:?}"),
    }

    match client
        .request(ClientRequest::UndoClose { stack_id: None })
        .await
    {
        DaemonResponse::UndoRestored {
            sessions,
            reattached_pane_ids,
            ..
        } => {
            assert_eq!(sessions.len(), 1);
            assert!(
                sessions[0].panes[0].reattached_live,
                "Tab 1 docker shell should reattach live inside Undo Grace"
            );
            assert!(reattached_pane_ids.contains(&pane1_id));
        }
        other => panic!("expected UndoRestored live reattach, got {other:?}"),
    }

    // Phase 2: Close Tab 1 again and let Undo Grace expire while Tab 2 is STILL running `docker`.
    match client
        .request(ClientRequest::CloseSession {
            session_id: sess1_id.clone(),
            force: false,
        })
        .await
    {
        DaemonResponse::CloseInitiated {
            undo_grace: Some(_),
            ..
        } => {}
        other => panic!("expected second CloseInitiated with undo_grace, got {other:?}"),
    }

    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for UndoGraceExpired");
        match tokio::time::timeout(rem, client.events_rx.recv()).await {
            Ok(Some(DaemonEvent::UndoGraceExpired {
                session_id: ev_sid,
                pane_id: ev_pid,
                ..
            })) if ev_sid == sess1_id && ev_pid == pane1_id => break,
            Ok(Some(_)) => continue,
            other => panic!("unexpected event waiting for UndoGraceExpired: {other:?}"),
        }
    }

    // Reopen Tab 1 from History while Tab 2's `docker` process is STILL running!
    // Must suggest ResumeKind::Relaunch with `docker exec -it web-api bash` (NOT AlreadyRunning).
    match client
        .request(ClientRequest::RestoreSession {
            session_id: sess1_id.clone(),
            cwd_override: None,
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => {
            assert_eq!(sessions.len(), 1);
            let resume = sessions[0].panes[0]
                .smart_resume
                .as_ref()
                .expect("expected smart_resume for closed docker session");
            assert_eq!(
                resume.kind,
                termon_core::resume::ResumeKind::Relaunch,
                "Tab 1 must offer Relaunch even while Tab 2 is running another docker container"
            );
            assert!(
                resume.suggested_command.contains("docker")
                    && resume.suggested_command.contains("web-api"),
                "expected exact container resume command, got: {}",
                resume.suggested_command
            );
        }
        other => panic!("expected SessionsRestored for Tab 1, got {other:?}"),
    }

    drop(client);
    daemon.stop().await;
}
