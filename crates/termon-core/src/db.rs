use crate::layout::{active_pane_ids, remove_pane, LayoutNode, SplitDirection};
use crate::resume::{
    enrich_resume_argv_for_cwd, extract_fg_cmd_argv_from_shell_line,
    extract_linked_ai_conversation, LinkedAiConversation,
};
use rusqlite::{
    params, params_from_iter, types::Value, Connection, OptionalExtension, Row, Transaction,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Errors returned by SQLite store operations.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("record not found: {0}")]
    NotFound(String),
    #[error("invalid stored value: {0}")]
    InvalidValue(String),
}

pub type Result<T> = std::result::Result<T, DbError>;

/// Lifecycle state of a tracked terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Active,
    UndoGrace,
    Closed,
}

impl SessionState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::UndoGrace => "undo_grace",
            Self::Closed => "closed",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "undo_grace" => Ok(Self::UndoGrace),
            "closed" => Ok(Self::Closed),
            other => Err(DbError::InvalidValue(format!("session state `{other}`"))),
        }
    }
}

/// Lifecycle state of an individual pane inside a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneState {
    Active,
    UndoGrace,
    Closed,
}

impl PaneState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::UndoGrace => "undo_grace",
            Self::Closed => "closed",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "undo_grace" => Ok(Self::UndoGrace),
            "closed" => Ok(Self::Closed),
            other => Err(DbError::InvalidValue(format!("pane state `{other}`"))),
        }
    }
}

/// Append-only session and pane lifecycle event classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEventType {
    PaneCreated,
    PaneSplit,
    PaneClosed,
    PaneRestored,
    SessionClosed,
    SessionRestored,
}

impl SessionEventType {
    fn as_str(self) -> &'static str {
        match self {
            Self::PaneCreated => "pane_created",
            Self::PaneSplit => "pane_split",
            Self::PaneClosed => "pane_closed",
            Self::PaneRestored => "pane_restored",
            Self::SessionClosed => "session_closed",
            Self::SessionRestored => "session_restored",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pane_created" => Ok(Self::PaneCreated),
            "pane_split" => Ok(Self::PaneSplit),
            "pane_closed" => Ok(Self::PaneClosed),
            "pane_restored" => Ok(Self::PaneRestored),
            "session_closed" => Ok(Self::SessionClosed),
            "session_restored" => Ok(Self::SessionRestored),
            other => Err(DbError::InvalidValue(format!(
                "session event type `{other}`"
            ))),
        }
    }
}

/// Kind of entry stored on the unified `Ctrl+Shift+T` closed stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosedKind {
    Pane,
    SessionBatch,
}

impl ClosedKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::SessionBatch => "session_batch",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pane" => Ok(Self::Pane),
            "session_batch" => Ok(Self::SessionBatch),
            other => Err(DbError::InvalidValue(format!("closed kind `{other}`"))),
        }
    }
}

/// Persisted session row (`sessions` table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    pub layout: LayoutNode,
    pub focused_pane_id: Option<String>,
    pub opened_at: i64,
    pub last_accessed_at: i64,
    pub closed_at: Option<i64>,
    pub state: SessionState,
}

/// Persisted pane row (`panes` table). All panes ever created in a session remain here for lineage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneRecord {
    pub id: String,
    pub session_id: String,
    pub parent_pane_id: Option<String>,
    /// `None` represents a root pane (`"root"` in SQLite).
    pub split_direction: Option<SplitDirection>,
    pub split_ratio: Option<f32>,
    pub shell: String,
    pub initial_cwd: String,
    pub last_cwd: String,
    pub opened_at: i64,
    pub last_accessed_at: i64,
    pub closed_at: Option<i64>,
    pub state: PaneState,
    pub last_fg_cmd: Option<String>,
    pub last_fg_argv: Option<Vec<String>>,
}

/// Persisted session lifecycle audit event (`session_events` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEventRecord {
    pub id: i64,
    pub session_id: String,
    pub pane_id: Option<String>,
    pub event_type: SessionEventType,
    pub occurred_at: i64,
    pub meta_json: Option<String>,
}

/// Entry in the unified `closed_stack` table used by `Ctrl+Shift+T`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedStackEntry {
    pub id: i64,
    pub kind: ClosedKind,
    pub target_ids: Vec<String>,
    pub closed_at: i64,
    pub restored_at: Option<i64>,
}

/// Directory visit recorded for a pane (`folder_visits` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderVisitRecord {
    pub id: i64,
    pub pane_id: String,
    pub session_id: String,
    pub path: String,
    pub entered_at: i64,
    pub left_at: Option<i64>,
}

/// Executed command metadata and optional compressed output (`commands` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    pub id: i64,
    pub pane_id: String,
    pub session_id: String,
    pub cwd: String,
    pub command_text: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub was_fg_at_close: bool,
    pub output_blob: Option<Vec<u8>>,
    pub output_truncated: bool,
    pub scrollback_line_anchor: Option<i64>,
}

/// Compressed ANSI scrollback tail snapshot for a pane (`scrollback_snapshots` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackSnapshot {
    pub pane_id: String,
    pub captured_at: i64,
    pub line_count: i64,
    pub ansi_blob: Vec<u8>,
}

/// Status filter pill for `Ctrl+H` History queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryStatusFilter {
    #[default]
    All,
    Open,
    Closed,
    Failed,
}

/// Filter parameters for [`Store::list_history_sessions`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryFilter {
    pub query: Option<String>,
    pub status: HistoryStatusFilter,
    pub since_ts: Option<i64>,
    pub until_ts: Option<i64>,
    pub limit: Option<usize>,
}

/// Aggregated session summary rendered in the `Ctrl+H` History list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistorySessionSummary {
    pub session: SessionRecord,
    pub total_pane_count: usize,
    pub active_pane_count: usize,
    pub closed_pane_count: usize,
    pub command_count: usize,
    pub failed_command_count: usize,
    pub folder_trail: Vec<String>,
}

/// Full inspection payload for a single session, including all panes ever created and lineage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInspection {
    pub session: SessionRecord,
    pub panes: Vec<PaneRecord>,
    pub events: Vec<SessionEventRecord>,
    pub folder_visits: Vec<FolderVisitRecord>,
    pub commands: Vec<CommandRecord>,
}

