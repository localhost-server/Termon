import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

// ---------------------------------------------------------------------------
// Event constants & Tauri bridge payloads (mirrors src-tauri/src/lib.rs)
// ---------------------------------------------------------------------------

export const EVENT_PTY_DATA = "termon://pty-data" as const;
export const EVENT_DAEMON_EVENT = "termon://daemon-event" as const;
export const EVENT_FOCUS_SESSION = "termon://focus-session" as const;
export const EVENT_OPEN_NEW_TAB = "termon://open-new-tab" as const;
export const EVENT_ADOPT_SESSIONS = "termon://adopt-sessions" as const;
export const EVENT_DETACH_SESSIONS = "termon://detach-sessions" as const;
export const EVENT_TAB_DROP_PREVIEW = "termon://tab-drop-preview" as const;
export const EVENT_FILES_DROPPED = "termon://files-dropped" as const;

export interface WindowMode {
  label: string;
  incognito: boolean;
}

export interface WindowInfo {
  label: string;
  title: string;
  incognito: boolean;
  session_count: number;
  is_current: boolean;
  is_focused: boolean;
}

export interface LaunchOptions {
  cwd: string | null;
  command: string | null;
  incognito: boolean;
  new_window?: boolean;
  explicit_launch?: boolean;
  adopt_session_ids?: string[];
}

export interface DefaultTerminalStatus {
  is_default: boolean;
  summary: string;
  detail: string;
}

export interface PtyDataEvent {
  pane_id: string;
  data_b64: string;
}

export interface FocusSessionEvent {
  target_window?: string;
  session_id: string;
}

export interface OpenNewTabEvent {
  target_window?: string;
  cwd: string | null;
  command: string | null;
}

export interface AdoptSessionsEvent {
  target_window?: string;
  session_ids: string[];
  activate_session_id: string | null;
}

export interface DetachSessionsEvent {
  target_window?: string;
  session_ids: string[];
  close_if_empty: boolean;
  force_close_window: boolean;
}

export interface TabDropPreviewEvent {
  target_window?: string;
  active: boolean;
  tab_title: string | null;
}

export interface FilesDroppedEvent {
  target_window?: string;
  paths: string[];
}

export interface TabDropHoverTarget {
  label: string;
  title: string;
}

export interface CrossWindowDropResult {
  action: "merged" | "detached" | "none";
  target_label: string | null;
}

// ---------------------------------------------------------------------------
// Core config types (mirrors crates/termon-core/src/config.rs)
// ---------------------------------------------------------------------------

export type KeymapPreset = "browser" | "classic_terminal";
export type StartupMode = "fresh_tab" | "restore_last_session";

export interface SmartResumeRule {
  command: string;
  resume_command: string;
}

export interface ThemeConfig {
  preset: string;
  font_size: number;
  ui_transparency_pct: number;
  window_opacity_pct: number;
  sync_text_to_border: boolean;
  ui_border_hex: string | null;
  ui_text_hex: string | null;
  term_bg_hex: string | null;
  term_fg_hex: string | null;
  term_cursor_hex: string | null;
}

export interface Config {
  shell: string;
  keymap_preset: KeymapPreset;
  undo_grace_secs: number;
  retention_days: number;
  output_capture_cap_bytes: number;
  startup_mode: StartupMode;
  alt_screen_passthrough: boolean;
  shell_integration: boolean;
  smooth_scrolling?: boolean;
  smart_resume_rules: SmartResumeRule[];
  custom_keybindings: Record<string, string>;
  theme?: ThemeConfig;
}

// ---------------------------------------------------------------------------
// Layout types (mirrors crates/termon-core/src/layout.rs)
// ---------------------------------------------------------------------------

export type SplitDirection = "vertical" | "horizontal";

export type LayoutNode =
  | {
      type: "leaf";
      pane_id: string;
    }
  | {
      type: "split";
      direction: SplitDirection;
      ratio: number;
      first: LayoutNode;
      second: LayoutNode;
    };

