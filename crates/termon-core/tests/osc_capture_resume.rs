use termon_core::capture::{
    compress_bytes, decompress_bytes, is_ignored_command, CommandOutputBuffer,
};
use termon_core::config::SmartResumeRule;
use termon_core::osc::{OscEvent, OscParser};
use termon_core::resume::{
    delete_claude_session_in_dir, detect_agy_conversation_id_from_db,
    detect_claude_session_id_in_dir, extract_fg_cmd_argv_from_shell_line,
    extract_linked_ai_conversation, list_agy_conversation_ids_from_db,
    list_claude_session_ids_in_dir, suggest_resume, suggest_resume_for_shell, LinkedAiConversation,
    ResumeKind, ShellSyntax,
};

#[test]
fn osc_parser_handles_chunk_splits_percent_encoded_paths_and_alt_screen() {
    let mut p = OscParser::new();
    // Split OSC 7 + OSC 133 across arbitrary chunk boundaries (Review Focus #1)
    let stream = b"\x1b]7;file://kali/home/dev/My%20Projects\x07\x1b]133;A\x07prompt$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07\x1b[?1049h\x1b[?1049l";
    let mut events = Vec::new();
    for chunk in stream.chunks(5) {
        events.extend(p.feed(chunk));
    }
    assert_eq!(
        events,
        vec![
            OscEvent::CwdChanged("/home/dev/My Projects".into()),
            OscEvent::PromptStart,
            OscEvent::CommandStart,
            OscEvent::CommandExecuted,
            OscEvent::CommandFinished(Some(0)),
            OscEvent::AltScreenChanged(true),
            OscEvent::AltScreenChanged(false),
        ]
    );
}

#[test]
fn osc_parser_handles_st_terminator_windows_paths_and_bounded_buffer() {
    let mut p = OscParser::new();
    // ST terminator (\x1b\\) split right between ESC and backslash, Windows file:///C:/Users/... path,
    // OSC 133;D without exit code and with nonzero exit code, plus an oversized malformed OSC (>4 KB).
    let mut stream = Vec::new();
    stream.extend_from_slice(b"\x1b]7;file:///C:/Users/Alice/My%20Repo\x1b\\");
    stream.extend_from_slice(b"\x1b]133;D\x1b\\");
    stream.extend_from_slice(b"\x1b]133;D;42\x1b\\");
    // Oversized OSC > 4096 bytes should be safely discarded without corrupting subsequent events.
    stream.extend_from_slice(b"\x1b]7;file://host/");
    stream.extend(std::iter::repeat_n(b'x', 8192));
    stream.extend_from_slice(b"\x07");
    stream.extend_from_slice(b"\x1b]133;A\x07");

    let mut events = Vec::new();
    for chunk in stream.chunks(3) {
        events.extend(p.feed(chunk));
    }
    assert_eq!(
        events,
        vec![
            OscEvent::CwdChanged("C:/Users/Alice/My Repo".into()),
            OscEvent::CommandFinished(None),
            OscEvent::CommandFinished(Some(42)),
            OscEvent::PromptStart,
        ]
    );
}

#[test]
fn capture_buffer_caps_at_64kb_head_tail_and_honors_ignorespace() {
    assert!(is_ignored_command(" export SECRET=123"));
    assert!(!is_ignored_command("git status"));

    // Flood >1 MB (Review Focus #4)
    let mut buf = CommandOutputBuffer::new(65_536);
    let head = vec![b'A'; 20_000];
    let mid = vec![b'M'; 1_000_000];
    let tail = vec![b'Z'; 50_000];
    buf.push(&head);
    buf.push(&mid);
    buf.push(&tail);
    let out = buf.finish();
    assert!(out.truncated);
    assert!(out.raw_bytes.starts_with(&vec![b'A'; 16_384]));
    assert!(out.raw_bytes.ends_with(&vec![b'Z'; 49_152]));
    let compressed = compress_bytes(&out.raw_bytes).unwrap();
    assert_eq!(decompress_bytes(&compressed).unwrap(), out.raw_bytes);
}