/// Session-first SQLite WAL persistence store for Termon (`termon.db`).
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open or create the SQLite database at `path`, configure WAL + foreign keys, enforce `0600`
    /// permissions on Unix, and initialize the schema.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
                #[cfg(unix)]
                if parent != std::env::temp_dir() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
                }
            }
        }

        ensure_private_file_before_open(path)?;
        let conn = Connection::open(path)?;
        enforce_private_permissions(path)?;

        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            ",
        )?;

        #[cfg(unix)]
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar_path = std::path::PathBuf::from(sidecar);
            if sidecar_path.exists() {
                let _ = enforce_private_permissions(&sidecar_path);
            }
        }

        init_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Create and persist a new active session.
    pub fn create_session(
        &self,
        id: &str,
        title: &str,
        layout: &LayoutNode,
        focused_pane_id: Option<&str>,
        opened_at: i64,
    ) -> Result<SessionRecord> {
        let layout_json = serde_json::to_string(layout)?;
        self.conn.execute(
            "INSERT INTO sessions (
                id, title, layout_json, focused_pane_id, opened_at, last_accessed_at, closed_at, state
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, 'active')",
            params![id, title, layout_json, focused_pane_id, opened_at],
        )?;

        Ok(SessionRecord {
            id: id.to_string(),
            title: title.to_string(),
            layout: layout.clone(),
            focused_pane_id: focused_pane_id.map(str::to_string),
            opened_at,
            last_accessed_at: opened_at,
            closed_at: None,
            state: SessionState::Active,
        })
    }

    /// Update a session's `last_accessed_at` timestamp (used for `Ctrl+H` sorting).
    pub fn touch_session_access(&self, session_id: &str, accessed_at: i64) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions SET last_accessed_at = ?2 WHERE id = ?1",
            params![session_id, accessed_at],
        )?;
        ensure_row_found(changed, || format!("session `{session_id}`"))
    }

    /// Update a session's title.
    pub fn update_session_title(&self, session_id: &str, title: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![session_id, title],
        )?;
        ensure_row_found(changed, || format!("session `{session_id}`"))
    }

    /// Update a session's active binary split tree and focused pane.
    pub fn update_session_layout(
        &self,
        session_id: &str,
        layout: &LayoutNode,
        focused_pane_id: Option<&str>,
    ) -> Result<()> {
        let layout_json = serde_json::to_string(layout)?;
        let changed = self.conn.execute(
            "UPDATE sessions SET layout_json = ?2, focused_pane_id = ?3 WHERE id = ?1",
            params![session_id, layout_json, focused_pane_id],
        )?;
        ensure_row_found(changed, || format!("session `{session_id}`"))
    }

    /// Update a session's lifecycle state and optional `closed_at` timestamp.
    pub fn mark_session_state(
        &self,
        session_id: &str,
        state: SessionState,
        closed_at: Option<i64>,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions SET state = ?2, closed_at = ?3 WHERE id = ?1",
            params![session_id, state.as_str(), closed_at],
        )?;
        ensure_row_found(changed, || format!("session `{session_id}`"))
    }

    /// Close one or more sessions together as a single unified `ClosedKind::SessionBatch` entry on
    /// `closed_stack`, closing any remaining active panes and open folder visits.
    pub fn close_sessions_batch(
        &self,
        session_ids: &[String],
        closed_at: i64,
    ) -> Result<Option<ClosedStackEntry>> {
        if session_ids.is_empty() {
            return Ok(None);
        }

        let tx = self.conn.unchecked_transaction()?;
        for session_id in session_ids {
            let changed = tx.execute(
                "UPDATE sessions SET state = 'closed', closed_at = ?2 WHERE id = ?1",
                params![session_id, closed_at],
            )?;
            ensure_row_found(changed, || format!("session `{session_id}`"))?;

            tx.execute(
                "UPDATE panes SET state = 'closed', closed_at = COALESCE(closed_at, ?2)
                 WHERE session_id = ?1 AND state != 'closed'",
                params![session_id, closed_at],
            )?;
            tx.execute(
                "UPDATE folder_visits SET left_at = ?2
                 WHERE session_id = ?1 AND left_at IS NULL",
                params![session_id, closed_at],
            )?;
            tx.execute(
                "UPDATE commands SET ended_at = MAX(started_at, ?2)
                 WHERE session_id = ?1 AND ended_at IS NULL",
                params![session_id, closed_at],
            )?;
            insert_session_event_tx(
                &tx,
                session_id,
                None,
                SessionEventType::SessionClosed,
                closed_at,
                None,
            )?;
        }

        let entry = push_closed_stack_tx(&tx, ClosedKind::SessionBatch, session_ids, closed_at)?;
        tx.commit()?;
        Ok(Some(entry))
    }

    /// Fetch a session record by ID.
    pub fn get_session(&self, session_id: &str) -> Result<Option<SessionRecord>> {
        self.conn
            .query_row(
                "SELECT id, title, layout_json, focused_pane_id, opened_at, last_accessed_at, closed_at, state
                 FROM sessions WHERE id = ?1",
                params![session_id],
                row_to_session,
            )
            .optional()
            .map_err(DbError::from)
            .and_then(|opt| opt.transpose())
    }

    /// Create and persist a pane inside an existing session, recording its creation or split event.
    #[allow(clippy::too_many_arguments)]
    pub fn create_pane(
        &self,
        id: &str,
        session_id: &str,
        parent_pane_id: Option<&str>,
        split_direction: Option<SplitDirection>,
        split_ratio: Option<f32>,
        shell: &str,
        initial_cwd: &str,
        opened_at: i64,
    ) -> Result<PaneRecord> {
        let dir_str = split_direction_to_str(split_direction);
        let ratio_f64 = split_ratio.map(f64::from);
        let tx = self.conn.unchecked_transaction()?;

        tx.execute(
            "INSERT INTO panes (
                id, session_id, parent_pane_id, split_direction, split_ratio,
                shell, initial_cwd, last_cwd, opened_at, last_accessed_at,
                closed_at, state, last_fg_cmd, last_fg_argv
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?8, NULL, 'active', NULL, NULL)",
            params![
                id,
                session_id,
                parent_pane_id,
                dir_str,
                ratio_f64,
                shell,
                initial_cwd,
                opened_at
            ],
        )?;

        let event_type = if parent_pane_id.is_some() {
            SessionEventType::PaneSplit
        } else {
            SessionEventType::PaneCreated
        };
        insert_session_event_tx(&tx, session_id, Some(id), event_type, opened_at, None)?;
        tx.commit()?;

        Ok(PaneRecord {
            id: id.to_string(),
            session_id: session_id.to_string(),
            parent_pane_id: parent_pane_id.map(str::to_string),
            split_direction,
            split_ratio,
            shell: shell.to_string(),
            initial_cwd: initial_cwd.to_string(),
            last_cwd: initial_cwd.to_string(),
            opened_at,
            last_accessed_at: opened_at,
            closed_at: None,
            state: PaneState::Active,
            last_fg_cmd: None,
            last_fg_argv: None,
        })
    }

    /// Fetch a pane record by ID.
    pub fn get_pane(&self, pane_id: &str) -> Result<Option<PaneRecord>> {
        self.conn
            .query_row(
                "SELECT id, session_id, parent_pane_id, split_direction, split_ratio,
                        shell, initial_cwd, last_cwd, opened_at, last_accessed_at,
                        closed_at, state, last_fg_cmd, last_fg_argv
                 FROM panes WHERE id = ?1",
                params![pane_id],
                row_to_pane,
            )
            .optional()
            .map_err(DbError::from)
            .and_then(|opt| opt.transpose())
    }

    /// Close a pane while preserving its row for session lineage, closing open folder visits,
    /// recording a `pane_closed` event, and optionally pushing `[pane_id]` onto `closed_stack`.
    pub fn close_pane(
        &self,
        pane_id: &str,
        closed_at: i64,
        push_to_stack: bool,
    ) -> Result<Option<ClosedStackEntry>> {
        let tx = self.conn.unchecked_transaction()?;
        let session_id: Option<String> = tx
            .query_row(
                "SELECT session_id FROM panes WHERE id = ?1",
                params![pane_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session_id) = session_id else {
            return Err(DbError::NotFound(format!("pane `{pane_id}`")));
        };

        tx.execute(
            "UPDATE panes SET state = 'closed', closed_at = ?2 WHERE id = ?1",
            params![pane_id, closed_at],
        )?;
        tx.execute(
            "UPDATE folder_visits SET left_at = ?2 WHERE pane_id = ?1 AND left_at IS NULL",
            params![pane_id, closed_at],
        )?;
        tx.execute(
            "UPDATE commands SET ended_at = MAX(started_at, ?2)
             WHERE pane_id = ?1 AND ended_at IS NULL",
            params![pane_id, closed_at],
        )?;
        insert_session_event_tx(
            &tx,
            &session_id,
            Some(pane_id),
            SessionEventType::PaneClosed,
            closed_at,
            None,
        )?;

        let entry = if push_to_stack {
            let ids = vec![pane_id.to_string()];
            Some(push_closed_stack_tx(
                &tx,
                ClosedKind::Pane,
                &ids,
                closed_at,
            )?)
        } else {
            None
        };

        tx.commit()?;
        Ok(entry)
    }

    /// Transition a pane's lifecycle state (e.g., to `UndoGrace` or back to `Active`) and update
    /// its recorded foreground process metadata at close time.
    pub fn mark_pane_state(
        &self,
        pane_id: &str,
        state: PaneState,
        closed_at: Option<i64>,
        last_fg_cmd: Option<&str>,
        last_fg_argv: Option<&[String]>,
    ) -> Result<()> {
        let argv_json = last_fg_argv.map(serde_json::to_string).transpose()?;
        let changed = self.conn.execute(
            "UPDATE panes
             SET state = ?2, closed_at = ?3, last_fg_cmd = ?4, last_fg_argv = ?5
             WHERE id = ?1",
            params![pane_id, state.as_str(), closed_at, last_fg_cmd, argv_json],
        )?;
        ensure_row_found(changed, || format!("pane `{pane_id}`"))
    }

    /// Update a pane's `last_fg_cmd` and `last_fg_argv` in place while it is running so crash
    /// recovery (after OOM/SIGKILL/reboot) knows which foreground command (e.g. `agy`, `claude`)
    /// was active without altering pane lifecycle `state`.
    pub fn update_pane_fg_cmd(
        &self,
        pane_id: &str,
        last_fg_cmd: Option<&str>,
        last_fg_argv: Option<&[String]>,
    ) -> Result<()> {
        let argv_json = last_fg_argv.map(serde_json::to_string).transpose()?;
        let changed = self.conn.execute(
            "UPDATE panes
             SET last_fg_cmd = ?2, last_fg_argv = ?3
             WHERE id = ?1",
            params![pane_id, last_fg_cmd, argv_json],
        )?;
        ensure_row_found(changed, || format!("pane `{pane_id}`"))
    }

    /// Update a pane's `last_cwd` and `last_accessed_at` timestamp.
    pub fn update_pane_cwd(&self, pane_id: &str, cwd: &str, accessed_at: i64) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE panes SET last_cwd = ?2, last_accessed_at = ?3 WHERE id = ?1",
            params![pane_id, cwd, accessed_at],
        )?;
        ensure_row_found(changed, || format!("pane `{pane_id}`"))
    }

    /// Append an explicit event to the `session_events` lineage log.
    pub fn record_session_event(
        &self,
        session_id: &str,
        pane_id: Option<&str>,
        event_type: SessionEventType,
        occurred_at: i64,
        meta_json: Option<&str>,
    ) -> Result<SessionEventRecord> {
        let tx = self.conn.unchecked_transaction()?;
        let record =
            insert_session_event_tx(&tx, session_id, pane_id, event_type, occurred_at, meta_json)?;
        tx.commit()?;
        Ok(record)
    }

    /// Record a folder visit for `pane_id`. Closes the prior open visit (`left_at IS NULL`) and
    /// skips inserting a duplicate if the currently open visit already has the exact same `path`.
    pub fn record_folder_visit(
        &self,
        pane_id: &str,
        session_id: &str,
        path: &str,
        entered_at: i64,
    ) -> Result<FolderVisitRecord> {
        let normalized = normalize_stored_path(path);
        let tx = self.conn.unchecked_transaction()?;
        let current_open: Option<FolderVisitRecord> = tx
            .query_row(
                "SELECT id, pane_id, session_id, path, entered_at, left_at
                 FROM folder_visits
                 WHERE pane_id = ?1 AND left_at IS NULL
                 ORDER BY id DESC LIMIT 1",
                params![pane_id],
                row_to_folder_visit,
            )
            .optional()?;

        if let Some(existing) = current_open {
            if paths_equivalent(&existing.path, &normalized) {
                tx.commit()?;
                return Ok(existing);
            }
            tx.execute(
                "UPDATE folder_visits SET left_at = ?2 WHERE pane_id = ?1 AND left_at IS NULL",
                params![pane_id, entered_at],
            )?;
        }

        tx.execute(
            "INSERT INTO folder_visits (pane_id, session_id, path, entered_at, left_at)
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![pane_id, session_id, &normalized, entered_at],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;

        Ok(FolderVisitRecord {
            id,
            pane_id: pane_id.to_string(),
            session_id: session_id.to_string(),
            path: normalized,
            entered_at,
            left_at: None,
        })
    }

    /// Insert a newly started command (automatically indexed into `commands_fts` via trigger).
    /// Also finalizes any prior unfinished command on the same pane so at most one command per
    /// pane can ever remain open (`ended_at IS NULL`).
    pub fn insert_command_start(
        &self,
        pane_id: &str,
        session_id: &str,
        cwd: &str,
        command_text: &str,
        started_at: i64,
        scrollback_line_anchor: Option<i64>,
    ) -> Result<i64> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE commands
             SET ended_at = MAX(started_at, ?2)
             WHERE pane_id = ?1 AND ended_at IS NULL",
            params![pane_id, started_at],
        )?;
        tx.execute(
            "INSERT INTO commands (
                pane_id, session_id, cwd, command_text, started_at,
                ended_at, exit_code, was_fg_at_close, output_blob,
                output_truncated, scrollback_line_anchor
            ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, 0, NULL, 0, ?6)",
            params![
                pane_id,
                session_id,
                cwd,
                command_text,
                started_at,
                scrollback_line_anchor
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    /// Finalize a command with its completion timestamp, exit code, and optional compressed output.
    pub fn finish_command(
        &self,
        command_id: i64,
        ended_at: i64,
        exit_code: Option<i32>,
        output_blob: Option<&[u8]>,
        output_truncated: bool,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE commands
             SET ended_at = ?2, exit_code = ?3, output_blob = ?4, output_truncated = ?5
             WHERE id = ?1",
            params![
                command_id,
                ended_at,
                exit_code,
                output_blob,
                i32::from(output_truncated)
            ],
        )?;
        ensure_row_found(changed, || format!("command `{command_id}`"))
    }

    /// Mark whether a command was the live foreground process when its pane/session closed.
    pub fn mark_fg_at_close(&self, command_id: i64, was_fg_at_close: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE commands SET was_fg_at_close = ?2 WHERE id = ?1",
            params![command_id, i32::from(was_fg_at_close)],
        )?;
        ensure_row_found(changed, || format!("command `{command_id}`"))
    }

    /// Save or replace the compressed scrollback snapshot for a pane.
    pub fn save_scrollback_snapshot(
        &self,
        pane_id: &str,
        captured_at: i64,
        line_count: i64,
        ansi_blob: &[u8],
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO scrollback_snapshots (pane_id, captured_at, line_count, ansi_blob)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(pane_id) DO UPDATE SET
                 captured_at = excluded.captured_at,
                 line_count = excluded.line_count,
                 ansi_blob = excluded.ansi_blob",
            params![pane_id, captured_at, line_count, ansi_blob],
        )?;
        Ok(())
    }

    /// Load the saved scrollback snapshot for `pane_id`, if present.
    pub fn load_scrollback_snapshot(&self, pane_id: &str) -> Result<Option<ScrollbackSnapshot>> {
        self.conn
            .query_row(
                "SELECT pane_id, captured_at, line_count, ansi_blob
                 FROM scrollback_snapshots WHERE pane_id = ?1",
                params![pane_id],
                |row| {
                    Ok(ScrollbackSnapshot {
                        pane_id: row.get(0)?,
                        captured_at: row.get(1)?,
                        line_count: row.get(2)?,
                        ansi_blob: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(DbError::from)
    }

    /// Pop the most recent un-restored entry from `closed_stack`, marking it restored.
    pub fn pop_closed_stack(&self) -> Result<Option<ClosedStackEntry>> {
        self.pop_closed_stack_at(now_unix_millis())
    }

    /// Pop the most recent un-restored entry from `closed_stack` using an explicit `restored_at`
    /// timestamp.
    pub fn pop_closed_stack_at(&self, restored_at: i64) -> Result<Option<ClosedStackEntry>> {
        let tx = self.conn.unchecked_transaction()?;
        let top = tx
            .query_row(
                "SELECT id, kind, target_ids_json, closed_at, restored_at
                 FROM closed_stack
                 WHERE restored_at IS NULL
                 ORDER BY id DESC
                 LIMIT 1",
                [],
                row_to_closed_stack,
            )
            .optional()?
            .transpose()?;

        let Some(mut entry) = top else {
            return Ok(None);
        };

        tx.execute(
            "UPDATE closed_stack SET restored_at = ?2 WHERE id = ?1",
            params![entry.id, restored_at],
        )?;
        tx.commit()?;
        entry.restored_at = Some(restored_at);
        Ok(Some(entry))
    }

    /// Mark a specific `closed_stack` entry restored by ID (for out-of-order Recently Closed pick).
    pub fn mark_closed_stack_restored(
        &self,
        stack_id: i64,
        restored_at: i64,
    ) -> Result<Option<ClosedStackEntry>> {
        let tx = self.conn.unchecked_transaction()?;
        let found = tx
            .query_row(
                "SELECT id, kind, target_ids_json, closed_at, restored_at
                 FROM closed_stack
                 WHERE id = ?1 AND restored_at IS NULL",
                params![stack_id],
                row_to_closed_stack,
            )
            .optional()?
            .transpose()?;

        let Some(mut entry) = found else {
            return Ok(None);
        };

        tx.execute(
            "UPDATE closed_stack SET restored_at = ?2 WHERE id = ?1",
            params![stack_id, restored_at],
        )?;
        tx.commit()?;
        entry.restored_at = Some(restored_at);
        Ok(Some(entry))
    }

    /// Mark any unrestored `closed_stack` entries referencing `target_id` as restored (or remove
    /// `target_id` from multi-target batch entries) so reopening a session/pane directly from
    /// History never leaves stale undo-close entries that could later duplicate a live tab.
    pub fn mark_closed_stack_target_restored(
        &self,
        kind: ClosedKind,
        target_id: &str,
        restored_at: i64,
    ) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let entries: Vec<ClosedStackEntry> = {
            let mut stmt = tx.prepare(
                "SELECT id, kind, target_ids_json, closed_at, restored_at
                 FROM closed_stack
                 WHERE kind = ?1 AND restored_at IS NULL",
            )?;
            let rows = stmt.query_map(params![kind.as_str()], row_to_closed_stack)?;
            collect_double_results(rows)?
        };

        let mut updated = 0usize;
        for entry in entries {
            if !entry.target_ids.iter().any(|id| id == target_id) {
                continue;
            }
            let remaining: Vec<String> = entry
                .target_ids
                .into_iter()
                .filter(|id| id != target_id)
                .collect();
            if remaining.is_empty() {
                tx.execute(
                    "UPDATE closed_stack SET restored_at = ?2 WHERE id = ?1",
                    params![entry.id, restored_at],
                )?;
            } else {
                let remaining_json = serde_json::to_string(&remaining)?;
                tx.execute(
                    "UPDATE closed_stack SET target_ids_json = ?2 WHERE id = ?1",
                    params![entry.id, remaining_json],
                )?;
            }
            updated += 1;
        }

        tx.commit()?;
        Ok(updated)
    }

    /// Peek up to `limit` un-restored entries from `closed_stack` in newest-first order.
    pub fn peek_closed_stack(&self, limit: usize) -> Result<Vec<ClosedStackEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, target_ids_json, closed_at, restored_at
             FROM closed_stack
             WHERE restored_at IS NULL
             ORDER BY id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_closed_stack)?;
        collect_double_results(rows)
    }

    /// List tracked sessions ordered by `last_accessed_at DESC`, applying status, date range,
    /// and sanitized FTS5 + title + folder search filters.
    pub fn list_history_sessions(
        &self,
        filter: &HistoryFilter,
    ) -> Result<Vec<HistorySessionSummary>> {
        if matches!(filter.limit, Some(0)) {
            return Ok(Vec::new());
        }

        let (sql, bind_values) = build_history_sessions_query(filter);
        let tx = self.conn.unchecked_transaction()?;
        let sessions = {
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(bind_values), row_to_session)?;
            collect_double_results(rows)?
        };

        let summaries = summarize_sessions_tx(&tx, sessions)?;
        tx.commit()?;
        Ok(summaries)
    }

    /// Directly search commands via `commands_fts` (falling back safely to `LIKE` for
    /// punctuation-only queries).
    pub fn search_commands(&self, query: &str, limit: usize) -> Result<Vec<CommandRecord>> {
        if limit == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let terms = split_query_terms(query);
        if let Some(fts_query) = build_fts5_query(&terms) {
            let mut stmt = self.conn.prepare(
                "SELECT c.id, c.pane_id, c.session_id, c.cwd, c.command_text, c.started_at,
                        c.ended_at, c.exit_code, c.was_fg_at_close, c.output_blob,
                        c.output_truncated, c.scrollback_line_anchor
                 FROM commands c
                 JOIN commands_fts ON commands_fts.rowid = c.id
                 WHERE commands_fts MATCH ?1
                 ORDER BY c.started_at DESC, c.id DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![fts_query, limit as i64], row_to_command)?;
            return rows
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from);
        }

        let mut sql = String::from(
            "SELECT c.id, c.pane_id, c.session_id, c.cwd, c.command_text, c.started_at,
                    c.ended_at, c.exit_code, c.was_fg_at_close, c.output_blob,
                    c.output_truncated, c.scrollback_line_anchor
             FROM commands c
             WHERE 1 = 1",
        );
        let mut bind_values: Vec<Value> = Vec::new();
        for term in &terms {
            let pat = like_contains_pattern(term);
            let idx = bind_values.len() + 1;
            bind_values.push(Value::Text(pat));
            sql.push_str(&format!(
                " AND (c.command_text LIKE ?{idx} ESCAPE '\\' OR c.cwd LIKE ?{idx} ESCAPE '\\')"
            ));
        }
        bind_values.push(Value::Integer(limit as i64));
        sql.push_str(&format!(
            " ORDER BY c.started_at DESC, c.id DESC LIMIT ?{}",
            bind_values.len()
        ));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bind_values), row_to_command)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(DbError::from)
    }

    /// Inspect a session together with all panes ever created in it, its `session_events` lineage,
    /// `folder_visits`, and `commands`.
    pub fn inspect_session(&self, session_id: &str) -> Result<Option<SessionInspection>> {
        let tx = self.conn.unchecked_transaction()?;
        let session = tx
            .query_row(
                "SELECT id, title, layout_json, focused_pane_id, opened_at, last_accessed_at, closed_at, state
                 FROM sessions WHERE id = ?1",
                params![session_id],
                row_to_session,
            )
            .optional()?
            .transpose()?;

        let Some(session) = session else {
            return Ok(None);
        };

        let panes = {
            let mut stmt = tx.prepare(
                "SELECT id, session_id, parent_pane_id, split_direction, split_ratio,
                        shell, initial_cwd, last_cwd, opened_at, last_accessed_at,
                        closed_at, state, last_fg_cmd, last_fg_argv
                 FROM panes WHERE session_id = ?1
                 ORDER BY opened_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![session_id], row_to_pane)?;
            collect_double_results(rows)?
        };

        let events = {
            let mut stmt = tx.prepare(
                "SELECT id, session_id, pane_id, event_type, occurred_at, meta_json
                 FROM session_events WHERE session_id = ?1
                 ORDER BY occurred_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![session_id], row_to_session_event)?;
            collect_double_results(rows)?
        };

        let folder_visits = {
            let mut stmt = tx.prepare(
                "SELECT id, pane_id, session_id, path, entered_at, left_at
                 FROM folder_visits WHERE session_id = ?1
                 ORDER BY entered_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![session_id], row_to_folder_visit)?;
            let raw_visits = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            dedup_folder_visits(raw_visits)
        };

        let commands = {
            let mut stmt = tx.prepare(
                "SELECT id, pane_id, session_id, cwd, command_text, started_at,
                        ended_at, exit_code, was_fg_at_close, output_blob,
                        output_truncated, scrollback_line_anchor
                 FROM commands WHERE session_id = ?1
                 ORDER BY started_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![session_id], row_to_command)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        tx.commit()?;
        Ok(Some(SessionInspection {
            session,
            panes,
            events,
            folder_visits,
            commands,
        }))
    }

    /// Delete a single command (FTS5 trigger automatically removes it from `commands_fts`).
    pub fn delete_command(&self, command_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM commands WHERE id = ?1", params![command_id])?;
        Ok(())
    }

    /// Delete a pane and cascade its commands, folder visits, snapshots, `session_events`, active
    /// layout reference, and any matching `closed_stack` pane entries.
    /// Collect any linked external AI conversations (`agy` / `claude`) belonging exclusively to
    /// `pane_id` (excluding any IDs still referenced by other remaining panes).
    pub fn unreferenced_ai_links_for_pane_delete(
        &self,
        pane_id: &str,
    ) -> Result<Vec<LinkedAiConversation>> {
        self.collect_unreferenced_ai_links(|p| p.id == pane_id)
    }

    /// Collect any linked external AI conversations belonging exclusively to `session_id`'s panes.
    pub fn unreferenced_ai_links_for_session_delete(
        &self,
        session_id: &str,
    ) -> Result<Vec<LinkedAiConversation>> {
        self.collect_unreferenced_ai_links(|p| p.session_id == session_id)
    }

    /// Collect any linked external AI conversations belonging exclusively to closed panes that
    /// `clear_history_since(min_ts)` will permanently delete.
    pub fn unreferenced_ai_links_for_clear_since(
        &self,
        min_ts: Option<i64>,
    ) -> Result<Vec<LinkedAiConversation>> {
        self.collect_unreferenced_ai_links(|p| {
            p.state == PaneState::Closed
                && match min_ts {
                    None => true,
                    Some(cutoff) => p.closed_at.unwrap_or(p.opened_at) >= cutoff,
                }
        })
    }

    /// Finalize any orphaned `undo_grace` panes/sessions left over from a previous daemon run.
    pub fn finalize_stale_undo_grace(&self, closed_at: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE panes SET state = 'closed', closed_at = COALESCE(closed_at, ?1)
             WHERE state = 'undo_grace'",
            params![closed_at],
        )?;
        tx.execute(
            "UPDATE sessions SET state = 'closed', closed_at = COALESCE(closed_at, ?1)
             WHERE state = 'undo_grace'",
            params![closed_at],
        )?;
        // First heal superseded unfinished commands using the next command's start time on the
        // same pane (so legacy rows don't get stamped with today's startup timestamp).
        tx.execute(
            "UPDATE commands
             SET ended_at = MAX(
                 started_at,
                 (SELECT MIN(c2.started_at) FROM commands c2
                  WHERE c2.pane_id = commands.pane_id
                    AND (c2.started_at > commands.started_at
                         OR (c2.started_at = commands.started_at AND c2.id > commands.id)))
             )
             WHERE ended_at IS NULL
               AND EXISTS (
                   SELECT 1 FROM commands c2
                   WHERE c2.pane_id = commands.pane_id
                     AND (c2.started_at > commands.started_at
                          OR (c2.started_at = commands.started_at AND c2.id > commands.id))
               )",
            [],
        )?;
        // Then heal any remaining unfinished commands belonging to already-closed panes.
        tx.execute(
            "UPDATE commands
             SET ended_at = MAX(
                 started_at,
                 COALESCE((SELECT closed_at FROM panes WHERE panes.id = commands.pane_id), ?1)
             )
             WHERE ended_at IS NULL
               AND pane_id IN (SELECT id FROM panes WHERE state = 'closed')",
            params![closed_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Backfill `last_fg_cmd`/`last_fg_argv` for crashed `active` panes left over from a previous
    /// daemon run (e.g., OOM kill or reboot) from their latest unfinished command, enrich AI CLI
    /// arguments with exact conversation IDs, and mark interrupted commands as ended so History
    /// does not report them as running forever.
    pub fn recover_crashed_state_on_startup(&self, now: i64) -> Result<usize> {
        struct CrashedPaneRow {
            id: String,
            last_cwd: String,
            last_accessed_at: i64,
            last_fg_cmd: Option<String>,
            last_fg_argv: Option<Vec<String>>,
        }

        let crashed_panes: Vec<CrashedPaneRow> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, last_cwd, last_accessed_at, last_fg_cmd, last_fg_argv
                 FROM panes
                 WHERE state = 'active'",
            )?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let last_cwd: String = row.get(1)?;
                let last_accessed_at: i64 = row.get(2)?;
                let last_fg_cmd: Option<String> = row.get(3)?;
                let last_fg_argv_raw: Option<String> = row.get(4)?;
                Ok((
                    id,
                    last_cwd,
                    last_accessed_at,
                    last_fg_cmd,
                    last_fg_argv_raw,
                ))
            })?;
            let mut list = Vec::new();
            for r in rows {
                let (id, last_cwd, last_accessed_at, last_fg_cmd, argv_raw) = r?;
                let last_fg_argv = decode_optional_argv(argv_raw)?;
                list.push(CrashedPaneRow {
                    id,
                    last_cwd,
                    last_accessed_at,
                    last_fg_cmd,
                    last_fg_argv,
                });
            }
            list
        };

        if crashed_panes.is_empty() {
            return Ok(0);
        }

        let tx = self.conn.unchecked_transaction()?;
        let mut recovered = 0usize;

        for CrashedPaneRow {
            id: pane_id,
            last_cwd,
            last_accessed_at,
            last_fg_cmd: existing_cmd,
            last_fg_argv: existing_argv,
        } in crashed_panes
        {
            let latest_unfinished: Option<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, command_text
                     FROM commands
                     WHERE pane_id = ?1 AND ended_at IS NULL
                     ORDER BY started_at DESC, id DESC
                     LIMIT 1",
                )?;
                stmt.query_row(params![&pane_id], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()?
            };

            let resolved: Option<(String, Vec<String>)> = match existing_cmd {
                Some(cmd) => {
                    let argv = existing_argv.unwrap_or_default();
                    let enriched = enrich_resume_argv_for_cwd(&cmd, &argv, &last_cwd);
                    Some((cmd, if enriched.is_empty() { argv } else { enriched }))
                }
                None => latest_unfinished.as_ref().and_then(|(_, cmd_text)| {
                    let (cmd, argv) = extract_fg_cmd_argv_from_shell_line(cmd_text)?;
                    let enriched = enrich_resume_argv_for_cwd(&cmd, &argv, &last_cwd);
                    Some((cmd, if enriched.is_empty() { argv } else { enriched }))
                }),
            };

            if let Some((cmd, argv)) = resolved {
                let argv_json = (!argv.is_empty())
                    .then(|| serde_json::to_string(&argv))
                    .transpose()?;
                tx.execute(
                    "UPDATE panes SET last_fg_cmd = ?2, last_fg_argv = ?3 WHERE id = ?1",
                    params![&pane_id, cmd, argv_json],
                )?;
                if let Some((cmd_id, _)) = latest_unfinished {
                    tx.execute(
                        "UPDATE commands SET was_fg_at_close = 1 WHERE id = ?1",
                        params![cmd_id],
                    )?;
                }
                recovered += 1;
            }

            let ended_at = if last_accessed_at > 0 {
                last_accessed_at
            } else {
                now
            };
            tx.execute(
                "UPDATE commands
                 SET ended_at = ?2
                 WHERE pane_id = ?1 AND ended_at IS NULL",
                params![&pane_id, ended_at],
            )?;
        }

        tx.commit()?;
        Ok(recovered)
    }

    /// Dismiss crashed (non-live `active`) sessions by marking them and their non-live panes as
    /// `closed` while preserving `last_fg_cmd` / `last_fg_argv` for future History reopen.
    pub fn dismiss_crashed_sessions(
        &self,
        session_ids: &[String],
        closed_at: i64,
    ) -> Result<usize> {
        if session_ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut updated = 0usize;
        for sid in session_ids {
            tx.execute(
                "UPDATE panes
                 SET state = 'closed', closed_at = COALESCE(closed_at, ?2)
                 WHERE session_id = ?1 AND state = 'active'",
                params![sid, closed_at],
            )?;
            let changed = tx.execute(
                "UPDATE sessions
                 SET state = 'closed', closed_at = COALESCE(closed_at, ?2)
                 WHERE id = ?1 AND state = 'active'",
                params![sid, closed_at],
            )?;
            updated += changed;
        }
        tx.commit()?;
        Ok(updated)
    }

    fn collect_unreferenced_ai_links<F>(&self, is_deleted: F) -> Result<Vec<LinkedAiConversation>>
    where
        F: Fn(&PaneRecord) -> bool,
    {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, parent_pane_id, split_direction, split_ratio, shell,
                    initial_cwd, last_cwd, opened_at, last_accessed_at, closed_at,
                    state, last_fg_cmd, last_fg_argv
             FROM panes",
        )?;
        let rows = stmt.query_map([], row_to_pane)?;

        let mut deleted_links: Vec<LinkedAiConversation> = Vec::new();
        let mut kept_links: std::collections::HashSet<LinkedAiConversation> =
            std::collections::HashSet::new();

        for row in rows {
            let pane = row??;
            let Some(link) = extract_linked_ai_conversation(
                pane.last_fg_cmd.as_deref(),
                pane.last_fg_argv.as_deref(),
                &pane.last_cwd,
            ) else {
                continue;
            };
            if is_deleted(&pane) {
                if !deleted_links.contains(&link) {
                    deleted_links.push(link);
                }
            } else {
                kept_links.insert(link);
            }
        }

        Ok(deleted_links
            .into_iter()
            .filter(|link| !kept_links.contains(link))
            .collect())
    }

    pub fn delete_pane(&self, pane_id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        reconcile_session_layout_on_pane_delete_tx(&tx, pane_id)?;
        tx.execute(
            "DELETE FROM session_events WHERE pane_id = ?1",
            params![pane_id],
        )?;
        tx.execute("DELETE FROM panes WHERE id = ?1", params![pane_id])?;
        prune_ids_from_closed_stack_tx(&tx, ClosedKind::Pane, &[pane_id.to_string()])?;
        tx.commit()?;
        Ok(())
    }

    /// Delete a session, cascading all panes, commands (plus FTS5), folder visits, events, and
    /// snapshots, while removing both the session ID and any of its pane IDs from `closed_stack`.
    pub fn delete_session(&self, session_id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let pane_ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id FROM panes WHERE session_id = ?1")?;
            let rows = stmt.query_map(params![session_id], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        prune_ids_from_closed_stack_tx(&tx, ClosedKind::SessionBatch, &[session_id.to_string()])?;
        prune_ids_from_closed_stack_tx(&tx, ClosedKind::Pane, &pane_ids)?;
        tx.commit()?;
        Ok(())
    }

    /// Clear history entries since `min_ts` (or all time when `min_ts` is `None`), keeping live
    /// active session/pane rows intact so running PTYs never hit foreign-key violations.
    pub fn clear_history_since(&self, min_ts: Option<i64>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        match min_ts {
            None => {
                tx.execute("DELETE FROM commands", [])?;
                tx.execute("DELETE FROM folder_visits", [])?;
                tx.execute("DELETE FROM session_events", [])?;
                tx.execute("DELETE FROM scrollback_snapshots", [])?;
                tx.execute("DELETE FROM closed_stack", [])?;
                tx.execute("DELETE FROM panes WHERE state = 'closed'", [])?;
                tx.execute("DELETE FROM sessions WHERE state = 'closed'", [])?;
            }
            Some(cutoff) => clear_history_since_ts_tx(&tx, cutoff)?,
        }
        tx.commit()?;
        Ok(())
    }

    /// Clear `commands.output_blob` and delete `scrollback_snapshots` strictly older than
    /// `cutoff_ts` while keeping command and folder metadata intact. Returns `(commands_cleared,
    /// snapshots_deleted)`.
    pub fn prune_old_blobs(&self, cutoff_ts: i64) -> Result<(usize, usize)> {
        let tx = self.conn.unchecked_transaction()?;
        let cleared_cmds = tx.execute(
            "UPDATE commands SET output_blob = NULL
             WHERE output_blob IS NOT NULL AND COALESCE(ended_at, started_at) < ?1",
            params![cutoff_ts],
        )?;
        let deleted_snaps = tx.execute(
            "DELETE FROM scrollback_snapshots WHERE captured_at < ?1",
            params![cutoff_ts],
        )?;
        tx.commit()?;
        Ok((cleared_cmds, deleted_snaps))
    }

    /// List sessions still marked `active` (used on daemon startup to detect crash recovery).
    pub fn list_crashed_active_sessions(&self) -> Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, layout_json, focused_pane_id, opened_at, last_accessed_at, closed_at, state
             FROM sessions
             WHERE state = 'active'
             ORDER BY opened_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_session)?;
        collect_double_results(rows)
    }
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            layout_json TEXT NOT NULL,
            focused_pane_id TEXT NULL,
            opened_at INTEGER NOT NULL,
            last_accessed_at INTEGER NOT NULL,
            closed_at INTEGER NULL,
            state TEXT NOT NULL CHECK (state IN ('active', 'undo_grace', 'closed'))
        );

        CREATE TABLE IF NOT EXISTS panes (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            parent_pane_id TEXT NULL,
            split_direction TEXT NOT NULL CHECK (split_direction IN ('root', 'vertical', 'horizontal')),
            split_ratio REAL NULL,
            shell TEXT NOT NULL,
            initial_cwd TEXT NOT NULL,
            last_cwd TEXT NOT NULL,
            opened_at INTEGER NOT NULL,
            last_accessed_at INTEGER NOT NULL,
            closed_at INTEGER NULL,
            state TEXT NOT NULL CHECK (state IN ('active', 'undo_grace', 'closed')),
            last_fg_cmd TEXT NULL,
            last_fg_argv TEXT NULL
        );

        CREATE TABLE IF NOT EXISTS session_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            pane_id TEXT NULL,
            event_type TEXT NOT NULL CHECK (
                event_type IN (
                    'pane_created',
                    'pane_split',
                    'pane_closed',
                    'pane_restored',
                    'session_closed',
                    'session_restored'
                )
            ),
            occurred_at INTEGER NOT NULL,
            meta_json TEXT NULL
        );

        CREATE TABLE IF NOT EXISTS closed_stack (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL CHECK (kind IN ('pane', 'session_batch')),
            target_ids_json TEXT NOT NULL,
            closed_at INTEGER NOT NULL,
            restored_at INTEGER NULL
        );

        CREATE TABLE IF NOT EXISTS folder_visits (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            pane_id TEXT NOT NULL REFERENCES panes(id) ON DELETE CASCADE,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            path TEXT NOT NULL,
            entered_at INTEGER NOT NULL,
            left_at INTEGER NULL
        );

        CREATE TABLE IF NOT EXISTS commands (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            pane_id TEXT NOT NULL REFERENCES panes(id) ON DELETE CASCADE,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            cwd TEXT NOT NULL,
            command_text TEXT NOT NULL,
            started_at INTEGER NOT NULL,
            ended_at INTEGER NULL,
            exit_code INTEGER NULL,
            was_fg_at_close INTEGER NOT NULL DEFAULT 0 CHECK (was_fg_at_close IN (0, 1)),
            output_blob BLOB NULL,
            output_truncated INTEGER NOT NULL DEFAULT 0 CHECK (output_truncated IN (0, 1)),
            scrollback_line_anchor INTEGER NULL
        );

        CREATE TABLE IF NOT EXISTS scrollback_snapshots (
            pane_id TEXT PRIMARY KEY REFERENCES panes(id) ON DELETE CASCADE,
            captured_at INTEGER NOT NULL,
            line_count INTEGER NOT NULL,
            ansi_blob BLOB NOT NULL
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS commands_fts USING fts5(
            command_text,
            cwd,
            content='commands',
            content_rowid='id'
        );

        CREATE TRIGGER IF NOT EXISTS commands_ai AFTER INSERT ON commands BEGIN
            INSERT INTO commands_fts(rowid, command_text, cwd)
            VALUES (new.id, new.command_text, new.cwd);
        END;

        CREATE TRIGGER IF NOT EXISTS commands_ad AFTER DELETE ON commands BEGIN
            INSERT INTO commands_fts(commands_fts, rowid, command_text, cwd)
            VALUES ('delete', old.id, old.command_text, old.cwd);
        END;

        CREATE TRIGGER IF NOT EXISTS commands_au AFTER UPDATE OF command_text, cwd ON commands BEGIN
            INSERT INTO commands_fts(commands_fts, rowid, command_text, cwd)
            VALUES ('delete', old.id, old.command_text, old.cwd);
            INSERT INTO commands_fts(rowid, command_text, cwd)
            VALUES (new.id, new.command_text, new.cwd);
        END;

        CREATE INDEX IF NOT EXISTS idx_sessions_last_accessed
            ON sessions(last_accessed_at DESC);
        CREATE INDEX IF NOT EXISTS idx_closed_stack_restored_id
            ON closed_stack(restored_at, id DESC);
        CREATE INDEX IF NOT EXISTS idx_panes_session_id
            ON panes(session_id);
        CREATE INDEX IF NOT EXISTS idx_session_events_session_id
            ON session_events(session_id, occurred_at ASC, id ASC);
        CREATE INDEX IF NOT EXISTS idx_folder_visits_session_id
            ON folder_visits(session_id, entered_at ASC, id ASC);
        CREATE INDEX IF NOT EXISTS idx_commands_session_id
            ON commands(session_id, started_at ASC, id ASC);
        ",
    )?;
    Ok(())
}

