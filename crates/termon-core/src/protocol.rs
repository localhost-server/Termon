use crate::config::Config;
use crate::db::{
    ClosedKind, ClosedStackEntry, CommandRecord, HistoryFilter, HistorySessionSummary,
    SessionInspection, SessionRecord,
};
use crate::layout::{LayoutNode, SplitDirection};
use crate::resume::ResumeSuggestion;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Frame type byte for UTF-8 JSON control messages.
pub const FRAME_TYPE_CONTROL: u8 = 0x01;

/// Frame type byte for raw binary PTY stream chunks (`[u16 pane_id_len BE][pane_id utf8][data]`).
pub const FRAME_TYPE_PTY_DATA: u8 = 0x02;

/// Maximum permitted frame body length in bytes (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

const DEFAULT_PTY_COLS: u16 = 80;
const DEFAULT_PTY_ROWS: u16 = 24;
const DEFAULT_CLOSED_STACK_LIMIT: usize = 20;

fn default_cols() -> u16 {
    DEFAULT_PTY_COLS
}

fn default_rows() -> u16 {
    DEFAULT_PTY_ROWS
}

fn default_closed_stack_limit() -> usize {
    DEFAULT_CLOSED_STACK_LIMIT
}

/// Errors produced while encoding or decoding wire protocol frames and messages.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("frame body length {len} exceeds maximum {max} bytes")]
    FrameTooLarge { len: usize, max: usize },
    #[error("frame body must not be empty")]
    EmptyFrame,
    #[error("truncated frame: expected {expected} bytes, got {actual}")]
    TruncatedFrame { expected: usize, actual: usize },
    #[error("unexpected {count} trailing byte(s) after frame")]
    TrailingBytes { count: usize },
    #[error("unknown frame type byte 0x{0:02x}")]
    UnknownFrameType(u8),
    #[error("PTY pane_id length {len} exceeds u16::MAX")]
    PaneIdTooLong { len: usize },
    #[error("invalid UTF-8 in PTY frame pane_id: {0}")]
    InvalidPaneIdUtf8(#[from] std::string::FromUtf8Error),
    #[error("unexpected frame type: expected {expected}, got {actual}")]
    UnexpectedFrameType {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Framed binary/control packet transmitted over the local IPC socket or pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Control frame (`0x01`) carrying a UTF-8 JSON payload.
    Control(Vec<u8>),
    /// Raw PTY stdin/stdout chunk (`0x02`) tagged with its target `pane_id`.
    PtyData { pane_id: String, data: Vec<u8> },
}

impl Frame {
    /// Serialize a [`ClientMessage`] into a [`Frame::Control`].
    pub fn from_client_message(msg: &ClientMessage) -> Result<Self, ProtocolError> {
        Ok(Self::Control(serde_json::to_vec(msg)?))
    }

    /// Serialize a [`DaemonMessage`] into a [`Frame::Control`].
    pub fn from_daemon_message(msg: &DaemonMessage) -> Result<Self, ProtocolError> {
        Ok(Self::Control(serde_json::to_vec(msg)?))
    }

    /// Decode a [`Frame::Control`] into a [`ClientMessage`].
    pub fn decode_client_message(&self) -> Result<ClientMessage, ProtocolError> {
        match self {
            Self::Control(payload) => Ok(serde_json::from_slice(payload)?),
            Self::PtyData { .. } => Err(ProtocolError::UnexpectedFrameType {
                expected: "control",
                actual: "pty_data",
            }),
        }
    }

    /// Decode a [`Frame::Control`] into a [`DaemonMessage`].
    pub fn decode_daemon_message(&self) -> Result<DaemonMessage, ProtocolError> {
        match self {
            Self::Control(payload) => Ok(serde_json::from_slice(payload)?),
            Self::PtyData { .. } => Err(ProtocolError::UnexpectedFrameType {
                expected: "control",
                actual: "pty_data",
            }),
        }
    }
}

/// Request envelope sent from a UI/client connection to `termond`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientMessage {
    pub request_id: u64,
    pub request: ClientRequest,
}

impl ClientMessage {
    /// Wrap a [`ClientRequest`] with a correlation `request_id`.
    pub fn new(request_id: u64, request: ClientRequest) -> Self {
        Self {
            request_id,
            request,
        }
    }
}

/// Target selector for [`ClientRequest::DeleteHistory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum DeleteHistoryTarget {
    Command { command_id: i64 },
    Pane { pane_id: String },
    Session { session_id: String },
    ClearSince { min_ts: Option<i64> },
}

