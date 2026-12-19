#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use termon_core::db::{HistoryFilter, HistoryStatusFilter, SessionState, Store};
use termon_core::layout::LayoutNode;
use termon_core::protocol::{
    encode_client_message, encode_frame, try_decode_frame, ClientMessage, ClientRequest,
    DaemonEvent, DaemonMessage, DaemonResponse, Frame,
};
use termon_core::resume::{suggest_resume_for_shell, ResumeKind, ShellSyntax};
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
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type PtyOutputLog = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

struct WinTestClient {
    stream: Arc<interprocess::local_socket::tokio::Stream>,
    next_request_id: u64,
    responses_rx: mpsc::UnboundedReceiver<(u64, DaemonResponse)>,
    events_rx: mpsc::UnboundedReceiver<DaemonEvent>,
    pty_output: PtyOutputLog,
    reader_task: tokio::task::JoinHandle<()>,
}

impl WinTestClient {
    async fn connect(endpoint: &str) -> Self {
        let stream = Arc::new(connect_ipc(endpoint).await.expect("connect to Windows IPC"));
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

    async fn request(&mut self, request: ClientRequest) -> DaemonResponse {
        let req_id = self.next_request_id;
        self.next_request_id += 1;
        let wire =
            encode_client_message(&ClientMessage::new(req_id, request)).expect("encode request");
        (&*self.stream)
            .write_all(&wire)
            .await
            .expect("write request");

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for response {req_id}"
            );
            let (id, resp) = tokio::time::timeout(remaining, self.responses_rx.recv())
                .await
                .expect("response timeout")
                .expect("daemon closed connection");
            if id == req_id {
                return resp;
            }
        }
    }

    async fn send_pty(&self, pane_id: &str, data: &[u8]) {
        let wire = encode_frame(&Frame::PtyData {
            pane_id: pane_id.to_string(),
            data: data.to_vec(),
        })
        .expect("encode pty frame");
        (&*self.stream)
            .write_all(&wire)
            .await
            .expect("write pty data");
    }

    async fn collect_pty_text(&self, pane_id: &str) -> String {
        let log = self.pty_output.lock().await;
        let mut bytes = Vec::new();
        for (pid, chunk) in log.iter() {
            if pid == pane_id {
                bytes.extend_from_slice(chunk);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn wait_for_pty_contains(&self, pane_id: &str, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let text = self.collect_pty_text(pane_id).await;
            if text.contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for `{needle}` in Windows ConPTY output for `{pane_id}`; got:\n{text}"
            );
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }

    async fn wait_for_pane_exited(
        &mut self,
        target_session_id: &str,
        target_pane_id: &str,
        timeout: Duration,
    ) -> Option<i32> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for PaneExited on `{target_pane_id}`"
            );
            let ev = tokio::time::timeout(remaining, self.events_rx.recv())
                .await
                .expect("timed out waiting for daemon event")
                .expect("daemon closed event stream");
            if let DaemonEvent::PaneExited {
                session_id,
                pane_id,
                exit_code,
            } = ev
            {
                if session_id == target_session_id && pane_id == target_pane_id {
                    return exit_code;
                }
            }
        }
    }
}

impl Drop for WinTestClient {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

struct WinTestDaemon {
    _dir: TempDirGuard,
    endpoint: String,
    shutdown: ShutdownHandle,
    server_task: tokio::task::JoinHandle<()>,
}

impl WinTestDaemon {
    async fn start(prefix: &str) -> Self {
        let dir = TempDirGuard::new(prefix);
        let endpoint = format!("termon-win-e2e-{}", uuid::Uuid::new_v4().simple());
        let db_path = dir.path().join("termon.db");
        let config_path = dir.path().join("config.toml");

        let server = DaemonServer::bind(&endpoint, &db_path, &config_path)
            .await
            .expect("bind Windows DaemonServer");
        let shutdown = server.shutdown_handle();
        let server_task = tokio::spawn(async move {
            server.run().await.expect("DaemonServer exited with error");
        });

        Self {
            _dir: dir,
            endpoint,
            shutdown,
            server_task,
        }
    }