// ---------------------------------------------------------------------------
// Smart Resume types (mirrors crates/termon-core/src/resume.rs)
// ---------------------------------------------------------------------------

export type ResumeKind = "relaunch" | "already_running";

export interface ResumeSuggestion {
  command: string;
  suggested_command: string;
  kind: ResumeKind;
}

// ---------------------------------------------------------------------------
// Database & History types (mirrors crates/termon-core/src/db.rs)
// ---------------------------------------------------------------------------

export type SessionState = "active" | "undo_grace" | "closed";
export type PaneState = "active" | "undo_grace" | "closed";
export type SessionEventType =
  | "pane_created"
  | "pane_split"
  | "pane_closed"
  | "pane_restored"
  | "session_closed"
  | "session_restored";
export type ClosedKind = "pane" | "session_batch";

export interface SessionRecord {
  id: string;
  title: string;
  layout: LayoutNode;
  focused_pane_id: string | null;
  opened_at: number;
  last_accessed_at: number;
  closed_at: number | null;
  state: SessionState;
}

export interface PaneRecord {
  id: string;
  session_id: string;
  parent_pane_id: string | null;
  split_direction: SplitDirection | null;
  split_ratio: number | null;
  shell: string;
  initial_cwd: string;
  last_cwd: string;
  opened_at: number;
  last_accessed_at: number;
  closed_at: number | null;
  state: PaneState;
  last_fg_cmd: string | null;
  last_fg_argv: string[] | null;
}

export interface SessionEventRecord {
  id: number;
  session_id: string;
  pane_id: string | null;
  event_type: SessionEventType;
  occurred_at: number;
  meta_json: string | null;
}

export interface ClosedStackEntry {
  id: number;
  kind: ClosedKind;
  target_ids: string[];
  closed_at: number;
  restored_at: number | null;
}

export interface FolderVisitRecord {
  id: number;
  pane_id: string;
  session_id: string;
  path: string;
  entered_at: number;
  left_at: number | null;
}

export interface CommandRecord {
  id: number;
  pane_id: string;
  session_id: string;
  cwd: string;
  command_text: string;
  started_at: number;
  ended_at: number | null;
  exit_code: number | null;
  was_fg_at_close: boolean;
  output_blob: number[] | null;
  output_truncated: boolean;
  scrollback_line_anchor: number | null;
}

export type HistoryStatusFilter = "all" | "open" | "closed" | "failed";

export interface HistoryFilter {
  query?: string | null;
  status?: HistoryStatusFilter;
  since_ts?: number | null;
  until_ts?: number | null;
  limit?: number | null;
}

export interface HistorySessionSummary {
  session: SessionRecord;
  total_pane_count: number;
  active_pane_count: number;
  closed_pane_count: number;
  command_count: number;
  failed_command_count: number;
  folder_trail: string[];
}

export interface SessionInspection {
  session: SessionRecord;
  panes: PaneRecord[];
  events: SessionEventRecord[];
  folder_visits: FolderVisitRecord[];
  commands: CommandRecord[];
}

// ---------------------------------------------------------------------------
// Daemon IPC protocol (mirrors crates/termon-core/src/protocol.rs)
// ---------------------------------------------------------------------------

export type DeleteHistoryTarget =
  | { target: "command"; command_id: number }
  | { target: "pane"; pane_id: string }
  | { target: "session"; session_id: string }
  | { target: "clear_since"; min_ts: number | null };