/// Control RPC commands sent from a client to `termond`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientRequest {
    CreateSession {
        cwd: Option<String>,
        shell: Option<String>,
        #[serde(default)]
        incognito: bool,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    SplitPane {
        session_id: String,
        target_pane_id: String,
        direction: SplitDirection,
        ratio: Option<f32>,
        cwd: Option<String>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    FocusPane {
        session_id: String,
        pane_id: String,
    },
    ResizePty {
        pane_id: String,
        cols: u16,
        rows: u16,
    },
    ResizeSplit {
        session_id: String,
        first_pane_id: String,
        second_pane_id: String,
        ratio: f32,
    },
    ClosePane {
        session_id: String,
        pane_id: String,
        #[serde(default)]
        force: bool,
    },
    CloseSession {
        session_id: String,
        #[serde(default)]
        force: bool,
    },
    CloseWindowBatch {
        session_ids: Vec<String>,
    },
    UndoClose {
        stack_id: Option<i64>,
    },
    KillGracePane {
        pane_id: String,
    },
    ListHistory {
        #[serde(default)]
        filter: HistoryFilter,
    },
    InspectSession {
        session_id: String,
    },
    DeleteHistory {
        target: DeleteHistoryTarget,
    },
    RestoreSession {
        session_id: String,
        cwd_override: Option<String>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    RestorePane {
        pane_id: String,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    RestoreBatch {
        stack_id: Option<i64>,
        #[serde(default)]
        session_ids: Vec<String>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    RestoreCrashedSessions {
        #[serde(default)]
        session_ids: Vec<String>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    DismissCrashedSessions {
        #[serde(default)]
        session_ids: Vec<String>,
    },
    GetConfig,
    UpdateConfig {
        config: Config,
    },
    AttachPane {
        pane_id: String,
        cols: Option<u16>,
        rows: Option<u16>,
    },
    ListActiveSessions,
    CheckCrashedSessions,
    PeekClosedStack {
        #[serde(default = "default_closed_stack_limit")]
        limit: usize,
    },
}

/// Runtime metadata for a live PTY pane managed by `termond`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LivePaneInfo {
    pub pane_id: String,
    pub session_id: String,
    pub parent_pane_id: Option<String>,
    pub split_direction: Option<SplitDirection>,
    pub split_ratio: Option<f32>,
    pub shell: String,
    pub cwd: String,
    pub title: String,
    pub alt_screen: bool,
    pub in_undo_grace: bool,
    pub active_fg_cmd: Option<String>,
}

/// Runtime metadata for an open terminal session (tab) managed by `termond`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveSessionInfo {
    pub session: SessionRecord,
    pub panes: Vec<LivePaneInfo>,
    pub incognito: bool,
}

/// Active Undo grace timer descriptor surfaced for a recently closed active pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoGraceInfo {
    pub session_id: String,
    pub pane_id: String,
    pub command_name: String,
    pub expires_at_ms: i64,
}

/// Per-pane restoration payload returned when restoring a closed or grace-period pane/session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestoredPaneData {
    pub pane: LivePaneInfo,
    pub restored_scrollback: Option<String>,
    pub previous_commands: Vec<CommandRecord>,
    pub smart_resume: Option<ResumeSuggestion>,
    pub cwd_fallback_notice: Option<String>,
    pub reattached_live: bool,
}

/// Session restoration payload containing the restored session record and live panes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestoredSessionData {
    pub session: SessionRecord,
    pub panes: Vec<RestoredPaneData>,
    pub incognito: bool,
}

/// Messages sent from `termond` to connected clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonMessage {
    Response {
        request_id: u64,
        result: DaemonResponse,
    },
    Event(DaemonEvent),
}

/// Correlated RPC response payloads returned for a [`ClientRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonResponse {
    Ack,
    Error {
        code: String,
        message: String,
    },
    SessionCreated {
        session: LiveSessionInfo,
    },
    PaneSplit {
        session_id: String,
        layout: LayoutNode,
        focused_pane_id: String,
        pane: LivePaneInfo,
    },
    LayoutUpdated {
        session_id: String,
        layout: LayoutNode,
        focused_pane_id: Option<String>,
    },
    CloseInitiated {
        session_id: String,
        pane_id: Option<String>,
        session_closed: bool,
        undo_grace: Option<UndoGraceInfo>,
        stack_entry: Option<ClosedStackEntry>,
    },
    WindowBatchClosed {
        stack_entry: Option<ClosedStackEntry>,
    },
    UndoRestored {
        kind: Option<ClosedKind>,
        sessions: Vec<RestoredSessionData>,
        reattached_pane_ids: Vec<String>,
    },
    SessionsRestored {
        sessions: Vec<RestoredSessionData>,
    },
    PaneAttached {
        pane_id: String,
        cwd: String,
        title: String,
        alt_screen: bool,
        scrollback_lines: Vec<String>,
    },
    ActiveSessions {
        sessions: Vec<LiveSessionInfo>,
    },
    HistoryList {
        sessions: Vec<HistorySessionSummary>,
    },
    SessionInspection {
        inspection: Option<SessionInspection>,
    },
    CrashedSessions {
        sessions: Vec<SessionRecord>,
    },
    ClosedStack {
        entries: Vec<ClosedStackEntry>,
    },
    Config {
        config: Config,
    },
}