#[test]
fn capture_buffer_keeps_small_output_verbatim_without_truncation() {
    let mut buf = CommandOutputBuffer::new(65_536);
    buf.push(b"hello ");
    buf.push(b"world\n");
    let out = buf.finish();
    assert!(!out.truncated);
    assert_eq!(out.raw_bytes, b"hello world\n");
    assert_eq!(out.total_bytes, 12);
}

#[test]
fn smart_resume_adapters_cover_claude_agy_and_running_gui_app() {
    let s1 = suggest_resume("claude", &["claude".into()], true, &[]).unwrap();
    assert_eq!(s1.suggested_command, "claude --continue");
    assert_eq!(s1.kind, ResumeKind::Relaunch);

    let s2 = suggest_resume(
        "agy",
        &["agy".into(), "--chat".into(), "abc".into()],
        true,
        &[],
    )
    .unwrap();
    assert_eq!(s2.suggested_command, "agy --chat abc");
    assert_eq!(s2.kind, ResumeKind::Relaunch);

    let s_agy_bare = suggest_resume("agy", &["agy".into()], true, &[]).unwrap();
    assert_eq!(s_agy_bare.suggested_command, "agy --continue");
    assert_eq!(s_agy_bare.kind, ResumeKind::Relaunch);

    let s_agy_id = suggest_resume(
        "agy",
        &["agy".into(), "--resume".into(), "4f0b2b1a".into()],
        true,
        &[],
    )
    .unwrap();
    assert_eq!(s_agy_id.suggested_command, "agy --resume 4f0b2b1a");
    assert_eq!(s_agy_id.kind, ResumeKind::Relaunch);

    let s3 = suggest_resume("antigravity-ide", &["antigravity-ide".into()], true, &[]).unwrap();
    assert_eq!(s3.kind, ResumeKind::AlreadyRunning);
}

#[test]
fn smart_resume_honors_custom_rules_first_and_generic_relaunch() {
    let custom = vec![SmartResumeRule::new("claude", "claude --resume latest")];
    let s1 = suggest_resume("claude", &["claude".into()], false, &custom).unwrap();
    assert_eq!(s1.suggested_command, "claude --resume latest");
    assert_eq!(s1.kind, ResumeKind::Relaunch);

    let s2 = suggest_resume(
        "/usr/bin/vim",
        &["vim".into(), "notes.md".into()],
        false,
        &custom,
    )
    .unwrap();
    assert_eq!(s2.suggested_command, "vim notes.md");
    assert_eq!(s2.kind, ResumeKind::Relaunch);

    assert_eq!(suggest_resume("   ", &[], false, &custom), None);
}

#[test]
fn smart_resume_covers_codex_gemini_opencode_aider_goose_and_custom_future_ai_clis() {
    // OpenAI Codex CLI (multi-instance, bare + explicit session ID + Windows uppercase .EXE)
    let codex_bare = suggest_resume("codex", &["codex".into()], true, &[]).unwrap();
    assert_eq!(codex_bare.suggested_command, "codex resume --last");
    assert_eq!(codex_bare.kind, ResumeKind::Relaunch);

    let codex_id = suggest_resume(
        "codex",
        &["codex".into(), "resume".into(), "0195a1b2".into()],
        true,
        &[SmartResumeRule::new("codex", "codex resume --last")],
    )
    .unwrap();
    assert_eq!(codex_id.suggested_command, "codex resume 0195a1b2");
    assert_eq!(codex_id.kind, ResumeKind::Relaunch);

    let codex_win =
        suggest_resume("C:\\Tools\\Codex.EXE", &["Codex.EXE".into()], true, &[]).unwrap();
    assert_eq!(codex_win.suggested_command, "codex resume --last");
    assert_eq!(codex_win.kind, ResumeKind::Relaunch);

    // Google Gemini CLI (@google/gemini-cli)
    let gemini_bare = suggest_resume("gemini", &["gemini".into()], true, &[]).unwrap();
    assert_eq!(gemini_bare.suggested_command, "gemini --resume");
    assert_eq!(gemini_bare.kind, ResumeKind::Relaunch);

    let gemini_id = suggest_resume(
        "gemini",
        &["gemini".into(), "--resume".into(), "latest".into()],
        true,
        &[SmartResumeRule::new("gemini", "gemini --resume")],
    )
    .unwrap();
    assert_eq!(gemini_id.suggested_command, "gemini --resume latest");
    assert_eq!(gemini_id.kind, ResumeKind::Relaunch);

    // OpenCode, Aider, Goose
    let opencode = suggest_resume("opencode", &["opencode".into()], true, &[]).unwrap();
    assert_eq!(opencode.suggested_command, "opencode --continue");
    assert_eq!(opencode.kind, ResumeKind::Relaunch);

    let aider = suggest_resume("aider", &["aider".into()], true, &[]).unwrap();
    assert_eq!(aider.suggested_command, "aider --restore-chat-history");
    assert_eq!(aider.kind, ResumeKind::Relaunch);

    let goose = suggest_resume("goose", &["goose".into()], true, &[]).unwrap();
    assert_eq!(goose.suggested_command, "goose session --resume");
    assert_eq!(goose.kind, ResumeKind::Relaunch);

    // Any brand-new future AI CLI added by a user in smart_resume_rules always relaunches
    let future_rules = vec![SmartResumeRule::new("future-ai", "future-ai --resume-last")];
    let future_cli =
        suggest_resume("future-ai", &["future-ai".into()], true, &future_rules).unwrap();
    assert_eq!(future_cli.suggested_command, "future-ai --resume-last");
    assert_eq!(future_cli.kind, ResumeKind::Relaunch);
}