export type ClientRequest =
  | {
      type: "create_session";
      cwd?: string | null;
      shell?: string | null;
      incognito?: boolean;
      cols?: number;
      rows?: number;
    }
  | {
      type: "split_pane";
      session_id: string;
      target_pane_id: string;
      direction: SplitDirection;
      ratio?: number | null;
      cwd?: string | null;
      cols?: number;
      rows?: number;
    }
  | {
      type: "focus_pane";
      session_id: string;
      pane_id: string;
    }
  | {
      type: "resize_pty";
      pane_id: string;
      cols: number;
      rows: number;
    }
  | {
      type: "resize_split";
      session_id: string;
      first_pane_id: string;
      second_pane_id: string;
      ratio: number;
    }
  | {
      type: "close_pane";
      session_id: string;
      pane_id: string;
      force?: boolean;
    }
  | {
      type: "close_session";
      session_id: string;
      force?: boolean;
    }
  | {
      type: "close_window_batch";
      session_ids: string[];
    }
  | {
      type: "undo_close";
      stack_id?: number | null;
    }
  | {
      type: "kill_grace_pane";
      pane_id: string;
    }
  | {
      type: "list_history";
      filter?: HistoryFilter;
    }
  | {
      type: "inspect_session";
      session_id: string;
    }
  | {
      type: "delete_history";
      target: DeleteHistoryTarget;
    }
  | {
      type: "restore_session";
      session_id: string;
      cwd_override?: string | null;
      cols?: number;
      rows?: number;
    }
  | {
      type: "restore_pane";
      pane_id: string;
      cols?: number;
      rows?: number;
    }
  | {
      type: "restore_batch";
      stack_id?: number | null;
      session_ids?: string[];
      cols?: number;
      rows?: number;
    }
  | {
      type: "restore_crashed_sessions";
      session_ids?: string[];
      cols?: number;
      rows?: number;
    }
  | {
      type: "dismiss_crashed_sessions";
      session_ids?: string[];
    }
  | {
      type: "get_config";
    }
  | {
      type: "update_config";
      config: Config;
    }
  | {
      type: "attach_pane";
      pane_id: string;
      cols?: number | null;
      rows?: number | null;
    }
  | {
      type: "list_active_sessions";
    }
  | {
      type: "check_crashed_sessions";
    }
  | {
      type: "peek_closed_stack";
      limit?: number;
    };

export interface LivePaneInfo {
  pane_id: string;
  session_id: string;
  parent_pane_id: string | null;
  split_direction: SplitDirection | null;
  split_ratio: number | null;
  shell: string;
  cwd: string;
  title: string;
  alt_screen: boolean;
  in_undo_grace: boolean;
  active_fg_cmd: string | null;
}

export interface LiveSessionInfo {
  session: SessionRecord;
  panes: LivePaneInfo[];
  incognito: boolean;
}

export interface UndoGraceInfo {
  session_id: string;
  pane_id: string;
  command_name: string;
  expires_at_ms: number;
}

export interface RestoredPaneData {
  pane: LivePaneInfo;
  restored_scrollback: string | null;
  previous_commands: CommandRecord[];
  smart_resume: ResumeSuggestion | null;
  cwd_fallback_notice: string | null;
  reattached_live: boolean;
}

export interface RestoredSessionData {
  session: SessionRecord;
  panes: RestoredPaneData[];
  incognito: boolean;
}

export type DaemonResponse =
  | { type: "ack" }
  | { type: "error"; code: string; message: string }
  | { type: "session_created"; session: LiveSessionInfo }
  | {
      type: "pane_split";
      session_id: string;
      layout: LayoutNode;
      focused_pane_id: string;
      pane: LivePaneInfo;
    }
  | {
      type: "layout_updated";
      session_id: string;
      layout: LayoutNode;
      focused_pane_id: string | null;
    }
  | {
      type: "close_initiated";
      session_id: string;
      pane_id: string | null;
      session_closed: boolean;
      undo_grace: UndoGraceInfo | null;
      stack_entry: ClosedStackEntry | null;
    }
  | {
      type: "window_batch_closed";
      stack_entry: ClosedStackEntry | null;
    }
  | {
      type: "undo_restored";
      kind: ClosedKind | null;
      sessions: RestoredSessionData[];
      reattached_pane_ids: string[];
    }
  | {
      type: "sessions_restored";
      sessions: RestoredSessionData[];
    }
  | {
      type: "pane_attached";
      pane_id: string;
      cwd: string;
      title: string;
      alt_screen: boolean;
      scrollback_lines: string[];
    }
  | {
      type: "active_sessions";
      sessions: LiveSessionInfo[];
    }
  | {
      type: "history_list";
      sessions: HistorySessionSummary[];
    }
  | {
      type: "session_inspection";
      inspection: SessionInspection | null;
    }
  | {
      type: "crashed_sessions";
      sessions: SessionRecord[];
    }
  | {
      type: "closed_stack";
      entries: ClosedStackEntry[];
    }
  | {
      type: "config";
      config: Config;
    };

