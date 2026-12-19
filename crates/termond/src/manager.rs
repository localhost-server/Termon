use crate::proc_inspect::{inspect_shell_process, is_command_running};
use crate::pty_session::{
    local_hostname, PaneSemanticEvent, PtyError, PtyHandle, PtyReadEvent, PtyStreamTracker,
};
use crate::shell_hooks::{default_shell, prepare_shell_launch};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use termon_core::capture::{compress_bytes, decompress_bytes};
use termon_core::config::{load_config, save_config, Config, SmartResumeRule};
use termon_core::db::{
    normalize_stored_path, ClosedKind, ClosedStackEntry, CommandRecord, DbError, HistoryFilter,
    HistorySessionSummary, HistoryStatusFilter, PaneRecord, PaneState, ScrollbackSnapshot,
    SessionEventType, SessionInspection, SessionRecord, SessionState, Store,
};
use termon_core::layout::{
    active_pane_ids, reinsert_pane, remove_pane, resize_split, split_pane, LayoutNode,
    SplitDirection,
};
use termon_core::protocol::{
    ClientRequest, DaemonEvent, DaemonResponse, DeleteHistoryTarget, LivePaneInfo, LiveSessionInfo,
    RestoredPaneData, RestoredSessionData, UndoGraceInfo,
};
use termon_core::resume::{
    delete_linked_ai_conversation, enrich_resume_argv_for_cwd, extract_fg_cmd_argv_from_shell_line,
    list_agy_conversation_ids_for_cwd, list_claude_session_ids_for_cwd, suggest_resume_for_shell,
    LinkedAiConversation, ShellSyntax,
};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, Notify};
use tokio::task::JoinHandle;
use uuid::Uuid;

const DB_QUEUE_CAPACITY: usize = 1024;
const BROADCAST_CAPACITY: usize = 4096;
const CHECKPOINT_INTERVAL_SECS: u64 = 30;
const FG_POLL_INTERVAL_SECS: u64 = 2;
const OUTPUT_PREVIEW_MAX_BYTES: usize = 4096;
const DEFAULT_RESTORE_COLS: u16 = 80;
const DEFAULT_RESTORE_ROWS: u16 = 24;