#[test]
fn smart_resume_treats_local_container_and_multiplexer_clis_as_multi_instance_without_ssh() {
    for (cmd, argv, expected) in [
        (
            "docker",
            vec![
                "docker".into(),
                "exec".into(),
                "-it".into(),
                "web-api".into(),
                "bash".into(),
            ],
            "docker exec -it web-api bash",
        ),
        (
            "podman",
            vec![
                "podman".into(),
                "exec".into(),
                "-it".into(),
                "db".into(),
                "sh".into(),
            ],
            "podman exec -it db sh",
        ),
        (
            "tmux",
            vec!["tmux".into(), "attach".into(), "-t".into(), "dev".into()],
            "tmux attach -t dev",
        ),
        (
            "screen",
            vec!["screen".into(), "-r".into(), "logs".into()],
            "screen -r logs",
        ),
        (
            "wsl.exe",
            vec!["wsl.exe".into(), "-d".into(), "Ubuntu".into()],
            "wsl.exe -d Ubuntu",
        ),
    ] {
        let s = suggest_resume(cmd, &argv, true, &[]).expect("local multi-instance suggestion");
        assert_eq!(s.suggested_command, expected);
        assert_eq!(s.kind, ResumeKind::Relaunch, "expected Relaunch for {cmd}");
    }

    // Network/password CLIs like ssh and kubectl are NOT assumed to be local multi-instance auto-relaunches.
    let ssh = suggest_resume("ssh", &["ssh".into(), "prod".into()], true, &[]).unwrap();
    assert_eq!(ssh.kind, ResumeKind::AlreadyRunning);
    let kubectl = suggest_resume(
        "kubectl",
        &["kubectl".into(), "exec".into(), "-it".into(), "pod".into()],
        true,
        &[],
    )
    .unwrap();
    assert_eq!(kubectl.kind, ResumeKind::AlreadyRunning);
}

#[test]
fn non_ascii_utf8_inputs_do_not_panic_in_osc7_or_resume() {
    let mut p = OscParser::new();
    // Byte index 7 inside "éééé" (2 bytes per char) must not panic, and valid UTF-8 OSC 7 works.
    let mut stream = Vec::new();
    stream.extend_from_slice("\x1b]7;éééé\x07".as_bytes());
    stream.extend_from_slice("\x1b]7;file://host/home/café\x07".as_bytes());
    assert_eq!(
        p.feed(&stream),
        vec![OscEvent::CwdChanged("/home/café".into())]
    );

    // len - 4 inside multi-byte UTF-8 chars ("aé123" = 6 bytes, "测试1" = 7 bytes) must not panic.
    let s1 = suggest_resume("aé123", &["aé123".into()], false, &[]).unwrap();
    assert_eq!(s1.command, "aé123");
    assert_eq!(s1.suggested_command, "'aé123'");

    let s2 = suggest_resume("测试1", &["测试1".into()], false, &[]).unwrap();
    assert_eq!(s2.command, "测试1");
    assert_eq!(s2.suggested_command, "'测试1'");

    let s3 = suggest_resume("café.EXE", &["café.EXE".into()], false, &[]).unwrap();
    assert_eq!(s3.command, "café");
    assert_eq!(s3.suggested_command, "'café.EXE'");
}