    async fn stop(self) {
        self.shutdown.shutdown();
        tokio::time::timeout(Duration::from_secs(15), self.server_task)
            .await
            .expect("timed out waiting for Windows daemon shutdown")
            .expect("daemon task panicked");
    }
}

#[tokio::test]
async fn windows_conpty_powershell_hooks_interactive_input_and_idle_close() {
    let daemon = WinTestDaemon::start("win-e2e-conpty").await;
    let mut client = WinTestClient::connect(&daemon.endpoint).await;

    let (session_id, pane_id) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("powershell.exe".to_string()),
            incognito: false,
            cols: 120,
            rows: 30,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    // ConPTY startup DSR (`\x1b[6n`) must be answered automatically by `termond` so PowerShell
    // boots cleanly without deadlocking, loads `pwsh-init.ps1` via `-ExecutionPolicy Bypass`,
    // and presents a live prompt.
    client
        .wait_for_pty_contains(&pane_id, "> ", Duration::from_secs(25))
        .await;
    let boot_output = client.collect_pty_text(&pane_id).await;
    assert!(
        !boot_output.contains("running scripts is disabled"),
        "pwsh-init.ps1 must not be blocked by PowerShell ExecutionPolicy:\n{boot_output}"
    );
    assert!(
        !boot_output.contains("\x1b[6n"),
        "termond must strip ConPTY startup DSR probe before forwarding output to clients:\n{boot_output:?}"
    );

    // Send a standard command terminated with CR (`\r`) and verify BOTH stdin/stdout and that
    // `pwsh-init.ps1` actually initialized (`$global:__TermonHooked == True`).
    client
        .send_pty(
            &pane_id,
            b"Write-Output (\"TERMON_\" + \"WIN_OK_\" + $global:__TermonHooked)\r",
        )
        .await;
    client
        .wait_for_pty_contains(&pane_id, "TERMON_WIN_OK_True", Duration::from_secs(15))
        .await;

    // Launch an interactive console prompt and verify stdin typing reaches it cleanly.
    client
        .send_pty(
            &pane_id,
            b"$ans = Read-Host 'WIN_PROMPT'; Write-Output \"ECHO:$ans\"\r",
        )
        .await;
    client
        .wait_for_pty_contains(&pane_id, "WIN_PROMPT:", Duration::from_secs(15))
        .await;
    client.send_pty(&pane_id, b"typed_in_conpty\r").await;
    client
        .wait_for_pty_contains(&pane_id, "ECHO:typed_in_conpty", Duration::from_secs(15))
        .await;

    // Verify a PowerShell ParserError (e.g. invalid syntax) is recorded with a non-zero exit code
    // rather than `0`, and that History folder_trail stays cleanly deduplicated to 1 entry.
    client
        .send_pty(&pane_id, b"'C:\\nonexistent.exe' --bad-flag\r")
        .await;
    client
        .wait_for_pty_contains(&pane_id, "ParserError", Duration::from_secs(15))
        .await;
    // Run one more simple command so PowerShell emits OSC 133;D for the failed command.
    client
        .send_pty(&pane_id, b"Write-Output 'AFTER_PARSE_ERR'\r")
        .await;
    client
        .wait_for_pty_contains(&pane_id, "AFTER_PARSE_ERR", Duration::from_secs(15))
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let inspection = match client
        .request(ClientRequest::InspectSession {
            session_id: session_id.clone(),
        })
        .await
    {
        DaemonResponse::SessionInspection { inspection } => {
            inspection.expect("expected session inspection")
        }
        other => panic!("expected SessionInspection, got {other:?}"),
    };
    let parse_err_cmd = inspection
        .commands
        .iter()
        .find(|c| c.command_text.contains("--bad-flag"))
        .expect("expected recorded ParserError command");
    assert_ne!(
        parse_err_cmd.exit_code,
        Some(0),
        "PowerShell ParserError must NOT be recorded with exit code 0: {parse_err_cmd:?}"
    );
    assert_eq!(
        inspection.folder_visits.len(),
        1,
        "staying in one Windows folder must produce exactly 1 folder_visit, got: {:?}",
        inspection.folder_visits
    );

    // Wait briefly for prompt return, then verify closing an idle PowerShell tab does NOT
    // falsely enter Undo Grace due to `conhost.exe` / `OpenConsole.exe` helper processes.
    tokio::time::sleep(Duration::from_millis(500)).await;
    match client
        .request(ClientRequest::CloseSession {
            session_id: session_id.clone(),
            force: false,
        })
        .await
    {
        DaemonResponse::CloseInitiated { undo_grace, .. } => {
            assert!(
                undo_grace.is_none(),
                "idle Windows PowerShell tab must close immediately without Undo Grace, got {undo_grace:?}"
            );
        }
        other => panic!("expected CloseInitiated, got {other:?}"),
    }

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn windows_crash_recovery_resumes_agy_and_reconciles_history() {
    let dir = TempDirGuard::new("win-e2e-crash");
    let db_path = dir.path().join("termon.db");
    let config_path = dir.path().join("config.toml");

    {
        let store = Store::open(&db_path).expect("open seed store");
        let now = 1_796_970_000_000_i64;
        let cwd = dir.path().to_string_lossy().into_owned();

        store
            .create_session(
                "win-crashed-agy",
                "agy windows project",
                &LayoutNode::leaf("win-pane-agy"),
                Some("win-pane-agy"),
                now - 60_000,
            )
            .expect("seed session");
        store
            .create_pane(
                "win-pane-agy",
                "win-crashed-agy",
                None,
                None,
                None,
                "cmd.exe",
                &cwd,
                now - 60_000,
            )
            .expect("seed pane");
        store
            .insert_command_start(
                "win-pane-agy",
                "win-crashed-agy",
                &cwd,
                "agy --resume 11111111-2222-3333-4444-555555555555",
                now - 30_000,
                Some(1),
            )
            .expect("seed unfinished agy command");
    }

    let endpoint = format!("termon-win-crash-{}", uuid::Uuid::new_v4().simple());
    let server = DaemonServer::bind(&endpoint, &db_path, &config_path)
        .await
        .expect("bind Windows crash recovery server");
    let shutdown = server.shutdown_handle();
    let server_task = tokio::spawn(async move {
        server.run().await.expect("daemon run");
    });

    let mut client = WinTestClient::connect(&endpoint).await;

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
    assert!(open_history.is_empty());

    let crashed = match client.request(ClientRequest::CheckCrashedSessions).await {
        DaemonResponse::CrashedSessions { sessions } => sessions,
        other => panic!("expected CrashedSessions, got {other:?}"),
    };
    assert_eq!(crashed.len(), 1);
    assert_eq!(crashed[0].id, "win-crashed-agy");

    let restored = match client
        .request(ClientRequest::RestoreCrashedSessions {
            session_ids: vec!["win-crashed-agy".to_string()],
            cols: 80,
            rows: 24,
        })
        .await
    {
        DaemonResponse::SessionsRestored { sessions } => sessions,
        other => panic!("expected SessionsRestored, got {other:?}"),
    };
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].session.state, SessionState::Active);
    let sr = restored[0].panes[0]
        .smart_resume
        .as_ref()
        .expect("expected smart_resume for Windows crashed agy session");
    assert_eq!(sr.command, "agy");
    assert_eq!(sr.kind, ResumeKind::Relaunch);
    assert_eq!(
        sr.suggested_command,
        "agy --resume 11111111-2222-3333-4444-555555555555"
    );