fn ensure_private_file_before_open(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if !path.exists() {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn enforce_private_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn ensure_row_found(changed: usize, what: impl FnOnce() -> String) -> Result<()> {
    if changed == 0 {
        Err(DbError::NotFound(what()))
    } else {
        Ok(())
    }
}

fn collect_double_results<T, I>(rows: I) -> Result<Vec<T>>
where
    I: Iterator<Item = rusqlite::Result<Result<T>>>,
{
    let mut out = Vec::new();
    for row_res in rows {
        out.push(row_res??);
    }
    Ok(out)
}

fn insert_session_event_tx(
    tx: &Transaction<'_>,
    session_id: &str,
    pane_id: Option<&str>,
    event_type: SessionEventType,
    occurred_at: i64,
    meta_json: Option<&str>,
) -> Result<SessionEventRecord> {
    tx.execute(
        "INSERT INTO session_events (session_id, pane_id, event_type, occurred_at, meta_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            session_id,
            pane_id,
            event_type.as_str(),
            occurred_at,
            meta_json
        ],
    )?;
    let id = tx.last_insert_rowid();
    Ok(SessionEventRecord {
        id,
        session_id: session_id.to_string(),
        pane_id: pane_id.map(str::to_string),
        event_type,
        occurred_at,
        meta_json: meta_json.map(str::to_string),
    })
}

fn push_closed_stack_tx(
    tx: &Transaction<'_>,
    kind: ClosedKind,
    target_ids: &[String],
    closed_at: i64,
) -> Result<ClosedStackEntry> {
    let target_ids_json = serde_json::to_string(target_ids)?;
    tx.execute(
        "INSERT INTO closed_stack (kind, target_ids_json, closed_at, restored_at)
         VALUES (?1, ?2, ?3, NULL)",
        params![kind.as_str(), target_ids_json, closed_at],
    )?;
    let id = tx.last_insert_rowid();
    Ok(ClosedStackEntry {
        id,
        kind,
        target_ids: target_ids.to_vec(),
        closed_at,
        restored_at: None,
    })
}

fn prune_ids_from_closed_stack_tx(
    tx: &Transaction<'_>,
    kind: ClosedKind,
    ids_to_remove: &[String],
) -> Result<()> {
    if ids_to_remove.is_empty() {
        return Ok(());
    }

    let entries: Vec<(i64, String)> = {
        let mut stmt =
            tx.prepare("SELECT id, target_ids_json FROM closed_stack WHERE kind = ?1")?;
        let rows = stmt.query_map(params![kind.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    for (stack_id, raw_json) in entries {
        let mut targets: Vec<String> = serde_json::from_str(&raw_json)?;
        let before_len = targets.len();
        targets.retain(|id| !ids_to_remove.iter().any(|removed| removed == id));
        if targets.len() == before_len {
            continue;
        }
        if targets.is_empty() {
            tx.execute("DELETE FROM closed_stack WHERE id = ?1", params![stack_id])?;
        } else {
            let updated_json = serde_json::to_string(&targets)?;
            tx.execute(
                "UPDATE closed_stack SET target_ids_json = ?2 WHERE id = ?1",
                params![stack_id, updated_json],
            )?;
        }
    }

    Ok(())
}

fn append_history_search_clause(raw_query: &str, sql: &mut String, bind_values: &mut Vec<Value>) {
    let terms = split_query_terms(raw_query);
    if terms.is_empty() {
        return;
    }

    let title_pred = build_like_conjunction("s.title", &terms, bind_values);
    let folder_pred = build_like_conjunction("fv.path", &terms, bind_values);

    if let Some(fts_query) = build_fts5_query(&terms) {
        bind_values.push(Value::Text(fts_query));
        let fts_idx = bind_values.len();
        sql.push_str(&format!(
            " AND (
                EXISTS (
                    SELECT 1 FROM commands c
                    JOIN commands_fts ON commands_fts.rowid = c.id
                    WHERE c.session_id = s.id AND commands_fts MATCH ?{fts_idx}
                )
                OR ({title_pred})
                OR EXISTS (
                    SELECT 1 FROM folder_visits fv
                    WHERE fv.session_id = s.id AND ({folder_pred})
                )
            )"
        ));
    } else {
        // Query consists solely of punctuation (e.g., "/" or "---"), which produces zero FTS5
        // unicode61 tokens; fall back to escaped LIKE matching across commands, folders, and title.
        let cmd_pred = build_like_conjunction("c.command_text", &terms, bind_values);
        let cwd_pred = build_like_conjunction("c.cwd", &terms, bind_values);
        sql.push_str(&format!(
            " AND (
                EXISTS (
                    SELECT 1 FROM commands c
                    WHERE c.session_id = s.id AND (({cmd_pred}) OR ({cwd_pred}))
                )
                OR ({title_pred})
                OR EXISTS (
                    SELECT 1 FROM folder_visits fv
                    WHERE fv.session_id = s.id AND ({folder_pred})
                )
            )"
        ));
    }
}

fn split_query_terms(raw: &str) -> Vec<&str> {
    raw.split_whitespace()
        .filter(|term| !term.is_empty())
        .collect()
}

/// Quote each token containing at least one alphanumeric character as an FTS5 double-quoted
/// literal so punctuation (`/`, `-`, `.`, quotes, FTS keywords) never triggers FTS5 syntax errors.
fn build_fts5_query(terms: &[&str]) -> Option<String> {
    let quoted_terms: Vec<String> = terms
        .iter()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .map(|term| {
            let escaped = term.replace('"', "\"\"");
            format!("\"{escaped}\"")
        })
        .collect();

    if quoted_terms.is_empty() {
        None
    } else {
        Some(quoted_terms.join(" "))
    }
}

fn build_like_conjunction(column: &str, terms: &[&str], bind_values: &mut Vec<Value>) -> String {
    let mut clauses = Vec::with_capacity(terms.len());
    for term in terms {
        bind_values.push(Value::Text(like_contains_pattern(term)));
        let idx = bind_values.len();
        clauses.push(format!("{column} LIKE ?{idx} ESCAPE '\\'"));
    }
    clauses.join(" AND ")
}

fn like_contains_pattern(term: &str) -> String {
    let mut escaped = String::with_capacity(term.len() + 2);
    escaped.push('%');
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

fn split_direction_to_str(dir: Option<SplitDirection>) -> &'static str {
    match dir {
        None => "root",
        Some(SplitDirection::Vertical) => "vertical",
        Some(SplitDirection::Horizontal) => "horizontal",
    }
}

fn parse_split_direction(raw: &str) -> Result<Option<SplitDirection>> {
    match raw {
        "root" => Ok(None),
        "vertical" => Ok(Some(SplitDirection::Vertical)),
        "horizontal" => Ok(Some(SplitDirection::Horizontal)),
        other => Err(DbError::InvalidValue(format!(
            "pane split_direction `{other}`"
        ))),
    }
}

fn decode_optional_argv(raw: Option<String>) -> Result<Option<Vec<String>>> {
    let Some(text) = raw else {
        return Ok(None);
    };
    if let Ok(parsed) = serde_json::from_str::<Vec<String>>(&text) {
        return Ok(Some(parsed));
    }
    Ok(Some(vec![text]))
}

fn row_to_session(row: &Row<'_>) -> rusqlite::Result<Result<SessionRecord>> {
    let id: String = row.get(0)?;
    let title: String = row.get(1)?;
    let layout_json: String = row.get(2)?;
    let focused_pane_id: Option<String> = row.get(3)?;
    let opened_at: i64 = row.get(4)?;
    let last_accessed_at: i64 = row.get(5)?;
    let closed_at: Option<i64> = row.get(6)?;
    let state_raw: String = row.get(7)?;

    Ok((|| {
        let layout = serde_json::from_str(&layout_json)?;
        let state = SessionState::parse(&state_raw)?;
        Ok(SessionRecord {
            id,
            title,
            layout,
            focused_pane_id,
            opened_at,
            last_accessed_at,
            closed_at,
            state,
        })
    })())
}

fn row_to_pane(row: &Row<'_>) -> rusqlite::Result<Result<PaneRecord>> {
    let id: String = row.get(0)?;
    let session_id: String = row.get(1)?;
    let parent_pane_id: Option<String> = row.get(2)?;
    let split_dir_raw: String = row.get(3)?;
    let split_ratio: Option<f64> = row.get(4)?;
    let shell: String = row.get(5)?;
    let initial_cwd: String = row.get(6)?;
    let last_cwd: String = row.get(7)?;
    let opened_at: i64 = row.get(8)?;
    let last_accessed_at: i64 = row.get(9)?;
    let closed_at: Option<i64> = row.get(10)?;
    let state_raw: String = row.get(11)?;
    let last_fg_cmd: Option<String> = row.get(12)?;
    let last_fg_argv_raw: Option<String> = row.get(13)?;

    Ok((|| {
        let split_direction = parse_split_direction(&split_dir_raw)?;
        let state = PaneState::parse(&state_raw)?;
        let last_fg_argv = decode_optional_argv(last_fg_argv_raw)?;
        Ok(PaneRecord {
            id,
            session_id,
            parent_pane_id,
            split_direction,
            split_ratio: split_ratio.map(|v| v as f32),
            shell,
            initial_cwd,
            last_cwd,
            opened_at,
            last_accessed_at,
            closed_at,
            state,
            last_fg_cmd,
            last_fg_argv,
        })
    })())
}

fn row_to_session_event(row: &Row<'_>) -> rusqlite::Result<Result<SessionEventRecord>> {
    let id: i64 = row.get(0)?;
    let session_id: String = row.get(1)?;
    let pane_id: Option<String> = row.get(2)?;
    let event_type_raw: String = row.get(3)?;
    let occurred_at: i64 = row.get(4)?;
    let meta_json: Option<String> = row.get(5)?;

    Ok((|| {
        let event_type = SessionEventType::parse(&event_type_raw)?;
        Ok(SessionEventRecord {
            id,
            session_id,
            pane_id,
            event_type,
            occurred_at,
            meta_json,
        })
    })())
}

fn row_to_closed_stack(row: &Row<'_>) -> rusqlite::Result<Result<ClosedStackEntry>> {
    let id: i64 = row.get(0)?;
    let kind_raw: String = row.get(1)?;
    let target_ids_json: String = row.get(2)?;
    let closed_at: i64 = row.get(3)?;
    let restored_at: Option<i64> = row.get(4)?;

    Ok((|| {
        let kind = ClosedKind::parse(&kind_raw)?;
        let target_ids = serde_json::from_str(&target_ids_json)?;
        Ok(ClosedStackEntry {
            id,
            kind,
            target_ids,
            closed_at,
            restored_at,
        })
    })())
}

fn row_to_folder_visit(row: &Row<'_>) -> rusqlite::Result<FolderVisitRecord> {
    Ok(FolderVisitRecord {
        id: row.get(0)?,
        pane_id: row.get(1)?,
        session_id: row.get(2)?,
        path: row.get(3)?,
        entered_at: row.get(4)?,
        left_at: row.get(5)?,
    })
}

fn row_to_command(row: &Row<'_>) -> rusqlite::Result<CommandRecord> {
    let was_fg: i64 = row.get(8)?;
    let truncated: i64 = row.get(10)?;
    Ok(CommandRecord {
        id: row.get(0)?,
        pane_id: row.get(1)?,
        session_id: row.get(2)?,
        cwd: row.get(3)?,
        command_text: row.get(4)?,
        started_at: row.get(5)?,
        ended_at: row.get(6)?,
        exit_code: row.get(7)?,
        was_fg_at_close: was_fg != 0,
        output_blob: row.get(9)?,
        output_truncated: truncated != 0,
        scrollback_line_anchor: row.get(11)?,
    })
}

fn now_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn build_history_sessions_query(filter: &HistoryFilter) -> (String, Vec<Value>) {
    let mut sql = String::from(
        "SELECT s.id, s.title, s.layout_json, s.focused_pane_id,
                s.opened_at, s.last_accessed_at, s.closed_at, s.state
         FROM sessions s
         WHERE 1 = 1",
    );
    let mut bind_values: Vec<Value> = Vec::new();

    match filter.status {
        HistoryStatusFilter::All => {}
        HistoryStatusFilter::Open => {
            sql.push_str(" AND s.state = 'active'");
        }
        HistoryStatusFilter::Closed => {
            sql.push_str(" AND s.state != 'active'");
        }
        HistoryStatusFilter::Failed => {
            sql.push_str(
                " AND EXISTS (
                    SELECT 1 FROM commands cf
                    WHERE cf.session_id = s.id AND cf.exit_code IS NOT NULL AND cf.exit_code != 0
                )",
            );
        }
    }

    if let Some(since_ts) = filter.since_ts {
        bind_values.push(Value::Integer(since_ts));
        sql.push_str(&format!(
            " AND s.last_accessed_at >= ?{}",
            bind_values.len()
        ));
    }
    if let Some(until_ts) = filter.until_ts {
        bind_values.push(Value::Integer(until_ts));
        sql.push_str(&format!(
            " AND s.last_accessed_at <= ?{}",
            bind_values.len()
        ));
    }

    if let Some(raw_query) = filter.query.as_deref() {
        append_history_search_clause(raw_query, &mut sql, &mut bind_values);
    }

    sql.push_str(" ORDER BY s.last_accessed_at DESC, s.id DESC");
    if let Some(limit) = filter.limit {
        bind_values.push(Value::Integer(limit as i64));
        sql.push_str(&format!(" LIMIT ?{}", bind_values.len()));
    }

    (sql, bind_values)
}

fn summarize_sessions_tx(
    tx: &Transaction<'_>,
    sessions: Vec<SessionRecord>,
) -> Result<Vec<HistorySessionSummary>> {
    let mut stmt_panes = tx.prepare(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN state = 'active' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN state = 'closed' THEN 1 ELSE 0 END), 0)
         FROM panes WHERE session_id = ?1",
    )?;
    let mut stmt_cmds = tx.prepare(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN exit_code IS NOT NULL AND exit_code != 0 THEN 1 ELSE 0 END), 0)
         FROM commands WHERE session_id = ?1",
    )?;
    let mut stmt_folders = tx.prepare(
        "SELECT path FROM folder_visits
         WHERE session_id = ?1
         ORDER BY entered_at ASC, id ASC",
    )?;

    let mut summaries = Vec::with_capacity(sessions.len());
    for session in sessions {
        let (total_panes, active_panes, closed_panes): (i64, i64, i64) = stmt_panes
            .query_row(params![&session.id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        let (cmd_count, failed_count): (i64, i64) =
            stmt_cmds.query_row(params![&session.id], |row| Ok((row.get(0)?, row.get(1)?)))?;

        let mut folder_trail: Vec<String> = Vec::new();
        let folder_rows =
            stmt_folders.query_map(params![&session.id], |row| row.get::<_, String>(0))?;
        for path_res in folder_rows {
            let normalized = normalize_stored_path(&path_res?);
            if folder_trail
                .last()
                .is_none_or(|prev| !paths_equivalent(prev, &normalized))
            {
                folder_trail.push(normalized);
            }
        }

        summaries.push(HistorySessionSummary {
            session,
            total_pane_count: total_panes.max(0) as usize,
            active_pane_count: active_panes.max(0) as usize,
            closed_pane_count: closed_panes.max(0) as usize,
            command_count: cmd_count.max(0) as usize,
            failed_command_count: failed_count.max(0) as usize,
            folder_trail,
        });
    }

    Ok(summaries)
}

fn reconcile_session_layout_on_pane_delete_tx(tx: &Transaction<'_>, pane_id: &str) -> Result<()> {
    let Some(session_id): Option<String> = tx
        .query_row(
            "SELECT session_id FROM panes WHERE id = ?1",
            params![pane_id],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(());
    };

    let Some((layout_json, focused_pane_id)): Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT layout_json, focused_pane_id FROM sessions WHERE id = ?1",
            params![&session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    else {
        return Ok(());
    };

    let Ok(layout) = serde_json::from_str::<LayoutNode>(&layout_json) else {
        return Ok(());
    };

    match remove_pane(&layout, pane_id) {
        Ok(Some(updated_layout)) => {
            let next_focus = if focused_pane_id.as_deref() == Some(pane_id) {
                active_pane_ids(&updated_layout).into_iter().next()
            } else {
                focused_pane_id
            };
            let updated_json = serde_json::to_string(&updated_layout)?;
            tx.execute(
                "UPDATE sessions SET layout_json = ?2, focused_pane_id = ?3 WHERE id = ?1",
                params![&session_id, updated_json, next_focus],
            )?;
        }
        Ok(None) if focused_pane_id.as_deref() == Some(pane_id) => {
            tx.execute(
                "UPDATE sessions SET focused_pane_id = NULL WHERE id = ?1",
                params![&session_id],
            )?;
        }
        Ok(None) | Err(_) => {}
    }
    Ok(())
}

fn clear_history_since_ts_tx(tx: &Transaction<'_>, cutoff: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM commands WHERE started_at >= ?1",
        params![cutoff],
    )?;
    tx.execute(
        "DELETE FROM folder_visits WHERE entered_at >= ?1",
        params![cutoff],
    )?;
    tx.execute(
        "DELETE FROM session_events WHERE occurred_at >= ?1",
        params![cutoff],
    )?;
    tx.execute(
        "DELETE FROM scrollback_snapshots WHERE captured_at >= ?1",
        params![cutoff],
    )?;
    tx.execute(
        "DELETE FROM closed_stack WHERE closed_at >= ?1",
        params![cutoff],
    )?;

    let closed_pane_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM panes
             WHERE state = 'closed' AND COALESCE(closed_at, last_accessed_at) >= ?1",
        )?;
        let rows = stmt.query_map(params![cutoff], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !closed_pane_ids.is_empty() {
        {
            let mut del_ev = tx.prepare("DELETE FROM session_events WHERE pane_id = ?1")?;
            for pid in &closed_pane_ids {
                del_ev.execute(params![pid])?;
            }
        }
        tx.execute(
            "DELETE FROM panes
             WHERE state = 'closed' AND COALESCE(closed_at, last_accessed_at) >= ?1",
            params![cutoff],
        )?;
        prune_ids_from_closed_stack_tx(tx, ClosedKind::Pane, &closed_pane_ids)?;
    }

    let closed_session_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM sessions
             WHERE state = 'closed' AND COALESCE(closed_at, last_accessed_at) >= ?1",
        )?;
        let rows = stmt.query_map(params![cutoff], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !closed_session_ids.is_empty() {
        let mut session_pane_ids = Vec::new();
        {
            let mut pane_stmt = tx.prepare("SELECT id FROM panes WHERE session_id = ?1")?;
            for sid in &closed_session_ids {
                let rows = pane_stmt.query_map(params![sid], |row| row.get(0))?;
                for pid in rows {
                    session_pane_ids.push(pid?);
                }
            }
        }
        tx.execute(
            "DELETE FROM sessions
             WHERE state = 'closed' AND COALESCE(closed_at, last_accessed_at) >= ?1",
            params![cutoff],
        )?;
        prune_ids_from_closed_stack_tx(tx, ClosedKind::SessionBatch, &closed_session_ids)?;
        prune_ids_from_closed_stack_tx(tx, ClosedKind::Pane, &session_pane_ids)?;
    }

    Ok(())
}

/// Normalize a working directory path for consistent storage and cross-format deduplication.
///
/// - Windows drive paths (`C:/Users/Alice/Proj/`, `c:\Users\Alice\Proj\`) normalize drive letters
///   to uppercase, unify separators to `\`, collapse duplicate separators, and strip trailing `\`
///   (preserving drive roots like `C:\`).
/// - Windows UNC paths (`\\server\share\dir\`) unify separators to `\` and strip trailing `\`.
/// - POSIX paths (`/home/dev/proj/`) strip trailing `/` (preserving `/`).
pub fn normalize_stored_path(raw: &str) -> String {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Strip Windows extended-length verbatim prefixes produced by `std::fs::canonicalize`
    // (`\\?\C:\...` -> `C:\...`, `\\?\UNC\server\share` -> `\\server\share`).
    let unc_stripped;
    if let Some(rest) = trimmed
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| trimmed.strip_prefix(r"\\?\unc\"))
    {
        unc_stripped = format!(r"\\{rest}");
        trimmed = &unc_stripped;
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        let rest_bytes = rest.as_bytes();
        if rest_bytes.len() >= 2 && rest_bytes[0].is_ascii_alphabetic() && rest_bytes[1] == b':' {
            trimmed = rest;
        }
    }

    let bytes = trimmed.as_bytes();
    let is_windows_drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/'));
    let is_windows_unc = trimmed.starts_with(r"\\");

    if is_windows_drive {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let rest = &trimmed[2..];
        let mut out = String::with_capacity(trimmed.len() + 1);
        out.push(drive);
        out.push(':');
        let mut prev_sep = false;
        for ch in rest.chars() {
            if ch == '/' || ch == '\\' {
                if !prev_sep {
                    out.push('\\');
                    prev_sep = true;
                }
            } else {
                out.push(ch);
                prev_sep = false;
            }
        }
        if out.len() == 2 {
            out.push('\\');
        } else {
            while out.len() > 3 && out.ends_with('\\') {
                out.pop();
            }
        }
        return out;
    }

    if is_windows_unc {
        let mut out = String::from(r"\\");
        let mut prev_sep = false;
        for ch in trimmed[2..].chars() {
            if ch == '/' || ch == '\\' {
                if !prev_sep {
                    out.push('\\');
                    prev_sep = true;
                }
            } else {
                out.push(ch);
                prev_sep = false;
            }
        }
        while out.len() > 2 && out.ends_with('\\') {
            out.pop();
        }
        return out;
    }

    let mut out = trimmed.to_string();
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

/// Compare two paths for semantic equality (normalizing slashes/trailing separators, and comparing
/// Windows drive/UNC paths case-insensitively).
pub fn paths_equivalent(a: &str, b: &str) -> bool {
    let na = normalize_stored_path(a);
    let nb = normalize_stored_path(b);
    let is_win = |s: &str| {
        let b = s.as_bytes();
        (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.starts_with(r"\\")
    };
    if is_win(&na) || is_win(&nb) {
        na.eq_ignore_ascii_case(&nb)
    } else {
        na == nb
    }
}

fn dedup_folder_visits(visits: Vec<FolderVisitRecord>) -> Vec<FolderVisitRecord> {
    let mut out: Vec<FolderVisitRecord> = Vec::with_capacity(visits.len());
    for mut visit in visits {
        visit.path = normalize_stored_path(&visit.path);
        if let Some(prev) = out
            .iter_mut()
            .rev()
            .find(|v| v.pane_id == visit.pane_id)
            .filter(|v| paths_equivalent(&v.path, &visit.path))
        {
            // Collapse consecutive equivalent visits on the same pane while preserving latest left_at.
            prev.left_at = visit.left_at;
            continue;
        }
        out.push(visit);
    }
    out
}