#[test]
fn smart_resume_quotes_shell_metacharacters_and_rejects_control_chars() {
    // Semicolon command injection must be strictly POSIX single-quoted.
    let s1 = suggest_resume("less", &["less".into(), "foo;id".into()], false, &[]).unwrap();
    assert_eq!(s1.suggested_command, "less 'foo;id'");

    // Embedded single quote + command substitution must use POSIX '\'' escaping, never double quotes.
    let s2 = suggest_resume("vim", &["vim".into(), "a'$(id)".into()], false, &[]).unwrap();
    assert_eq!(s2.suggested_command, "vim 'a'\\''$(id)'");

    // Pipe, background, backticks, redirections, parens, and empty args must all be single-quoted.
    let s3 = suggest_resume(
        "grep",
        &[
            "grep".into(),
            "`whoami`|nc&>out".into(),
            "(sub)".into(),
            "".into(),
        ],
        false,
        &[],
    )
    .unwrap();
    assert_eq!(s3.suggested_command, "grep '`whoami`|nc&>out' '(sub)' ''");

    // Empty argv fallback also quotes raw_cmd.
    let s4 = suggest_resume("tool;id", &[], false, &[]).unwrap();
    assert_eq!(s4.suggested_command, "'tool;id'");

    // Control characters (\n, \r, \0) in args or raw_cmd must be rejected completely.
    assert_eq!(
        suggest_resume("cat", &["cat".into(), "foo\nid".into()], false, &[]),
        None
    );
    assert_eq!(
        suggest_resume("cat", &["cat".into(), "foo\rid".into()], false, &[]),
        None
    );
    assert_eq!(
        suggest_resume("cat", &["cat".into(), "foo\0id".into()], false, &[]),
        None
    );
    assert_eq!(suggest_resume("cat\nid", &[], false, &[]), None);

    // Custom rule containing a newline must be skipped safely.
    let bad_rules = vec![SmartResumeRule::new("less", "less foo\nid")];
    let s5 = suggest_resume("less", &["less".into(), "ok.txt".into()], false, &bad_rules).unwrap();
    assert_eq!(s5.suggested_command, "less ok.txt");
}

#[test]
fn osc_parser_decodes_osc633_command_line_preserving_leading_space_and_semicolons() {
    let mut p = OscParser::new();
    let stream = concat!(
        "\x1b]633;E;ls%20-la%3B%20echo%20hi\x07",
        "\x1b]633;E;%20secret_cmd\x1b\\",
        "\x1b]633;E;git%20status;nonce123\x07",
    );
    let mut events = Vec::new();
    for chunk in stream.as_bytes().chunks(4) {
        events.extend(p.feed(chunk));
    }
    assert_eq!(
        events,
        vec![
            OscEvent::CommandLine("ls -la; echo hi".into()),
            OscEvent::CommandLine(" secret_cmd".into()),
            OscEvent::CommandLine("git status".into()),
        ]
    );
}