/// Asynchronous events broadcast by `termond` to connected clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonEvent {
    PaneCwdChanged {
        session_id: String,
        pane_id: String,
        cwd: String,
        accessed_at: i64,
    },
    PaneTitleChanged {
        session_id: String,
        pane_id: String,
        title: String,
    },
    CommandStarted {
        session_id: String,
        pane_id: String,
        command: CommandRecord,
    },
    CommandFinished {
        session_id: String,
        pane_id: String,
        command_id: i64,
        ended_at: i64,
        exit_code: Option<i32>,
        output_preview: Option<String>,
        output_truncated: bool,
    },
    AltScreenChanged {
        session_id: String,
        pane_id: String,
        active: bool,
    },
    PaneForegroundChanged {
        session_id: String,
        pane_id: String,
        active_fg_cmd: Option<String>,
    },
    PaneExited {
        session_id: String,
        pane_id: String,
        exit_code: Option<i32>,
    },
    UndoGraceStarted {
        session_id: String,
        pane_id: String,
        command_name: String,
        expires_at_ms: i64,
    },
    UndoGraceExpired {
        session_id: String,
        pane_id: String,
        killed: bool,
    },
    SessionLayoutUpdated {
        session_id: String,
        layout: LayoutNode,
        focused_pane_id: Option<String>,
    },
    SessionClosed {
        session_id: String,
    },
    HistoryChanged,
    ConfigUpdated {
        config: Config,
    },
    /// Emitted (coalesced) when a slow/stalled client's PTY broadcast receiver lagged and
    /// skipped raw output frames, signaling the client to resync active panes from `termond`'s
    /// monotonic scrollback ring buffer via `attach_pane`.
    PtyOutputLagged {
        skipped_frames: u64,
    },
}

/// Encode a [`Frame`] into `[u32 body_len BE][u8 frame_type][payload]`, rejecting bodies > 16 MiB.
pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>, ProtocolError> {
    let body_len = match frame {
        Frame::Control(payload) => 1usize.saturating_add(payload.len()),
        Frame::PtyData { pane_id, data } => {
            if pane_id.len() > u16::MAX as usize {
                return Err(ProtocolError::PaneIdTooLong { len: pane_id.len() });
            }
            1usize
                .saturating_add(2)
                .saturating_add(pane_id.len())
                .saturating_add(data.len())
        }
    };

    if body_len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: body_len,
            max: MAX_FRAME_BYTES,
        });
    }

    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    match frame {
        Frame::Control(payload) => {
            out.push(FRAME_TYPE_CONTROL);
            out.extend_from_slice(payload);
        }
        Frame::PtyData { pane_id, data } => {
            out.push(FRAME_TYPE_PTY_DATA);
            out.extend_from_slice(&(pane_id.len() as u16).to_be_bytes());
            out.extend_from_slice(pane_id.as_bytes());
            out.extend_from_slice(data);
        }
    }
    Ok(out)
}

/// Decode one complete length-prefixed [`Frame`] from `bytes`, rejecting oversized or malformed input.
pub fn decode_frame(bytes: &[u8]) -> Result<Frame, ProtocolError> {
    let Some((frame, consumed)) = try_decode_frame(bytes)? else {
        let expected = if bytes.len() >= 4 {
            let body_len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
            4usize.saturating_add(body_len)
        } else {
            4
        };
        return Err(ProtocolError::TruncatedFrame {
            expected,
            actual: bytes.len(),
        });
    };

    if consumed != bytes.len() {
        return Err(ProtocolError::TrailingBytes {
            count: bytes.len() - consumed,
        });
    }
    Ok(frame)
}

/// Incrementally decode the next length-prefixed [`Frame`] from a streaming byte buffer.
///
/// Returns `Ok(None)` when more bytes are needed, or `Ok(Some((frame, bytes_consumed)))` on success.
pub fn try_decode_frame(bytes: &[u8]) -> Result<Option<(Frame, usize)>, ProtocolError> {
    if bytes.len() < 4 {
        return Ok(None);
    }
    let body_len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if body_len == 0 {
        return Err(ProtocolError::EmptyFrame);
    }
    if body_len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: body_len,
            max: MAX_FRAME_BYTES,
        });
    }

    let total_len = 4usize.saturating_add(body_len);
    if bytes.len() < total_len {
        return Ok(None);
    }

    let frame = decode_frame_body(&bytes[4..total_len])?;
    Ok(Some((frame, total_len)))
}