export type DaemonEvent =
  | {
      type: "pane_cwd_changed";
      session_id: string;
      pane_id: string;
      cwd: string;
      accessed_at: number;
    }
  | {
      type: "pane_title_changed";
      session_id: string;
      pane_id: string;
      title: string;
    }
  | {
      type: "command_started";
      session_id: string;
      pane_id: string;
      command: CommandRecord;
    }
  | {
      type: "command_finished";
      session_id: string;
      pane_id: string;
      command_id: number;
      ended_at: number;
      exit_code: number | null;
      output_preview: string | null;
      output_truncated: boolean;
    }
  | {
      type: "alt_screen_changed";
      session_id: string;
      pane_id: string;
      active: boolean;
    }
  | {
      type: "pane_foreground_changed";
      session_id: string;
      pane_id: string;
      active_fg_cmd: string | null;
    }
  | {
      type: "pane_exited";
      session_id: string;
      pane_id: string;
      exit_code: number | null;
    }
  | {
      type: "undo_grace_started";
      session_id: string;
      pane_id: string;
      command_name: string;
      expires_at_ms: number;
    }
  | {
      type: "undo_grace_expired";
      session_id: string;
      pane_id: string;
      killed: boolean;
    }
  | {
      type: "session_layout_updated";
      session_id: string;
      layout: LayoutNode;
      focused_pane_id: string | null;
    }
  | {
      type: "session_closed";
      session_id: string;
    }
  | {
      type: "history_changed";
    }
  | {
      type: "config_updated";
      config: Config;
    }
  | {
      type: "pty_output_lagged";
      skipped_frames: number;
    };

// ---------------------------------------------------------------------------
// Base64 helpers for binary PTY streaming
// ---------------------------------------------------------------------------

const textEncoder = new TextEncoder();

export function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

export function utf8ToBase64(text: string): string {
  return bytesToBase64(textEncoder.encode(text));
}

export function base64ToBytes(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

// ---------------------------------------------------------------------------
// Tauri IPC commands & typed RPC helpers
// ---------------------------------------------------------------------------

export class DaemonRpcError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(`${code}: ${message}`);
    this.name = "DaemonRpcError";
    this.code = code;
  }
}

export async function daemonRequest(request: ClientRequest): Promise<DaemonResponse> {
  return invoke<DaemonResponse>("daemon_request", { request });
}

async function expectResponse<T extends DaemonResponse["type"]>(
  request: ClientRequest,
  expectedType: T,
): Promise<Extract<DaemonResponse, { type: T }>> {
  const resp = await daemonRequest(request);
  if (resp.type === "error") {
    throw new DaemonRpcError(resp.code, resp.message);
  }
  if (resp.type !== expectedType) {
    throw new Error(`Unexpected daemon response: expected "${expectedType}", got "${resp.type}"`);
  }
  return resp as Extract<DaemonResponse, { type: T }>;
}

export async function ptyWriteBase64(paneId: string, dataB64: string): Promise<void> {
  await invoke<void>("pty_write", { paneId, dataB64 });
}