    drop(client);
    shutdown.shutdown();
    tokio::time::timeout(Duration::from_secs(15), server_task)
        .await
        .expect("daemon shutdown")
        .expect("daemon task ok");
}

#[tokio::test]
async fn windows_shell_exit_command_emits_pane_exited_and_closes_session() {
    let daemon = WinTestDaemon::start("win-e2e-exit").await;
    let mut client = WinTestClient::connect(&daemon.endpoint).await;

    let (session_id, pane_id) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("powershell.exe".to_string()),
            incognito: false,
            cols: 120,
            rows: 30,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .wait_for_pty_contains(&pane_id, "> ", Duration::from_secs(25))
        .await;

    // Running `exit` inside PowerShell must terminate ConPTY cleanly, emit `PaneExited`,
    // and remove the session from active live sessions so the tab closes automatically.
    client.send_pty(&pane_id, b"exit\r").await;

    let exit_code = client
        .wait_for_pane_exited(&session_id, &pane_id, Duration::from_secs(15))
        .await;
    assert_eq!(exit_code, Some(0));

    let live_sessions = match client.request(ClientRequest::ListActiveSessions).await {
        DaemonResponse::ActiveSessions { sessions } => sessions,
        other => panic!("expected ActiveSessions, got {other:?}"),
    };
    assert!(
        live_sessions.iter().all(|s| s.session.id != session_id),
        "exited Windows session must no longer appear in ListActiveSessions: {live_sessions:?}"
    );

    drop(client);
    daemon.stop().await;
}