/// Errors returned while initializing [`SessionManager`].
#[derive(Debug, Error)]
pub enum ManagerError {
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("config error: {0}")]
    Config(#[from] termon_core::config::ConfigError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("PTY error: {0}")]
    Pty(#[from] PtyError),
    #[error("DB worker channel closed")]
    DbWorkerClosed,
}

/// Raw PTY output chunk broadcast by [`SessionManager`] on its dedicated high-volume channel.
#[derive(Debug, Clone)]
pub struct PtyBroadcast {
    pub pane_id: String,
    pub data: Vec<u8>,
}

const EVENT_BROADCAST_CAPACITY: usize = 2048;

enum DbOp {
    CreateSession {
        id: String,
        title: String,
        layout: LayoutNode,
        focused_pane_id: Option<String>,
        opened_at: i64,
        reply: oneshot::Sender<Result<SessionRecord, DbError>>,
    },
    TouchSessionAccess {
        session_id: String,
        accessed_at: i64,
    },
    UpdateSessionTitle {
        session_id: String,
        title: String,
    },
    UpdateSessionLayout {
        session_id: String,
        layout: LayoutNode,
        focused_pane_id: Option<String>,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    MarkSessionState {
        session_id: String,
        state: SessionState,
        closed_at: Option<i64>,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    CloseSessionsBatch {
        session_ids: Vec<String>,
        closed_at: i64,
        reply: oneshot::Sender<Result<Option<ClosedStackEntry>, DbError>>,
    },
    CreatePane {
        id: String,
        session_id: String,
        parent_pane_id: Option<String>,
        split_direction: Option<SplitDirection>,
        split_ratio: Option<f32>,
        shell: String,
        initial_cwd: String,
        opened_at: i64,
        reply: oneshot::Sender<Result<PaneRecord, DbError>>,
    },
    GetPane {
        pane_id: String,
        reply: oneshot::Sender<Result<Option<PaneRecord>, DbError>>,
    },
    ClosePane {
        pane_id: String,
        closed_at: i64,
        push_to_stack: bool,
        reply: oneshot::Sender<Result<Option<ClosedStackEntry>, DbError>>,
    },
    MarkPaneState {
        pane_id: String,
        state: PaneState,
        closed_at: Option<i64>,
        last_fg_cmd: Option<String>,
        last_fg_argv: Option<Vec<String>>,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    UpdatePaneCwd {
        pane_id: String,
        cwd: String,
        accessed_at: i64,
    },
    UpdatePaneFgCmd {
        pane_id: String,
        last_fg_cmd: Option<String>,
        last_fg_argv: Option<Vec<String>>,
    },
    RecordSessionEvent {
        session_id: String,
        pane_id: Option<String>,
        event_type: SessionEventType,
        occurred_at: i64,
        meta_json: Option<String>,
    },
    RecordFolderVisit {
        pane_id: String,
        session_id: String,
        path: String,
        entered_at: i64,
    },
    InsertCommandStart {
        pane_id: String,
        session_id: String,
        cwd: String,
        command_text: String,
        started_at: i64,
        scrollback_line_anchor: Option<i64>,
        reply: oneshot::Sender<Result<i64, DbError>>,
    },
    FinishCommand {
        command_id: i64,
        ended_at: i64,
        exit_code: Option<i32>,
        output_blob: Option<Vec<u8>>,
        output_truncated: bool,
    },
    MarkFgAtClose {
        command_id: i64,
        was_fg_at_close: bool,
    },
    SaveScrollbackSnapshot {
        pane_id: String,
        captured_at: i64,
        line_count: i64,
        ansi_blob: Vec<u8>,
    },
    LoadScrollbackSnapshot {
        pane_id: String,
        reply: oneshot::Sender<Result<Option<ScrollbackSnapshot>, DbError>>,
    },
    PopClosedStackAt {
        restored_at: i64,
        reply: oneshot::Sender<Result<Option<ClosedStackEntry>, DbError>>,
    },
    MarkClosedStackRestored {
        stack_id: i64,
        restored_at: i64,
        reply: oneshot::Sender<Result<Option<ClosedStackEntry>, DbError>>,
    },
    MarkClosedStackTargetRestored {
        kind: ClosedKind,
        target_id: String,
        restored_at: i64,
    },
    PeekClosedStack {
        limit: usize,
        reply: oneshot::Sender<Result<Vec<ClosedStackEntry>, DbError>>,
    },
    ListHistorySessions {
        filter: HistoryFilter,
        reply: oneshot::Sender<Result<Vec<HistorySessionSummary>, DbError>>,
    },
    InspectSession {
        session_id: String,
        reply: oneshot::Sender<Result<Option<SessionInspection>, DbError>>,
    },
    DeleteCommand {
        command_id: i64,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    DeletePane {
        pane_id: String,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    DeleteSession {
        session_id: String,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    ClearHistorySince {
        min_ts: Option<i64>,
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    CollectAiLinksForPaneDelete {
        pane_id: String,
        reply: oneshot::Sender<Result<Vec<LinkedAiConversation>, DbError>>,
    },
    CollectAiLinksForSessionDelete {
        session_id: String,
        reply: oneshot::Sender<Result<Vec<LinkedAiConversation>, DbError>>,
    },
    CollectAiLinksForClearSince {
        min_ts: Option<i64>,
        reply: oneshot::Sender<Result<Vec<LinkedAiConversation>, DbError>>,
    },
    PruneOldBlobs {
        cutoff_ts: i64,
    },
    ListCrashedActiveSessions {
        reply: oneshot::Sender<Result<Vec<SessionRecord>, DbError>>,
    },
    DismissCrashedSessions {
        session_ids: Vec<String>,
        closed_at: i64,
        reply: oneshot::Sender<Result<usize, DbError>>,
    },
    Flush {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
struct DbHandle {
    tx: mpsc::Sender<DbOp>,
}

impl DbHandle {
    fn spawn(store: Store) -> Result<Self, ManagerError> {
        let (tx, mut rx) = mpsc::channel::<DbOp>(DB_QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("termond-db-worker".to_string())
            .spawn(move || {
                while let Some(op) = rx.blocking_recv() {
                    handle_db_op(&store, op);
                }
            })?;
        Ok(Self { tx })
    }

    async fn send_fire_and_forget(&self, op: DbOp) {
        let _ = self.tx.send(op).await;
    }

    async fn call<T, F>(&self, build: F) -> Result<T, DbError>
    where
        F: FnOnce(oneshot::Sender<Result<T, DbError>>) -> DbOp,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(build(reply_tx))
            .await
            .map_err(|_| DbError::InvalidValue("DB worker unavailable".to_string()))?;
        reply_rx
            .await
            .map_err(|_| DbError::InvalidValue("DB worker dropped reply".to_string()))?
    }

    async fn flush(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(DbOp::Flush { reply: reply_tx }).await.is_ok() {
            let _ = reply_rx.await;
        }
    }
}

fn handle_db_op(store: &Store, op: DbOp) {
    match op {
        DbOp::CreateSession {
            id,
            title,
            layout,
            focused_pane_id,
            opened_at,
            reply,
        } => {
            let _ = reply.send(store.create_session(
                &id,
                &title,
                &layout,
                focused_pane_id.as_deref(),
                opened_at,
            ));
        }
        DbOp::TouchSessionAccess {
            session_id,
            accessed_at,
        } => {
            let _ = store.touch_session_access(&session_id, accessed_at);
        }
        DbOp::UpdateSessionTitle { session_id, title } => {
            let _ = store.update_session_title(&session_id, &title);
        }
        DbOp::UpdateSessionLayout {
            session_id,
            layout,
            focused_pane_id,
            reply,
        } => {
            let _ = reply.send(store.update_session_layout(
                &session_id,
                &layout,
                focused_pane_id.as_deref(),
            ));
        }
        DbOp::MarkSessionState {
            session_id,
            state,
            closed_at,
            reply,
        } => {
            let _ = reply.send(store.mark_session_state(&session_id, state, closed_at));
        }
        DbOp::CloseSessionsBatch {
            session_ids,
            closed_at,
            reply,
        } => {
            let _ = reply.send(store.close_sessions_batch(&session_ids, closed_at));
        }
        DbOp::CreatePane {
            id,
            session_id,
            parent_pane_id,
            split_direction,
            split_ratio,
            shell,
            initial_cwd,
            opened_at,
            reply,
        } => {
            let _ = reply.send(store.create_pane(
                &id,
                &session_id,
                parent_pane_id.as_deref(),
                split_direction,
                split_ratio,
                &shell,
                &initial_cwd,
                opened_at,
            ));
        }
        DbOp::GetPane { pane_id, reply } => {
            let _ = reply.send(store.get_pane(&pane_id));
        }
        DbOp::ClosePane {
            pane_id,
            closed_at,
            push_to_stack,
            reply,
        } => {
            let _ = reply.send(store.close_pane(&pane_id, closed_at, push_to_stack));
        }
        DbOp::MarkPaneState {
            pane_id,
            state,
            closed_at,
            last_fg_cmd,
            last_fg_argv,
            reply,
        } => {
            let _ = reply.send(store.mark_pane_state(
                &pane_id,
                state,
                closed_at,
                last_fg_cmd.as_deref(),
                last_fg_argv.as_deref(),
            ));
        }
        DbOp::UpdatePaneCwd {
            pane_id,
            cwd,
            accessed_at,
        } => {
            let _ = store.update_pane_cwd(&pane_id, &cwd, accessed_at);
        }
        DbOp::UpdatePaneFgCmd {
            pane_id,
            last_fg_cmd,
            last_fg_argv,
        } => {
            let _ =
                store.update_pane_fg_cmd(&pane_id, last_fg_cmd.as_deref(), last_fg_argv.as_deref());
        }
        DbOp::RecordSessionEvent {
            session_id,
            pane_id,
            event_type,
            occurred_at,
            meta_json,
        } => {
            let _ = store.record_session_event(
                &session_id,
                pane_id.as_deref(),
                event_type,
                occurred_at,
                meta_json.as_deref(),
            );
        }
        DbOp::RecordFolderVisit {
            pane_id,
            session_id,
            path,
            entered_at,
        } => {
            let _ = store.record_folder_visit(&pane_id, &session_id, &path, entered_at);
        }
        DbOp::InsertCommandStart {
            pane_id,
            session_id,
            cwd,
            command_text,
            started_at,
            scrollback_line_anchor,
            reply,
        } => {
            let _ = reply.send(store.insert_command_start(
                &pane_id,
                &session_id,
                &cwd,
                &command_text,
                started_at,
                scrollback_line_anchor,
            ));
        }
        DbOp::FinishCommand {
            command_id,
            ended_at,
            exit_code,
            output_blob,
            output_truncated,
        } => {
            let _ = store.finish_command(
                command_id,
                ended_at,
                exit_code,
                output_blob.as_deref(),
                output_truncated,
            );
        }
        DbOp::MarkFgAtClose {
            command_id,
            was_fg_at_close,
        } => {
            let _ = store.mark_fg_at_close(command_id, was_fg_at_close);
        }
        DbOp::SaveScrollbackSnapshot {
            pane_id,
            captured_at,
            line_count,
            ansi_blob,
        } => {
            let _ = store.save_scrollback_snapshot(&pane_id, captured_at, line_count, &ansi_blob);
        }
        DbOp::LoadScrollbackSnapshot { pane_id, reply } => {
            let _ = reply.send(store.load_scrollback_snapshot(&pane_id));
        }
        DbOp::PopClosedStackAt { restored_at, reply } => {
            let _ = reply.send(store.pop_closed_stack_at(restored_at));
        }
        DbOp::MarkClosedStackRestored {
            stack_id,
            restored_at,
            reply,
        } => {
            let _ = reply.send(store.mark_closed_stack_restored(stack_id, restored_at));
        }
        DbOp::MarkClosedStackTargetRestored {
            kind,
            target_id,
            restored_at,
        } => {
            let _ = store.mark_closed_stack_target_restored(kind, &target_id, restored_at);
        }
        DbOp::PeekClosedStack { limit, reply } => {
            let _ = reply.send(store.peek_closed_stack(limit));
        }
        DbOp::ListHistorySessions { filter, reply } => {
            let _ = reply.send(store.list_history_sessions(&filter));
        }
        DbOp::InspectSession { session_id, reply } => {
            let _ = reply.send(store.inspect_session(&session_id));
        }
        DbOp::DeleteCommand { command_id, reply } => {
            let _ = reply.send(store.delete_command(command_id));
        }
        DbOp::DeletePane { pane_id, reply } => {
            let _ = reply.send(store.delete_pane(&pane_id));
        }
        DbOp::DeleteSession { session_id, reply } => {
            let _ = reply.send(store.delete_session(&session_id));
        }
        DbOp::ClearHistorySince { min_ts, reply } => {
            let _ = reply.send(store.clear_history_since(min_ts));
        }
        DbOp::CollectAiLinksForPaneDelete { pane_id, reply } => {
            let _ = reply.send(store.unreferenced_ai_links_for_pane_delete(&pane_id));
        }
        DbOp::CollectAiLinksForSessionDelete { session_id, reply } => {
            let _ = reply.send(store.unreferenced_ai_links_for_session_delete(&session_id));
        }
        DbOp::CollectAiLinksForClearSince { min_ts, reply } => {
            let _ = reply.send(store.unreferenced_ai_links_for_clear_since(min_ts));
        }
        DbOp::PruneOldBlobs { cutoff_ts } => {
            let _ = store.prune_old_blobs(cutoff_ts);
        }
        DbOp::ListCrashedActiveSessions { reply } => {
            let _ = reply.send(store.list_crashed_active_sessions());
        }
        DbOp::DismissCrashedSessions {
            session_ids,
            closed_at,
            reply,
        } => {
            let _ = reply.send(store.dismiss_crashed_sessions(&session_ids, closed_at));
        }
        DbOp::Flush { reply } => {
            let _ = reply.send(());
        }
    }
}

struct LiveSession {
    record: SessionRecord,
    incognito: bool,
}

#[derive(Debug, Clone, Default)]
struct IncognitoCwdBaseline {
    agy_ids: HashSet<String>,
    claude_ids: HashSet<String>,
    ran_agy: bool,
    ran_claude: bool,
}

struct LivePane {
    pane_id: String,
    session_id: String,
    parent_pane_id: Option<String>,
    split_direction: Option<SplitDirection>,
    split_ratio: Option<f32>,
    shell: String,
    incognito: bool,
    incognito_ai_baselines: HashMap<String, IncognitoCwdBaseline>,
    in_undo_grace: bool,
    active_fg_cmd: Option<String>,
    current_command_id: Option<i64>,
    current_command_text: Option<String>,
    pty: Arc<PtyHandle>,
    tracker: PtyStreamTracker,
    reader_task: JoinHandle<()>,
}

impl LivePane {
    fn to_info(&self) -> LivePaneInfo {
        LivePaneInfo {
            pane_id: self.pane_id.clone(),
            session_id: self.session_id.clone(),
            parent_pane_id: self.parent_pane_id.clone(),
            split_direction: self.split_direction,
            split_ratio: self.split_ratio,
            shell: self.shell.clone(),
            cwd: self.tracker.cwd().to_string(),
            title: self.tracker.title().to_string(),
            alt_screen: self.tracker.alt_screen(),
            in_undo_grace: self.in_undo_grace,
            active_fg_cmd: self.active_fg_cmd.clone(),
        }
    }
}

struct GraceEntry {
    session_id: String,
    fg_cmd: Option<String>,
    fg_argv: Option<Vec<String>>,
    timer_task: JoinHandle<()>,
}

struct ManagerState {
    config: Config,
    config_path: PathBuf,
    runtime_dir: PathBuf,
    sessions: HashMap<String, LiveSession>,
    panes: HashMap<String, LivePane>,
    grace_pool: HashMap<String, GraceEntry>,
    checkpoint_task: Option<JoinHandle<()>>,
    fg_poll_task: Option<JoinHandle<()>>,
}

/// Core session, PTY, persistence, and Undo Grace Pool coordinator for `termond`.
pub struct SessionManager {
    db: DbHandle,
    event_tx: broadcast::Sender<DaemonEvent>,
    pty_tx: broadcast::Sender<PtyBroadcast>,
    state: Mutex<ManagerState>,
    grace_drained: Arc<Notify>,
    next_incognito_cmd_id: AtomicI64,
}

impl SessionManager {
    /// Open SQLite store and config, start the bounded async DB worker and 30-second periodic
    /// scrollback checkpoint task, and prune expired blobs according to `retention_days`.
    pub async fn new(
        db_path: impl AsRef<Path>,
        config_path: impl AsRef<Path>,
    ) -> Result<Arc<Self>, ManagerError> {
        let db_path = db_path.as_ref().to_path_buf();
        let config_path = config_path.as_ref().to_path_buf();

        let store = Store::open(&db_path)?;
        let startup_now = now_unix_millis();
        let _ = store.finalize_stale_undo_grace(startup_now);
        let _ = store.recover_crashed_state_on_startup(startup_now);
        let config = load_config(&config_path)?;
        let db = DbHandle::spawn(store)?;

        let runtime_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("runtime"))
            .unwrap_or_else(|| {
                #[cfg(unix)]
                {
                    let uid = unsafe { libc::geteuid() };
                    std::env::temp_dir().join(format!("termon-runtime-{uid}"))
                }
                #[cfg(not(unix))]
                {
                    std::env::temp_dir().join("termon-runtime")
                }
            });
        let _ = std::fs::create_dir_all(&runtime_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700));
        }

        if config.retention_days > 0 {
            let retention_ms = i64::from(config.retention_days).saturating_mul(86_400_000);
            let cutoff_ts = now_unix_millis().saturating_sub(retention_ms);
            db.send_fire_and_forget(DbOp::PruneOldBlobs { cutoff_ts })
                .await;
        }

        let (event_tx, _) = broadcast::channel(EVENT_BROADCAST_CAPACITY);
        let (pty_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let manager = Arc::new(Self {
            db,
            event_tx,
            pty_tx,
            state: Mutex::new(ManagerState {
                config,
                config_path,
                runtime_dir,
                sessions: HashMap::new(),
                panes: HashMap::new(),
                grace_pool: HashMap::new(),
                checkpoint_task: None,
                fg_poll_task: None,
            }),
            grace_drained: Arc::new(Notify::new()),
            next_incognito_cmd_id: AtomicI64::new(-1),
        });

        let weak_mgr = Arc::downgrade(&manager);
        let checkpoint_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(CHECKPOINT_INTERVAL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // skip immediate tick at startup
            loop {
                interval.tick().await;
                let Some(mgr) = weak_mgr.upgrade() else {
                    break;
                };
                mgr.checkpoint_all_active_panes().await;
            }
        });
        let weak_mgr_fg = Arc::downgrade(&manager);
        let fg_poll_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(FG_POLL_INTERVAL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // skip immediate tick at startup
            loop {
                interval.tick().await;
                let Some(mgr) = weak_mgr_fg.upgrade() else {
                    break;
                };
                mgr.poll_active_pane_foregrounds().await;
            }
        });
        {
            let mut st = manager.state.lock().await;
            st.checkpoint_task = Some(checkpoint_task);
            st.fg_poll_task = Some(fg_poll_task);
        }

        Ok(manager)
    }

    /// Subscribe to reliable asynchronous daemon control events (isolated from PTY bursts).
    pub fn subscribe_events(&self) -> broadcast::Receiver<DaemonEvent> {
        self.event_tx.subscribe()
    }

    /// Subscribe to raw PTY stdout output frames.
    pub fn subscribe_pty(&self) -> broadcast::Receiver<PtyBroadcast> {
        self.pty_tx.subscribe()
    }

    /// Return the current number of panes held alive in the Undo Grace Pool.
    pub async fn active_grace_count(&self) -> usize {
        self.state.lock().await.grace_pool.len()
    }

    /// Return a notifier signalled whenever the Undo Grace Pool transitions to empty.
    pub fn grace_drained_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.grace_drained)
    }

    /// Forward raw stdin bytes (`Frame::PtyData`) into the target pane's PTY.
    pub async fn write_pty(&self, pane_id: &str, data: &[u8]) -> Result<(), String> {
        let pty = {
            let mut st = self.state.lock().await;
            let Some(pane) = st.panes.get_mut(pane_id) else {
                return Err(format!("pane `{pane_id}` not found"));
            };
            pane.tracker.record_input(data);
            Arc::clone(&pane.pty)
        };

        let owned = data.to_vec();
        tokio::task::spawn_blocking(move || pty.write_all(&owned))
            .await
            .map_err(|err| format!("PTY write join error: {err}"))?
            .map_err(|err| err.to_string())
    }

    /// Dispatch a [`ClientRequest`] and return its correlated [`DaemonResponse`].
    pub async fn handle_request(self: &Arc<Self>, req: ClientRequest) -> DaemonResponse {
        let is_history_ack_mutation = matches!(
            req,
            ClientRequest::DeleteHistory { .. } | ClientRequest::KillGracePane { .. }
        );
        let response = match req {
            ClientRequest::CreateSession {
                cwd,
                shell,
                incognito,
                cols,
                rows,
            } => self.create_session(cwd, shell, incognito, cols, rows).await,
            ClientRequest::SplitPane {
                session_id,
                target_pane_id,
                direction,
                ratio,
                cwd,
                cols,
                rows,
            } => {
                self.split_pane_req(
                    session_id,
                    target_pane_id,
                    direction,
                    ratio,
                    cwd,
                    cols,
                    rows,
                )
                .await
            }
            ClientRequest::FocusPane {
                session_id,
                pane_id,
            } => self.focus_pane(session_id, pane_id).await,
            ClientRequest::ResizePty {
                pane_id,
                cols,
                rows,
            } => self.resize_pty(pane_id, cols, rows).await,
            ClientRequest::ResizeSplit {
                session_id,
                first_pane_id,
                second_pane_id,
                ratio,
            } => {
                self.resize_split_req(session_id, first_pane_id, second_pane_id, ratio)
                    .await
            }
            ClientRequest::ClosePane {
                session_id,
                pane_id,
                force,
            } => self.close_pane_req(session_id, pane_id, force).await,
            ClientRequest::CloseSession { session_id, force } => {
                self.close_session_req(session_id, force).await
            }
            ClientRequest::CloseWindowBatch { session_ids } => {
                self.close_window_batch(session_ids).await
            }
            ClientRequest::UndoClose { stack_id } => self.undo_close(stack_id).await,
            ClientRequest::KillGracePane { pane_id } => self.kill_grace_pane(pane_id).await,
            ClientRequest::ListHistory { filter } => self.list_history(filter).await,
            ClientRequest::InspectSession { session_id } => self.inspect_session(session_id).await,
            ClientRequest::DeleteHistory { target } => self.delete_history(target).await,
            ClientRequest::RestoreSession {
                session_id,
                cwd_override,
                cols,
                rows,
            } => {
                self.restore_session_req(session_id, cwd_override, cols, rows)
                    .await
            }
            ClientRequest::RestorePane {
                pane_id,
                cols,
                rows,
            } => self.restore_pane_req(pane_id, cols, rows).await,
            ClientRequest::RestoreBatch {
                stack_id,
                session_ids,
                cols,
                rows,
            } => {
                self.restore_batch_req(stack_id, session_ids, cols, rows)
                    .await
            }
            ClientRequest::RestoreCrashedSessions {
                session_ids,
                cols,
                rows,
            } => self.restore_crashed_sessions(session_ids, cols, rows).await,
            ClientRequest::DismissCrashedSessions { session_ids } => {
                self.dismiss_crashed_sessions(session_ids).await
            }
            ClientRequest::GetConfig => {
                let config = self.state.lock().await.config.clone();
                DaemonResponse::Config { config }
            }
            ClientRequest::UpdateConfig { config } => self.update_config(config).await,
            ClientRequest::AttachPane {
                pane_id,
                cols,
                rows,
            } => self.attach_pane(pane_id, cols, rows).await,
            ClientRequest::ListActiveSessions => self.list_active_sessions().await,
            ClientRequest::CheckCrashedSessions => self.check_crashed_sessions().await,
            ClientRequest::PeekClosedStack { limit } => self.peek_closed_stack(limit).await,
        };

        match &response {
            DaemonResponse::SessionCreated { session } if !session.incognito => {
                self.emit_event(DaemonEvent::HistoryChanged);
            }
            DaemonResponse::PaneSplit { .. } => {
                self.emit_event(DaemonEvent::HistoryChanged);
            }
            DaemonResponse::CloseInitiated {
                session_id,
                session_closed,
                ..
            } => {
                if *session_closed {
                    self.emit_event(DaemonEvent::SessionClosed {
                        session_id: session_id.clone(),
                    });
                }
                self.emit_event(DaemonEvent::HistoryChanged);
            }
            DaemonResponse::WindowBatchClosed { .. } => {
                self.emit_event(DaemonEvent::HistoryChanged);
            }
            DaemonResponse::UndoRestored { sessions, .. }
            | DaemonResponse::SessionsRestored { sessions }
                if !sessions.is_empty() =>
            {
                self.emit_event(DaemonEvent::HistoryChanged);
            }
            DaemonResponse::Ack if is_history_ack_mutation => {
                self.emit_event(DaemonEvent::HistoryChanged);
            }
            _ => {}
        }

        response
    }

    /// Cleanly checkpoint all non-incognito sessions, finalize grace panes, tear down all PTYs,
    /// and flush the DB worker before daemon exit.
    pub async fn shutdown(&self) {
        let (ptys_to_teardown, persisted_session_ids, snapshots, grace_finalizations) = {
            let mut st = self.state.lock().await;
            if let Some(task) = st.checkpoint_task.take() {
                task.abort();
            }
            if let Some(task) = st.fg_poll_task.take() {
                task.abort();
            }

            let mut grace_finalizations = Vec::new();
            for (pane_id, entry) in st.grace_pool.drain() {
                entry.timer_task.abort();
                grace_finalizations.push((pane_id, entry.session_id, entry.fg_cmd, entry.fg_argv));
            }

            let mut raw_snapshots = Vec::new();
            let mut ptys = Vec::new();
            for (_, pane) in st.panes.drain() {
                pane.reader_task.abort();
                if !pane.incognito {
                    let (line_count, raw_text) = pane.tracker.scrollback_snapshot_raw();
                    raw_snapshots.push((
                        pane.pane_id.clone(),
                        pane.tracker.cwd().to_string(),
                        line_count,
                        raw_text,
                    ));
                }
                ptys.push(pane.pty);
            }

            let mut persisted_active_ids = Vec::new();
            let mut undo_grace_session_ids = Vec::new();
            for (sid, sess) in st.sessions.drain() {
                if !sess.incognito {
                    match sess.record.state {
                        SessionState::Active => persisted_active_ids.push(sid),
                        SessionState::UndoGrace => undo_grace_session_ids.push(sid),
                        SessionState::Closed => {}
                    }
                }
            }

            (
                ptys,
                (persisted_active_ids, undo_grace_session_ids),
                raw_snapshots,
                grace_finalizations,
            )
        };

        let now = now_unix_millis();
        for (pane_id, cwd, line_count, raw_text) in snapshots {
            self.db
                .send_fire_and_forget(DbOp::UpdatePaneCwd {
                    pane_id: pane_id.clone(),
                    cwd,
                    accessed_at: now,
                })
                .await;
            if let Ok(ansi_blob) = compress_bytes(raw_text.as_bytes()) {
                self.db
                    .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                        pane_id,
                        captured_at: now,
                        line_count,
                        ansi_blob,
                    })
                    .await;
            }
        }

        for (pane_id, _session_id, fg_cmd, fg_argv) in grace_finalizations {
            let _ = self
                .db
                .call(|reply| DbOp::MarkPaneState {
                    pane_id,
                    state: PaneState::Closed,
                    closed_at: Some(now),
                    last_fg_cmd: fg_cmd,
                    last_fg_argv: fg_argv,
                    reply,
                })
                .await;
        }

        let (persisted_active_ids, undo_grace_session_ids) = persisted_session_ids;
        for sid in undo_grace_session_ids {
            let _ = self
                .db
                .call(|reply| DbOp::MarkSessionState {
                    session_id: sid,
                    state: SessionState::Closed,
                    closed_at: Some(now),
                    reply,
                })
                .await;
        }
        if !persisted_active_ids.is_empty() {
            let _ = self
                .db
                .call(|reply| DbOp::CloseSessionsBatch {
                    session_ids: persisted_active_ids,
                    closed_at: now,
                    reply,
                })
                .await;
        }

        let _ = tokio::task::spawn_blocking(move || {
            for pty in ptys_to_teardown {
                pty.teardown();
            }
        })
        .await;

        self.db.flush().await;
    }

    async fn create_session(
        self: &Arc<Self>,
        cwd: Option<String>,
        shell: Option<String>,
        incognito: bool,
        cols: u16,
        rows: u16,
    ) -> DaemonResponse {
        let (effective_cwd, _) = resolve_cwd_with_fallback(cwd.as_deref());
        let (resolved_shell, enable_hooks, cap_bytes, runtime_dir) = {
            let st = self.state.lock().await;
            let resolved_shell = shell
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if !st.config.shell.trim().is_empty() {
                        st.config.shell.clone()
                    } else {
                        default_shell()
                    }
                });
            (
                resolved_shell,
                st.config.shell_integration,
                st.config.output_capture_cap_bytes,
                st.runtime_dir.clone(),
            )
        };

        let session_id = Uuid::new_v4().to_string();
        let pane_id = Uuid::new_v4().to_string();
        let now = now_unix_millis();
        let title = session_title_from_cwd(&effective_cwd);
        let layout = LayoutNode::leaf(pane_id.clone());

        let launch_spec = match prepare_shell_launch(
            &resolved_shell,
            Path::new(&effective_cwd),
            enable_hooks,
            incognito,
            &runtime_dir,
        ) {
            Ok(spec) => spec,
            Err(err) => return err_resp("shell_hook_error", err.to_string()),
        };

        let (pty, rx) = match PtyHandle::spawn(pane_id.clone(), &launch_spec, cols, rows) {
            Ok(pair) => pair,
            Err(err) => return err_resp("pty_spawn_failed", err.to_string()),
        };

        let session_record = if incognito {
            SessionRecord {
                id: session_id.clone(),
                title: title.clone(),
                layout: layout.clone(),
                focused_pane_id: Some(pane_id.clone()),
                opened_at: now,
                last_accessed_at: now,
                closed_at: None,
                state: SessionState::Active,
            }
        } else {
            let created = match self
                .db
                .call(|reply| DbOp::CreateSession {
                    id: session_id.clone(),
                    title: title.clone(),
                    layout: layout.clone(),
                    focused_pane_id: Some(pane_id.clone()),
                    opened_at: now,
                    reply,
                })
                .await
            {
                Ok(rec) => rec,
                Err(err) => {
                    teardown_pty_async(pty).await;
                    return err_resp("db_error", err.to_string());
                }
            };

            if let Err(err) = self
                .db
                .call(|reply| DbOp::CreatePane {
                    id: pane_id.clone(),
                    session_id: session_id.clone(),
                    parent_pane_id: None,
                    split_direction: None,
                    split_ratio: None,
                    shell: resolved_shell.clone(),
                    initial_cwd: effective_cwd.clone(),
                    opened_at: now,
                    reply,
                })
                .await
            {
                teardown_pty_async(pty).await;
                return err_resp("db_error", err.to_string());
            }

            self.db
                .send_fire_and_forget(DbOp::RecordFolderVisit {
                    pane_id: pane_id.clone(),
                    session_id: session_id.clone(),
                    path: effective_cwd.clone(),
                    entered_at: now,
                })
                .await;
            created
        };

        let mut incognito_ai_baselines = HashMap::new();
        if incognito {
            let baseline = snapshot_incognito_baseline_async(effective_cwd.clone()).await;
            incognito_ai_baselines.insert(effective_cwd.clone(), baseline);
        }

        let pane_info = {
            let mut st = self.state.lock().await;
            let reader_task = self.spawn_pty_reader_task(session_id.clone(), pane_id.clone(), rx);
            let live_pane = LivePane {
                pane_id: pane_id.clone(),
                session_id: session_id.clone(),
                parent_pane_id: None,
                split_direction: None,
                split_ratio: None,
                shell: resolved_shell,
                incognito,
                incognito_ai_baselines,
                in_undo_grace: false,
                active_fg_cmd: None,
                current_command_id: None,
                current_command_text: None,
                pty,
                tracker: PtyStreamTracker::with_security(
                    effective_cwd,
                    title,
                    cap_bytes,
                    launch_spec.osc_nonce.clone(),
                    local_hostname(),
                ),
                reader_task,
            };
            let pane_info = live_pane.to_info();
            st.sessions.insert(
                session_id,
                LiveSession {
                    record: session_record.clone(),
                    incognito,
                },
            );
            st.panes.insert(pane_id, live_pane);
            pane_info
        };

        DaemonResponse::SessionCreated {
            session: LiveSessionInfo {
                session: session_record,
                panes: vec![pane_info],
                incognito,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn split_pane_req(
        self: &Arc<Self>,
        session_id: String,
        target_pane_id: String,
        direction: SplitDirection,
        ratio: Option<f32>,
        cwd: Option<String>,
        cols: u16,
        rows: u16,
    ) -> DaemonResponse {
        let new_pane_id = Uuid::new_v4().to_string();
        let split_ratio = ratio.unwrap_or(0.5).clamp(0.1, 0.9);

        let (new_layout, incognito, inherited_cwd, shell, enable_hooks, cap_bytes, runtime_dir) = {
            let st = self.state.lock().await;
            let Some(sess) = st.sessions.get(&session_id) else {
                return err_resp("not_found", format!("session `{session_id}` not found"));
            };
            let Some(target) = st.panes.get(&target_pane_id) else {
                return err_resp("not_found", format!("pane `{target_pane_id}` not found"));
            };
            let new_layout = match split_pane(
                &sess.record.layout,
                &target_pane_id,
                &new_pane_id,
                direction,
                split_ratio,
            ) {
                Ok(l) => l,
                Err(err) => return err_resp("layout_error", err.to_string()),
            };
            let inherited_cwd = cwd.unwrap_or_else(|| target.tracker.cwd().to_string());
            (
                new_layout,
                sess.incognito,
                inherited_cwd,
                target.shell.clone(),
                st.config.shell_integration,
                st.config.output_capture_cap_bytes,
                st.runtime_dir.clone(),
            )
        };

        let (effective_cwd, _) = resolve_cwd_with_fallback(Some(&inherited_cwd));
        let launch_spec = match prepare_shell_launch(
            &shell,
            Path::new(&effective_cwd),
            enable_hooks,
            incognito,
            &runtime_dir,
        ) {
            Ok(spec) => spec,
            Err(err) => return err_resp("shell_hook_error", err.to_string()),
        };

        let (pty, rx) = match PtyHandle::spawn(new_pane_id.clone(), &launch_spec, cols, rows) {
            Ok(pair) => pair,
            Err(err) => return err_resp("pty_spawn_failed", err.to_string()),
        };

        let now = now_unix_millis();
        if !incognito {
            if let Err(err) = self
                .db
                .call(|reply| DbOp::CreatePane {
                    id: new_pane_id.clone(),
                    session_id: session_id.clone(),
                    parent_pane_id: Some(target_pane_id.clone()),
                    split_direction: Some(direction),
                    split_ratio: Some(split_ratio),
                    shell: shell.clone(),
                    initial_cwd: effective_cwd.clone(),
                    opened_at: now,
                    reply,
                })
                .await
            {
                teardown_pty_async(pty).await;
                return err_resp("db_error", err.to_string());
            }

            if let Err(err) = self
                .db
                .call(|reply| DbOp::UpdateSessionLayout {
                    session_id: session_id.clone(),
                    layout: new_layout.clone(),
                    focused_pane_id: Some(new_pane_id.clone()),
                    reply,
                })
                .await
            {
                teardown_pty_async(pty).await;
                return err_resp("db_error", err.to_string());
            }

            self.db
                .send_fire_and_forget(DbOp::RecordFolderVisit {
                    pane_id: new_pane_id.clone(),
                    session_id: session_id.clone(),
                    path: effective_cwd.clone(),
                    entered_at: now,
                })
                .await;
            self.db
                .send_fire_and_forget(DbOp::TouchSessionAccess {
                    session_id: session_id.clone(),
                    accessed_at: now,
                })
                .await;
        }

        let mut incognito_ai_baselines = HashMap::new();
        if incognito {
            let baseline = snapshot_incognito_baseline_async(effective_cwd.clone()).await;
            incognito_ai_baselines.insert(effective_cwd.clone(), baseline);
        }

        let title = session_title_from_cwd(&effective_cwd);
        let pane_info = {
            let mut st = self.state.lock().await;
            let reader_task =
                self.spawn_pty_reader_task(session_id.clone(), new_pane_id.clone(), rx);
            let live_pane = LivePane {
                pane_id: new_pane_id.clone(),
                session_id: session_id.clone(),
                parent_pane_id: Some(target_pane_id),
                split_direction: Some(direction),
                split_ratio: Some(split_ratio),
                shell,
                incognito,
                incognito_ai_baselines,
                in_undo_grace: false,
                active_fg_cmd: None,
                current_command_id: None,
                current_command_text: None,
                pty,
                tracker: PtyStreamTracker::with_security(
                    effective_cwd,
                    title,
                    cap_bytes,
                    launch_spec.osc_nonce.clone(),
                    local_hostname(),
                ),
                reader_task,
            };
            let pane_info = live_pane.to_info();
            if let Some(sess) = st.sessions.get_mut(&session_id) {
                sess.record.layout = new_layout.clone();
                sess.record.focused_pane_id = Some(new_pane_id.clone());
                sess.record.last_accessed_at = now;
            }
            st.panes.insert(new_pane_id.clone(), live_pane);
            pane_info
        };

        self.emit_event(DaemonEvent::SessionLayoutUpdated {
            session_id: session_id.clone(),
            layout: new_layout.clone(),
            focused_pane_id: Some(new_pane_id.clone()),
        });

        DaemonResponse::PaneSplit {
            session_id,
            layout: new_layout,
            focused_pane_id: new_pane_id,
            pane: pane_info,
        }
    }

    async fn focus_pane(&self, session_id: String, pane_id: String) -> DaemonResponse {
        let now = now_unix_millis();
        let (layout, incognito) = {
            let mut st = self.state.lock().await;
            let Some(sess) = st.sessions.get_mut(&session_id) else {
                return err_resp("not_found", format!("session `{session_id}` not found"));
            };
            if !active_pane_ids(&sess.record.layout).contains(&pane_id) {
                return err_resp(
                    "not_found",
                    format!("pane `{pane_id}` is not active in session `{session_id}`"),
                );
            }
            sess.record.focused_pane_id = Some(pane_id.clone());
            sess.record.last_accessed_at = now;
            (sess.record.layout.clone(), sess.incognito)
        };

        if !incognito {
            let _ = self
                .db
                .call(|reply| DbOp::UpdateSessionLayout {
                    session_id: session_id.clone(),
                    layout: layout.clone(),
                    focused_pane_id: Some(pane_id.clone()),
                    reply,
                })
                .await;
            self.db
                .send_fire_and_forget(DbOp::TouchSessionAccess {
                    session_id: session_id.clone(),
                    accessed_at: now,
                })
                .await;
        }

        self.emit_event(DaemonEvent::SessionLayoutUpdated {
            session_id: session_id.clone(),
            layout: layout.clone(),
            focused_pane_id: Some(pane_id.clone()),
        });

        DaemonResponse::LayoutUpdated {
            session_id,
            layout,
            focused_pane_id: Some(pane_id),
        }
    }

    async fn resize_pty(&self, pane_id: String, cols: u16, rows: u16) -> DaemonResponse {
        let pty = {
            let st = self.state.lock().await;
            let Some(pane) = st.panes.get(&pane_id) else {
                return err_resp("not_found", format!("pane `{pane_id}` not found"));
            };
            Arc::clone(&pane.pty)
        };

        match tokio::task::spawn_blocking(move || pty.resize(cols, rows)).await {
            Ok(Ok(())) => DaemonResponse::Ack,
            Ok(Err(err)) => err_resp("pty_resize_failed", err.to_string()),
            Err(err) => err_resp("internal_error", err.to_string()),
        }
    }

    async fn resize_split_req(
        &self,
        session_id: String,
        first_pane_id: String,
        second_pane_id: String,
        ratio: f32,
    ) -> DaemonResponse {
        let (new_layout, focused_pane_id, incognito) = {
            let mut st = self.state.lock().await;
            let Some(sess) = st.sessions.get_mut(&session_id) else {
                return err_resp("not_found", format!("session `{session_id}` not found"));
            };
            let updated =
                match resize_split(&sess.record.layout, &first_pane_id, &second_pane_id, ratio) {
                    Ok(l) => l,
                    Err(err) => return err_resp("layout_error", err.to_string()),
                };
            sess.record.layout = updated.clone();
            (updated, sess.record.focused_pane_id.clone(), sess.incognito)
        };

        if !incognito {
            if let Err(err) = self
                .db
                .call(|reply| DbOp::UpdateSessionLayout {
                    session_id: session_id.clone(),
                    layout: new_layout.clone(),
                    focused_pane_id: focused_pane_id.clone(),
                    reply,
                })
                .await
            {
                return err_resp("db_error", err.to_string());
            }
        }

        self.emit_event(DaemonEvent::SessionLayoutUpdated {
            session_id: session_id.clone(),
            layout: new_layout.clone(),
            focused_pane_id: focused_pane_id.clone(),
        });

        DaemonResponse::LayoutUpdated {
            session_id,
            layout: new_layout,
            focused_pane_id,
        }
    }

    async fn close_pane_req(
        self: &Arc<Self>,
        session_id: String,
        pane_id: String,
        force: bool,
    ) -> DaemonResponse {
        let (
            pty,
            shell_pid,
            tty_fg_pgrp,
            incognito,
            undo_grace_secs,
            current_cmd_id,
            current_cmd_text,
        ) = {
            let st = self.state.lock().await;
            let Some(pane) = st.panes.get(&pane_id) else {
                return err_resp("not_found", format!("pane `{pane_id}` not found"));
            };
            if pane.in_undo_grace {
                return err_resp(
                    "already_in_undo_grace",
                    format!("pane `{pane_id}` is already in undo grace"),
                );
            }
            if pane.session_id != session_id {
                return err_resp(
                    "invalid_request",
                    format!("pane `{pane_id}` does not belong to session `{session_id}`"),
                );
            }
            (
                Arc::clone(&pane.pty),
                pane.pty.shell_pid(),
                pane.pty.tty_fg_pgrp(),
                pane.incognito,
                st.config.undo_grace_secs,
                pane.current_command_id,
                pane.current_command_text.clone(),
            )
        };

        let snapshot = if let Some(pid) = shell_pid {
            tokio::task::spawn_blocking(move || inspect_shell_process(pid, tty_fg_pgrp))
                .await
                .unwrap_or_default()
        } else {
            Default::default()
        };

        let now = now_unix_millis();
        let enter_grace = !force && !incognito && undo_grace_secs > 0 && snapshot.has_active_jobs;

        let fg_cmd = snapshot.fg_cmd.clone();
        let mut fg_argv = (!snapshot.fg_argv.is_empty()).then_some(snapshot.fg_argv.clone());

        // Checkpoint scrollback (raw text under lock; compress outside lock) and latest CWD.
        let scrollback_data = {
            let mut st = self.state.lock().await;
            if let Some(pane) = st.panes.get_mut(&pane_id) {
                if pane.in_undo_grace {
                    return err_resp(
                        "already_in_undo_grace",
                        format!("pane `{pane_id}` is already in undo grace"),
                    );
                }
                if let Some(ref cwd) = snapshot.cwd {
                    pane.tracker.set_cwd(cwd.to_string_lossy().into_owned());
                }
                pane.active_fg_cmd = fg_cmd.clone();
                if !incognito {
                    let cwd = pane.tracker.cwd().to_string();
                    let raw_snap = pane.tracker.scrollback_snapshot_raw();
                    Some((cwd, raw_snap))
                } else {
                    None
                }
            } else {
                return err_resp("not_found", format!("pane `{pane_id}` not found"));
            }
        };

        if let (Some(cmd_ref), Some((cwd_ref, _))) = (fg_cmd.as_ref(), scrollback_data.as_ref()) {
            let cmd_owned = cmd_ref.clone();
            let argv_owned = fg_argv.clone().unwrap_or_default();
            let cwd_owned = cwd_ref.clone();
            let enriched = tokio::task::spawn_blocking(move || {
                enrich_resume_argv_for_cwd(&cmd_owned, &argv_owned, &cwd_owned)
            })
            .await
            .unwrap_or_default();
            if !enriched.is_empty() {
                fg_argv = Some(enriched);
            }
        }

        if let Some((cwd, (line_count, raw_text))) = scrollback_data {
            self.db
                .send_fire_and_forget(DbOp::UpdatePaneCwd {
                    pane_id: pane_id.clone(),
                    cwd,
                    accessed_at: now,
                })
                .await;
            if let Ok(ansi_blob) = compress_bytes(raw_text.as_bytes()) {
                self.db
                    .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                        pane_id: pane_id.clone(),
                        captured_at: now,
                        line_count,
                        ansi_blob,
                    })
                    .await;
            }
            if fg_cmd.is_some() {
                if let Some(cmd_id) = current_cmd_id {
                    self.db
                        .send_fire_and_forget(DbOp::MarkFgAtClose {
                            command_id: cmd_id,
                            was_fg_at_close: true,
                        })
                        .await;
                }
            }
        }

        // Compute layout transition (keeping session alive in UndoGrace if any sibling pane
        // remains in grace_pool).
        let (session_closed, session_has_grace_panes, updated_layout_and_focus) = {
            let mut st = self.state.lock().await;
            if st.panes.get(&pane_id).is_none_or(|p| p.in_undo_grace) {
                return err_resp(
                    "already_in_undo_grace",
                    format!("pane `{pane_id}` is already closing or in undo grace"),
                );
            }
            let has_existing_grace = st
                .grace_pool
                .values()
                .any(|entry| entry.session_id == session_id);
            let Some(sess) = st.sessions.get_mut(&session_id) else {
                return err_resp("not_found", format!("session `{session_id}` not found"));
            };
            match remove_pane(&sess.record.layout, &pane_id) {
                Ok(Some(new_layout)) => {
                    let new_focus = if sess.record.focused_pane_id.as_deref() == Some(&pane_id) {
                        active_pane_ids(&new_layout).into_iter().next()
                    } else {
                        sess.record.focused_pane_id.clone()
                    };
                    sess.record.layout = new_layout.clone();
                    sess.record.focused_pane_id = new_focus.clone();
                    (false, has_existing_grace, Some((new_layout, new_focus)))
                }
                Ok(None) => {
                    if enter_grace || has_existing_grace {
                        sess.record.state = SessionState::UndoGrace;
                        sess.record.closed_at = Some(now);
                    } else {
                        st.sessions.remove(&session_id);
                    }
                    (true, has_existing_grace, None)
                }
                Err(err) => return err_resp("layout_error", err.to_string()),
            }
        };

        if let Some((ref new_layout, ref new_focus)) = updated_layout_and_focus {
            if !incognito {
                let _ = self
                    .db
                    .call(|reply| DbOp::UpdateSessionLayout {
                        session_id: session_id.clone(),
                        layout: new_layout.clone(),
                        focused_pane_id: new_focus.clone(),
                        reply,
                    })
                    .await;
            }
            self.emit_event(DaemonEvent::SessionLayoutUpdated {
                session_id: session_id.clone(),
                layout: new_layout.clone(),
                focused_pane_id: new_focus.clone(),
            });
        }

        if incognito {
            let removed_pane = self.state.lock().await.panes.remove(&pane_id);
            let mut baselines = if let Some(pane) = removed_pane {
                pane.reader_task.abort();
                let mut b = pane.incognito_ai_baselines;
                mark_fg_cmd_in_incognito_baselines(&mut b, pane.tracker.cwd(), fg_cmd.as_deref());
                b
            } else {
                HashMap::new()
            };
            teardown_pty_async(pty).await;
            spawn_incognito_ai_cleanup(std::mem::take(&mut baselines));
            return DaemonResponse::CloseInitiated {
                session_id,
                pane_id: Some(pane_id),
                session_closed,
                undo_grace: None,
                stack_entry: None,
            };
        }

        let stack_entry = match self
            .db
            .call(|reply| DbOp::ClosePane {
                pane_id: pane_id.clone(),
                closed_at: now,
                push_to_stack: true,
                reply,
            })
            .await
        {
            Ok(entry) => entry,
            Err(err) => return err_resp("db_error", err.to_string()),
        };

        if enter_grace {
            let _ = self
                .db
                .call(|reply| DbOp::MarkPaneState {
                    pane_id: pane_id.clone(),
                    state: PaneState::UndoGrace,
                    closed_at: Some(now),
                    last_fg_cmd: fg_cmd.clone(),
                    last_fg_argv: fg_argv.clone(),
                    reply,
                })
                .await;

            if session_closed {
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkSessionState {
                        session_id: session_id.clone(),
                        state: SessionState::UndoGrace,
                        closed_at: Some(now),
                        reply,
                    })
                    .await;
            }

            let expires_at_ms = now.saturating_add((undo_grace_secs * 1000) as i64);
            let command_name = fg_cmd
                .clone()
                .or(current_cmd_text)
                .unwrap_or_else(|| "active process".to_string());

            let weak_mgr = Arc::downgrade(self);
            let timer_pane_id = pane_id.clone();
            let timer_task = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(undo_grace_secs)).await;
                if let Some(mgr) = weak_mgr.upgrade() {
                    mgr.finalize_grace_pane(&timer_pane_id, true, false).await;
                }
            });

            {
                let mut st = self.state.lock().await;
                if let Some(pane) = st.panes.get_mut(&pane_id) {
                    pane.in_undo_grace = true;
                }
                st.grace_pool.insert(
                    pane_id.clone(),
                    GraceEntry {
                        session_id: session_id.clone(),
                        fg_cmd,
                        fg_argv,
                        timer_task,
                    },
                );
            }

            self.emit_event(DaemonEvent::UndoGraceStarted {
                session_id: session_id.clone(),
                pane_id: pane_id.clone(),
                command_name: command_name.clone(),
                expires_at_ms,
            });

            return DaemonResponse::CloseInitiated {
                session_id: session_id.clone(),
                pane_id: Some(pane_id.clone()),
                session_closed,
                undo_grace: Some(UndoGraceInfo {
                    session_id,
                    pane_id,
                    command_name,
                    expires_at_ms,
                }),
                stack_entry,
            };
        }

        // Immediate close (idle pane or force=true).
        let _ = self
            .db
            .call(|reply| DbOp::MarkPaneState {
                pane_id: pane_id.clone(),
                state: PaneState::Closed,
                closed_at: Some(now),
                last_fg_cmd: fg_cmd,
                last_fg_argv: fg_argv,
                reply,
            })
            .await;

        if session_closed {
            let next_state = if session_has_grace_panes {
                SessionState::UndoGrace
            } else {
                SessionState::Closed
            };
            let _ = self
                .db
                .call(|reply| DbOp::MarkSessionState {
                    session_id: session_id.clone(),
                    state: next_state,
                    closed_at: Some(now),
                    reply,
                })
                .await;
            if next_state == SessionState::Closed {
                self.db
                    .send_fire_and_forget(DbOp::RecordSessionEvent {
                        session_id: session_id.clone(),
                        pane_id: None,
                        event_type: SessionEventType::SessionClosed,
                        occurred_at: now,
                        meta_json: None,
                    })
                    .await;
            }
        }

        if let Some(pane) = self.state.lock().await.panes.remove(&pane_id) {
            pane.reader_task.abort();
        }
        teardown_pty_async(pty).await;

        DaemonResponse::CloseInitiated {
            session_id,
            pane_id: Some(pane_id),
            session_closed,
            undo_grace: None,
            stack_entry,
        }
    }

    async fn close_session_req(
        self: &Arc<Self>,
        session_id: String,
        force: bool,
    ) -> DaemonResponse {
        let (incognito, pane_ids, undo_grace_secs) = {
            let st = self.state.lock().await;
            let Some(sess) = st.sessions.get(&session_id) else {
                return err_resp("not_found", format!("session `{session_id}` not found"));
            };
            let pane_ids: Vec<String> = st
                .panes
                .values()
                .filter(|p| p.session_id == session_id && !p.in_undo_grace)
                .map(|p| p.pane_id.clone())
                .collect();
            (sess.incognito, pane_ids, st.config.undo_grace_secs)
        };

        if incognito {
            let mut incognito_panes = Vec::new();
            {
                let mut st = self.state.lock().await;
                st.sessions.remove(&session_id);
                for pid in &pane_ids {
                    if let Some(pane) = st.panes.remove(pid) {
                        pane.reader_task.abort();
                        incognito_panes.push(pane);
                    }
                }
            }
            let mut all_baselines: Vec<HashMap<String, IncognitoCwdBaseline>> = Vec::new();
            let mut ptys = Vec::with_capacity(incognito_panes.len());
            for mut pane in incognito_panes {
                let shell_pid = pane.pty.shell_pid();
                let tty_fg_pgrp = pane.pty.tty_fg_pgrp();
                if let Some(spid) = shell_pid {
                    let snap = tokio::task::spawn_blocking(move || {
                        inspect_shell_process(spid, tty_fg_pgrp)
                    })
                    .await
                    .unwrap_or_default();
                    let cwd = snap
                        .cwd
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| pane.tracker.cwd().to_string());
                    mark_fg_cmd_in_incognito_baselines(
                        &mut pane.incognito_ai_baselines,
                        &cwd,
                        snap.fg_cmd.as_deref(),
                    );
                }
                all_baselines.push(pane.incognito_ai_baselines);
                ptys.push(pane.pty);
            }
            let _ = tokio::task::spawn_blocking(move || {
                for pty in ptys {
                    pty.teardown();
                }
            })
            .await;
            for baselines in all_baselines {
                spawn_incognito_ai_cleanup(baselines);
            }

            return DaemonResponse::CloseInitiated {
                session_id,
                pane_id: None,
                session_closed: true,
                undo_grace: None,
                stack_entry: None,
            };
        }

        // Inspect each active pane in the session.
        let now = now_unix_millis();
        let mut active_panes_info = Vec::new();
        let mut idle_pane_ids = Vec::new();

        for pid in &pane_ids {
            let meta = {
                let st = self.state.lock().await;
                st.panes.get(pid).map(|p| {
                    (
                        Arc::clone(&p.pty),
                        p.pty.shell_pid(),
                        p.pty.tty_fg_pgrp(),
                        p.current_command_id,
                        p.current_command_text.clone(),
                    )
                })
            };
            let Some((pty, shell_pid, tty_fg_pgrp, cmd_id, cmd_text)) = meta else {
                continue;
            };
            let snapshot = if let Some(spid) = shell_pid {
                tokio::task::spawn_blocking(move || inspect_shell_process(spid, tty_fg_pgrp))
                    .await
                    .unwrap_or_default()
            } else {
                Default::default()
            };

            // Save scrollback (raw under lock; compress outside lock) + cwd snapshot.
            let snap_data = {
                let mut st = self.state.lock().await;
                if let Some(pane) = st.panes.get_mut(pid) {
                    if let Some(ref cwd) = snapshot.cwd {
                        pane.tracker.set_cwd(cwd.to_string_lossy().into_owned());
                    }
                    let cwd = pane.tracker.cwd().to_string();
                    let raw_snap = pane.tracker.scrollback_snapshot_raw();
                    Some((cwd, raw_snap))
                } else {
                    None
                }
            };
            let mut saved_cwd = String::new();
            if let Some((cwd, (line_count, raw_text))) = snap_data {
                saved_cwd = cwd.clone();
                self.db
                    .send_fire_and_forget(DbOp::UpdatePaneCwd {
                        pane_id: pid.clone(),
                        cwd,
                        accessed_at: now,
                    })
                    .await;
                if let Ok(ansi_blob) = compress_bytes(raw_text.as_bytes()) {
                    self.db
                        .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                            pane_id: pid.clone(),
                            captured_at: now,
                            line_count,
                            ansi_blob,
                        })
                        .await;
                }
            }
            if snapshot.fg_cmd.is_some() {
                if let Some(cid) = cmd_id {
                    self.db
                        .send_fire_and_forget(DbOp::MarkFgAtClose {
                            command_id: cid,
                            was_fg_at_close: true,
                        })
                        .await;
                }
            }

            let fg_argv = if let Some(ref cmd_ref) = snapshot.fg_cmd {
                let cmd_owned = cmd_ref.clone();
                let argv_owned = snapshot.fg_argv;
                let cwd_owned = saved_cwd;
                let enriched = tokio::task::spawn_blocking(move || {
                    enrich_resume_argv_for_cwd(&cmd_owned, &argv_owned, &cwd_owned)
                })
                .await
                .unwrap_or_default();
                (!enriched.is_empty()).then_some(enriched)
            } else {
                (!snapshot.fg_argv.is_empty()).then_some(snapshot.fg_argv)
            };
            if !force && undo_grace_secs > 0 && snapshot.has_active_jobs {
                active_panes_info.push((pid.clone(), snapshot.fg_cmd, fg_argv, cmd_text));
            } else {
                idle_pane_ids.push((pid.clone(), pty, snapshot.fg_cmd, fg_argv));
            }
        }

        // Snapshot any panes of this session that are already in grace_pool before calling
        // CloseSessionsBatch so we preserve their `undo_grace` DB state and keep the session entry.
        let existing_grace_panes: Vec<(String, Option<String>, Option<Vec<String>>)> = {
            let st = self.state.lock().await;
            st.grace_pool
                .iter()
                .filter(|(_, entry)| entry.session_id == session_id)
                .map(|(pid, entry)| (pid.clone(), entry.fg_cmd.clone(), entry.fg_argv.clone()))
                .collect()
        };

        // Push SessionBatch onto closed_stack via close_sessions_batch.
        let stack_entry = match self
            .db
            .call(|reply| DbOp::CloseSessionsBatch {
                session_ids: vec![session_id.clone()],
                closed_at: now,
                reply,
            })
            .await
        {
            Ok(entry) => entry,
            Err(err) => return err_resp("db_error", err.to_string()),
        };

        // Restore `undo_grace` DB state for pre-existing grace panes that CloseSessionsBatch
        // touched.
        for (pid, fg_cmd, fg_argv) in &existing_grace_panes {
            let _ = self
                .db
                .call(|reply| DbOp::MarkPaneState {
                    pane_id: pid.clone(),
                    state: PaneState::UndoGrace,
                    closed_at: Some(now),
                    last_fg_cmd: fg_cmd.clone(),
                    last_fg_argv: fg_argv.clone(),
                    reply,
                })
                .await;
        }

        // Tear down idle panes immediately and persist their fg metadata if any.
        let mut ptys_to_teardown = Vec::new();
        for (pid, pty, fg_cmd, fg_argv) in idle_pane_ids {
            let _ = self
                .db
                .call(|reply| DbOp::MarkPaneState {
                    pane_id: pid.clone(),
                    state: PaneState::Closed,
                    closed_at: Some(now),
                    last_fg_cmd: fg_cmd,
                    last_fg_argv: fg_argv,
                    reply,
                })
                .await;
            if let Some(pane) = self.state.lock().await.panes.remove(&pid) {
                pane.reader_task.abort();
            }
            ptys_to_teardown.push(pty);
        }
        if !ptys_to_teardown.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for pty in ptys_to_teardown {
                    pty.teardown();
                }
            })
            .await;
        }

        if active_panes_info.is_empty() && existing_grace_panes.is_empty() {
            self.state.lock().await.sessions.remove(&session_id);
            return DaemonResponse::CloseInitiated {
                session_id,
                pane_id: None,
                session_closed: true,
                undo_grace: None,
                stack_entry,
            };
        }

        // Keep session in UndoGrace while active or pre-existing grace panes remain in grace_pool.
        {
            let mut st = self.state.lock().await;
            if let Some(sess) = st.sessions.get_mut(&session_id) {
                sess.record.state = SessionState::UndoGrace;
                sess.record.closed_at = Some(now);
            }
        }
        let _ = self
            .db
            .call(|reply| DbOp::MarkSessionState {
                session_id: session_id.clone(),
                state: SessionState::UndoGrace,
                closed_at: Some(now),
                reply,
            })
            .await;

        if active_panes_info.is_empty() {
            return DaemonResponse::CloseInitiated {
                session_id,
                pane_id: None,
                session_closed: true,
                undo_grace: None,
                stack_entry,
            };
        }

        let expires_at_ms = now.saturating_add((undo_grace_secs * 1000) as i64);
        let mut first_grace: Option<UndoGraceInfo> = None;

        for (pid, fg_cmd, fg_argv, cmd_text) in active_panes_info {
            let _ = self
                .db
                .call(|reply| DbOp::MarkPaneState {
                    pane_id: pid.clone(),
                    state: PaneState::UndoGrace,
                    closed_at: Some(now),
                    last_fg_cmd: fg_cmd.clone(),
                    last_fg_argv: fg_argv.clone(),
                    reply,
                })
                .await;

            let command_name = fg_cmd
                .clone()
                .or(cmd_text)
                .unwrap_or_else(|| "active process".to_string());

            let weak_mgr = Arc::downgrade(self);
            let timer_pid = pid.clone();
            let timer_task = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(undo_grace_secs)).await;
                if let Some(mgr) = weak_mgr.upgrade() {
                    mgr.finalize_grace_pane(&timer_pid, true, false).await;
                }
            });

            {
                let mut st = self.state.lock().await;
                if let Some(sess) = st.sessions.get_mut(&session_id) {
                    sess.record.state = SessionState::UndoGrace;
                    sess.record.closed_at = Some(now);
                }
                if let Some(pane) = st.panes.get_mut(&pid) {
                    pane.in_undo_grace = true;
                }
                st.grace_pool.insert(
                    pid.clone(),
                    GraceEntry {
                        session_id: session_id.clone(),
                        fg_cmd,
                        fg_argv,
                        timer_task,
                    },
                );
            }

            self.emit_event(DaemonEvent::UndoGraceStarted {
                session_id: session_id.clone(),
                pane_id: pid.clone(),
                command_name: command_name.clone(),
                expires_at_ms,
            });

            if first_grace.is_none() {
                first_grace = Some(UndoGraceInfo {
                    session_id: session_id.clone(),
                    pane_id: pid,
                    command_name,
                    expires_at_ms,
                });
            }
        }

        DaemonResponse::CloseInitiated {
            session_id,
            pane_id: first_grace.as_ref().map(|g| g.pane_id.clone()),
            session_closed: true,
            undo_grace: first_grace,
            stack_entry,
        }
    }

    async fn close_window_batch(self: &Arc<Self>, session_ids: Vec<String>) -> DaemonResponse {
        struct ExistingBatchGracePane {
            session_id: String,
            pane_id: String,
            fg_cmd: Option<String>,
            fg_argv: Option<Vec<String>>,
        }
        struct ActiveBatchPane {
            session_id: String,
            pane_id: String,
            fg_cmd: Option<String>,
            fg_argv: Option<Vec<String>>,
            cmd_text: Option<String>,
        }
        struct IdleBatchPane {
            pane_id: String,
            pty: Arc<PtyHandle>,
            fg_cmd: Option<String>,
            fg_argv: Option<Vec<String>>,
        }

        let now = now_unix_millis();
        let undo_grace_secs = { self.state.lock().await.config.undo_grace_secs };

        let mut persisted_ids = Vec::new();
        let mut closed_session_ids = Vec::new();
        let mut incognito_panes = Vec::new();
        let mut persisted_live_panes: Vec<(String, String)> = Vec::new();
        let mut existing_grace_panes: Vec<ExistingBatchGracePane> = Vec::new();

        {
            let mut st = self.state.lock().await;
            for sid in &session_ids {
                let Some(is_incognito) = st.sessions.get(sid).map(|s| s.incognito) else {
                    continue;
                };
                closed_session_ids.push(sid.clone());
                if is_incognito {
                    st.sessions.remove(sid);
                    let matching_panes: Vec<String> = st
                        .panes
                        .values()
                        .filter(|p| p.session_id == *sid)
                        .map(|p| p.pane_id.clone())
                        .collect();
                    for pid in matching_panes {
                        if let Some(entry) = st.grace_pool.remove(&pid) {
                            entry.timer_task.abort();
                        }
                        if let Some(pane) = st.panes.remove(&pid) {
                            pane.reader_task.abort();
                            incognito_panes.push(pane);
                        }
                    }
                } else {
                    persisted_ids.push(sid.clone());
                    for (pid, pane) in &st.panes {
                        if pane.session_id == *sid {
                            if pane.in_undo_grace {
                                if let Some(entry) = st.grace_pool.get(pid) {
                                    existing_grace_panes.push(ExistingBatchGracePane {
                                        session_id: sid.clone(),
                                        pane_id: pid.clone(),
                                        fg_cmd: entry.fg_cmd.clone(),
                                        fg_argv: entry.fg_argv.clone(),
                                    });
                                }
                            } else {
                                persisted_live_panes.push((sid.clone(), pid.clone()));
                            }
                        }
                    }
                }
            }
            if st.grace_pool.is_empty() {
                self.grace_drained.notify_one();
            }
        }

        // Tear down incognito panes immediately and clean up any linked AI conversations.
        let mut ptys_to_teardown = Vec::new();
        let mut incognito_cleanup_list: Vec<HashMap<String, IncognitoCwdBaseline>> = Vec::new();
        for mut pane in incognito_panes {
            let shell_pid = pane.pty.shell_pid();
            let tty_fg_pgrp = pane.pty.tty_fg_pgrp();
            if let Some(spid) = shell_pid {
                let snap =
                    tokio::task::spawn_blocking(move || inspect_shell_process(spid, tty_fg_pgrp))
                        .await
                        .unwrap_or_default();
                let cwd = snap
                    .cwd
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| pane.tracker.cwd().to_string());
                mark_fg_cmd_in_incognito_baselines(
                    &mut pane.incognito_ai_baselines,
                    &cwd,
                    snap.fg_cmd.as_deref(),
                );
            }
            incognito_cleanup_list.push(pane.incognito_ai_baselines);
            ptys_to_teardown.push(pane.pty);
        }

        // Inspect each persisted live pane: snapshot scrollback/CWD/fg command, then partition into
        // active panes (kept alive in Undo Grace) vs idle panes (closed immediately).
        let mut active_panes_info: Vec<ActiveBatchPane> = Vec::new();
        let mut idle_panes_info: Vec<IdleBatchPane> = Vec::new();

        for (sid, pid) in &persisted_live_panes {
            let meta = {
                let st = self.state.lock().await;
                st.panes.get(pid).map(|p| {
                    (
                        Arc::clone(&p.pty),
                        p.pty.shell_pid(),
                        p.pty.tty_fg_pgrp(),
                        p.current_command_id,
                        p.current_command_text.clone(),
                    )
                })
            };
            let Some((pty, shell_pid, tty_fg_pgrp, cmd_id, cmd_text)) = meta else {
                continue;
            };
            let snapshot = if let Some(spid) = shell_pid {
                tokio::task::spawn_blocking(move || inspect_shell_process(spid, tty_fg_pgrp))
                    .await
                    .unwrap_or_default()
            } else {
                Default::default()
            };

            let snap_data = {
                let mut st = self.state.lock().await;
                if let Some(pane) = st.panes.get_mut(pid) {
                    if let Some(ref cwd) = snapshot.cwd {
                        pane.tracker.set_cwd(cwd.to_string_lossy().into_owned());
                    }
                    let cwd = pane.tracker.cwd().to_string();
                    let raw_snap = pane.tracker.scrollback_snapshot_raw();
                    Some((cwd, raw_snap))
                } else {
                    None
                }
            };
            let mut saved_cwd = String::new();
            if let Some((cwd, (line_count, raw_text))) = snap_data {
                saved_cwd = cwd.clone();
                self.db
                    .send_fire_and_forget(DbOp::UpdatePaneCwd {
                        pane_id: pid.clone(),
                        cwd,
                        accessed_at: now,
                    })
                    .await;
                if let Ok(ansi_blob) = compress_bytes(raw_text.as_bytes()) {
                    self.db
                        .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                            pane_id: pid.clone(),
                            captured_at: now,
                            line_count,
                            ansi_blob,
                        })
                        .await;
                }
            }
            if snapshot.fg_cmd.is_some() {
                if let Some(cid) = cmd_id {
                    self.db
                        .send_fire_and_forget(DbOp::MarkFgAtClose {
                            command_id: cid,
                            was_fg_at_close: true,
                        })
                        .await;
                }
            }

            let fg_argv = if let Some(ref cmd_ref) = snapshot.fg_cmd {
                let cmd_owned = cmd_ref.clone();
                let argv_owned = snapshot.fg_argv;
                let cwd_owned = saved_cwd;
                let enriched = tokio::task::spawn_blocking(move || {
                    enrich_resume_argv_for_cwd(&cmd_owned, &argv_owned, &cwd_owned)
                })
                .await
                .unwrap_or_default();
                (!enriched.is_empty()).then_some(enriched)
            } else {
                (!snapshot.fg_argv.is_empty()).then_some(snapshot.fg_argv)
            };

            if undo_grace_secs > 0 && snapshot.has_active_jobs {
                active_panes_info.push(ActiveBatchPane {
                    session_id: sid.clone(),
                    pane_id: pid.clone(),
                    fg_cmd: snapshot.fg_cmd,
                    fg_argv,
                    cmd_text,
                });
            } else {
                idle_panes_info.push(IdleBatchPane {
                    pane_id: pid.clone(),
                    pty,
                    fg_cmd: snapshot.fg_cmd,
                    fg_argv,
                });
            }
        }

        // Persist a single SessionBatch entry on closed_stack preserving tab order.
        let stack_entry = if persisted_ids.is_empty() {
            None
        } else {
            match self
                .db
                .call(|reply| DbOp::CloseSessionsBatch {
                    session_ids: persisted_ids.clone(),
                    closed_at: now,
                    reply,
                })
                .await
            {
                Ok(entry) => entry,
                Err(err) => return err_resp("db_error", err.to_string()),
            }
        };

        // Restore UndoGrace DB state for pre-existing grace panes that CloseSessionsBatch touched.
        let mut grace_session_ids: HashSet<String> = HashSet::new();
        for existing in &existing_grace_panes {
            let still_in_grace = {
                self.state
                    .lock()
                    .await
                    .grace_pool
                    .contains_key(&existing.pane_id)
            };
            if still_in_grace {
                grace_session_ids.insert(existing.session_id.clone());
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkPaneState {
                        pane_id: existing.pane_id.clone(),
                        state: PaneState::UndoGrace,
                        closed_at: Some(now),
                        last_fg_cmd: existing.fg_cmd.clone(),
                        last_fg_argv: existing.fg_argv.clone(),
                        reply,
                    })
                    .await;
            }
        }

        // Tear down idle persisted panes immediately and persist their fg metadata if any.
        for idle in idle_panes_info {
            let _ = self
                .db
                .call(|reply| DbOp::MarkPaneState {
                    pane_id: idle.pane_id.clone(),
                    state: PaneState::Closed,
                    closed_at: Some(now),
                    last_fg_cmd: idle.fg_cmd,
                    last_fg_argv: idle.fg_argv,
                    reply,
                })
                .await;
            if let Some(pane) = self.state.lock().await.panes.remove(&idle.pane_id) {
                pane.reader_task.abort();
            }
            ptys_to_teardown.push(idle.pty);
        }

        if !ptys_to_teardown.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for pty in ptys_to_teardown {
                    pty.teardown();
                }
            })
            .await;
        }

        // Keep active panes alive in grace_pool for `undo_grace_secs` so reopening Termon or
        // pressing Ctrl+Shift+T within the grace window reattaches every running process live.
        let expires_at_ms = now.saturating_add((undo_grace_secs * 1000) as i64);
        for active in active_panes_info {
            let command_name = active
                .fg_cmd
                .clone()
                .or(active.cmd_text)
                .unwrap_or_else(|| "active process".to_string());

            let entered_grace = {
                let mut st = self.state.lock().await;
                if let Some(pane) = st.panes.get_mut(&active.pane_id) {
                    pane.in_undo_grace = true;
                    pane.active_fg_cmd = active.fg_cmd.clone();
                    let weak_mgr = Arc::downgrade(self);
                    let timer_pid = active.pane_id.clone();
                    let timer_task = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(undo_grace_secs)).await;
                        if let Some(mgr) = weak_mgr.upgrade() {
                            mgr.finalize_grace_pane(&timer_pid, true, false).await;
                        }
                    });
                    st.grace_pool.insert(
                        active.pane_id.clone(),
                        GraceEntry {
                            session_id: active.session_id.clone(),
                            fg_cmd: active.fg_cmd.clone(),
                            fg_argv: active.fg_argv.clone(),
                            timer_task,
                        },
                    );
                    true
                } else {
                    false
                }
            };

            if entered_grace {
                grace_session_ids.insert(active.session_id.clone());
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkPaneState {
                        pane_id: active.pane_id.clone(),
                        state: PaneState::UndoGrace,
                        closed_at: Some(now),
                        last_fg_cmd: active.fg_cmd,
                        last_fg_argv: active.fg_argv,
                        reply,
                    })
                    .await;
                self.emit_event(DaemonEvent::UndoGraceStarted {
                    session_id: active.session_id,
                    pane_id: active.pane_id,
                    command_name,
                    expires_at_ms,
                });
            }
        }

        // Keep sessions with live grace panes in SessionState::UndoGrace; remove fully closed ones.
        {
            let mut st = self.state.lock().await;
            for sid in &persisted_ids {
                if grace_session_ids.contains(sid) {
                    if let Some(sess) = st.sessions.get_mut(sid) {
                        sess.record.state = SessionState::UndoGrace;
                        sess.record.closed_at = Some(now);
                    }
                } else {
                    st.sessions.remove(sid);
                }
            }
        }
        for sid in &grace_session_ids {
            let _ = self
                .db
                .call(|reply| DbOp::MarkSessionState {
                    session_id: sid.clone(),
                    state: SessionState::UndoGrace,
                    closed_at: Some(now),
                    reply,
                })
                .await;
        }

        for baselines in incognito_cleanup_list {
            spawn_incognito_ai_cleanup(baselines);
        }

        for session_id in closed_session_ids {
            self.emit_event(DaemonEvent::SessionClosed { session_id });
        }

        DaemonResponse::WindowBatchClosed { stack_entry }
    }

    async fn undo_close(self: &Arc<Self>, stack_id: Option<i64>) -> DaemonResponse {
        let now = now_unix_millis();
        loop {
            let popped = match stack_id {
                Some(id) => {
                    self.db
                        .call(|reply| DbOp::MarkClosedStackRestored {
                            stack_id: id,
                            restored_at: now,
                            reply,
                        })
                        .await
                }
                None => {
                    self.db
                        .call(|reply| DbOp::PopClosedStackAt {
                            restored_at: now,
                            reply,
                        })
                        .await
                }
            };

            let entry = match popped {
                Ok(Some(entry)) => entry,
                Ok(None) => {
                    return DaemonResponse::UndoRestored {
                        kind: None,
                        sessions: Vec::new(),
                        reattached_pane_ids: Vec::new(),
                    };
                }
                Err(err) => return err_resp("db_error", err.to_string()),
            };

            match entry.kind {
                ClosedKind::Pane => {
                    let live_active_panes: HashSet<String> = {
                        let st = self.state.lock().await;
                        st.panes
                            .iter()
                            .filter(|(_, p)| !p.in_undo_grace)
                            .map(|(id, _)| id.clone())
                            .collect()
                    };
                    let targets: Vec<String> = entry
                        .target_ids
                        .into_iter()
                        .filter(|pid| !live_active_panes.contains(pid))
                        .collect();
                    if targets.is_empty() && stack_id.is_none() {
                        continue;
                    }
                    let mut sessions = Vec::new();
                    let mut reattached_pane_ids = Vec::new();
                    for pane_id in targets {
                        match self.restore_single_pane(&pane_id).await {
                            Ok((restored_session, was_live)) => {
                                if was_live {
                                    reattached_pane_ids.push(pane_id);
                                }
                                sessions.push(restored_session);
                            }
                            Err(err) => return err_resp("restore_failed", err),
                        }
                    }
                    return DaemonResponse::UndoRestored {
                        kind: Some(ClosedKind::Pane),
                        sessions,
                        reattached_pane_ids,
                    };
                }
                ClosedKind::SessionBatch => {
                    let live_active_sessions: HashSet<String> = {
                        let st = self.state.lock().await;
                        st.sessions
                            .iter()
                            .filter(|(_, s)| s.record.state == SessionState::Active)
                            .map(|(id, _)| id.clone())
                            .collect()
                    };
                    let targets: Vec<String> = entry
                        .target_ids
                        .into_iter()
                        .filter(|sid| !live_active_sessions.contains(sid))
                        .collect();
                    if targets.is_empty() && stack_id.is_none() {
                        continue;
                    }
                    let mut sessions = Vec::new();
                    let mut reattached_pane_ids = Vec::new();
                    for sid in targets {
                        match self
                            .restore_session_internal(
                                &sid,
                                None,
                                DEFAULT_RESTORE_COLS,
                                DEFAULT_RESTORE_ROWS,
                            )
                            .await
                        {
                            Ok(restored) => {
                                for p in &restored.panes {
                                    if p.reattached_live {
                                        reattached_pane_ids.push(p.pane.pane_id.clone());
                                    }
                                }
                                sessions.push(restored);
                            }
                            Err(err) => return err_resp("restore_failed", err),
                        }
                    }
                    return DaemonResponse::UndoRestored {
                        kind: Some(ClosedKind::SessionBatch),
                        sessions,
                        reattached_pane_ids,
                    };
                }
            }
        }
    }

    async fn kill_grace_pane(&self, pane_id: String) -> DaemonResponse {
        let existed = self.finalize_grace_pane(&pane_id, true, true).await;
        if existed {
            DaemonResponse::Ack
        } else {
            err_resp(
                "not_found",
                format!("pane `{pane_id}` is not in undo grace"),
            )
        }
    }

    async fn finalize_grace_pane(&self, pane_id: &str, killed: bool, abort_timer: bool) -> bool {
        let extracted = {
            let mut st = self.state.lock().await;
            let Some(entry) = st.grace_pool.remove(pane_id) else {
                return false;
            };
            // Only abort the timer task when finalized externally (e.g. KillGracePane /
            // DeleteHistory). When invoked from inside the timer task itself, calling
            // `entry.timer_task.abort()` would cancel this running future at the next `.await`
            // before PTY teardown and SQLite `Closed` updates finish!
            if abort_timer {
                entry.timer_task.abort();
            }
            let pane = st.panes.remove(pane_id);
            if let Some(ref p) = pane {
                p.reader_task.abort();
            }

            let session_has_remaining_panes =
                st.panes.values().any(|p| p.session_id == entry.session_id);
            let close_session = if !session_has_remaining_panes {
                st.sessions
                    .get(&entry.session_id)
                    .is_some_and(|s| s.record.state == SessionState::UndoGrace)
            } else {
                false
            };
            if close_session {
                st.sessions.remove(&entry.session_id);
            }
            let grace_empty = st.grace_pool.is_empty();
            (entry, pane, close_session, grace_empty)
        };

        let (entry, pane, close_session, grace_empty) = extracted;
        if grace_empty {
            self.grace_drained.notify_one();
        }

        let now = now_unix_millis();
        if let Some(live_pane) = pane {
            if !live_pane.incognito {
                if let Ok((line_count, ansi_blob)) = live_pane.tracker.compressed_scrollback() {
                    self.db
                        .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                            pane_id: pane_id.to_string(),
                            captured_at: now,
                            line_count,
                            ansi_blob,
                        })
                        .await;
                }
            }
            teardown_pty_async(live_pane.pty).await;
        }

        let _ = self
            .db
            .call(|reply| DbOp::MarkPaneState {
                pane_id: pane_id.to_string(),
                state: PaneState::Closed,
                closed_at: Some(now),
                last_fg_cmd: entry.fg_cmd,
                last_fg_argv: entry.fg_argv,
                reply,
            })
            .await;

        if close_session {
            let _ = self
                .db
                .call(|reply| DbOp::MarkSessionState {
                    session_id: entry.session_id.clone(),
                    state: SessionState::Closed,
                    closed_at: Some(now),
                    reply,
                })
                .await;
            self.db
                .send_fire_and_forget(DbOp::RecordSessionEvent {
                    session_id: entry.session_id.clone(),
                    pane_id: None,
                    event_type: SessionEventType::SessionClosed,
                    occurred_at: now,
                    meta_json: None,
                })
                .await;
        }

        self.emit_event(DaemonEvent::UndoGraceExpired {
            session_id: entry.session_id,
            pane_id: pane_id.to_string(),
            killed,
        });

        true
    }

    async fn restore_single_pane(
        self: &Arc<Self>,
        pane_id: &str,
    ) -> Result<(RestoredSessionData, bool), String> {
        self.restore_single_pane_sized(pane_id, DEFAULT_RESTORE_COLS, DEFAULT_RESTORE_ROWS)
            .await
    }

    async fn restore_single_pane_sized(
        self: &Arc<Self>,
        pane_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(RestoredSessionData, bool), String> {
        let now = now_unix_millis();

        // Fast path: live PTY still alive in Undo Grace Pool.
        // Peek first without mutating `grace_pool` so that if `st.sessions` lacks the session we
        // can load the session metadata from SQLite before removing the grace entry.
        let grace_session_id = {
            let st = self.state.lock().await;
            if st.grace_pool.contains_key(pane_id) && st.panes.contains_key(pane_id) {
                st.panes.get(pane_id).map(|p| p.session_id.clone())
            } else {
                None
            }
        };

        if let Some(session_id) = grace_session_id {
            let missing_session = {
                let st = self.state.lock().await;
                !st.sessions.contains_key(&session_id)
            };
            let fallback_session_record = if missing_session {
                self.db
                    .call(|reply| DbOp::InspectSession {
                        session_id: session_id.clone(),
                        reply,
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .map(|insp| insp.session)
            } else {
                None
            };

            let live_reattach = {
                let mut st = self.state.lock().await;
                if st.grace_pool.contains_key(pane_id) && st.panes.contains_key(pane_id) {
                    let can_recover_session =
                        st.sessions.contains_key(&session_id) || fallback_session_record.is_some();
                    if can_recover_session {
                        if let Some(entry) = st.grace_pool.remove(pane_id) {
                            entry.timer_task.abort();
                        }
                        if st.grace_pool.is_empty() {
                            self.grace_drained.notify_one();
                        }

                        let (
                            pane_info,
                            parent_pane_id,
                            split_dir,
                            split_ratio,
                            pane_incognito,
                            live_scrollback,
                        ) = {
                            let pane = st.panes.get_mut(pane_id).expect("checked pane exists");
                            pane.in_undo_grace = false;
                            let lines = pane.tracker.scrollback_lines();
                            let scrollback = (!lines.is_empty()).then(|| lines.join("\n"));
                            (
                                pane.to_info(),
                                pane.parent_pane_id.clone(),
                                pane.split_direction.unwrap_or(SplitDirection::Vertical),
                                pane.split_ratio.unwrap_or(0.5),
                                pane.incognito,
                                scrollback,
                            )
                        };

                        let (session_record, incognito) =
                            if let Some(sess) = st.sessions.get_mut(&session_id) {
                                if sess.record.state == SessionState::UndoGrace {
                                    sess.record.layout = LayoutNode::leaf(pane_id.to_string());
                                    sess.record.state = SessionState::Active;
                                    sess.record.closed_at = None;
                                    sess.record.focused_pane_id = Some(pane_id.to_string());
                                    sess.record.last_accessed_at = now;
                                } else {
                                    let fallback = sess
                                        .record
                                        .focused_pane_id
                                        .clone()
                                        .or_else(|| {
                                            active_pane_ids(&sess.record.layout).into_iter().next()
                                        })
                                        .unwrap_or_else(|| pane_id.to_string());
                                    sess.record.layout = reinsert_pane(
                                        &sess.record.layout,
                                        pane_id,
                                        parent_pane_id.as_deref(),
                                        &fallback,
                                        split_dir,
                                        split_ratio,
                                    );
                                    sess.record.focused_pane_id = Some(pane_id.to_string());
                                    sess.record.last_accessed_at = now;
                                }
                                (sess.record.clone(), sess.incognito)
                            } else {
                                let mut rec =
                                    fallback_session_record.expect("checked fallback session");
                                rec.layout = LayoutNode::leaf(pane_id.to_string());
                                rec.focused_pane_id = Some(pane_id.to_string());
                                rec.state = SessionState::Active;
                                rec.closed_at = None;
                                rec.last_accessed_at = now;
                                st.sessions.insert(
                                    rec.id.clone(),
                                    LiveSession {
                                        record: rec.clone(),
                                        incognito: pane_incognito,
                                    },
                                );
                                (rec, pane_incognito)
                            };
                        Some((session_record, incognito, pane_info, live_scrollback))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            if let Some((session_record, incognito, pane_info, live_scrollback)) = live_reattach {
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkPaneState {
                        pane_id: pane_id.to_string(),
                        state: PaneState::Active,
                        closed_at: None,
                        last_fg_cmd: None,
                        last_fg_argv: None,
                        reply,
                    })
                    .await;
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkSessionState {
                        session_id: session_record.id.clone(),
                        state: SessionState::Active,
                        closed_at: None,
                        reply,
                    })
                    .await;
                let _ = self
                    .db
                    .call(|reply| DbOp::UpdateSessionLayout {
                        session_id: session_record.id.clone(),
                        layout: session_record.layout.clone(),
                        focused_pane_id: session_record.focused_pane_id.clone(),
                        reply,
                    })
                    .await;
                self.db
                    .send_fire_and_forget(DbOp::RecordSessionEvent {
                        session_id: session_record.id.clone(),
                        pane_id: Some(pane_id.to_string()),
                        event_type: SessionEventType::PaneRestored,
                        occurred_at: now,
                        meta_json: None,
                    })
                    .await;

                self.emit_event(DaemonEvent::SessionLayoutUpdated {
                    session_id: session_record.id.clone(),
                    layout: session_record.layout.clone(),
                    focused_pane_id: session_record.focused_pane_id.clone(),
                });

                return Ok((
                    RestoredSessionData {
                        session: session_record,
                        panes: vec![RestoredPaneData {
                            pane: pane_info,
                            restored_scrollback: live_scrollback,
                            previous_commands: Vec::new(),
                            smart_resume: None,
                            cwd_fallback_notice: None,
                            reattached_live: true,
                        }],
                        incognito,
                    },
                    true,
                ));
            }
        }

        // Guard against duplicate PTY spawns if the pane is already live (e.g., restored earlier
        // via RestoreSession before UndoClose popped an older stack entry).
        let already_live = {
            let mut st = self.state.lock().await;
            if let Some(pane) = st.panes.get(pane_id).filter(|p| !p.in_undo_grace) {
                let pane_info = pane.to_info();
                let sid = pane.session_id.clone();
                if let Some(sess) = st.sessions.get_mut(&sid) {
                    sess.record.focused_pane_id = Some(pane_id.to_string());
                    sess.record.last_accessed_at = now;
                    Some((sess.record.clone(), sess.incognito, pane_info))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((session_record, incognito, pane_info)) = already_live {
            return Ok((
                RestoredSessionData {
                    session: session_record,
                    panes: vec![RestoredPaneData {
                        pane: pane_info,
                        restored_scrollback: None,
                        previous_commands: Vec::new(),
                        smart_resume: None,
                        cwd_fallback_notice: None,
                        reattached_live: true,
                    }],
                    incognito,
                },
                true,
            ));
        }

        // Cold restore from SQLite.
        let pane_rec = self
            .db
            .call(|reply| DbOp::GetPane {
                pane_id: pane_id.to_string(),
                reply,
            })
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("pane `{pane_id}` not found in database"))?;

        let inspection = self
            .db
            .call(|reply| DbOp::InspectSession {
                session_id: pane_rec.session_id.clone(),
                reply,
            })
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("session `{}` not found in database", pane_rec.session_id))?;

        let pane_commands: Vec<CommandRecord> = inspection
            .commands
            .into_iter()
            .filter(|c| c.pane_id == pane_rec.id)
            .collect();

        let restored_pane = self
            .spawn_restored_pane(&pane_rec, None, pane_commands, cols, rows)
            .await?;

        let session_record = {
            let mut st = self.state.lock().await;
            if let Some(sess) = st.sessions.get_mut(&pane_rec.session_id) {
                if sess.record.state == SessionState::UndoGrace {
                    sess.record.layout = LayoutNode::leaf(pane_rec.id.clone());
                } else {
                    let fallback = sess
                        .record
                        .focused_pane_id
                        .clone()
                        .or_else(|| active_pane_ids(&sess.record.layout).into_iter().next())
                        .unwrap_or_else(|| pane_rec.id.clone());
                    sess.record.layout = reinsert_pane(
                        &sess.record.layout,
                        &pane_rec.id,
                        pane_rec.parent_pane_id.as_deref(),
                        &fallback,
                        pane_rec.split_direction.unwrap_or(SplitDirection::Vertical),
                        pane_rec.split_ratio.unwrap_or(0.5),
                    );
                }
                sess.record.focused_pane_id = Some(pane_rec.id.clone());
                sess.record.state = SessionState::Active;
                sess.record.closed_at = None;
                sess.record.last_accessed_at = now;
                sess.record.clone()
            } else {
                let mut rec = inspection.session;
                rec.layout = LayoutNode::leaf(pane_rec.id.clone());
                rec.focused_pane_id = Some(pane_rec.id.clone());
                rec.state = SessionState::Active;
                rec.closed_at = None;
                rec.last_accessed_at = now;
                st.sessions.insert(
                    rec.id.clone(),
                    LiveSession {
                        record: rec.clone(),
                        incognito: false,
                    },
                );
                rec
            }
        };

        let _ = self
            .db
            .call(|reply| DbOp::MarkSessionState {
                session_id: session_record.id.clone(),
                state: SessionState::Active,
                closed_at: None,
                reply,
            })
            .await;
        let _ = self
            .db
            .call(|reply| DbOp::UpdateSessionLayout {
                session_id: session_record.id.clone(),
                layout: session_record.layout.clone(),
                focused_pane_id: session_record.focused_pane_id.clone(),
                reply,
            })
            .await;

        self.emit_event(DaemonEvent::SessionLayoutUpdated {
            session_id: session_record.id.clone(),
            layout: session_record.layout.clone(),
            focused_pane_id: session_record.focused_pane_id.clone(),
        });

        Ok((
            RestoredSessionData {
                session: session_record,
                panes: vec![restored_pane],
                incognito: false,
            },
            false,
        ))
    }

    async fn restore_session_internal(
        self: &Arc<Self>,
        session_id: &str,
        cwd_override: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Result<RestoredSessionData, String> {
        let now = now_unix_millis();

        // Check if session has live grace-pool panes we can reattach.
        let grace_pane_ids: Vec<String> = {
            let st = self.state.lock().await;
            st.grace_pool
                .iter()
                .filter(|(_, entry)| entry.session_id == session_id)
                .map(|(pid, _)| pid.clone())
                .collect()
        };

        let inspection = self
            .db
            .call(|reply| DbOp::InspectSession {
                session_id: session_id.to_string(),
                reply,
            })
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("session `{session_id}` not found"))?;

        let layout_pane_ids = active_pane_ids(&inspection.session.layout);
        let target_pane_ids: Vec<String> = if layout_pane_ids.is_empty() {
            inspection
                .panes
                .iter()
                .last()
                .map(|p| vec![p.id.clone()])
                .unwrap_or_default()
        } else {
            layout_pane_ids
        };

        let mut pane_map: HashMap<String, PaneRecord> = inspection
            .panes
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();

        let mut commands_by_pane: HashMap<String, Vec<CommandRecord>> = HashMap::new();
        for cmd in inspection.commands {
            commands_by_pane
                .entry(cmd.pane_id.clone())
                .or_default()
                .push(cmd);
        }

        let mut restored_panes = Vec::new();
        for pid in &target_pane_ids {
            if grace_pane_ids.contains(pid) {
                // Reattach live grace pane and include its in-memory scrollback inline so the
                // frontend mounts with full output immediately (no racy post-mount attachPane).
                let (pane_info, live_scrollback, preserved_fg_cmd, preserved_fg_argv) = {
                    let mut st = self.state.lock().await;
                    let grace_entry = st.grace_pool.remove(pid);
                    let (fg_cmd, fg_argv) = if let Some(entry) = grace_entry {
                        entry.timer_task.abort();
                        (entry.fg_cmd, entry.fg_argv)
                    } else {
                        (None, None)
                    };
                    if st.grace_pool.is_empty() {
                        self.grace_drained.notify_one();
                    }
                    let Some(pane) = st.panes.get_mut(pid) else {
                        continue;
                    };
                    pane.in_undo_grace = false;
                    if pane.active_fg_cmd.is_none() {
                        pane.active_fg_cmd = fg_cmd.clone();
                    }
                    let lines = pane.tracker.scrollback_lines();
                    let scrollback = (!lines.is_empty()).then(|| lines.join("\n"));
                    (pane.to_info(), scrollback, fg_cmd, fg_argv)
                };
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkPaneState {
                        pane_id: pid.clone(),
                        state: PaneState::Active,
                        closed_at: None,
                        last_fg_cmd: preserved_fg_cmd,
                        last_fg_argv: preserved_fg_argv,
                        reply,
                    })
                    .await;
                self.db
                    .send_fire_and_forget(DbOp::RecordSessionEvent {
                        session_id: session_id.to_string(),
                        pane_id: Some(pid.clone()),
                        event_type: SessionEventType::PaneRestored,
                        occurred_at: now,
                        meta_json: None,
                    })
                    .await;
                restored_panes.push(RestoredPaneData {
                    pane: pane_info,
                    restored_scrollback: live_scrollback,
                    previous_commands: commands_by_pane.remove(pid).unwrap_or_default(),
                    smart_resume: None,
                    cwd_fallback_notice: None,
                    reattached_live: true,
                });
                continue;
            }

            // If pane is already live in memory (active), return it directly with live scrollback.
            if let Some((existing_info, live_scrollback)) = {
                let st = self.state.lock().await;
                st.panes.get(pid).map(|pane| {
                    let lines = pane.tracker.scrollback_lines();
                    let scrollback = (!lines.is_empty()).then(|| lines.join("\n"));
                    (pane.to_info(), scrollback)
                })
            } {
                restored_panes.push(RestoredPaneData {
                    pane: existing_info,
                    restored_scrollback: live_scrollback,
                    previous_commands: commands_by_pane.remove(pid).unwrap_or_default(),
                    smart_resume: None,
                    cwd_fallback_notice: None,
                    reattached_live: true,
                });
                continue;
            }

            let Some(pane_rec) = pane_map.remove(pid) else {
                continue;
            };
            let prev_cmds = commands_by_pane.remove(pid).unwrap_or_default();
            let restored = self
                .spawn_restored_pane(&pane_rec, cwd_override, prev_cmds, cols, rows)
                .await?;
            restored_panes.push(restored);
        }

        let mut session_record = inspection.session;
        session_record.state = SessionState::Active;
        session_record.closed_at = None;
        session_record.last_accessed_at = now;
        if session_record.focused_pane_id.is_none() {
            session_record.focused_pane_id = target_pane_ids.first().cloned();
        }

        let _ = self
            .db
            .call(|reply| DbOp::MarkSessionState {
                session_id: session_record.id.clone(),
                state: SessionState::Active,
                closed_at: None,
                reply,
            })
            .await;
        self.db
            .send_fire_and_forget(DbOp::TouchSessionAccess {
                session_id: session_record.id.clone(),
                accessed_at: now,
            })
            .await;
        self.db
            .send_fire_and_forget(DbOp::RecordSessionEvent {
                session_id: session_record.id.clone(),
                pane_id: None,
                event_type: SessionEventType::SessionRestored,
                occurred_at: now,
                meta_json: None,
            })
            .await;
        self.db
            .send_fire_and_forget(DbOp::MarkClosedStackTargetRestored {
                kind: ClosedKind::SessionBatch,
                target_id: session_record.id.clone(),
                restored_at: now,
            })
            .await;

        {
            let mut st = self.state.lock().await;
            st.sessions.insert(
                session_record.id.clone(),
                LiveSession {
                    record: session_record.clone(),
                    incognito: false,
                },
            );
        }

        Ok(RestoredSessionData {
            session: session_record,
            panes: restored_panes,
            incognito: false,
        })
    }

    async fn spawn_restored_pane(
        self: &Arc<Self>,
        pane_rec: &PaneRecord,
        cwd_override: Option<&str>,
        previous_commands: Vec<CommandRecord>,
        cols: u16,
        rows: u16,
    ) -> Result<RestoredPaneData, String> {
        let now = now_unix_millis();
        let requested_cwd = cwd_override.unwrap_or(&pane_rec.last_cwd);
        let (effective_cwd, cwd_fallback_notice) = resolve_cwd_with_fallback(Some(requested_cwd));

        let (enable_hooks, cap_bytes, runtime_dir, filtered_rules) = {
            let st = self.state.lock().await;
            (
                st.config.shell_integration,
                st.config.output_capture_cap_bytes,
                st.runtime_dir.clone(),
                filter_smart_resume_rules(&st.config.smart_resume_rules),
            )
        };

        let shell = if pane_rec.shell.trim().is_empty() {
            default_shell()
        } else {
            pane_rec.shell.clone()
        };

        let restored_scrollback = match self
            .db
            .call(|reply| DbOp::LoadScrollbackSnapshot {
                pane_id: pane_rec.id.clone(),
                reply,
            })
            .await
        {
            Ok(Some(snap)) => decompress_bytes(&snap.ansi_blob)
                .ok()
                .map(|raw| String::from_utf8_lossy(&raw).into_owned()),
            _ => None,
        };

        let mut launch_spec = prepare_shell_launch(
            &shell,
            Path::new(&effective_cwd),
            enable_hooks,
            false,
            &runtime_dir,
        )
        .map_err(|e| e.to_string())?;
        if restored_scrollback
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            launch_spec
                .env_set
                .push(("TERMON_RESTORED".to_string(), "1".to_string()));
        }

        let (pty, rx) = PtyHandle::spawn(pane_rec.id.clone(), &launch_spec, cols, rows)
            .map_err(|e| e.to_string())?;

        let resolved_fg: Option<(String, Vec<String>)> =
            if let Some(ref fg_cmd) = pane_rec.last_fg_cmd {
                Some((
                    fg_cmd.clone(),
                    pane_rec.last_fg_argv.clone().unwrap_or_default(),
                ))
            } else {
                previous_commands
                    .iter()
                    .rev()
                    .find(|c| c.ended_at.is_none() || c.was_fg_at_close)
                    .and_then(|c| extract_fg_cmd_argv_from_shell_line(&c.command_text))
            };

        let smart_resume = if let Some((fg_cmd, raw_argv)) = resolved_fg {
            let cmd_clone = fg_cmd.clone();
            let raw_argv_fallback = raw_argv.clone();
            let cwd_for_resume = effective_cwd.clone();
            let (already_running, enriched_argv) = tokio::task::spawn_blocking(move || {
                let running = is_command_running(&cmd_clone);
                let enriched = enrich_resume_argv_for_cwd(&cmd_clone, &raw_argv, &cwd_for_resume);
                (running, enriched)
            })
            .await
            .unwrap_or((false, raw_argv_fallback));
            suggest_resume_for_shell(
                &fg_cmd,
                &enriched_argv,
                already_running,
                &filtered_rules,
                ShellSyntax::from_shell_path(&shell),
            )
        } else {
            None
        };

        let _ = self
            .db
            .call(|reply| DbOp::MarkPaneState {
                pane_id: pane_rec.id.clone(),
                state: PaneState::Active,
                closed_at: None,
                last_fg_cmd: None,
                last_fg_argv: None,
                reply,
            })
            .await;

        if cwd_fallback_notice.is_some() || cwd_override.is_some() {
            self.db
                .send_fire_and_forget(DbOp::UpdatePaneCwd {
                    pane_id: pane_rec.id.clone(),
                    cwd: effective_cwd.clone(),
                    accessed_at: now,
                })
                .await;
        }
        self.db
            .send_fire_and_forget(DbOp::RecordFolderVisit {
                pane_id: pane_rec.id.clone(),
                session_id: pane_rec.session_id.clone(),
                path: effective_cwd.clone(),
                entered_at: now,
            })
            .await;
        self.db
            .send_fire_and_forget(DbOp::RecordSessionEvent {
                session_id: pane_rec.session_id.clone(),
                pane_id: Some(pane_rec.id.clone()),
                event_type: SessionEventType::PaneRestored,
                occurred_at: now,
                meta_json: None,
            })
            .await;

        let title = session_title_from_cwd(&effective_cwd);
        let pane_info = {
            let mut st = self.state.lock().await;
            let reader_task =
                self.spawn_pty_reader_task(pane_rec.session_id.clone(), pane_rec.id.clone(), rx);
            let mut tracker = PtyStreamTracker::with_security(
                effective_cwd,
                title,
                cap_bytes,
                launch_spec.osc_nonce.clone(),
                local_hostname(),
            );
            if let Some(ref prev_sb) = restored_scrollback {
                // Skip seeding broken alt-screen scrollback when auto-resuming agy/claude.
                let auto_resuming_ai = smart_resume.as_ref().is_some_and(|s| {
                    s.kind == termon_core::resume::ResumeKind::Relaunch
                        && matches!(s.command.as_str(), "agy" | "claude")
                });
                if !auto_resuming_ai {
                    tracker.seed_scrollback(prev_sb);
                }
            }
            let live_pane = LivePane {
                pane_id: pane_rec.id.clone(),
                session_id: pane_rec.session_id.clone(),
                parent_pane_id: pane_rec.parent_pane_id.clone(),
                split_direction: pane_rec.split_direction,
                split_ratio: pane_rec.split_ratio,
                shell,
                incognito: false,
                incognito_ai_baselines: HashMap::new(),
                in_undo_grace: false,
                active_fg_cmd: None,
                current_command_id: None,
                current_command_text: None,
                pty,
                tracker,
                reader_task,
            };
            let pane_info = live_pane.to_info();
            st.panes.insert(pane_rec.id.clone(), live_pane);
            pane_info
        };

        Ok(RestoredPaneData {
            pane: pane_info,
            restored_scrollback,
            previous_commands,
            smart_resume,
            cwd_fallback_notice,
            reattached_live: false,
        })
    }

    async fn restore_session_req(
        self: &Arc<Self>,
        session_id: String,
        cwd_override: Option<String>,
        cols: u16,
        rows: u16,
    ) -> DaemonResponse {
        match self
            .restore_session_internal(&session_id, cwd_override.as_deref(), cols, rows)
            .await
        {
            Ok(restored) => DaemonResponse::SessionsRestored {
                sessions: vec![restored],
            },
            Err(err) => err_resp("restore_failed", err),
        }
    }

    async fn restore_pane_req(
        self: &Arc<Self>,
        pane_id: String,
        cols: u16,
        rows: u16,
    ) -> DaemonResponse {
        match self.restore_single_pane_sized(&pane_id, cols, rows).await {
            Ok((restored, _reattached_live)) => DaemonResponse::SessionsRestored {
                sessions: vec![restored],
            },
            Err(err) => err_resp("restore_failed", err),
        }
    }

    async fn restore_batch_req(
        self: &Arc<Self>,
        stack_id: Option<i64>,
        session_ids: Vec<String>,
        cols: u16,
        rows: u16,
    ) -> DaemonResponse {
        let targets = if let Some(id) = stack_id {
            let now = now_unix_millis();
            match self
                .db
                .call(|reply| DbOp::MarkClosedStackRestored {
                    stack_id: id,
                    restored_at: now,
                    reply,
                })
                .await
            {
                Ok(Some(entry)) => match entry.kind {
                    ClosedKind::SessionBatch => entry.target_ids,
                    ClosedKind::Pane => {
                        let mut sessions = Vec::new();
                        for pane_id in entry.target_ids {
                            match self.restore_single_pane(&pane_id).await {
                                Ok((restored, _)) => sessions.push(restored),
                                Err(err) => return err_resp("restore_failed", err),
                            }
                        }
                        return DaemonResponse::SessionsRestored { sessions };
                    }
                },
                Ok(None) => {
                    return DaemonResponse::SessionsRestored {
                        sessions: Vec::new(),
                    }
                }
                Err(err) => return err_resp("db_error", err.to_string()),
            }
        } else {
            session_ids
        };

        let live_active_sessions: HashSet<String> = {
            let st = self.state.lock().await;
            st.sessions
                .iter()
                .filter(|(_, s)| s.record.state == SessionState::Active)
                .map(|(id, _)| id.clone())
                .collect()
        };

        let mut sessions = Vec::new();
        for sid in targets {
            if live_active_sessions.contains(&sid) {
                continue;
            }
            match self.restore_session_internal(&sid, None, cols, rows).await {
                Ok(restored) => sessions.push(restored),
                Err(err) => return err_resp("restore_failed", err),
            }
        }
        DaemonResponse::SessionsRestored { sessions }
    }

    async fn restore_crashed_sessions(
        self: &Arc<Self>,
        session_ids: Vec<String>,
        cols: u16,
        rows: u16,
    ) -> DaemonResponse {
        let targets = if session_ids.is_empty() {
            match self.crashed_sessions_not_live().await {
                Ok(list) => list.into_iter().map(|s| s.id).collect(),
                Err(err) => return err_resp("db_error", err.to_string()),
            }
        } else {
            session_ids
        };

        let live_active_sessions: HashSet<String> = {
            let st = self.state.lock().await;
            st.sessions
                .iter()
                .filter(|(_, s)| s.record.state == SessionState::Active)
                .map(|(id, _)| id.clone())
                .collect()
        };

        let mut sessions = Vec::new();
        for sid in targets {
            if live_active_sessions.contains(&sid) {
                continue;
            }
            match self.restore_session_internal(&sid, None, cols, rows).await {
                Ok(restored) => sessions.push(restored),
                Err(err) => return err_resp("restore_failed", err),
            }
        }
        DaemonResponse::SessionsRestored { sessions }
    }

    async fn dismiss_crashed_sessions(&self, session_ids: Vec<String>) -> DaemonResponse {
        let targets: Vec<String> = {
            let live_ids: HashSet<String> = {
                let st = self.state.lock().await;
                st.sessions.keys().cloned().collect()
            };
            if session_ids.is_empty() {
                match self.crashed_sessions_not_live().await {
                    Ok(list) => list.into_iter().map(|s| s.id).collect(),
                    Err(err) => return err_resp("db_error", err.to_string()),
                }
            } else {
                session_ids
                    .into_iter()
                    .filter(|id| !live_ids.contains(id))
                    .collect()
            }
        };

        if targets.is_empty() {
            return DaemonResponse::Ack;
        }

        let now = now_unix_millis();
        match self
            .db
            .call(|reply| DbOp::DismissCrashedSessions {
                session_ids: targets,
                closed_at: now,
                reply,
            })
            .await
        {
            Ok(_) => {
                self.emit_event(DaemonEvent::HistoryChanged);
                DaemonResponse::Ack
            }
            Err(err) => err_resp("db_error", err.to_string()),
        }
    }

    async fn list_history(&self, filter: HistoryFilter) -> DaemonResponse {
        let requested_status = filter.status;
        let requested_limit = filter.limit;
        let mut db_filter = filter;
        if matches!(
            requested_status,
            HistoryStatusFilter::Open | HistoryStatusFilter::Closed
        ) {
            db_filter.status = HistoryStatusFilter::All;
            db_filter.limit = None;
        }

        match self
            .db
            .call(|reply| DbOp::ListHistorySessions {
                filter: db_filter,
                reply,
            })
            .await
        {
            Ok(mut sessions) => {
                let (live_active_ids, live_grace_session_ids): (HashSet<String>, HashSet<String>) = {
                    let st = self.state.lock().await;
                    let active = st
                        .sessions
                        .iter()
                        .filter(|(_, s)| s.record.state == SessionState::Active)
                        .map(|(id, _)| id.clone())
                        .collect();
                    let grace = st
                        .grace_pool
                        .values()
                        .map(|entry| entry.session_id.clone())
                        .collect();
                    (active, grace)
                };

                // Reconcile any crashed DB `active` or orphaned `undo_grace` rows not backed by a
                // live daemon session/grace entry so History never falsely displays dead sessions
                // as "Open" or stuck in "Closing".
                for summary in &mut sessions {
                    if summary.session.state == SessionState::Active
                        && !live_active_ids.contains(&summary.session.id)
                    {
                        summary.session.state = SessionState::Closed;
                        summary.closed_pane_count = summary
                            .closed_pane_count
                            .saturating_add(summary.active_pane_count);
                        summary.active_pane_count = 0;
                    } else if summary.session.state == SessionState::UndoGrace
                        && !live_grace_session_ids.contains(&summary.session.id)
                    {
                        summary.session.state = SessionState::Closed;
                    }
                }

                match requested_status {
                    HistoryStatusFilter::Open => {
                        sessions.retain(|s| s.session.state == SessionState::Active);
                    }
                    HistoryStatusFilter::Closed => {
                        sessions.retain(|s| s.session.state != SessionState::Active);
                    }
                    HistoryStatusFilter::All | HistoryStatusFilter::Failed => {}
                }

                if let Some(limit) = requested_limit {
                    sessions.truncate(limit);
                }

                DaemonResponse::HistoryList { sessions }
            }
            Err(err) => err_resp("db_error", err.to_string()),
        }
    }

    async fn inspect_session(&self, session_id: String) -> DaemonResponse {
        match self
            .db
            .call(|reply| DbOp::InspectSession { session_id, reply })
            .await
        {
            Ok(mut inspection) => {
                if let Some(ref mut insp) = inspection {
                    let (session_live, session_in_grace, live_pane_ids, grace_pane_ids): (
                        bool,
                        bool,
                        HashSet<String>,
                        HashSet<String>,
                    ) = {
                        let st = self.state.lock().await;
                        let s_live = st
                            .sessions
                            .get(&insp.session.id)
                            .is_some_and(|s| s.record.state == SessionState::Active);
                        let s_grace = st
                            .grace_pool
                            .values()
                            .any(|entry| entry.session_id == insp.session.id);
                        let p_ids = st
                            .panes
                            .iter()
                            .filter(|(_, p)| p.session_id == insp.session.id && !p.in_undo_grace)
                            .map(|(id, _)| id.clone())
                            .collect();
                        let g_ids = st
                            .grace_pool
                            .iter()
                            .filter(|(_, entry)| entry.session_id == insp.session.id)
                            .map(|(id, _)| id.clone())
                            .collect();
                        (s_live, s_grace, p_ids, g_ids)
                    };
                    if (insp.session.state == SessionState::Active && !session_live)
                        || (insp.session.state == SessionState::UndoGrace && !session_in_grace)
                    {
                        insp.session.state = SessionState::Closed;
                    }
                    for pane in &mut insp.panes {
                        if (pane.state == PaneState::Active && !live_pane_ids.contains(&pane.id))
                            || (pane.state == PaneState::UndoGrace
                                && !grace_pane_ids.contains(&pane.id))
                        {
                            pane.state = PaneState::Closed;
                        }
                    }
                }
                DaemonResponse::SessionInspection { inspection }
            }
            Err(err) => err_resp("db_error", err.to_string()),
        }
    }

    async fn delete_history(&self, target: DeleteHistoryTarget) -> DaemonResponse {
        let mut ai_links_to_delete: Vec<LinkedAiConversation> = Vec::new();
        let res = match target {
            DeleteHistoryTarget::Command { command_id } => {
                self.db
                    .call(|reply| DbOp::DeleteCommand { command_id, reply })
                    .await
            }
            DeleteHistoryTarget::Pane { pane_id } => {
                let (is_active, in_grace) = {
                    let st = self.state.lock().await;
                    let grace = st.grace_pool.contains_key(&pane_id);
                    let active = st.panes.get(&pane_id).is_some_and(|p| !p.in_undo_grace);
                    (active, grace)
                };
                if is_active {
                    return err_resp(
                        "cannot_delete_active",
                        format!("cannot delete active pane `{pane_id}`"),
                    );
                }
                if in_grace {
                    self.finalize_grace_pane(&pane_id, true, true).await;
                }
                if let Ok(links) = self
                    .db
                    .call(|reply| DbOp::CollectAiLinksForPaneDelete {
                        pane_id: pane_id.clone(),
                        reply,
                    })
                    .await
                {
                    ai_links_to_delete = links;
                }
                self.db
                    .call(|reply| DbOp::DeletePane { pane_id, reply })
                    .await
            }
            DeleteHistoryTarget::Session { session_id } => {
                let (is_active, grace_pids) = {
                    let st = self.state.lock().await;
                    let active = st
                        .sessions
                        .get(&session_id)
                        .is_some_and(|s| s.record.state == SessionState::Active)
                        || st
                            .panes
                            .values()
                            .any(|p| p.session_id == session_id && !p.in_undo_grace);
                    let grace: Vec<String> = st
                        .grace_pool
                        .iter()
                        .filter(|(_, g)| g.session_id == session_id)
                        .map(|(pid, _)| pid.clone())
                        .collect();
                    (active, grace)
                };
                if is_active {
                    return err_resp(
                        "cannot_delete_active",
                        format!("cannot delete active session `{session_id}`"),
                    );
                }
                for pid in grace_pids {
                    self.finalize_grace_pane(&pid, true, true).await;
                }
                if let Ok(links) = self
                    .db
                    .call(|reply| DbOp::CollectAiLinksForSessionDelete {
                        session_id: session_id.clone(),
                        reply,
                    })
                    .await
                {
                    ai_links_to_delete = links;
                }
                self.db
                    .call(|reply| DbOp::DeleteSession { session_id, reply })
                    .await
            }
            DeleteHistoryTarget::ClearSince { min_ts } => {
                // Immediately kill & finalize any closing (undo_grace) panes so Clear History
                // removes them cleanly and dismisses their Undo Grace toasts instead of leaving
                // them behind as "Closing".
                let grace_pids: Vec<String> = {
                    let st = self.state.lock().await;
                    st.grace_pool.keys().cloned().collect()
                };
                for pid in grace_pids {
                    self.finalize_grace_pane(&pid, true, true).await;
                }
                if let Ok(links) = self
                    .db
                    .call(|reply| DbOp::CollectAiLinksForClearSince { min_ts, reply })
                    .await
                {
                    ai_links_to_delete = links;
                }
                self.db
                    .call(|reply| DbOp::ClearHistorySince { min_ts, reply })
                    .await
            }
        };
        match res {
            Ok(()) => {
                if !ai_links_to_delete.is_empty() {
                    spawn_linked_ai_cleanup(ai_links_to_delete);
                }
                DaemonResponse::Ack
            }
            Err(err) => err_resp("db_error", err.to_string()),
        }
    }

    async fn update_config(&self, config: Config) -> DaemonResponse {
        let config_path = { self.state.lock().await.config_path.clone() };
        if let Err(err) = save_config(&config_path, &config) {
            return err_resp("config_save_failed", err.to_string());
        }

        {
            let mut st = self.state.lock().await;
            st.config = config.clone();
            let cap = config.output_capture_cap_bytes;
            for pane in st.panes.values_mut() {
                pane.tracker.set_output_capture_cap_bytes(cap);
            }
        }

        self.emit_event(DaemonEvent::ConfigUpdated {
            config: config.clone(),
        });
        DaemonResponse::Config { config }
    }

    async fn attach_pane(
        &self,
        pane_id: String,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> DaemonResponse {
        let (pty, cwd, title, alt_screen, scrollback_lines) = {
            let st = self.state.lock().await;
            let Some(pane) = st.panes.get(&pane_id) else {
                return err_resp("not_found", format!("pane `{pane_id}` not found"));
            };
            (
                Arc::clone(&pane.pty),
                pane.tracker.cwd().to_string(),
                pane.tracker.title().to_string(),
                pane.tracker.alt_screen(),
                pane.tracker.scrollback_lines(),
            )
        };

        if let (Some(c), Some(r)) = (cols, rows) {
            let _ = tokio::task::spawn_blocking(move || pty.resize(c, r)).await;
        }

        DaemonResponse::PaneAttached {
            pane_id,
            cwd,
            title,
            alt_screen,
            scrollback_lines,
        }
    }

    async fn list_active_sessions(&self) -> DaemonResponse {
        let st = self.state.lock().await;
        let mut sessions = Vec::new();
        for sess in st.sessions.values() {
            if sess.record.state != SessionState::Active {
                continue;
            }
            let panes: Vec<LivePaneInfo> = st
                .panes
                .values()
                .filter(|p| p.session_id == sess.record.id && !p.in_undo_grace)
                .map(LivePane::to_info)
                .collect();
            sessions.push(LiveSessionInfo {
                session: sess.record.clone(),
                panes,
                incognito: sess.incognito,
            });
        }
        sessions.sort_by_key(|s| s.session.opened_at);
        DaemonResponse::ActiveSessions { sessions }
    }

    async fn check_crashed_sessions(&self) -> DaemonResponse {
        match self.crashed_sessions_not_live().await {
            Ok(sessions) => DaemonResponse::CrashedSessions { sessions },
            Err(err) => err_resp("db_error", err.to_string()),
        }
    }

    async fn crashed_sessions_not_live(&self) -> Result<Vec<SessionRecord>, DbError> {
        let active_in_db = self
            .db
            .call(|reply| DbOp::ListCrashedActiveSessions { reply })
            .await?;
        let st = self.state.lock().await;
        Ok(active_in_db
            .into_iter()
            .filter(|s| !st.sessions.contains_key(&s.id))
            .collect())
    }

    async fn peek_closed_stack(&self, limit: usize) -> DaemonResponse {
        match self
            .db
            .call(|reply| DbOp::PeekClosedStack { limit, reply })
            .await
        {
            Ok(mut entries) => {
                let (live_active_sessions, live_active_panes): (HashSet<String>, HashSet<String>) = {
                    let st = self.state.lock().await;
                    let sessions = st
                        .sessions
                        .iter()
                        .filter(|(_, s)| s.record.state == SessionState::Active)
                        .map(|(id, _)| id.clone())
                        .collect();
                    let panes = st
                        .panes
                        .iter()
                        .filter(|(_, p)| !p.in_undo_grace)
                        .map(|(id, _)| id.clone())
                        .collect();
                    (sessions, panes)
                };

                for entry in &mut entries {
                    match entry.kind {
                        ClosedKind::SessionBatch => {
                            entry
                                .target_ids
                                .retain(|sid| !live_active_sessions.contains(sid));
                        }
                        ClosedKind::Pane => {
                            entry
                                .target_ids
                                .retain(|pid| !live_active_panes.contains(pid));
                        }
                    }
                }
                entries.retain(|entry| !entry.target_ids.is_empty());

                DaemonResponse::ClosedStack { entries }
            }
            Err(err) => err_resp("db_error", err.to_string()),
        }
    }

    async fn poll_active_pane_foregrounds(&self) {
        struct FgProbeInput {
            pane_id: String,
            session_id: String,
            shell_pid: u32,
            tty_fg_pgrp: Option<i32>,
            active_fg_cmd: Option<String>,
            has_tracked_command: bool,
        }

        let probes: Vec<FgProbeInput> = {
            let st = self.state.lock().await;
            st.panes
                .values()
                .filter(|p| !p.in_undo_grace)
                .filter_map(|p| {
                    let shell_pid = p.pty.shell_pid()?;
                    Some(FgProbeInput {
                        pane_id: p.pane_id.clone(),
                        session_id: p.session_id.clone(),
                        shell_pid,
                        tty_fg_pgrp: p.pty.tty_fg_pgrp(),
                        active_fg_cmd: p.active_fg_cmd.clone(),
                        has_tracked_command: p.current_command_id.is_some(),
                    })
                })
                .collect()
        };

        for probe in probes {
            let pid = probe.shell_pid;
            let tty_pgrp = probe.tty_fg_pgrp;
            let snap = tokio::task::spawn_blocking(move || inspect_shell_process(pid, tty_pgrp))
                .await
                .unwrap_or_default();

            if let Some(os_fg_cmd) = snap.fg_cmd {
                if probe.active_fg_cmd.is_none() {
                    let updated = {
                        let mut st = self.state.lock().await;
                        if let Some(pane) = st.panes.get_mut(&probe.pane_id) {
                            if !pane.in_undo_grace && pane.active_fg_cmd.is_none() {
                                pane.active_fg_cmd = Some(os_fg_cmd.clone());
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if updated {
                        self.emit_event(DaemonEvent::PaneForegroundChanged {
                            session_id: probe.session_id,
                            pane_id: probe.pane_id,
                            active_fg_cmd: Some(os_fg_cmd),
                        });
                    }
                }
            } else if !snap.has_active_jobs
                && probe.active_fg_cmd.is_some()
                && !probe.has_tracked_command
            {
                let cleared = {
                    let mut st = self.state.lock().await;
                    if let Some(pane) = st.panes.get_mut(&probe.pane_id) {
                        if !pane.in_undo_grace
                            && pane.current_command_id.is_none()
                            && pane.active_fg_cmd.is_some()
                        {
                            pane.active_fg_cmd = None;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if cleared {
                    self.emit_event(DaemonEvent::PaneForegroundChanged {
                        session_id: probe.session_id,
                        pane_id: probe.pane_id,
                        active_fg_cmd: None,
                    });
                }
            }
        }
    }

    async fn checkpoint_all_active_panes(&self) {
        struct PaneCheckpointInput {
            pane_id: String,
            cwd: String,
            line_count: i64,
            raw_text: String,
            shell_pid: Option<u32>,
            tty_fg_pgrp: Option<i32>,
            current_cmd_text: Option<String>,
        }

        let raw_snapshots: Vec<PaneCheckpointInput> = {
            let st = self.state.lock().await;
            st.panes
                .values()
                .filter(|p| !p.incognito && !p.in_undo_grace)
                .map(|p| {
                    let (line_count, raw_text) = p.tracker.scrollback_snapshot_raw();
                    PaneCheckpointInput {
                        pane_id: p.pane_id.clone(),
                        cwd: p.tracker.cwd().to_string(),
                        line_count,
                        raw_text,
                        shell_pid: p.pty.shell_pid(),
                        tty_fg_pgrp: p.pty.tty_fg_pgrp(),
                        current_cmd_text: p.current_command_text.clone(),
                    }
                })
                .collect()
        };

        let now = now_unix_millis();
        for item in raw_snapshots {
            let fallback_cwd = item.cwd.clone();
            let fallback_cmd_text = item.current_cmd_text.clone();
            let (effective_cwd, fg_cmd, fg_argv) = if let Some(pid) = item.shell_pid {
                let tty_pgrp = item.tty_fg_pgrp;
                tokio::task::spawn_blocking(move || {
                    let snap = inspect_shell_process(pid, tty_pgrp);
                    let eff_cwd = snap
                        .cwd
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or(fallback_cwd);
                    if let Some(cmd) = snap.fg_cmd {
                        let enriched = enrich_resume_argv_for_cwd(&cmd, &snap.fg_argv, &eff_cwd);
                        let argv = if !enriched.is_empty() {
                            Some(enriched)
                        } else if !snap.fg_argv.is_empty() {
                            Some(snap.fg_argv)
                        } else {
                            None
                        };
                        (eff_cwd, Some(cmd), argv)
                    } else if let Some((cmd, raw_argv)) = fallback_cmd_text
                        .as_deref()
                        .and_then(extract_fg_cmd_argv_from_shell_line)
                    {
                        let enriched = enrich_resume_argv_for_cwd(&cmd, &raw_argv, &eff_cwd);
                        let argv = if !enriched.is_empty() {
                            Some(enriched)
                        } else {
                            Some(raw_argv)
                        };
                        (eff_cwd, Some(cmd), argv)
                    } else {
                        (eff_cwd, None, None)
                    }
                })
                .await
                .unwrap_or_else(|_| (item.cwd.clone(), None, None))
            } else {
                (item.cwd.clone(), None, None)
            };

            self.db
                .send_fire_and_forget(DbOp::UpdatePaneCwd {
                    pane_id: item.pane_id.clone(),
                    cwd: effective_cwd,
                    accessed_at: now,
                })
                .await;
            self.db
                .send_fire_and_forget(DbOp::UpdatePaneFgCmd {
                    pane_id: item.pane_id.clone(),
                    last_fg_cmd: fg_cmd,
                    last_fg_argv: fg_argv,
                })
                .await;
            if let Ok(ansi_blob) = compress_bytes(item.raw_text.as_bytes()) {
                self.db
                    .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                        pane_id: item.pane_id,
                        captured_at: now,
                        line_count: item.line_count,
                        ansi_blob,
                    })
                    .await;
            }
        }
    }

    fn spawn_pty_reader_task(
        self: &Arc<Self>,
        session_id: String,
        pane_id: String,
        mut rx: mpsc::Receiver<PtyReadEvent>,
    ) -> JoinHandle<()> {
        let weak_mgr = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let Some(mgr) = weak_mgr.upgrade() else {
                    break;
                };
                match ev {
                    PtyReadEvent::Data(bytes) => {
                        // Stream raw PTY bytes to connected clients immediately without waiting on DB.
                        let _ = mgr.pty_tx.send(PtyBroadcast {
                            pane_id: pane_id.clone(),
                            data: bytes.clone(),
                        });

                        let (semantic_events, incognito) = {
                            let mut st = mgr.state.lock().await;
                            let Some(pane) = st.panes.get_mut(&pane_id) else {
                                break;
                            };
                            (pane.tracker.feed_output(&bytes), pane.incognito)
                        };

                        for sev in semantic_events {
                            mgr.handle_semantic_event(&session_id, &pane_id, incognito, sev)
                                .await;
                        }
                    }
                    PtyReadEvent::Eof(exit_code) => {
                        mgr.handle_pane_eof(&session_id, &pane_id, exit_code).await;
                        break;
                    }
                }
            }
        })
    }

    async fn handle_semantic_event(
        &self,
        session_id: &str,
        pane_id: &str,
        incognito: bool,
        ev: PaneSemanticEvent,
    ) {
        let now = now_unix_millis();
        match ev {
            PaneSemanticEvent::CwdChanged(cwd) => {
                if incognito {
                    let needs_baseline = {
                        let st = self.state.lock().await;
                        st.panes
                            .get(pane_id)
                            .is_some_and(|p| !p.incognito_ai_baselines.contains_key(&cwd))
                    };
                    if needs_baseline {
                        let baseline = snapshot_incognito_baseline_async(cwd.clone()).await;
                        let mut st = self.state.lock().await;
                        if let Some(pane) = st.panes.get_mut(pane_id) {
                            pane.incognito_ai_baselines
                                .entry(cwd.clone())
                                .or_insert(baseline);
                        }
                    }
                } else {
                    self.db
                        .send_fire_and_forget(DbOp::UpdatePaneCwd {
                            pane_id: pane_id.to_string(),
                            cwd: cwd.clone(),
                            accessed_at: now,
                        })
                        .await;
                    self.db
                        .send_fire_and_forget(DbOp::RecordFolderVisit {
                            pane_id: pane_id.to_string(),
                            session_id: session_id.to_string(),
                            path: cwd.clone(),
                            entered_at: now,
                        })
                        .await;
                    self.db
                        .send_fire_and_forget(DbOp::TouchSessionAccess {
                            session_id: session_id.to_string(),
                            accessed_at: now,
                        })
                        .await;
                }
                self.emit_event(DaemonEvent::PaneCwdChanged {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    cwd,
                    accessed_at: now,
                });
            }
            PaneSemanticEvent::TitleChanged(title) => {
                let update_session = {
                    let mut st = self.state.lock().await;
                    if let Some(sess) = st.sessions.get_mut(session_id) {
                        if sess.record.focused_pane_id.as_deref() == Some(pane_id) {
                            sess.record.title = title.clone();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if !incognito && update_session {
                    self.db
                        .send_fire_and_forget(DbOp::UpdateSessionTitle {
                            session_id: session_id.to_string(),
                            title: title.clone(),
                        })
                        .await;
                }
                self.emit_event(DaemonEvent::PaneTitleChanged {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    title,
                });
            }
            PaneSemanticEvent::AltScreenChanged(active) => {
                self.emit_event(DaemonEvent::AltScreenChanged {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    active,
                });
            }
            PaneSemanticEvent::ForegroundActivityChanged(active_fg_cmd) => {
                {
                    let mut st = self.state.lock().await;
                    if let Some(pane) = st.panes.get_mut(pane_id) {
                        pane.active_fg_cmd = active_fg_cmd.clone();
                    }
                }
                self.emit_event(DaemonEvent::PaneForegroundChanged {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    active_fg_cmd,
                });
            }
            PaneSemanticEvent::CommandStarted {
                command_text,
                cwd,
                scrollback_line_anchor,
            } => {
                let command_id = if incognito {
                    self.next_incognito_cmd_id.fetch_sub(1, Ordering::Relaxed)
                } else {
                    match self
                        .db
                        .call(|reply| DbOp::InsertCommandStart {
                            pane_id: pane_id.to_string(),
                            session_id: session_id.to_string(),
                            cwd: cwd.clone(),
                            command_text: command_text.clone(),
                            started_at: now,
                            scrollback_line_anchor: Some(scrollback_line_anchor),
                            reply,
                        })
                        .await
                    {
                        Ok(id) => id,
                        Err(_) => return,
                    }
                };

                if incognito {
                    let ai_cli = detect_ai_cli_from_command(&command_text);
                    if ai_cli.is_some() {
                        let needs_baseline = {
                            let st = self.state.lock().await;
                            st.panes
                                .get(pane_id)
                                .is_some_and(|p| !p.incognito_ai_baselines.contains_key(&cwd))
                        };
                        let maybe_baseline = if needs_baseline {
                            Some(snapshot_incognito_baseline_async(cwd.clone()).await)
                        } else {
                            None
                        };
                        let mut st = self.state.lock().await;
                        if let Some(pane) = st.panes.get_mut(pane_id) {
                            let entry = pane
                                .incognito_ai_baselines
                                .entry(cwd.clone())
                                .or_insert_with(|| maybe_baseline.unwrap_or_default());
                            match ai_cli {
                                Some("agy") => entry.ran_agy = true,
                                Some("claude") => entry.ran_claude = true,
                                _ => {}
                            }
                        }
                    }
                }

                {
                    let mut st = self.state.lock().await;
                    if let Some(pane) = st.panes.get_mut(pane_id) {
                        pane.current_command_id = Some(command_id);
                        pane.current_command_text = Some(command_text.clone());
                        pane.active_fg_cmd = Some(command_text.clone());
                    }
                }

                if !incognito {
                    if let Some((fg_cmd, fg_argv)) =
                        extract_fg_cmd_argv_from_shell_line(&command_text)
                    {
                        self.db
                            .send_fire_and_forget(DbOp::UpdatePaneFgCmd {
                                pane_id: pane_id.to_string(),
                                last_fg_cmd: Some(fg_cmd),
                                last_fg_argv: Some(fg_argv),
                            })
                            .await;
                    }
                }

                self.emit_event(DaemonEvent::CommandStarted {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    command: CommandRecord {
                        id: command_id,
                        pane_id: pane_id.to_string(),
                        session_id: session_id.to_string(),
                        cwd,
                        command_text,
                        started_at: now,
                        ended_at: None,
                        exit_code: None,
                        was_fg_at_close: false,
                        output_blob: None,
                        output_truncated: false,
                        scrollback_line_anchor: Some(scrollback_line_anchor),
                    },
                });
            }
            PaneSemanticEvent::CommandFinished {
                exit_code,
                captured,
            } => {
                let cmd_id = {
                    let mut st = self.state.lock().await;
                    st.panes.get_mut(pane_id).and_then(|pane| {
                        pane.current_command_text = None;
                        pane.active_fg_cmd = None;
                        pane.current_command_id.take()
                    })
                };

                let (output_blob, output_preview, output_truncated) = match captured {
                    Some(cap) => {
                        let preview_len = cap.raw_bytes.len().min(OUTPUT_PREVIEW_MAX_BYTES);
                        let preview =
                            String::from_utf8_lossy(&cap.raw_bytes[..preview_len]).into_owned();
                        let compressed = compress_bytes(&cap.raw_bytes).ok();
                        (compressed, Some(preview), cap.truncated)
                    }
                    None => (None, None, false),
                };

                if !incognito {
                    if let Some(id) = cmd_id.filter(|&id| id > 0) {
                        self.db
                            .send_fire_and_forget(DbOp::FinishCommand {
                                command_id: id,
                                ended_at: now,
                                exit_code,
                                output_blob,
                                output_truncated,
                            })
                            .await;
                    }
                    self.db
                        .send_fire_and_forget(DbOp::UpdatePaneFgCmd {
                            pane_id: pane_id.to_string(),
                            last_fg_cmd: None,
                            last_fg_argv: None,
                        })
                        .await;
                }

                self.emit_event(DaemonEvent::CommandFinished {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    command_id: cmd_id.unwrap_or(0),
                    ended_at: now,
                    exit_code,
                    output_preview,
                    output_truncated,
                });
            }
        }
    }

    async fn handle_pane_eof(&self, session_id: &str, pane_id: &str, exit_code: Option<i32>) {
        let removed = {
            let mut st = self.state.lock().await;
            let Some(pane) = st.panes.remove(pane_id) else {
                // Already torn down explicitly via ClosePane / CloseSession / KillGracePane.
                return;
            };
            let was_in_grace = if let Some(entry) = st.grace_pool.remove(pane_id) {
                entry.timer_task.abort();
                true
            } else {
                false
            };
            if st.grace_pool.is_empty() {
                self.grace_drained.notify_one();
            }

            let has_other_grace = st
                .grace_pool
                .values()
                .any(|entry| entry.session_id == session_id);
            let layout_update = if let Some(sess) = st.sessions.get_mut(session_id) {
                match remove_pane(&sess.record.layout, pane_id) {
                    Ok(Some(new_layout)) => {
                        let new_focus = if sess.record.focused_pane_id.as_deref() == Some(pane_id) {
                            active_pane_ids(&new_layout).into_iter().next()
                        } else {
                            sess.record.focused_pane_id.clone()
                        };
                        sess.record.layout = new_layout.clone();
                        sess.record.focused_pane_id = new_focus.clone();
                        Some(Ok((new_layout, new_focus)))
                    }
                    Ok(None) => {
                        if has_other_grace {
                            sess.record.state = SessionState::UndoGrace;
                            sess.record.closed_at = Some(now_unix_millis());
                            None
                        } else {
                            st.sessions.remove(session_id);
                            Some(Err(()))
                        }
                    }
                    Err(_) => {
                        let has_others = st.panes.values().any(|p| p.session_id == session_id);
                        if !has_others {
                            st.sessions.remove(session_id);
                            Some(Err(()))
                        } else {
                            None
                        }
                    }
                }
            } else {
                None
            };

            (pane, was_in_grace, layout_update)
        };

        let (pane, was_in_grace, layout_update) = removed;
        let now = now_unix_millis();

        if pane.incognito {
            spawn_incognito_ai_cleanup(pane.incognito_ai_baselines);
        } else {
            if let Ok((line_count, ansi_blob)) = pane.tracker.compressed_scrollback() {
                self.db
                    .send_fire_and_forget(DbOp::SaveScrollbackSnapshot {
                        pane_id: pane_id.to_string(),
                        captured_at: now,
                        line_count,
                        ansi_blob,
                    })
                    .await;
            }
            if was_in_grace {
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkPaneState {
                        pane_id: pane_id.to_string(),
                        state: PaneState::Closed,
                        closed_at: Some(now),
                        last_fg_cmd: None,
                        last_fg_argv: None,
                        reply,
                    })
                    .await;
                self.emit_event(DaemonEvent::UndoGraceExpired {
                    session_id: session_id.to_string(),
                    pane_id: pane_id.to_string(),
                    killed: false,
                });
            } else {
                let _ = self
                    .db
                    .call(|reply| DbOp::ClosePane {
                        pane_id: pane_id.to_string(),
                        closed_at: now,
                        push_to_stack: true,
                        reply,
                    })
                    .await;
            }
        }

        match layout_update {
            Some(Ok((new_layout, new_focus))) => {
                if !pane.incognito {
                    let _ = self
                        .db
                        .call(|reply| DbOp::UpdateSessionLayout {
                            session_id: session_id.to_string(),
                            layout: new_layout.clone(),
                            focused_pane_id: new_focus.clone(),
                            reply,
                        })
                        .await;
                }
                self.emit_event(DaemonEvent::SessionLayoutUpdated {
                    session_id: session_id.to_string(),
                    layout: new_layout,
                    focused_pane_id: new_focus,
                });
            }
            Some(Err(())) if !pane.incognito => {
                let _ = self
                    .db
                    .call(|reply| DbOp::MarkSessionState {
                        session_id: session_id.to_string(),
                        state: SessionState::Closed,
                        closed_at: Some(now),
                        reply,
                    })
                    .await;
            }
            Some(Err(())) | None => {}
        }

        self.emit_event(DaemonEvent::PaneExited {
            session_id: session_id.to_string(),
            pane_id: pane_id.to_string(),
            exit_code,
        });
    }

    fn emit_event(&self, event: DaemonEvent) {
        let _ = self.event_tx.send(event);
    }
}

async fn teardown_pty_async(pty: Arc<PtyHandle>) {
    let _ = tokio::task::spawn_blocking(move || pty.teardown()).await;
}

async fn snapshot_incognito_baseline_async(cwd: String) -> IncognitoCwdBaseline {
    tokio::task::spawn_blocking(move || IncognitoCwdBaseline {
        agy_ids: list_agy_conversation_ids_for_cwd(&cwd),
        claude_ids: list_claude_session_ids_for_cwd(&cwd),
        ran_agy: false,
        ran_claude: false,
    })
    .await
    .unwrap_or_default()
}

fn detect_ai_cli_from_command(command_text: &str) -> Option<&'static str> {
    let first = command_text.split_whitespace().next()?;
    let base = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let lower = base.to_ascii_lowercase();
    let trimmed = lower.strip_suffix(".exe").unwrap_or(&lower);
    match trimmed {
        "agy" => Some("agy"),
        "claude" => Some("claude"),
        _ => None,
    }
}

fn mark_fg_cmd_in_incognito_baselines(
    baselines: &mut HashMap<String, IncognitoCwdBaseline>,
    cwd: &str,
    fg_cmd: Option<&str>,
) {
    let Some(cmd) = fg_cmd.and_then(detect_ai_cli_from_command) else {
        return;
    };
    if let Some(entry) = baselines.get_mut(cwd) {
        match cmd {
            "agy" => entry.ran_agy = true,
            "claude" => entry.ran_claude = true,
            _ => {}
        }
    }
}

fn spawn_linked_ai_cleanup(links: Vec<LinkedAiConversation>) {
    if links.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            for link in links {
                if let Err(err) = delete_linked_ai_conversation(&link) {
                    tracing::warn!(?link, error = %err, "failed to clean up linked AI conversation");
                }
            }
        })
        .await;
    });
}

fn spawn_incognito_ai_cleanup(baselines: HashMap<String, IncognitoCwdBaseline>) {
    let active_entries: Vec<(String, IncognitoCwdBaseline)> = baselines
        .into_iter()
        .filter(|(_, b)| b.ran_agy || b.ran_claude)
        .collect();
    if active_entries.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            for (cwd, baseline) in active_entries {
                if baseline.ran_agy {
                    let current = list_agy_conversation_ids_for_cwd(&cwd);
                    for new_id in current.difference(&baseline.agy_ids) {
                        let link = LinkedAiConversation::Agy {
                            conversation_id: new_id.clone(),
                        };
                        if let Err(err) = delete_linked_ai_conversation(&link) {
                            tracing::warn!(
                                conversation_id = %new_id,
                                error = %err,
                                "failed to clean up incognito agy conversation"
                            );
                        }
                    }
                }
                if baseline.ran_claude {
                    let current = list_claude_session_ids_for_cwd(&cwd);
                    for new_id in current.difference(&baseline.claude_ids) {
                        let link = LinkedAiConversation::Claude {
                            cwd: cwd.clone(),
                            session_id: new_id.clone(),
                        };
                        if let Err(err) = delete_linked_ai_conversation(&link) {
                            tracing::warn!(
                                session_id = %new_id,
                                error = %err,
                                "failed to clean up incognito claude session"
                            );
                        }
                    }
                }
            }
        })
        .await;
    });
}