export async function ptyWrite(paneId: string, data: string | Uint8Array): Promise<void> {
  if (typeof data === "string") {
    if (data.length === 0) return;
    await ptyWriteBase64(paneId, utf8ToBase64(data));
    return;
  }
  if (data.byteLength === 0) return;
  await ptyWriteBase64(paneId, bytesToBase64(data));
}

export async function openNewWindow(
  incognito: boolean,
  cwd?: string | null,
): Promise<string> {
  return invoke<string>("open_new_window", { incognito, cwd: cwd ?? null });
}

export async function closeWindowIfOthersExist(): Promise<boolean> {
  if (!isTauriRuntime()) return false;
  return invoke<boolean>("close_window_if_others_exist");
}

export async function listWindows(): Promise<WindowInfo[]> {
  return invoke<WindowInfo[]>("list_windows");
}

export async function moveSessionToWindow(
  sessionId: string,
  targetWindowLabel: string,
): Promise<boolean> {
  return invoke<boolean>("move_session_to_window", { sessionId, targetWindowLabel });
}

export async function detachSessionToNewWindow(sessionId: string): Promise<string> {
  return invoke<string>("detach_session_to_new_window", { sessionId });
}

export async function mergeAllWindows(): Promise<number> {
  return invoke<number>("merge_all_windows");
}

export async function updateTabDragHover(
  tabTitle: string,
  clientX: number,
  clientY: number,
): Promise<TabDropHoverTarget | null> {
  return invoke<TabDropHoverTarget | null>("update_tab_drag_hover", {
    tabTitle,
    clientX,
    clientY,
  });
}

export async function clearTabDragHover(): Promise<void> {
  await invoke<void>("clear_tab_drag_hover");
}

export async function completeCrossWindowTabDrag(
  sessionId: string,
  canDetachNewWindow: boolean,
  clientX: number,
  clientY: number,
): Promise<CrossWindowDropResult> {
  return invoke<CrossWindowDropResult>("complete_cross_window_tab_drag", {
    sessionId,
    canDetachNewWindow,
    clientX,
    clientY,
  });
}

export async function openFolderInFileManager(path: string): Promise<void> {
  await invoke<void>("open_folder_in_file_manager", { path });
}

export async function openExternalUrl(url: string): Promise<void> {
  await invoke<void>("open_external_url", { url });
}

export async function openConfigFile(): Promise<void> {
  await invoke<void>("open_config_file");
}

export async function registerWindowSessions(
  windowLabel: string,
  sessionIds: string[],
  tabTitles?: string[],
): Promise<void> {
  await invoke<void>("register_window_sessions", {
    windowLabel,
    sessionIds,
    tabTitles: tabTitles ?? null,
  });
}

export async function focusWindowWithSession(sessionId: string): Promise<boolean> {
  return invoke<boolean>("focus_window_with_session", { sessionId });
}

export const focusOpenSession = focusWindowWithSession;

export async function getWindowMode(): Promise<WindowMode> {
  return invoke<WindowMode>("get_window_mode");
}

export async function getLaunchOptions(): Promise<LaunchOptions> {
  return invoke<LaunchOptions>("get_launch_options");
}

export async function getDefaultTerminalStatus(): Promise<DefaultTerminalStatus> {
  return invoke<DefaultTerminalStatus>("get_default_terminal_status");
}

export async function setAsDefaultTerminal(): Promise<DefaultTerminalStatus> {
  return invoke<DefaultTerminalStatus>("set_as_default_terminal");
}

function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    Boolean((window as unknown as Record<string, unknown>).__TAURI_INTERNALS__)
  );
}

export async function readClipboardText(): Promise<string> {
  if (isTauriRuntime()) {
    try {
      const text = await invoke<string>("plugin:clipboard-manager|read_text");
      return typeof text === "string" ? text : "";
    } catch {
      // Native clipboard returns an error when clipboard holds non-text data (e.g. image/png)
      return "";
    }
  }
  if (typeof navigator !== "undefined" && navigator.clipboard?.readText) {
    try {
      return await navigator.clipboard.readText();
    } catch {
      return "";
    }
  }
  return "";
}