#[tokio::test]
async fn windows_powershell_smart_resume_executes_quoted_executable_path_with_spaces() {
    let daemon = WinTestDaemon::start("win-e2e-ps-resume").await;
    let mut client = WinTestClient::connect(&daemon.endpoint).await;

    // Create a real runnable script inside a directory containing spaces to mimic
    // `C:\Users\First Last\AppData\Local\agy\bin\agy.exe`.
    let spaced_dir = daemon._dir.path().join("Dir With Spaces");
    std::fs::create_dir_all(&spaced_dir).expect("create spaced dir");
    let probe_cmd = spaced_dir.join("agy_probe.cmd");
    std::fs::write(&probe_cmd, "@echo off\r\necho PS_RESUME_OK:%*\r\n").expect("write probe cmd");

    let probe_path = probe_cmd.to_string_lossy().into_owned();
    let suggestion = suggest_resume_for_shell(
        "agy_probe",
        &[
            probe_path,
            "--resume".to_string(),
            "11111111-2222-3333-4444-555555555555".to_string(),
        ],
        false,
        &[],
        ShellSyntax::PowerShell,
    )
    .expect("expected PowerShell resume suggestion");

    assert!(
        suggestion.suggested_command.starts_with("& '"),
        "PowerShell quoted executable must start with `& '`, got: {}",
        suggestion.suggested_command
    );

    let (_session_id, pane_id) = match client
        .request(ClientRequest::CreateSession {
            cwd: Some(daemon._dir.path().to_string_lossy().into_owned()),
            shell: Some("powershell.exe".to_string()),
            incognito: false,
            cols: 140,
            rows: 30,
        })
        .await
    {
        DaemonResponse::SessionCreated { session } => {
            (session.session.id, session.panes[0].pane_id.clone())
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .wait_for_pty_contains(&pane_id, "> ", Duration::from_secs(25))
        .await;

    // Feed the generated PowerShell Smart Resume command verbatim into live PowerShell ConPTY.
    let wire_cmd = format!("{}\r", suggestion.suggested_command);
    client.send_pty(&pane_id, wire_cmd.as_bytes()).await;

    client
        .wait_for_pty_contains(
            &pane_id,
            "PS_RESUME_OK:--resume 11111111-2222-3333-4444-555555555555",
            Duration::from_secs(15),
        )
        .await;

    let output = client.collect_pty_text(&pane_id).await;
    assert!(
        !output.contains("ParserError"),
        "PowerShell Smart Resume must execute cleanly without ParserError:\n{output}"
    );

    client.send_pty(&pane_id, b"exit\r").await;
    drop(client);
    daemon.stop().await;
}
