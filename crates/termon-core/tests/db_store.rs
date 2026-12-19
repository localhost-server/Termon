use std::path::PathBuf;
use termon_core::capture::compress_bytes;
use termon_core::db::{
    ClosedKind, CommandRecord, FolderVisitRecord, HistoryFilter, HistorySessionSummary,
    HistoryStatusFilter, PaneRecord, PaneState, SessionEventRecord, SessionEventType,
    SessionRecord, SessionState, Store,
};
use termon_core::layout::{split_pane, LayoutNode, SplitDirection};

fn temp_db_path(name: &str) -> PathBuf {
    std::env::temp_dir()
        .join(format!("termon-db-test-{}-{}", name, uuid::Uuid::new_v4()))
        .join("nested")
        .join("termon.db")
}

fn cleanup_db_dir(db_path: &std::path::Path) {
    if let Some(root) = db_path.parent().and_then(|p| p.parent()) {
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn db_creates_0600_permissions_and_wal_mode() {
    let db_path = temp_db_path("perms_wal");
    let store = Store::open(&db_path).expect("Store::open should succeed");
    assert!(db_path.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&db_path)
            .expect("metadata should exist")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "DB file permissions must be 0600");
    }

    let conn = rusqlite::Connection::open(&db_path).expect("direct sqlite open");
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .expect("PRAGMA journal_mode");
    assert!(
        journal_mode.eq_ignore_ascii_case("wal"),
        "expected WAL mode, got {journal_mode}"
    );

    // Verify session-first schema: no `windows` table and no `window_id` column anywhere.
    let windows_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='windows'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(windows_count, 0);

    let window_id_cols: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name='window_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(window_id_cols, 0);

    drop(conn);
    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn session_pane_lineage_and_closed_stack_batch_semantics() {
    let db_path = temp_db_path("lineage_stack");
    let store = Store::open(&db_path).unwrap();

    // Create 4 sessions s1..s4 with root panes.
    for (idx, sid) in ["s1", "s2", "s3", "s4"].iter().enumerate() {
        let root_pane = format!("p_root_{}", idx + 1);
        let pid = if *sid == "s1" {
            "p1".to_string()
        } else {
            root_pane
        };
        let layout = LayoutNode::leaf(pid.clone());
        let session: SessionRecord = store
            .create_session(
                sid,
                &format!("tab {sid}"),
                &layout,
                Some(&pid),
                100 + idx as i64,
            )
            .unwrap();
        assert_eq!(session.state, SessionState::Active);

        let pane: PaneRecord = store
            .create_pane(
                &pid,
                sid,
                None,
                None,
                None,
                "/bin/bash",
                "/home/kali",
                100 + idx as i64,
            )
            .unwrap();
        assert_eq!(pane.state, PaneState::Active);
    }

    // Split s1 (p1 -> p2).
    let s1_split_layout = split_pane(
        &LayoutNode::leaf("p1"),
        "p1",
        "p2",
        SplitDirection::Vertical,
        0.5,
    )
    .unwrap();
    store
        .create_pane(
            "p2",
            "s1",
            Some("p1"),
            Some(SplitDirection::Vertical),
            Some(0.5),
            "/bin/bash",
            "/home/kali/repo",
            150,
        )
        .unwrap();
    store
        .update_session_layout("s1", &s1_split_layout, Some("p2"))
        .unwrap();

    // Close p2 (pushes ClosedKind::Pane).
    let pane_stack_entry = store.close_pane("p2", 200, true).unwrap().unwrap();
    assert_eq!(pane_stack_entry.kind, ClosedKind::Pane);
    assert_eq!(pane_stack_entry.target_ids, vec!["p2"]);
    store
        .update_session_layout("s1", &LayoutNode::leaf("p1"), Some("p1"))
        .unwrap();

    // Close s1..s4 together (pushes single ClosedKind::SessionBatch with 4 IDs).
    let batch_ids = vec![
        "s1".to_string(),
        "s2".to_string(),
        "s3".to_string(),
        "s4".to_string(),
    ];
    let batch_entry = store
        .close_sessions_batch(&batch_ids, 300)
        .unwrap()
        .unwrap();
    assert_eq!(batch_entry.kind, ClosedKind::SessionBatch);
    assert_eq!(batch_entry.target_ids, batch_ids);

    // Peek returns newest first without consuming.
    let peeked = store.peek_closed_stack(10).unwrap();
    assert_eq!(peeked.len(), 2);
    assert_eq!(peeked[0].kind, ClosedKind::SessionBatch);
    assert_eq!(peeked[1].kind, ClosedKind::Pane);

    // Pop pops the 4-session batch first, then p2 second.
    let first_pop = store.pop_closed_stack().unwrap().unwrap();
    assert_eq!(first_pop.kind, ClosedKind::SessionBatch);
    assert_eq!(first_pop.target_ids, vec!["s1", "s2", "s3", "s4"]);
    assert!(first_pop.restored_at.is_some());

    let second_pop = store.pop_closed_stack().unwrap().unwrap();
    assert_eq!(second_pop.kind, ClosedKind::Pane);
    assert_eq!(second_pop.target_ids, vec!["p2"]);
    assert!(second_pop.restored_at.is_some());

    assert!(store.pop_closed_stack().unwrap().is_none());
    assert!(store.peek_closed_stack(10).unwrap().is_empty());

    // inspect_session("s1") returns both p1 and p2 with session_events lineage.
    let inspected = store.inspect_session("s1").unwrap().unwrap();
    assert_eq!(inspected.session.id, "s1");
    assert_eq!(inspected.session.state, SessionState::Closed);
    let pane_ids: Vec<&str> = inspected.panes.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(pane_ids, vec!["p1", "p2"]);
    assert_eq!(inspected.panes[1].parent_pane_id.as_deref(), Some("p1"));
    assert_eq!(
        inspected.panes[1].split_direction,
        Some(SplitDirection::Vertical)
    );
    assert_eq!(inspected.panes[1].state, PaneState::Closed);

    let event_types: Vec<SessionEventType> =
        inspected.events.iter().map(|e| e.event_type).collect();
    assert!(event_types.contains(&SessionEventType::PaneCreated));
    assert!(event_types.contains(&SessionEventType::PaneSplit));
    assert!(event_types.contains(&SessionEventType::PaneClosed));
    assert!(event_types.contains(&SessionEventType::SessionClosed));

    // Also test explicit record_session_event.
    let ev: SessionEventRecord = store
        .record_session_event(
            "s1",
            Some("p2"),
            SessionEventType::PaneRestored,
            350,
            Some(r#"{"source":"test"}"#),
        )
        .unwrap();
    assert_eq!(ev.event_type, SessionEventType::PaneRestored);

    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn history_sorts_by_last_accessed_and_fts5_searches_commands_and_folders() {
    let db_path = temp_db_path("history_fts5");
    let store = Store::open(&db_path).unwrap();

    store
        .create_session("s1", "backend", &LayoutNode::leaf("p1"), Some("p1"), 100)
        .unwrap();
    store
        .create_pane("p1", "s1", None, None, None, "/bin/bash", "/home/kali", 100)
        .unwrap();

    store
        .create_session("s2", "frontend", &LayoutNode::leaf("p2"), Some("p2"), 200)
        .unwrap();
    store
        .create_pane(
            "p2",
            "s2",
            None,
            None,
            None,
            "/bin/bash",
            "/home/kali/web",
            200,
        )
        .unwrap();

    // Touch s1 at 300, then s2 at 400 -> [s2, s1].
    store.touch_session_access("s1", 300).unwrap();
    store.touch_session_access("s2", 400).unwrap();

    let all: Vec<HistorySessionSummary> = store
        .list_history_sessions(&HistoryFilter::default())
        .unwrap();
    let ordered_ids: Vec<&str> = all.iter().map(|h| h.session.id.as_str()).collect();
    assert_eq!(ordered_ids, vec!["s2", "s1"]);

    // Record folder visits and commands.
    let fv1: FolderVisitRecord = store
        .record_folder_visit("p1", "s1", "/home/kali/Projects/api/src", 310)
        .unwrap();
    assert_eq!(fv1.path, "/home/kali/Projects/api/src");
    store
        .update_pane_cwd("p1", "/home/kali/Projects/api/src", 310)
        .unwrap();

    let cmd1: i64 = store
        .insert_command_start(
            "p1",
            "s1",
            "/home/kali/Projects/api/src",
            "cargo test --workspace",
            320,
            Some(10),
        )
        .unwrap();
    store
        .finish_command(cmd1, 325, Some(0), Some(b"ok"), false)
        .unwrap();

    let cmd2: i64 = store
        .insert_command_start(
            "p2",
            "s2",
            "/home/kali/web",
            "claude --continue",
            410,
            Some(20),
        )
        .unwrap();
    store
        .finish_command(cmd2, 420, Some(1), Some(b"failed"), false)
        .unwrap();
    store.mark_fg_at_close(cmd2, true).unwrap();

    // FTS5 search: "cargo test" matches s1's command_text.
    let by_cmd = store
        .list_history_sessions(&HistoryFilter {
            query: Some("cargo test".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        by_cmd
            .iter()
            .map(|s| s.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s1"]
    );

    // FTS5 search: "api/src" (contains '/') matches cwd safely without FTS5 syntax error.
    let by_cwd = store
        .list_history_sessions(&HistoryFilter {
            query: Some("api/src".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        by_cwd
            .iter()
            .map(|s| s.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s1"]
    );

    // Special FTS5 punctuation queries ("--continue", "--workspace", "/", quotes) must never error.
    let by_dash = store
        .list_history_sessions(&HistoryFilter {
            query: Some("--continue".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        by_dash
            .iter()
            .map(|s| s.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s2"]
    );

    let by_slash_only = store
        .list_history_sessions(&HistoryFilter {
            query: Some("/".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(!by_slash_only.is_empty());

    let by_quote = store
        .list_history_sessions(&HistoryFilter {
            query: Some("\"cargo\"".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        by_quote
            .iter()
            .map(|s| s.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s1"]
    );

    // Status filter: Failed returns only s2.
    let failed = store
        .list_history_sessions(&HistoryFilter {
            status: HistoryStatusFilter::Failed,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        failed
            .iter()
            .map(|s| s.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s2"]
    );

    // Both sessions are still active -> list_crashed_active_sessions returns both.
    let crashed = store.list_crashed_active_sessions().unwrap();
    assert_eq!(crashed.len(), 2);

    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn delete_cascades_and_reconciles_closed_stack_and_fts5() {
    let db_path = temp_db_path("delete_prune");
    let store = Store::open(&db_path).unwrap();

    // Session s1 with p1 and split p2.
    let s1_layout = split_pane(
        &LayoutNode::leaf("p1"),
        "p1",
        "p2",
        SplitDirection::Horizontal,
        0.5,
    )
    .unwrap();
    store
        .create_session("s1", "one", &s1_layout, Some("p2"), 100)
        .unwrap();
    store
        .create_pane("p1", "s1", None, None, None, "/bin/bash", "/tmp/one", 100)
        .unwrap();
    store
        .create_pane(
            "p2",
            "s1",
            Some("p1"),
            Some(SplitDirection::Horizontal),
            Some(0.5),
            "/bin/bash",
            "/tmp/one",
            110,
        )
        .unwrap();

    // Session s2 with p3.
    store
        .create_session("s2", "two", &LayoutNode::leaf("p3"), Some("p3"), 120)
        .unwrap();
    store
        .create_pane("p3", "s2", None, None, None, "/bin/bash", "/tmp/two", 120)
        .unwrap();

    // Commands and scrollback snapshots for pruning + FTS5 deletion checks.
    let old_blob = compress_bytes(b"old output data").unwrap();
    let new_blob = compress_bytes(b"new output data").unwrap();

    let c_old = store
        .insert_command_start("p1", "s1", "/tmp/one", "cargo check old", 130, Some(1))
        .unwrap();
    store
        .finish_command(c_old, 140, Some(0), Some(&old_blob), false)
        .unwrap();

    let c_del = store
        .insert_command_start("p1", "s1", "/tmp/one", "unique_delete_target", 150, Some(2))
        .unwrap();
    store
        .finish_command(c_del, 160, Some(0), Some(&old_blob), false)
        .unwrap();

    let c_new = store
        .insert_command_start("p3", "s2", "/tmp/two", "cargo build new", 500, Some(1))
        .unwrap();
    store
        .finish_command(c_new, 520, Some(0), Some(&new_blob), true)
        .unwrap();

    store
        .save_scrollback_snapshot("p1", 150, 20, &compress_bytes(b"old scroll").unwrap())
        .unwrap();
    store
        .save_scrollback_snapshot("p3", 520, 30, &compress_bytes(b"new scroll").unwrap())
        .unwrap();

    // Test prune_old_blobs clears output_blob and scrollback_snapshots < cutoff while keeping metadata.
    store.prune_old_blobs(300).unwrap();
    assert!(store.load_scrollback_snapshot("p1").unwrap().is_none());
    assert!(store.load_scrollback_snapshot("p3").unwrap().is_some());

    let s1_inspected = store.inspect_session("s1").unwrap().unwrap();
    let old_cmd_record: &CommandRecord = s1_inspected
        .commands
        .iter()
        .find(|c| c.id == c_old)
        .unwrap();
    assert_eq!(old_cmd_record.command_text, "cargo check old");
    assert_eq!(old_cmd_record.exit_code, Some(0));
    assert!(old_cmd_record.output_blob.is_none());

    let s2_inspected = store.inspect_session("s2").unwrap().unwrap();
    let new_cmd_record = s2_inspected
        .commands
        .iter()
        .find(|c| c.id == c_new)
        .unwrap();
    assert_eq!(
        new_cmd_record.output_blob.as_deref(),
        Some(new_blob.as_slice())
    );
    assert!(new_cmd_record.output_truncated);

    // Delete single command -> FTS5 no longer returns it.
    assert_eq!(
        store
            .list_history_sessions(&HistoryFilter {
                query: Some("unique_delete_target".to_string()),
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );
    store.delete_command(c_del).unwrap();
    assert!(store
        .list_history_sessions(&HistoryFilter {
            query: Some("unique_delete_target".to_string()),
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // Push p2 pane entry and [s1, s2] batch entry onto closed_stack.
    store.close_pane("p2", 600, true).unwrap();
    store
        .close_sessions_batch(&["s1".to_string(), "s2".to_string()], 700)
        .unwrap();

    // Delete session s1 -> cascades panes/commands/folders and reconciles closed_stack.
    store.delete_session("s1").unwrap();
    assert!(store.inspect_session("s1").unwrap().is_none());
    assert!(store
        .list_history_sessions(&HistoryFilter {
            query: Some("cargo check old".to_string()),
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // closed_stack should have removed p2's pane entry AND removed "s1" from the batch, leaving ["s2"].
    let stack = store.peek_closed_stack(10).unwrap();
    assert_eq!(stack.len(), 1);
    assert_eq!(stack[0].kind, ClosedKind::SessionBatch);
    assert_eq!(stack[0].target_ids, vec!["s2"]);

    // Deleting s2 removes the remaining batch row because target_ids becomes empty.
    store.delete_session("s2").unwrap();
    assert!(store.peek_closed_stack(10).unwrap().is_empty());

    // Re-populate and verify clear_history_since(None).
    store
        .create_session("s3", "three", &LayoutNode::leaf("p4"), Some("p4"), 800)
        .unwrap();
    store
        .create_pane("p4", "s3", None, None, None, "/bin/bash", "/tmp", 800)
        .unwrap();
    store
        .insert_command_start("p4", "s3", "/tmp", "echo bye", 810, None)
        .unwrap();
    store
        .close_sessions_batch(&["s3".to_string()], 820)
        .unwrap();
    store.clear_history_since(None).unwrap();
    assert!(store
        .list_history_sessions(&HistoryFilter::default())
        .unwrap()
        .is_empty());
    assert!(store.peek_closed_stack(10).unwrap().is_empty());
    assert!(store.search_commands("echo bye", 10).unwrap().is_empty());

    // Ensure inserting a new command after full clear has no stale FTS5 tokens from prior rows.
    store
        .create_session("s4", "four", &LayoutNode::leaf("p5"), Some("p5"), 900)
        .unwrap();
    store
        .create_pane("p5", "s4", None, None, None, "/bin/bash", "/tmp", 900)
        .unwrap();
    store
        .insert_command_start("p5", "s4", "/tmp", "pwd", 910, None)
        .unwrap();
    assert!(store.search_commands("bye", 10).unwrap().is_empty());
    assert_eq!(store.search_commands("pwd", 10).unwrap().len(), 1);

    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn undo_grace_pane_state_folder_dedup_direct_fts5_and_partial_clear() {
    let db_path = temp_db_path("edge_cases");

    // Pre-create file with loose 0644 permissions on Unix to verify Store::open tightens it to 0600.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        std::fs::write(&db_path, b"").unwrap();
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    let store = Store::open(&db_path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let layout = split_pane(
        &LayoutNode::leaf("p1"),
        "p1",
        "p2",
        SplitDirection::Vertical,
        0.5,
    )
    .unwrap();
    store
        .create_session("s1", "initial", &layout, Some("p2"), 100)
        .unwrap();
    store.update_session_title("s1", "renamed").unwrap();
    assert_eq!(store.get_session("s1").unwrap().unwrap().title, "renamed");

    store
        .create_pane("p1", "s1", None, None, None, "/bin/bash", "/a", 100)
        .unwrap();
    store
        .create_pane(
            "p2",
            "s1",
            Some("p1"),
            Some(SplitDirection::Vertical),
            Some(0.5),
            "/bin/bash",
            "/b",
            110,
        )
        .unwrap();

    // Folder visit consecutive deduplication & revisit left_at tracking.
    let fv_a1 = store.record_folder_visit("p1", "s1", "/a", 120).unwrap();
    let fv_a1_dup = store.record_folder_visit("p1", "s1", "/a", 130).unwrap();
    assert_eq!(fv_a1.id, fv_a1_dup.id);
    store.record_folder_visit("p1", "s1", "/b", 140).unwrap();
    store.record_folder_visit("p1", "s1", "/a", 150).unwrap();
    let inspected = store.inspect_session("s1").unwrap().unwrap();
    assert_eq!(inspected.folder_visits.len(), 3);
    assert_eq!(inspected.folder_visits[0].left_at, Some(140));
    assert_eq!(inspected.folder_visits[1].left_at, Some(150));
    assert_eq!(inspected.folder_visits[2].left_at, None);

    // UndoGrace metadata persistence for Smart Resume.
    let argv = vec![
        "agy".to_string(),
        "--chat".to_string(),
        "my chat".to_string(),
    ];
    store
        .mark_pane_state(
            "p2",
            PaneState::UndoGrace,
            Some(200),
            Some("agy"),
            Some(&argv),
        )
        .unwrap();
    let p2 = store.get_pane("p2").unwrap().unwrap();
    assert_eq!(p2.state, PaneState::UndoGrace);
    assert_eq!(p2.last_fg_cmd.as_deref(), Some("agy"));
    assert_eq!(p2.last_fg_argv.as_ref(), Some(&argv));

    store
        .mark_pane_state("p2", PaneState::Active, None, None, None)
        .unwrap();
    assert_eq!(
        store.get_pane("p2").unwrap().unwrap().state,
        PaneState::Active
    );

    // Direct commands_fts query on cwd without any folder_visits entry for "api/src".
    let cmd_id = store
        .insert_command_start(
            "p2",
            "s1",
            "/srv/only_cmd/api/src",
            "pytest -k foo",
            210,
            Some(5),
        )
        .unwrap();
    let direct_hits = store.search_commands("api/src", 10).unwrap();
    assert_eq!(direct_hits.len(), 1);
    assert_eq!(direct_hits[0].id, cmd_id);

    // delete_pane reconciles active layout_json, focused_pane_id, commands_fts, and closed_stack.
    store.delete_pane("p2").unwrap();
    assert!(store.get_pane("p2").unwrap().is_none());
    assert!(store.search_commands("api/src", 10).unwrap().is_empty());
    let s1_after_del = store.get_session("s1").unwrap().unwrap();
    assert_eq!(s1_after_del.layout, LayoutNode::leaf("p1"));
    assert_eq!(s1_after_del.focused_pane_id.as_deref(), Some("p1"));

    // Closed vs Open filters, mark_closed_stack_restored, and clear_history_since(Some(cutoff)).
    store
        .create_session(
            "s_old",
            "old",
            &LayoutNode::leaf("p_old"),
            Some("p_old"),
            50,
        )
        .unwrap();
    store
        .create_pane("p_old", "s_old", None, None, None, "/bin/bash", "/old", 50)
        .unwrap();
    store
        .insert_command_start("p_old", "s_old", "/old", "echo old", 60, None)
        .unwrap();
    let old_stack = store
        .close_sessions_batch(&["s_old".to_string()], 70)
        .unwrap()
        .unwrap();

    store
        .create_session(
            "s_new",
            "new",
            &LayoutNode::leaf("p_new"),
            Some("p_new"),
            300,
        )
        .unwrap();
    store
        .create_pane("p_new", "s_new", None, None, None, "/bin/bash", "/new", 300)
        .unwrap();
    store
        .insert_command_start("p_new", "s_new", "/new", "echo new", 310, None)
        .unwrap();
    store
        .close_sessions_batch(&["s_new".to_string()], 320)
        .unwrap();

    // Open filter returns s1 only; Closed returns [s_new, s_old].
    assert_eq!(
        store
            .list_history_sessions(&HistoryFilter {
                status: HistoryStatusFilter::Open,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .map(|h| h.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s1"]
    );
    assert_eq!(
        store
            .list_history_sessions(&HistoryFilter {
                status: HistoryStatusFilter::Closed,
                ..Default::default()
            })
            .unwrap()
            .iter()
            .map(|h| h.session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s_new", "s_old"]
    );

    // Out-of-order restore of s_old leaves s_new on stack.
    assert!(store
        .mark_closed_stack_restored(old_stack.id, 330)
        .unwrap()
        .is_some());
    store
        .mark_session_state("s_old", SessionState::Active, None)
        .unwrap();
    assert_eq!(
        store.get_session("s_old").unwrap().unwrap().state,
        SessionState::Active
    );
    store
        .mark_session_state("s_old", SessionState::Closed, Some(70))
        .unwrap();

    // Clear only entries >= 250: s_new is deleted, s_old and active s1 (with earlier visits) survive.
    store.clear_history_since(Some(250)).unwrap();
    assert!(store.get_session("s_new").unwrap().is_none());
    assert!(store.get_session("s_old").unwrap().is_some());
    assert!(store.get_session("s1").unwrap().is_some());
    assert!(store.peek_closed_stack(10).unwrap().is_empty());

    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn collects_unreferenced_ai_links_on_delete_and_finalizes_stale_undo_grace() {
    use termon_core::resume::LinkedAiConversation;

    let db_path = temp_db_path("ai-links-delete");
    let store = Store::open(&db_path).expect("open store");

    for (sid, title, pid, ts) in [
        ("s1", "agy-1", "p1", 100),
        ("s2", "agy-shared", "p2", 200),
        ("s3", "agy-other", "p3", 300),
    ] {
        let layout = LayoutNode::leaf(pid);
        store
            .create_session(sid, title, &layout, Some(pid), ts)
            .unwrap();
        store
            .create_pane(pid, sid, None, None, None, "/bin/fish", "/home/kali", ts)
            .unwrap();
    }

    // p1 & p2 share conv-shared; p3 exclusively owns conv-unique
    let shared_argv = vec![
        "agy".to_string(),
        "--resume".to_string(),
        "conv-shared".to_string(),
    ];
    let unique_argv = vec![
        "agy".to_string(),
        "--resume".to_string(),
        "conv-unique".to_string(),
    ];
    store
        .mark_pane_state(
            "p1",
            PaneState::Closed,
            Some(150),
            Some("agy"),
            Some(&shared_argv),
        )
        .unwrap();
    store
        .mark_pane_state(
            "p2",
            PaneState::Active,
            None,
            Some("agy"),
            Some(&shared_argv),
        )
        .unwrap();
    store
        .mark_pane_state(
            "p3",
            PaneState::UndoGrace,
            Some(350),
            Some("agy"),
            Some(&unique_argv),
        )
        .unwrap();
    store
        .mark_session_state("s3", SessionState::UndoGrace, Some(350))
        .unwrap();

    // Deleting s1 must NOT return conv-shared because active p2 still references it
    assert!(store
        .unreferenced_ai_links_for_session_delete("s1")
        .unwrap()
        .is_empty());

    // Finalize stale undo_grace flips s3 & p3 to closed
    store.finalize_stale_undo_grace(400).unwrap();
    assert_eq!(
        store.get_session("s3").unwrap().unwrap().state,
        SessionState::Closed
    );

    // Deleting s3 returns conv-unique
    assert_eq!(
        store
            .unreferenced_ai_links_for_session_delete("s3")
            .unwrap(),
        vec![LinkedAiConversation::Agy {
            conversation_id: "conv-unique".to_string(),
        }]
    );

    // Clear all closed history also returns conv-unique (and skips conv-shared still on active p2)
    assert_eq!(
        store.unreferenced_ai_links_for_clear_since(None).unwrap(),
        vec![LinkedAiConversation::Agy {
            conversation_id: "conv-unique".to_string(),
        }]
    );

    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn folder_visits_and_history_trail_deduplicate_windows_slashes_trailing_sep_and_case() {
    let db_path = temp_db_path("win-folder-dedup");
    let store = Store::open(&db_path).expect("open store");

    store
        .create_session(
            "s-win",
            "PowerShell",
            &LayoutNode::leaf("p-win"),
            Some("p-win"),
            1000,
        )
        .unwrap();
    store
        .create_pane(
            "p-win",
            "s-win",
            None,
            None,
            None,
            "powershell.exe",
            r"C:\Users\Alice\OneDrive\Desktop\Test\",
            1000,
        )
        .unwrap();

    // Alternate backslash + trailing slash, forward slash, and lowercase drive/path repeatedly.
    let v1 = store
        .record_folder_visit(
            "p-win",
            "s-win",
            r"C:\Users\Alice\OneDrive\Desktop\Test\",
            1000,
        )
        .unwrap();
    let v2 = store
        .record_folder_visit(
            "p-win",
            "s-win",
            "C:/Users/Alice/OneDrive/Desktop/Test",
            1010,
        )
        .unwrap();
    let v3 = store
        .record_folder_visit(
            "p-win",
            "s-win",
            r"c:\users\alice\onedrive\desktop\test\",
            1020,
        )
        .unwrap();
    let v3_verbatim = store
        .record_folder_visit(
            "p-win",
            "s-win",
            r"\\?\C:\Users\Alice\OneDrive\Desktop\Test\",
            1025,
        )
        .unwrap();

    assert_eq!(v1.id, v2.id);
    assert_eq!(v1.id, v3.id);
    assert_eq!(v1.id, v3_verbatim.id);
    assert_eq!(v1.path, r"C:\Users\Alice\OneDrive\Desktop\Test");

    // Moving to a different folder records a second entry, normalized cleanly.
    let v4 = store
        .record_folder_visit("p-win", "s-win", "C:/Users/Alice/Projects/", 1030)
        .unwrap();
    assert_ne!(v4.id, v1.id);
    assert_eq!(v4.path, r"C:\Users\Alice\Projects");

    let history = store
        .list_history_sessions(&HistoryFilter::default())
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].folder_trail,
        vec![
            r"C:\Users\Alice\OneDrive\Desktop\Test".to_string(),
            r"C:\Users\Alice\Projects".to_string(),
        ]
    );

    let inspected = store.inspect_session("s-win").unwrap().unwrap();
    assert_eq!(inspected.folder_visits.len(), 2);
    assert_eq!(
        inspected.folder_visits[0].path,
        r"C:\Users\Alice\OneDrive\Desktop\Test"
    );

    drop(store);
    cleanup_db_dir(&db_path);
}

#[test]
fn commands_finalize_on_next_start_pane_close_and_startup_heal() {
    let db_path = temp_db_path("cmd-finalize");
    let store = Store::open(&db_path).unwrap();

    store
        .create_session("s1", "dev", &LayoutNode::leaf("p1"), Some("p1"), 1000)
        .unwrap();
    store
        .create_pane("p1", "s1", None, None, None, "/bin/bash", "/home/dev", 1000)
        .unwrap();

    // Starting a second command automatically finalizes the prior unfinished command on the same pane.
    let c1 = store
        .insert_command_start("p1", "s1", "/home/dev", "agy --resume abc", 1010, Some(1))
        .unwrap();
    let c2 = store
        .insert_command_start("p1", "s1", "/home/dev", "git status", 1050, Some(2))
        .unwrap();

    let cmds = store.inspect_session("s1").unwrap().unwrap().commands;
    let r1 = cmds.iter().find(|c| c.id == c1).unwrap();
    let r2 = cmds.iter().find(|c| c.id == c2).unwrap();
    assert_eq!(r1.ended_at, Some(1050));
    assert_eq!(r2.ended_at, None);

    // Closing the pane finalizes its remaining open command.
    store.close_pane("p1", 1100, false).unwrap();
    let cmds_after_close = store.inspect_session("s1").unwrap().unwrap().commands;
    assert_eq!(
        cmds_after_close
            .iter()
            .find(|c| c.id == c2)
            .unwrap()
            .ended_at,
        Some(1100)
    );

    // Simulate a legacy DB that already has a closed pane with an orphaned ended_at IS NULL row,
    // and verify finalize_stale_undo_grace heals it automatically on daemon startup.
    let c_orphan = store
        .insert_command_start("p1", "s1", "/home/dev", "legacy-stuck", 1060, Some(3))
        .unwrap();
    assert_eq!(
        store
            .inspect_session("s1")
            .unwrap()
            .unwrap()
            .commands
            .iter()
            .find(|c| c.id == c_orphan)
            .unwrap()
            .ended_at,
        None
    );
    store.finalize_stale_undo_grace(1200).unwrap();
    let healed = store.inspect_session("s1").unwrap().unwrap().commands;
    assert!(healed.iter().all(|c| c.ended_at.is_some()));

    drop(store);
    cleanup_db_dir(&db_path);
}