export async function clipboardHasImage(): Promise<boolean> {
  if (isTauriRuntime()) {
    try {
      return Boolean(await invoke<boolean>("clipboard_has_image"));
    } catch {
      return false;
    }
  }
  if (typeof navigator !== "undefined" && typeof navigator.clipboard?.read === "function") {
    try {
      const items = await navigator.clipboard.read();
      return items.some((item) => item.types.some((t) => t.startsWith("image/")));
    } catch {
      return false;
    }
  }
  return false;
}

export async function writeClipboardText(text: string): Promise<void> {
  if (isTauriRuntime()) {
    try {
      await invoke("plugin:clipboard-manager|write_text", { text });
      return;
    } catch {
      // Fall back to navigator.clipboard below
    }
  }
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
  }
}

export async function createSession(params: {
  cwd?: string | null;
  shell?: string | null;
  incognito?: boolean;
  cols?: number;
  rows?: number;
} = {}): Promise<LiveSessionInfo> {
  const resp = await expectResponse(
    {
      type: "create_session",
      cwd: params.cwd ?? null,
      shell: params.shell ?? null,
      incognito: params.incognito ?? false,
      cols: params.cols,
      rows: params.rows,
    },
    "session_created",
  );
  return resp.session;
}

export async function splitPane(params: {
  session_id: string;
  target_pane_id: string;
  direction: SplitDirection;
  ratio?: number | null;
  cwd?: string | null;
  incognito?: boolean;
  cols?: number;
  rows?: number;
}): Promise<Extract<DaemonResponse, { type: "pane_split" }>> {
  return expectResponse(
    {
      type: "split_pane",
      session_id: params.session_id,
      target_pane_id: params.target_pane_id,
      direction: params.direction,
      ratio: params.ratio ?? null,
      cwd: params.cwd ?? null,
      cols: params.cols,
      rows: params.rows,
    },
    "pane_split",
  );
}

export async function focusPane(
  sessionId: string,
  paneId: string,
): Promise<Extract<DaemonResponse, { type: "layout_updated" }>> {
  return expectResponse(
    { type: "focus_pane", session_id: sessionId, pane_id: paneId },
    "layout_updated",
  );
}

export async function resizePty(paneId: string, cols: number, rows: number): Promise<void> {
  await expectResponse({ type: "resize_pty", pane_id: paneId, cols, rows }, "ack");
}

export async function resizeSplit(
  sessionId: string,
  firstPaneId: string,
  secondPaneId: string,
  ratio: number,
): Promise<Extract<DaemonResponse, { type: "layout_updated" }>> {
  return expectResponse(
    {
      type: "resize_split",
      session_id: sessionId,
      first_pane_id: firstPaneId,
      second_pane_id: secondPaneId,
      ratio,
    },
    "layout_updated",
  );
}

export async function closePane(
  sessionId: string,
  paneId: string,
  force = false,
): Promise<Extract<DaemonResponse, { type: "close_initiated" }>> {
  return expectResponse(
    { type: "close_pane", session_id: sessionId, pane_id: paneId, force },
    "close_initiated",
  );
}

export async function closeSession(
  sessionId: string,
  force = false,
): Promise<Extract<DaemonResponse, { type: "close_initiated" }>> {
  return expectResponse(
    { type: "close_session", session_id: sessionId, force },
    "close_initiated",
  );
}

export async function closeWindowBatch(
  sessionIds: string[],
): Promise<ClosedStackEntry | null> {
  const resp = await expectResponse(
    { type: "close_window_batch", session_ids: sessionIds },
    "window_batch_closed",
  );
  return resp.stack_entry;
}