/// Decode a frame body `[u8 frame_type][payload]` whose 4-byte length prefix has already been read.
pub fn decode_frame_body(body: &[u8]) -> Result<Frame, ProtocolError> {
    if body.is_empty() {
        return Err(ProtocolError::EmptyFrame);
    }
    if body.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: body.len(),
            max: MAX_FRAME_BYTES,
        });
    }

    match body[0] {
        FRAME_TYPE_CONTROL => Ok(Frame::Control(body[1..].to_vec())),
        FRAME_TYPE_PTY_DATA => {
            if body.len() < 3 {
                return Err(ProtocolError::TruncatedFrame {
                    expected: 3,
                    actual: body.len(),
                });
            }
            let pane_id_len = u16::from_be_bytes([body[1], body[2]]) as usize;
            let payload_start = 3 + pane_id_len;
            if body.len() < payload_start {
                return Err(ProtocolError::TruncatedFrame {
                    expected: payload_start,
                    actual: body.len(),
                });
            }
            let pane_id = String::from_utf8(body[3..payload_start].to_vec())?;
            let data = body[payload_start..].to_vec();
            Ok(Frame::PtyData { pane_id, data })
        }
        other => Err(ProtocolError::UnknownFrameType(other)),
    }
}

/// Encode a [`ClientMessage`] into a framed `0x01` control wire packet.
pub fn encode_client_message(msg: &ClientMessage) -> Result<Vec<u8>, ProtocolError> {
    let frame = Frame::from_client_message(msg)?;
    encode_frame(&frame)
}

/// Decode a framed `0x01` control wire packet into a [`ClientMessage`].
pub fn decode_client_message(bytes: &[u8]) -> Result<ClientMessage, ProtocolError> {
    decode_frame(bytes)?.decode_client_message()
}

/// Encode a [`DaemonMessage`] into a framed `0x01` control wire packet.
pub fn encode_daemon_message(msg: &DaemonMessage) -> Result<Vec<u8>, ProtocolError> {
    let frame = Frame::from_daemon_message(msg)?;
    encode_frame(&frame)
}

/// Decode a framed `0x01` control wire packet into a [`DaemonMessage`].
pub fn decode_daemon_message(bytes: &[u8]) -> Result<DaemonMessage, ProtocolError> {
    decode_frame(bytes)?.decode_daemon_message()
}

/// Return the OS-standard local IPC endpoint name shared between `termond` and `termon`.
///
/// - Linux/Unix: `$XDG_RUNTIME_DIR/termond.sock` (fallback `/tmp/termond-<uid>.sock`)
/// - macOS: `$XDG_RUNTIME_DIR/termond.sock` (fallback `$TMPDIR/termond-<user>.sock`)
/// - Windows: `termond-<user>` (resolved by `interprocess` `GenericNamespaced` to `\\.\pipe\termond-<user>`)
pub fn default_ipc_endpoint_name() -> String {
    #[cfg(unix)]
    {
        use std::path::PathBuf;
        if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
            return PathBuf::from(runtime_dir)
                .join("termond.sock")
                .to_string_lossy()
                .into_owned();
        }

        #[cfg(target_os = "macos")]
        {
            let tmpdir = std::env::var_os("TMPDIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let user = current_user_token();
            tmpdir
                .join(format!("termond-{user}.sock"))
                .to_string_lossy()
                .into_owned()
        }

        #[cfg(not(target_os = "macos"))]
        {
            let uid_or_user = current_unix_uid()
                .map(|uid| uid.to_string())
                .unwrap_or_else(current_user_token);
            PathBuf::from("/tmp")
                .join(format!("termond-{uid_or_user}.sock"))
                .to_string_lossy()
                .into_owned()
        }
    }

    #[cfg(windows)]
    {
        let user = current_user_token();
        format!("termond-{user}")
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn current_unix_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = std::fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    std::env::var("UID")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
}

fn current_user_token() -> String {
    for key in ["USER", "USERNAME", "LOGNAME"] {
        if let Ok(val) = std::env::var(key) {
            let sanitized = sanitize_endpoint_component(&val);
            if !sanitized.is_empty() {
                return sanitized;
            }
        }
    }
    "user".to_string()
}

fn sanitize_endpoint_component(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}