fn err_resp(code: &str, message: String) -> DaemonResponse {
    DaemonResponse::Error {
        code: code.to_string(),
        message,
    }
}

fn filter_smart_resume_rules(rules: &[SmartResumeRule]) -> Vec<SmartResumeRule> {
    rules
        .iter()
        .filter(|rule| {
            let cmd = rule.command.trim();
            let resume = rule.resume_command.trim();
            !cmd.is_empty() && !resume.is_empty() && cmd != resume
        })
        .cloned()
        .collect()
}

fn canonicalize_existing_dir(raw: &str) -> String {
    #[cfg(windows)]
    {
        // Resolve Windows 8.3 short paths (e.g. `RUNNER~1` -> `runneradmin`) to match
        // PowerShell's `CurrentFileSystemLocation.ProviderPath` and avoid duplicate folder visits.
        if let Ok(canon) = std::fs::canonicalize(raw) {
            return normalize_stored_path(&canon.to_string_lossy());
        }
    }
    normalize_stored_path(raw)
}

fn resolve_cwd_with_fallback(requested: Option<&str>) -> (String, Option<String>) {
    let fallback_home = dirs::home_dir()
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
        .to_string_lossy()
        .into_owned();
    let fallback_home = canonicalize_existing_dir(&fallback_home);

    let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return (fallback_home, None);
    };

    if Path::new(raw).is_dir() {
        (canonicalize_existing_dir(raw), None)
    } else {
        let notice =
            format!("Previous directory `{raw}` no longer exists; opened in `{fallback_home}`.");
        (fallback_home, Some(notice))
    }
}