export async function undoClose(
  stackId: number | null = null,
): Promise<Extract<DaemonResponse, { type: "undo_restored" }>> {
  return expectResponse({ type: "undo_close", stack_id: stackId }, "undo_restored");
}

export async function killGracePane(paneId: string): Promise<void> {
  await expectResponse({ type: "kill_grace_pane", pane_id: paneId }, "ack");
}

export async function listHistory(
  filter: HistoryFilter = {},
): Promise<HistorySessionSummary[]> {
  const resp = await expectResponse({ type: "list_history", filter }, "history_list");
  return resp.sessions;
}

export async function inspectSession(
  sessionId: string,
): Promise<SessionInspection | null> {
  const resp = await expectResponse(
    { type: "inspect_session", session_id: sessionId },
    "session_inspection",
  );
  return resp.inspection;
}

export async function deleteHistory(target: DeleteHistoryTarget): Promise<void> {
  await expectResponse({ type: "delete_history", target }, "ack");
}

export async function restoreSession(params: {
  session_id: string;
  cwd_override?: string | null;
  cols?: number;
  rows?: number;
}): Promise<RestoredSessionData[]> {
  const resp = await expectResponse(
    {
      type: "restore_session",
      session_id: params.session_id,
      cwd_override: params.cwd_override ?? null,
      cols: params.cols,
      rows: params.rows,
    },
    "sessions_restored",
  );
  return resp.sessions;
}

export async function restorePane(params: {
  pane_id: string;
  cols?: number;
  rows?: number;
}): Promise<RestoredSessionData[]> {
  const resp = await expectResponse(
    {
      type: "restore_pane",
      pane_id: params.pane_id,
      cols: params.cols,
      rows: params.rows,
    },
    "sessions_restored",
  );
  return resp.sessions;
}

export async function restoreBatch(params: {
  stack_id?: number | null;
  session_ids?: string[];
  cols?: number;
  rows?: number;
}): Promise<RestoredSessionData[]> {
  const resp = await expectResponse(
    {
      type: "restore_batch",
      stack_id: params.stack_id ?? null,
      session_ids: params.session_ids ?? [],
      cols: params.cols,
      rows: params.rows,
    },
    "sessions_restored",
  );
  return resp.sessions;
}

export async function restoreCrashedSessions(params: {
  session_ids?: string[];
  cols?: number;
  rows?: number;
} = {}): Promise<RestoredSessionData[]> {
  const resp = await expectResponse(
    {
      type: "restore_crashed_sessions",
      session_ids: params.session_ids ?? [],
      cols: params.cols,
      rows: params.rows,
    },
    "sessions_restored",
  );
  return resp.sessions;
}

export async function dismissCrashedSessions(sessionIds: string[] = []): Promise<void> {
  await expectResponse(
    {
      type: "dismiss_crashed_sessions",
      session_ids: sessionIds,
    },
    "ack",
  );
}

export async function getConfig(): Promise<Config> {
  const resp = await expectResponse({ type: "get_config" }, "config");
  return resp.config;
}

export async function updateConfig(config: Config): Promise<Config> {
  const resp = await expectResponse({ type: "update_config", config }, "config");
  return resp.config;
}

export async function attachPane(
  paneId: string,
  cols?: number,
  rows?: number,
): Promise<Extract<DaemonResponse, { type: "pane_attached" }>> {
  return expectResponse(
    { type: "attach_pane", pane_id: paneId, cols: cols ?? null, rows: rows ?? null },
    "pane_attached",
  );
}

export async function listActiveSessions(): Promise<LiveSessionInfo[]> {
  const resp = await expectResponse({ type: "list_active_sessions" }, "active_sessions");
  return resp.sessions;
}

export async function checkCrashedSessions(): Promise<SessionRecord[]> {
  const resp = await expectResponse({ type: "check_crashed_sessions" }, "crashed_sessions");
  return resp.sessions;
}

