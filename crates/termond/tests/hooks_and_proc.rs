use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use termon_core::config::Config;
use termon_core::db::{
    ClosedKind, CommandRecord, HistoryFilter, HistoryStatusFilter, SessionRecord, SessionState,
};
use termon_core::layout::{LayoutNode, SplitDirection};
use termon_core::protocol::{
    decode_client_message, decode_daemon_message, decode_frame, default_ipc_endpoint_name,
    encode_client_message, encode_daemon_message, encode_frame, try_decode_frame, ClientMessage,
    ClientRequest, DaemonEvent, DaemonMessage, DaemonResponse, DeleteHistoryTarget, Frame,
    LivePaneInfo, LiveSessionInfo, ProtocolError, MAX_FRAME_BYTES,
};
use termond::proc_inspect::is_command_running;
use termond::shell_hooks::{default_shell, prepare_shell_launch, ShellKind};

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
        #[cfg(unix)]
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
        #[cfg(unix)]
        make_writable_recursive(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn protocol_frame_roundtrip_json_and_binary_pty() {
    let client_msg = ClientMessage::new(
        42,
        ClientRequest::CreateSession {
            cwd: Some("/tmp/my project".to_string()),
            shell: Some("/bin/bash".to_string()),
            incognito: false,
            cols: 120,
            rows: 40,
        },
    );

    let client_wire = encode_client_message(&client_msg).expect("encode client msg");
    let expected_body_len = (client_wire.len() - 4) as u32;
    assert_eq!(&client_wire[..4], &expected_body_len.to_be_bytes());
    assert_eq!(client_wire[4], 0x01);

    let decoded_frame = decode_frame(&client_wire).expect("decode control frame");
    assert!(matches!(decoded_frame, Frame::Control(_)));
    let decoded_client = decode_client_message(&client_wire).expect("decode client msg");
    assert_eq!(decoded_client, client_msg);

    // Exercise additional ClientRequest variants required by Tasks 5 & 6.
    let extra_requests = vec![
        ClientRequest::SplitPane {
            session_id: "s1".into(),
            target_pane_id: "p1".into(),
            direction: SplitDirection::Vertical,
            ratio: Some(0.5),
            cwd: None,
            cols: 80,
            rows: 24,
        },
        ClientRequest::FocusPane {
            session_id: "s1".into(),
            pane_id: "p2".into(),
        },
        ClientRequest::ResizePty {
            pane_id: "p1".into(),
            cols: 100,
            rows: 30,
        },
        ClientRequest::ResizeSplit {
            session_id: "s1".into(),
            first_pane_id: "p1".into(),
            second_pane_id: "p2".into(),
            ratio: 0.65,
        },
        ClientRequest::ClosePane {
            session_id: "s1".into(),
            pane_id: "p2".into(),
            force: false,
        },
        ClientRequest::CloseSession {
            session_id: "s1".into(),
            force: false,
        },
        ClientRequest::CloseWindowBatch {
            session_ids: vec!["s1".into(), "s2".into()],
        },
        ClientRequest::UndoClose { stack_id: None },
        ClientRequest::KillGracePane {
            pane_id: "p2".into(),
        },
        ClientRequest::ListHistory {
            filter: HistoryFilter {
                query: Some("cargo".into()),
                status: HistoryStatusFilter::All,
                since_ts: None,
                until_ts: None,
                limit: Some(50),
            },
        },
        ClientRequest::InspectSession {
            session_id: "s1".into(),
        },
        ClientRequest::DeleteHistory {
            target: DeleteHistoryTarget::ClearSince { min_ts: Some(1000) },
        },
        ClientRequest::RestoreSession {
            session_id: "s1".into(),
            cwd_override: None,
            cols: 80,
            rows: 24,
        },
        ClientRequest::RestoreBatch {
            stack_id: Some(9),
            session_ids: vec!["s1".into()],
            cols: 80,
            rows: 24,
        },
        ClientRequest::RestoreCrashedSessions {
            session_ids: vec!["s1".into()],
            cols: 80,
            rows: 24,
        },
        ClientRequest::GetConfig,
        ClientRequest::UpdateConfig {
            config: Config::default(),
        },
        ClientRequest::AttachPane {
            pane_id: "p1".into(),
            cols: Some(80),
            rows: Some(24),
        },
        ClientRequest::ListActiveSessions,
        ClientRequest::CheckCrashedSessions,
        ClientRequest::PeekClosedStack { limit: 20 },
    ];
    for (idx, req) in extra_requests.into_iter().enumerate() {
        let msg = ClientMessage::new(idx as u64 + 100, req);
        let bytes = encode_client_message(&msg).expect("encode extra client msg");
        assert_eq!(decode_client_message(&bytes).expect("decode extra"), msg);
    }

    // DaemonMessage response & event roundtrip.
    let session = SessionRecord {
        id: "s1".into(),
        title: "termon".into(),
        layout: LayoutNode::leaf("p1"),
        focused_pane_id: Some("p1".into()),
        opened_at: 100,
        last_accessed_at: 100,
        closed_at: None,
        state: SessionState::Active,
    };
    let pane = LivePaneInfo {
        pane_id: "p1".into(),
        session_id: "s1".into(),
        parent_pane_id: None,
        split_direction: None,
        split_ratio: None,
        shell: "/bin/bash".into(),
        cwd: "/tmp".into(),
        title: "bash".into(),
        alt_screen: false,
        in_undo_grace: false,
        active_fg_cmd: None,
    };
    let daemon_msgs = vec![
        DaemonMessage::Response {
            request_id: 42,
            result: DaemonResponse::SessionCreated {
                session: LiveSessionInfo {
                    session,
                    panes: vec![pane],
                    incognito: false,
                },
            },
        },
        DaemonMessage::Event(DaemonEvent::PaneCwdChanged {
            session_id: "s1".into(),
            pane_id: "p1".into(),
            cwd: "/tmp/sub".into(),
            accessed_at: 101,
        }),
        DaemonMessage::Event(DaemonEvent::CommandStarted {
            session_id: "s1".into(),
            pane_id: "p1".into(),
            command: CommandRecord {
                id: 1,
                pane_id: "p1".into(),
                session_id: "s1".into(),
                cwd: "/tmp".into(),
                command_text: "ls -la".into(),
                started_at: 102,
                ended_at: None,
                exit_code: None,
                was_fg_at_close: false,
                output_blob: None,
                output_truncated: false,
                scrollback_line_anchor: Some(12),
            },
        }),
        DaemonMessage::Event(DaemonEvent::UndoGraceExpired {
            session_id: "s1".into(),
            pane_id: "p1".into(),
            killed: true,
        }),
        DaemonMessage::Event(DaemonEvent::ConfigUpdated {
            config: Config::default(),
        }),
    ];
    for dm in daemon_msgs {
        let encoded = encode_daemon_message(&dm).expect("encode daemon msg");
        assert_eq!(
            decode_daemon_message(&encoded).expect("decode daemon msg"),
            dm
        );
    }

    // Raw binary PTY frame roundtrip and exact wire layout verification.
    let pty_frame = Frame::PtyData {
        pane_id: "pane-1".into(),
        data: b"\x1b[32mhello\x1b[0m".to_vec(),
    };
    let pty_wire = encode_frame(&pty_frame).expect("encode pty frame");
    // [u32 len BE = 1 + 2 + 6 + 14 = 23][0x02][u16 6 BE]["pane-1"][payload]
    assert_eq!(&pty_wire[..4], &23u32.to_be_bytes());
    assert_eq!(pty_wire[4], 0x02);
    assert_eq!(&pty_wire[5..7], &6u16.to_be_bytes());
    assert_eq!(&pty_wire[7..13], b"pane-1");
    assert_eq!(&pty_wire[13..], b"\x1b[32mhello\x1b[0m");
    assert_eq!(
        decode_frame(&pty_wire).expect("decode pty frame"),
        pty_frame
    );

    // Streaming try_decode_frame across partial and concatenated frames.
    let mut stream = Vec::new();
    stream.extend_from_slice(&client_wire);
    stream.extend_from_slice(&pty_wire);
    assert_eq!(try_decode_frame(&stream[..3]).expect("short prefix"), None);
    assert_eq!(
        try_decode_frame(&stream[..client_wire.len() - 1]).expect("partial body"),
        None
    );
    let (first, consumed1) = try_decode_frame(&stream).expect("first").expect("some");
    assert_eq!(consumed1, client_wire.len());
    assert!(matches!(first, Frame::Control(_)));
    let (second, consumed2) = try_decode_frame(&stream[consumed1..])
        .expect("second")
        .expect("some");
    assert_eq!(consumed2, pty_wire.len());
    assert_eq!(second, pty_frame);

    // Reject frames > 16 MiB and invalid framing.
    let oversized_len = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
    assert!(matches!(
        decode_frame(&oversized_len),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
    assert!(matches!(
        try_decode_frame(&oversized_len),
        Err(ProtocolError::FrameTooLarge { .. })
    ));
    assert!(matches!(
        decode_frame(&0u32.to_be_bytes()),
        Err(ProtocolError::EmptyFrame)
    ));
    assert!(matches!(
        decode_frame(&[0, 0, 0, 2, 0x99, 0x00]),
        Err(ProtocolError::UnknownFrameType(0x99))
    ));
    let mut with_trailing = pty_wire.clone();
    with_trailing.push(0x00);
    assert!(matches!(
        decode_frame(&with_trailing),
        Err(ProtocolError::TrailingBytes { count: 1 })
    ));
    assert!(matches!(
        pty_frame.decode_client_message(),
        Err(ProtocolError::UnexpectedFrameType { .. })
    ));
    assert!(matches!(
        pty_frame.decode_daemon_message(),
        Err(ProtocolError::UnexpectedFrameType { .. })
    ));
    let overlong_pane_id = "p".repeat(u16::MAX as usize + 1);
    assert!(matches!(
        encode_frame(&Frame::PtyData {
            pane_id: overlong_pane_id,
            data: Vec::new(),
        }),
        Err(ProtocolError::PaneIdTooLong { .. })
    ));

    let endpoint = default_ipc_endpoint_name();
    assert!(!endpoint.trim().is_empty());
    #[cfg(unix)]
    assert!(
        endpoint.ends_with("termond.sock") || endpoint.ends_with(".sock"),
        "unexpected unix endpoint: {endpoint}"
    );
    #[cfg(windows)]
    assert!(
        endpoint.starts_with("termond-"),
        "unexpected windows endpoint: {endpoint}"
    );
    let _ = ClosedKind::Pane;
}

#[test]
fn shell_hooks_generate_cross_platform_shims_and_incognito_isolation() {
    let tmp = TempDirGuard::new("termon-hooks");
    let runtime_dir = tmp.path().join("runtime");
    let fake_home = tmp.path().join("fake-home");
    let cwd = tmp.path().join("work");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();

    assert!(!default_shell().trim().is_empty());

    // 1. Zsh (ZDOTDIR + HISTFILE=/dev/null)
    let zsh_spec = prepare_shell_launch("/bin/zsh", &cwd, true, true, &runtime_dir)
        .expect("prepare zsh launch");
    assert_eq!(zsh_spec.shell_kind, ShellKind::Zsh);
    let zsh_env: BTreeMap<_, _> = zsh_spec.env_set.iter().cloned().collect();
    let expected_zdotdir = runtime_dir.join("hooks").join("zsh");
    assert_eq!(
        zsh_env.get("ZDOTDIR").map(String::as_str),
        Some(expected_zdotdir.to_string_lossy().as_ref())
    );
    assert_eq!(
        zsh_env.get("HISTFILE").map(String::as_str),
        Some("/dev/null")
    );
    let zshenv_path = expected_zdotdir.join(".zshenv");
    assert!(zshenv_path.exists(), "zsh/.zshenv shim must be generated");
    assert!(std::fs::metadata(&zshenv_path)
        .unwrap()
        .permissions()
        .readonly());
    let zshenv_src = std::fs::read_to_string(&zshenv_path).unwrap();
    assert!(
        zshenv_src.contains("${TERMON_ORIG_ZDOTDIR:-$HOME}/.zshenv"),
        "zsh/.zshenv must forward user .zshenv without mutating $HOME"
    );
    assert!(
        zshenv_src.contains("${ZDOTDIR:-}"),
        "zsh/.zshenv must guard ZDOTDIR against set -u / NO_UNSET"
    );

    let zshrc_path = expected_zdotdir.join(".zshrc");
    assert!(zshrc_path.exists());
    assert!(std::fs::metadata(&zshrc_path)
        .unwrap()
        .permissions()
        .readonly());
    let zshrc_src = std::fs::read_to_string(&zshrc_path).unwrap();
    assert!(
        zshrc_src.contains("133;A") && zshrc_src.contains("133;C") && zshrc_src.contains("133;D")
    );
    assert!(zshrc_src.contains("HISTFILE=/dev/null"));
    assert!(
        zshrc_src.contains(r#"PS1=$'%{\033]133;A\007%}'"${PS1:-}"$'%{\033]133;B\007%}'"#),
        "zsh/.zshrc must guard PS1 against set -u / NO_UNSET and use ANSI-C quoting for OSC 133"
    );

    // 2. Bash (--rcfile + HISTFILE=/dev/null)
    let bash_spec = prepare_shell_launch("/bin/bash", &cwd, true, true, &runtime_dir)
        .expect("prepare bash launch");
    assert_eq!(bash_spec.shell_kind, ShellKind::Bash);
    let bash_init = runtime_dir.join("hooks").join("bash-init.sh");
    assert_eq!(
        bash_spec.args,
        vec![
            "--rcfile".to_string(),
            bash_init.to_string_lossy().into_owned()
        ]
    );
    let bash_env: BTreeMap<_, _> = bash_spec.env_set.iter().cloned().collect();
    assert_eq!(
        bash_env.get("HISTFILE").map(String::as_str),
        Some("/dev/null")
    );
    assert!(bash_init.exists());
    assert!(std::fs::metadata(&bash_init)
        .unwrap()
        .permissions()
        .readonly());
    let bash_src = std::fs::read_to_string(&bash_init).unwrap();
    assert!(
        bash_src.contains("(exit \"$ec\")"),
        "bash-init.sh must preserve $? before invoking original PROMPT_COMMAND"
    );
    assert!(
        bash_src.contains(r#""${PS1:-}"$'\[\033]133;B\007\]'"#),
        "bash-init.sh must guard PS1 against set -u and use ANSI-C quoting for OSC 133"
    );

    // 3. Fish (XDG_DATA_DIRS + fish_private_mode=1)
    let fish_spec = prepare_shell_launch("/usr/bin/fish", &cwd, true, true, &runtime_dir)
        .expect("prepare fish launch");
    assert_eq!(fish_spec.shell_kind, ShellKind::Fish);
    let fish_env: BTreeMap<_, _> = fish_spec.env_set.iter().cloned().collect();
    let hooks_root = runtime_dir.join("hooks");
    let xdg_dirs = fish_env.get("XDG_DATA_DIRS").expect("XDG_DATA_DIRS set");
    assert!(
        xdg_dirs.starts_with(hooks_root.to_string_lossy().as_ref()),
        "expected XDG_DATA_DIRS to prepend hooks dir, got {xdg_dirs}"
    );
    assert_eq!(
        fish_env.get("fish_private_mode").map(String::as_str),
        Some("1")
    );
    let fish_hook = hooks_root
        .join("fish")
        .join("vendor_conf.d")
        .join("termon.fish");
    assert!(fish_hook.exists());
    assert!(std::fs::metadata(&fish_hook)
        .unwrap()
        .permissions()
        .readonly());

    // 4. PowerShell / pwsh (-NoLogo -ExecutionPolicy Bypass -NoExit -Command + HistorySaveStyle SaveNothing)
    let pwsh_spec =
        prepare_shell_launch("pwsh", &cwd, true, true, &runtime_dir).expect("prepare pwsh launch");
    assert_eq!(pwsh_spec.shell_kind, ShellKind::Pwsh);
    assert_eq!(pwsh_spec.args[0], "-NoLogo");
    assert_eq!(pwsh_spec.args[1], "-ExecutionPolicy");
    assert_eq!(pwsh_spec.args[2], "Bypass");
    assert_eq!(pwsh_spec.args[3], "-NoExit");
    assert_eq!(pwsh_spec.args[4], "-Command");
    assert!(pwsh_spec.args[5].contains("pwsh-init.ps1"));
    assert!(pwsh_spec.args[5].contains("HistorySaveStyle SaveNothing"));
    let pwsh_hook = hooks_root.join("pwsh-init.ps1");
    assert!(pwsh_hook.exists());
    assert!(std::fs::metadata(&pwsh_hook)
        .unwrap()
        .permissions()
        .readonly());
    let pwsh_src = std::fs::read_to_string(&pwsh_hook).unwrap();
    let (_, prompt_body) = pwsh_src
        .split_once("function global:prompt")
        .expect("pwsh-init.ps1 must define global:prompt");
    assert!(
        prompt_body.contains("$global:__TermonHasRanCommand = $false"),
        "prompt must reset $global:__TermonHasRanCommand = $false after emitting OSC 133;D"
    );

    // 5. cmd fallback and hooks disabled
    let cmd_spec = prepare_shell_launch("cmd.exe", &cwd, true, true, &runtime_dir)
        .expect("prepare cmd launch");
    assert_eq!(cmd_spec.shell_kind, ShellKind::Cmd);
    assert!(cmd_spec.args.is_empty());

    let no_hooks_bash = prepare_shell_launch("/bin/bash", &cwd, false, false, &runtime_dir)
        .expect("prepare bash without hooks");
    assert!(no_hooks_bash.args.is_empty());
    assert!(no_hooks_bash.env_set.is_empty());
    assert!(
        no_hooks_bash
            .env_remove
            .contains(&"TERMON_INCOGNITO".to_string()),
        "non-incognito launches must clear inherited TERMON_INCOGNITO"
    );

    // Verify sourcing bash-init.sh in an interactive PTY emits OSC 7 and OSC 133 without touching $HOME
    // in incognito mode (and without creating/modifying ~/.bashrc in normal mode).
    #[cfg(unix)]
    if Path::new("/bin/bash").exists() {
        use portable_pty::{native_pty_system, PtySize};
        use std::io::{Read, Write};
        use termon_core::osc::{OscEvent, OscParser};

        for incognito in [true, false] {
            let iter_home = tmp.path().join(format!("home-{incognito}"));
            std::fs::create_dir_all(&iter_home).unwrap();

            let mut live_bash_spec =
                prepare_shell_launch("/bin/bash", &cwd, true, incognito, &runtime_dir)
                    .expect("prepare live bash launch");
            live_bash_spec
                .env_set
                .push(("HOME".into(), iter_home.to_string_lossy().into_owned()));
            live_bash_spec
                .env_set
                .push(("TERM".into(), "xterm-256color".into()));

            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .expect("open pty");
            let mut child = pair
                .slave
                .spawn_command(live_bash_spec.to_command_builder())
                .expect("spawn bash in pty");
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().expect("pty reader");
            let mut writer = pair.master.take_writer().expect("pty writer");
            let reader_handle = std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(n) = reader.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                buf
            });

            std::thread::sleep(std::time::Duration::from_millis(200));
            writer
                .write_all(b"echo termon_hook_ok\nexit\n")
                .expect("write commands");
            writer.flush().expect("flush pty");
            drop(writer);
            let status = child.wait().expect("wait bash pty");
            drop(pair.master);
            assert!(status.success());

            let raw_output = reader_handle.join().expect("join pty reader");
            let mut parser = OscParser::new();
            let events = parser.feed(&raw_output);
            let expected_cwd = std::fs::canonicalize(&cwd)
                .unwrap_or_else(|_| cwd.clone())
                .to_string_lossy()
                .into_owned();
            assert!(
                events.contains(&OscEvent::CwdChanged(expected_cwd.clone())),
                "expected OSC 7 CwdChanged({expected_cwd}) in {events:?}"
            );
            assert!(
                events.contains(&OscEvent::PromptStart),
                "missing 133;A in {events:?}"
            );
            assert!(
                events.contains(&OscEvent::CommandStart),
                "missing 133;B in {events:?}"
            );
            assert!(
                events.contains(&OscEvent::CommandExecuted),
                "missing 133;C in {events:?}"
            );
            assert!(
                events.contains(&OscEvent::CommandFinished(Some(0))),
                "missing 133;D;0 in {events:?}"
            );

            assert!(!iter_home.join(".bashrc").exists());
            if incognito {
                let home_entries: Vec<_> = std::fs::read_dir(&iter_home).unwrap().collect();
                assert!(
                    home_entries.is_empty(),
                    "incognito shell must never write history or dotfiles to $HOME, found {home_entries:?}"
                );
            }
        }
    }

    // Verify fish loads vendor_conf.d/termon.fish with private mode and leaves $HOME untouched.
    #[cfg(unix)]
    if Path::new("/usr/bin/fish").exists() {
        let mut cmd = std::process::Command::new("/usr/bin/fish");
        cmd.arg("-i")
            .arg("-c")
            .arg("echo $fish_private_mode")
            .current_dir(&cwd)
            .env("HOME", &fake_home)
            .env("TERM", "xterm-256color");
        for (k, v) in &fish_spec.env_set {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run fish");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn proc_inspector_distinguishes_same_session_vs_setsid_child() {
    use portable_pty::{native_pty_system, PtySize};
    use std::io::{Read, Write};
    use termond::proc_inspect::{
        inspect_shell_process, same_session_pgrps, terminate_session_jobs,
    };

    struct PtyPidCleanup {
        pids: Vec<i32>,
        child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    }

    impl Drop for PtyPidCleanup {
        fn drop(&mut self) {
            for &pid in &self.pids {
                if pid > 1 {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let tmp = TempDirGuard::new("termon-proc-test");
    let pids_file = tmp.path().join("pids.txt");

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");

    let mut cmd = portable_pty::CommandBuilder::new("/bin/bash");
    cmd.arg("--norc");
    cmd.arg("--noprofile");
    cmd.arg("-i");
    cmd.cwd(tmp.path());
    cmd.env("TERM", "xterm-256color");
    cmd.env("HISTFILE", "/dev/null");

    let child = pair.slave.spawn_command(cmd).expect("spawn bash pty");
    let shell_pid = child.process_id().expect("shell pid");
    drop(pair.slave);

    let mut writer = pair.master.take_writer().expect("pty writer");
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    std::thread::spawn(move || {
        let mut discard = [0u8; 4096];
        while let Ok(n) = reader.read(&mut discard) {
            if n == 0 {
                break;
            }
        }
    });

    // Spawn a same-session background job (distinct pgrp, same session) and a detached setsid
    // process (distinct sid) from the interactive PTY shell.
    let script = format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & SAME=$!\n\
         setsid sh -c 'echo SETSID=$$ >> \"{}\"; exec sleep 30' </dev/null >/dev/null 2>&1 &\n\
         echo SAME=$SAME >> \"{}\"\n",
        pids_file.display(),
        pids_file.display(),
    );
    writer.write_all(script.as_bytes()).expect("write script");
    writer.flush().expect("flush script");

    let mut same_pid = None;
    let mut setsid_pid = None;
    for _ in 0..80 {
        if let Ok(contents) = std::fs::read_to_string(&pids_file) {
            for line in contents.lines() {
                if let Some(val) = line.strip_prefix("SAME=") {
                    same_pid = val.trim().parse::<i32>().ok();
                } else if let Some(val) = line.strip_prefix("SETSID=") {
                    setsid_pid = val.trim().parse::<i32>().ok();
                }
            }
        }
        if same_pid.is_some() && setsid_pid.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let same_pid = same_pid.expect("SAME pid recorded");
    let setsid_pid = setsid_pid.expect("SETSID pid recorded");

    let mut guard = PtyPidCleanup {
        pids: vec![same_pid, setsid_pid],
        child: Some(child),
    };

    // Wait briefly until both sleep processes have settled in /proc with distinct pgrp/sid.
    let mut same_pgrp = -1;
    let mut setsid_pgrp = -1;
    let mut observed_pgrps = Vec::new();
    for _ in 0..40 {
        same_pgrp = unsafe { libc::getpgid(same_pid) };
        setsid_pgrp = unsafe { libc::getpgid(setsid_pid) };
        observed_pgrps = same_session_pgrps(shell_pid);
        if same_pgrp > 0
            && setsid_pgrp > 0
            && same_pgrp != shell_pid as i32
            && observed_pgrps.contains(&same_pgrp)
            && !observed_pgrps.contains(&setsid_pgrp)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    assert_ne!(same_pgrp, shell_pid as i32);
    assert!(
        observed_pgrps.contains(&same_pgrp),
        "expected same-session pgrp {same_pgrp} in {observed_pgrps:?}"
    );
    assert!(
        !observed_pgrps.contains(&setsid_pgrp),
        "setsid pgrp {setsid_pgrp} must be excluded from {observed_pgrps:?}"
    );

    // Passing `same_pgrp` as `tty_fg_pgrp` exercises foreground process argv/cwd resolution.
    let snap = inspect_shell_process(shell_pid, Some(same_pgrp));
    assert!(snap.has_active_jobs);
    assert_eq!(snap.fg_pid, Some(same_pid as u32));
    assert_eq!(snap.fg_cmd.as_deref(), Some("sleep"));
    assert_eq!(snap.fg_argv, vec!["sleep".to_string(), "30".to_string()]);
    assert_eq!(snap.cwd.as_deref(), Some(tmp.path()));
    assert!(snap.same_session_pgrps.contains(&same_pgrp));
    assert!(!snap.same_session_pgrps.contains(&setsid_pgrp));

    // Terminating session jobs must kill the same-session sleep while leaving setsid sleep alive.
    terminate_session_jobs(shell_pid).expect("terminate session jobs");
    std::thread::sleep(std::time::Duration::from_millis(120));
    let remaining = same_session_pgrps(shell_pid);
    assert!(
        !remaining.contains(&same_pgrp),
        "same-session job pgrp {same_pgrp} should be terminated, remaining: {remaining:?}"
    );
    let setsid_alive = unsafe { libc::kill(setsid_pid, 0) } == 0;
    assert!(
        setsid_alive,
        "detached setsid process {setsid_pid} must survive terminate_session_jobs"
    );

    // Once background job is dead and shell is idle, has_active_jobs must be false.
    let idle_snap = inspect_shell_process(shell_pid, pair.master.process_group_leader());
    assert!(
        !idle_snap.has_active_jobs,
        "expected idle shell: {idle_snap:?}"
    );

    // Nonexistent PID returns empty snapshot cleanly.
    let missing = inspect_shell_process(u32::MAX, None);
    assert!(!missing.has_active_jobs);
    assert!(missing.same_session_pgrps.is_empty());

    drop(writer);
    drop(pair.master);
    if let Some(mut child) = guard.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(guard);
}

#[test]
fn is_command_running_detects_current_process() {
    assert!(!is_command_running("termon_nonexistent_process_name_99999"));
    assert!(!is_command_running("   "));

    let current_exe = std::env::current_exe().expect("current_exe");
    let file_name = current_exe
        .file_name()
        .expect("exe file name")
        .to_string_lossy()
        .into_owned();
    assert!(
        is_command_running(&file_name),
        "expected current test binary {file_name} to be detected as running"
    );
}