fn session_title_from_cwd(cwd: &str) -> String {
    Path::new(cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_string()
}

fn now_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::filter_smart_resume_rules;
    use termon_core::config::Config;
    use termon_core::resume::suggest_resume;

    #[test]
    fn filtered_default_smart_resume_rules_preserve_agy_argv_and_claude_continue() {
        let cfg = Config::default();
        let filtered = filter_smart_resume_rules(&cfg.smart_resume_rules);

        let agy = suggest_resume(
            "agy",
            &["agy".to_string(), "--chat".to_string(), "abc".to_string()],
            false,
            &filtered,
        )
        .expect("agy suggestion");
        assert_eq!(agy.suggested_command, "agy --chat abc");

        let claude = suggest_resume("claude", &["claude".to_string()], false, &filtered)
            .expect("claude suggestion");
        assert_eq!(claude.suggested_command, "claude --continue");
    }

    #[tokio::test]
    async fn session_create_and_close_broadcast_history_changed_and_session_closed() {
        use super::SessionManager;
        use termon_core::protocol::{ClientRequest, DaemonEvent, DaemonResponse};

        let tmp =
            std::env::temp_dir().join(format!("termond-history-bcast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mgr = SessionManager::new(tmp.join("termon.db"), tmp.join("config.toml"))
            .await
            .expect("create manager");
        let mut rx = mgr.subscribe_events();

        #[cfg(windows)]
        let test_shell = "cmd.exe".to_string();
        #[cfg(not(windows))]
        let test_shell = "/bin/sh".to_string();

        let created = mgr
            .handle_request(ClientRequest::CreateSession {
                cwd: Some(tmp.to_string_lossy().into_owned()),
                shell: Some(test_shell),
                incognito: false,
                cols: 80,
                rows: 24,
            })
            .await;
        let session_id = match created {
            DaemonResponse::SessionCreated { session } => session.session.id,
            other => panic!("expected SessionCreated, got {other:?}"),
        };

        let mut saw_history_changed_on_create = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, DaemonEvent::HistoryChanged) {
                saw_history_changed_on_create = true;
            }
        }
        assert!(
            saw_history_changed_on_create,
            "CreateSession must broadcast DaemonEvent::HistoryChanged for other windows"
        );

        let closed = mgr
            .handle_request(ClientRequest::CloseSession {
                session_id: session_id.clone(),
                force: true,
            })
            .await;
        assert!(matches!(
            closed,
            DaemonResponse::CloseInitiated {
                session_closed: true,
                ..
            }
        ));

        let mut saw_session_closed = false;
        let mut saw_history_changed_on_close = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                DaemonEvent::SessionClosed { session_id: sid } if sid == session_id => {
                    saw_session_closed = true;
                }
                DaemonEvent::HistoryChanged => {
                    saw_history_changed_on_close = true;
                }
                _ => {}
            }
        }
        assert!(
            saw_session_closed,
            "CloseSession must broadcast DaemonEvent::SessionClosed"
        );
        assert!(
            saw_history_changed_on_close,
            "CloseSession must broadcast DaemonEvent::HistoryChanged"
        );

        mgr.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn restore_pane_reopens_exact_closed_split_without_creating_duplicate_pane() {
        use super::SessionManager;
        use termon_core::db::PaneState;
        use termon_core::layout::{active_pane_ids, SplitDirection};
        use termon_core::protocol::{ClientRequest, DaemonResponse};

        let tmp = std::env::temp_dir().join(format!("termond-restore-pane-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mgr = SessionManager::new(tmp.join("termon.db"), tmp.join("config.toml"))
            .await
            .expect("create manager");

        #[cfg(windows)]
        let test_shell = "cmd.exe".to_string();
        #[cfg(not(windows))]
        let test_shell = "/bin/sh".to_string();

        let created = mgr
            .handle_request(ClientRequest::CreateSession {
                cwd: Some(tmp.to_string_lossy().into_owned()),
                shell: Some(test_shell),
                incognito: false,
                cols: 80,
                rows: 24,
            })
            .await;
        let (session_id, main_pane_id) = match created {
            DaemonResponse::SessionCreated { session } => {
                (session.session.id, session.panes[0].pane_id.clone())
            }
            other => panic!("expected SessionCreated, got {other:?}"),
        };

        let split = mgr
            .handle_request(ClientRequest::SplitPane {
                session_id: session_id.clone(),
                target_pane_id: main_pane_id.clone(),
                direction: SplitDirection::Vertical,
                ratio: Some(0.5),
                cwd: Some(tmp.to_string_lossy().into_owned()),
                cols: 80,
                rows: 24,
            })
            .await;
        let split_pane_id = match split {
            DaemonResponse::PaneSplit { pane, .. } => pane.pane_id,
            other => panic!("expected PaneSplit, got {other:?}"),
        };

        // Close the split pane
        let closed = mgr
            .handle_request(ClientRequest::ClosePane {
                session_id: session_id.clone(),
                pane_id: split_pane_id.clone(),
                force: true,
            })
            .await;
        assert!(matches!(
            closed,
            DaemonResponse::CloseInitiated {
                session_closed: false,
                ..
            }
        ));

        // Restore that exact closed split pane via RestorePane
        let restored = mgr
            .handle_request(ClientRequest::RestorePane {
                pane_id: split_pane_id.clone(),
                cols: 80,
                rows: 24,
            })
            .await;
        let restored_sessions = match restored {
            DaemonResponse::SessionsRestored { sessions } => sessions,
            other => panic!("expected SessionsRestored, got {other:?}"),
        };
        assert_eq!(restored_sessions.len(), 1);
        assert_eq!(restored_sessions[0].session.id, session_id);
        assert_eq!(restored_sessions[0].panes.len(), 1);
        assert_eq!(restored_sessions[0].panes[0].pane.pane_id, split_pane_id);

        let leaves = active_pane_ids(&restored_sessions[0].session.layout);
        assert_eq!(leaves.len(), 2);
        assert!(leaves.contains(&main_pane_id));
        assert!(leaves.contains(&split_pane_id));

        // Inspect session: MUST still have ONLY 2 panes total (NO 3rd duplicate pane created!), both Active
        let insp = match mgr
            .handle_request(ClientRequest::InspectSession {
                session_id: session_id.clone(),
            })
            .await
        {
            DaemonResponse::SessionInspection {
                inspection: Some(i),
            } => i,
            other => panic!("expected SessionInspection, got {other:?}"),
        };
        assert_eq!(
            insp.panes.len(),
            2,
            "Reopen Split must restore the existing pane instead of creating a new 3rd pane"
        );
        assert!(insp.panes.iter().all(|p| p.state == PaneState::Active));

        mgr.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