#[test]
fn detects_latest_agy_conversation_id_and_claude_session_id_for_cwd() {
    let tmp = std::env::temp_dir().join(format!("termon-resume-detect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    // 1. Test agy conversation_summaries.db lookup
    let db_path = tmp.join("conversation_summaries.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                workspace_uris TEXT NOT NULL,
                last_modified_time DATETIME NOT NULL,
                parent_conversation_id TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO conversation_summaries VALUES
                ('old-conv-1', '[\"file:///home/kali/My%20Projects\"]', '2026-12-06 08:00:00+00:00', ''),
                ('other-workspace', '[\"file:///home/kali/other\"]', '2026-12-06 10:00:00+00:00', ''),
                ('subagent-conv', '[\"file:///home/kali/My%20Projects\"]', '2026-12-06 11:00:00+00:00', '4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2'),
                ('4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2', '[\"file:///home/kali/My%20Projects\"]', '2026-12-06 09:30:00+00:00', '');",
        )
        .unwrap();
    }

    let found_agy = detect_agy_conversation_id_from_db(&db_path, "/home/kali/My Projects");
    assert_eq!(
        found_agy.as_deref(),
        Some("4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2")
    );
    assert_eq!(
        detect_agy_conversation_id_from_db(&db_path, "/nonexistent/dir"),
        None
    );

    // 2. Test claude projects session UUID detection
    let claude_dir = tmp.join("claude-projects").join("-home-kali-My-Projects");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let uuid = "12345678-1234-1234-1234-123456789abc";
    std::fs::write(claude_dir.join(format!("{uuid}.jsonl")), "{}\n").unwrap();
    std::fs::write(claude_dir.join("not-a-uuid.jsonl"), "{}\n").unwrap();

    let found_claude =
        detect_claude_session_id_in_dir(&tmp.join("claude-projects"), "/home/kali/My Projects");
    assert_eq!(found_claude.as_deref(), Some(uuid));

    // 3. Test baseline listing & linked conversation extraction + targeted Claude deletion
    let agy_ids = list_agy_conversation_ids_from_db(&db_path, "/home/kali/My Projects");
    assert!(agy_ids.contains("4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2"));
    assert!(agy_ids.contains("old-conv-1"));
    assert!(!agy_ids.contains("subagent-conv"));
    assert!(!agy_ids.contains("other-workspace"));

    assert_eq!(
        extract_linked_ai_conversation(
            Some("agy"),
            Some(&[
                "agy".into(),
                "--resume".into(),
                "4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2".into(),
            ]),
            "/home/kali/My Projects",
        ),
        Some(LinkedAiConversation::Agy {
            conversation_id: "4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2".into(),
        })
    );
    assert_eq!(
        extract_linked_ai_conversation(
            Some("claude"),
            Some(&["claude".into(), "-r".into(), uuid.into()]),
            "/home/kali/My Projects",
        ),
        Some(LinkedAiConversation::Claude {
            cwd: "/home/kali/My Projects".into(),
            session_id: uuid.into(),
        })
    );

    let keep_uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    std::fs::write(claude_dir.join(format!("{keep_uuid}.jsonl")), "{}\n").unwrap();
    let claude_ids =
        list_claude_session_ids_in_dir(&tmp.join("claude-projects"), "/home/kali/My Projects");
    assert_eq!(claude_ids.len(), 2);

    let deleted =
        delete_claude_session_in_dir(&tmp.join("claude-projects"), "/home/kali/My Projects", uuid)
            .unwrap();
    assert!(deleted);
    assert!(!claude_dir.join(format!("{uuid}.jsonl")).exists());
    assert!(claude_dir.join(format!("{keep_uuid}.jsonl")).exists());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn osc_parser_security_enforces_633e_nonce_and_osc7_local_host() {
    let mut parser = OscParser::with_security(
        Some("secret-nonce-42".to_string()),
        Some("kali-host".to_string()),
    );

    // 1. Valid 633;E with matching nonce is accepted; missing or wrong nonce is rejected.
    let events = parser.feed(
        concat!(
            "\x1b]633;E;echo%20spoofed\x07",
            "\x1b]633;E;echo%20wrong;wrong-nonce\x07",
            "\x1b]633;E;git%20status;secret-nonce-42\x07",
        )
        .as_bytes(),
    );
    assert_eq!(
        events,
        vec![OscEvent::CommandLine("git status".to_string())]
    );

    // 2. OSC 7 with local hostname, localhost, 127.0.0.1, or empty host is accepted;
    //    foreign remote hostname (e.g. over SSH or spoofed output) is rejected.
    let cwd_events = parser.feed(
        concat!(
            "\x1b]7;file://evil.remote.example/etc/shadow\x07",
            "\x1b]7;file://kali-host.evil.com/tmp\x07",
            "\x1b]7;file://kali-host/home/kali/project\x07",
            "\x1b]7;file://localhost/var/log\x07",
            "\x1b]7;file:///tmp/empty-host\x07",
            "\x1b]7;file://kali-host.local/opt\x07",
        )
        .as_bytes(),
    );
    assert_eq!(
        cwd_events,
        vec![
            OscEvent::CwdChanged("/home/kali/project".to_string()),
            OscEvent::CwdChanged("/var/log".to_string()),
            OscEvent::CwdChanged("/tmp/empty-host".to_string()),
            OscEvent::CwdChanged("/opt".to_string()),
        ]
    );
}

#[test]
fn smart_resume_shell_aware_quoting_handles_powershell_cmd_and_posix() {
    // 1. ShellSyntax::from_shell_path detection across OSes
    assert_eq!(
        ShellSyntax::from_shell_path("powershell.exe"),
        ShellSyntax::PowerShell
    );
    assert_eq!(
        ShellSyntax::from_shell_path(r"C:\Program Files\PowerShell\7\pwsh.exe"),
        ShellSyntax::PowerShell
    );
    assert_eq!(ShellSyntax::from_shell_path("cmd.exe"), ShellSyntax::Cmd);
    assert_eq!(
        ShellSyntax::from_shell_path("/usr/bin/fish"),
        ShellSyntax::Posix
    );

    let win_agy_argv = vec![
        r"C:\Users\First Last\AppData\Local\agy\bin\agy.exe".to_string(),
        "--resume".to_string(),
        "11111111-2222-3333-4444-555555555555".to_string(),
    ];

    // 2. PowerShell: quoted executable path MUST be prefixed with `& `
    let ps_quoted =
        suggest_resume_for_shell("agy", &win_agy_argv, false, &[], ShellSyntax::PowerShell)
            .unwrap();
    assert_eq!(ps_quoted.command, "agy");
    assert_eq!(ps_quoted.kind, ResumeKind::Relaunch);
    assert_eq!(
        ps_quoted.suggested_command,
        r"& 'C:\Users\First Last\AppData\Local\agy\bin\agy.exe' --resume 11111111-2222-3333-4444-555555555555"
    );

    // 3. PowerShell: embedded apostrophe escapes as `''` (not POSIX `'\''`)
    let ps_apostrophe = suggest_resume_for_shell(
        "agy",
        &[
            r"C:\Users\O'Connor\AppData\Local\agy\bin\agy.exe".to_string(),
            "--resume".to_string(),
            "abc-123".to_string(),
        ],
        false,
        &[],
        ShellSyntax::PowerShell,
    )
    .unwrap();
    assert_eq!(
        ps_apostrophe.suggested_command,
        r"& 'C:\Users\O''Connor\AppData\Local\agy\bin\agy.exe' --resume abc-123"
    );

    // 4. PowerShell: bare unquoted executable does NOT add `& `
    let ps_bare = suggest_resume_for_shell(
        "agy",
        &[
            "agy".to_string(),
            "--resume".to_string(),
            "11111111-2222-3333-4444-555555555555".to_string(),
        ],
        false,
        &[],
        ShellSyntax::PowerShell,
    )
    .unwrap();
    assert_eq!(
        ps_bare.suggested_command,
        "agy --resume 11111111-2222-3333-4444-555555555555"
    );

    // 5. cmd.exe: double-quotes paths with spaces without `& `
    let cmd_quoted =
        suggest_resume_for_shell("agy", &win_agy_argv, false, &[], ShellSyntax::Cmd).unwrap();
    assert_eq!(
        cmd_quoted.suggested_command,
        r#""C:\Users\First Last\AppData\Local\agy\bin\agy.exe" --resume 11111111-2222-3333-4444-555555555555"#
    );

    // 6. POSIX: keeps single-quoting (`'\''`) and never adds `& `
    let posix_quoted = suggest_resume_for_shell(
        "agy",
        &[
            "/opt/my apps/O'Connor/agy".to_string(),
            "--resume".to_string(),
            "abc-123".to_string(),
        ],
        false,
        &[],
        ShellSyntax::Posix,
    )
    .unwrap();
    assert_eq!(
        posix_quoted.suggested_command,
        r"'/opt/my apps/O'\''Connor/agy' --resume abc-123"
    );

    // 7. Re-extracting a recorded PowerShell `& '...'` line recovers `agy` cleanly
    let (extracted_cmd, extracted_argv) =
        extract_fg_cmd_argv_from_shell_line(&ps_quoted.suggested_command).unwrap();
    assert_eq!(extracted_cmd, "agy");
    assert_eq!(extracted_argv, win_agy_argv);
}