export async function peekClosedStack(limit = 20): Promise<ClosedStackEntry[]> {
  const resp = await expectResponse({ type: "peek_closed_stack", limit }, "closed_stack");
  return resp.entries;
}

// ---------------------------------------------------------------------------
// Event listeners
// ---------------------------------------------------------------------------

export function onPtyData(handler: (event: PtyDataEvent) => void): Promise<UnlistenFn> {
  return listen<PtyDataEvent>(EVENT_PTY_DATA, (event) => handler(event.payload));
}

export function onDaemonEvent(handler: (event: DaemonEvent) => void): Promise<UnlistenFn> {
  return listen<DaemonEvent>(EVENT_DAEMON_EVENT, (event) => handler(event.payload));
}

function listenWindowEvent<T>(
  eventName: string,
  handler: (event: T) => void,
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    try {
      return getCurrentWindow().listen<T>(eventName, (event) => handler(event.payload));
    } catch {
      // Fall back to global listen below
    }
  }
  return listen<T>(eventName, (event) => handler(event.payload));
}

export function onFocusSession(handler: (event: FocusSessionEvent) => void): Promise<UnlistenFn> {
  return listenWindowEvent<FocusSessionEvent>(EVENT_FOCUS_SESSION, handler);
}

export function onOpenNewTab(handler: (event: OpenNewTabEvent) => void): Promise<UnlistenFn> {
  return listenWindowEvent<OpenNewTabEvent>(EVENT_OPEN_NEW_TAB, handler);
}

export function onAdoptSessions(
  handler: (event: AdoptSessionsEvent) => void,
): Promise<UnlistenFn> {
  return listenWindowEvent<AdoptSessionsEvent>(EVENT_ADOPT_SESSIONS, handler);
}

export function onDetachSessions(
  handler: (event: DetachSessionsEvent) => void,
): Promise<UnlistenFn> {
  return listenWindowEvent<DetachSessionsEvent>(EVENT_DETACH_SESSIONS, handler);
}

export function onTabDropPreview(
  handler: (event: TabDropPreviewEvent) => void,
): Promise<UnlistenFn> {
  return listenWindowEvent<TabDropPreviewEvent>(EVENT_TAB_DROP_PREVIEW, handler);
}

export function onFilesDropped(
  handler: (event: FilesDroppedEvent) => void,
): Promise<UnlistenFn> {
  return listenWindowEvent<FilesDroppedEvent>(EVENT_FILES_DROPPED, handler);
}

export const ipc = {
  daemonRequest,
  ptyWrite,
  ptyWriteBase64,
  openNewWindow,
  closeWindowIfOthersExist,
  listWindows,
  moveSessionToWindow,
  detachSessionToNewWindow,
  mergeAllWindows,
  updateTabDragHover,
  clearTabDragHover,
  completeCrossWindowTabDrag,
  openFolderInFileManager,
  openExternalUrl,
  openConfigFile,
  registerWindowSessions,
  focusWindowWithSession,
  focusOpenSession,
  getWindowMode,
  getLaunchOptions,
  getDefaultTerminalStatus,
  setAsDefaultTerminal,
  readClipboardText,
  clipboardHasImage,
  writeClipboardText,
  createSession,
  splitPane,
  focusPane,
  resizePty,
  resizeSplit,
  closePane,
  closeSession,
  closeWindowBatch,
  undoClose,
  killGracePane,
  listHistory,
  inspectSession,
  deleteHistory,
  restoreSession,
  restorePane,
  restoreBatch,
  restoreCrashedSessions,
  dismissCrashedSessions,
  getConfig,
  updateConfig,
  attachPane,
  listActiveSessions,
  checkCrashedSessions,
  peekClosedStack,
  onPtyData,
  onDaemonEvent,
  onFocusSession,
  onOpenNewTab,
  onAdoptSessions,
  onDetachSessions,
  onTabDropPreview,
  onFilesDropped,
};
