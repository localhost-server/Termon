import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import {
  CommandLogSidebar,
  type CommandLogItem,
} from "./components/CommandLogSidebar";
import { ConfirmCloseModal } from "./components/ConfirmCloseModal";
import { ContextMenu, shouldOpenContextMenu } from "./components/ContextMenu";
import { HistoryTab } from "./components/HistoryTab";
import { SettingsTab } from "./components/SettingsTab";
import { SplitContainer } from "./components/SplitContainer";
import {
  HISTORY_TAB_ID,
  SETTINGS_TAB_ID,
  TabBar,
  type TabItem,
} from "./components/TabBar";
import {
  sanitizeRestoredScrollback,
  TerminalPane,
  type TerminalPaneHandle,
} from "./components/TerminalPane";
import {
  base64ToBytes,
  DaemonRpcError,
  ipc,
  type ClosedStackEntry,
  type Config,
  type CrossWindowDropResult,
  type DaemonEvent,
  type LayoutNode,
  type LivePaneInfo,
  type LiveSessionInfo,
  type PaneRecord,
  type RestoredPaneData,
  type RestoredSessionData,
  type ResumeSuggestion,
  type SessionRecord,
  type SplitDirection,
  type TabDropHoverTarget,
  type WindowInfo,
} from "./lib/ipc";
import {
  containsPane,
  countPanes,
  findAdjacentPane,
  getFirstLeafPaneId,
  getLeafPaneIds,
} from "./lib/layoutUtils";
import { detectIsMac, resolveShortcut, type ShortcutAction } from "./lib/shortcuts";
import {
  applyThemeToDocument,
  DEFAULT_THEME_CONFIG,
  normalizeThemeConfig,
  resolveTheme,
} from "./lib/themes";

// ---------------------------------------------------------------------------
// Local workspace state models
// ---------------------------------------------------------------------------

interface PaneState {
  paneId: string;
  sessionId: string;
  parentPaneId: string | null;
  splitDirection: SplitDirection | null;
  splitRatio: number | null;
  shell: string;
  cwd: string;
  title: string;
  altScreen: boolean;
  inUndoGrace: boolean;
  activeFgCmd: string | null;
  restoredScrollback: string | null;
  liveReattach?: boolean;
  cwdFallbackNotice: string | null;
  smartResume: ResumeSuggestion | null;
  commands: CommandLogItem[];
  previousSessionCount: number;
}

interface OpenSession {
  sessionId: string;
  title: string;
  layout: LayoutNode;
  focusedPaneId: string;
  zoomedPaneId: string | null;
  openedAt: number;
  lastAccessedAt: number;
  incognito: boolean;
  panes: Record<string, PaneState>;
}

interface ContextMenuState {
  open: boolean;
  x: number;
  y: number;
  sessionId: string | null;
  paneId: string | null;
  hasSelection: boolean;
}

interface InspectTarget {
  sessionId: string;
  paneId: string | null;
}

const DEFAULT_CONFIG: Config = {
  shell: "/bin/bash",
  keymap_preset: "browser",
  undo_grace_secs: 20,
  retention_days: 90,
  output_capture_cap_bytes: 65_536,
  startup_mode: "fresh_tab",
  alt_screen_passthrough: false,
  shell_integration: true,
  smooth_scrolling: true,
  smart_resume_rules: [],
  custom_keybindings: {},
  theme: { ...DEFAULT_THEME_CONFIG },
};

const MAX_PENDING_PTY_CHUNKS = 64;
const textEncoder = new TextEncoder();

function parseIncognitoFromUrl(): boolean {
  if (typeof window === "undefined") return false;
  const params = new URLSearchParams(window.location.search);
  const raw = params.get("incognito");
  if (!raw) return false;
  const lower = raw.toLowerCase();
  return lower === "1" || lower === "true" || lower === "yes";
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
    return true;
  }
  return target.isContentEditable;
}

function basenameOfPath(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  if (!trimmed) return path || "shell";
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

function reconcileTabOrder(
  currentOrder: string[],
  sessionIds: string[],
  historyOpen: boolean,
  settingsOpen: boolean,
): string[] {
  const validIds = new Set<string>(sessionIds);
  if (historyOpen) validIds.add(HISTORY_TAB_ID);
  if (settingsOpen) validIds.add(SETTINGS_TAB_ID);

  const next: string[] = [];
  const seen = new Set<string>();
  for (const id of currentOrder) {
    if (validIds.has(id) && !seen.has(id)) {
      next.push(id);
      seen.add(id);
    }
  }
  for (const sid of sessionIds) {
    if (!seen.has(sid)) {
      next.push(sid);
      seen.add(sid);
    }
  }
  if (historyOpen && !seen.has(HISTORY_TAB_ID)) {
    next.push(HISTORY_TAB_ID);
    seen.add(HISTORY_TAB_ID);
  }
  if (settingsOpen && !seen.has(SETTINGS_TAB_ID)) {
    next.push(SETTINGS_TAB_ID);
    seen.add(SETTINGS_TAB_ID);
  }
  return next;
}

function paneStateFromLive(pane: LivePaneInfo): PaneState {
  return {
    paneId: pane.pane_id,
    sessionId: pane.session_id,
    parentPaneId: pane.parent_pane_id,
    splitDirection: pane.split_direction,
    splitRatio: pane.split_ratio,
    shell: pane.shell,
    cwd: pane.cwd,
    title: pane.title,
    altScreen: pane.alt_screen,
    inUndoGrace: pane.in_undo_grace,
    activeFgCmd: pane.active_fg_cmd,
    restoredScrollback: null,
    liveReattach: false,
    cwdFallbackNotice: null,
    smartResume: null,
    commands: [],
    previousSessionCount: 0,
  };
}

function isAutoResumeAiSuggestion(suggestion: ResumeSuggestion | null | undefined): boolean {
  if (!suggestion || suggestion.kind !== "relaunch") return false;
  if (suggestion.command !== "agy" && suggestion.command !== "claude") return false;
  return /(?:^|\s)(?:--resume|--conversation|--continue|-r|-c)(?:\s|=|$)/.test(
    suggestion.suggested_command,
  );
}

function paneStateFromRestored(rp: RestoredPaneData): PaneState {
  const previousCommands: CommandLogItem[] = rp.previous_commands.map((cmd) => ({
    ...cmd,
    isPreviousSession: true,
  }));
  const autoResumingAi = !rp.reattached_live && isAutoResumeAiSuggestion(rp.smart_resume);
  return {
    ...paneStateFromLive(rp.pane),
    // When auto-resuming an interactive AI TUI (agy/claude), skip replaying old broken alt-screen
    // scrollback above it — the resumed CLI renders the full conversation cleanly on its own.
    restoredScrollback: autoResumingAi ? null : rp.restored_scrollback,
    liveReattach: Boolean(rp.reattached_live),
    cwdFallbackNotice: rp.cwd_fallback_notice,
    smartResume: autoResumingAi ? null : rp.smart_resume,
    commands: previousCommands,
    previousSessionCount: previousCommands.length,
  };
}

/**
 * Shell-quote OS file paths dropped onto a Termon window (e.g. images dragged into `agy` / `claude`).
 */
export function formatDroppedPathsForShell(paths: string[]): string {
  const safeRe = /^[A-Za-z0-9_./:@%+,-]+$/;
  const quoted = paths
    .map((raw) => raw.replace(/[\r\n\0]/g, "").trim())
    .filter((p) => p.length > 0)
    .map((p) => (safeRe.test(p) ? p : `'${p.replace(/'/g, "'\\''")}'`));
  return quoted.length > 0 ? `${quoted.join(" ")} ` : "";
}

function openSessionFromLive(live: LiveSessionInfo): OpenSession {
  const panes: Record<string, PaneState> = {};
  for (const pane of live.panes) {
    panes[pane.pane_id] = paneStateFromLive(pane);
  }
  const focusedPaneId =
    live.session.focused_pane_id ??
    live.panes[0]?.pane_id ??
    getFirstLeafPaneId(live.session.layout);
  return {
    sessionId: live.session.id,
    title: live.session.title,
    layout: live.session.layout,
    focusedPaneId,
    zoomedPaneId: null,
    openedAt: live.session.opened_at,
    lastAccessedAt: live.session.last_accessed_at,
    incognito: live.incognito,
    panes,
  };
}

function openSessionFromRestored(restored: RestoredSessionData): OpenSession {
  const panes: Record<string, PaneState> = {};
  for (const rp of restored.panes) {
    panes[rp.pane.pane_id] = paneStateFromRestored(rp);
  }
  const focusedPaneId =
    restored.session.focused_pane_id ??
    restored.panes[0]?.pane.pane_id ??
    getFirstLeafPaneId(restored.session.layout);
  return {
    sessionId: restored.session.id,
    title: restored.session.title,
    layout: restored.session.layout,
    focusedPaneId,
    zoomedPaneId: null,
    openedAt: restored.session.opened_at,
    lastAccessedAt: restored.session.last_accessed_at,
    incognito: restored.incognito,
    panes,
  };
}

function mergeRestoredIntoSessions(
  prev: OpenSession[],
  restoredList: RestoredSessionData[],
): OpenSession[] {
  if (restoredList.length === 0) return prev;
  const next = [...prev];

  for (const restored of restoredList) {
    const incoming = openSessionFromRestored(restored);
    const existingIdx = next.findIndex((s) => s.sessionId === incoming.sessionId);
    if (existingIdx === -1) {
      next.push(incoming);
    } else {
      const existing = next[existingIdx];
      const mergedPanes: Record<string, PaneState> = { ...existing.panes };
      for (const [paneId, pane] of Object.entries(incoming.panes)) {
        const prevPane = existing.panes[paneId];
        if (prevPane) {
          mergedPanes[paneId] = {
            ...prevPane,
            cwd: pane.cwd || prevPane.cwd,
            title: pane.title || prevPane.title,
            altScreen: pane.altScreen,
            inUndoGrace: pane.inUndoGrace,
            activeFgCmd: pane.activeFgCmd,
            restoredScrollback: pane.restoredScrollback ?? prevPane.restoredScrollback,
            cwdFallbackNotice: pane.cwdFallbackNotice ?? prevPane.cwdFallbackNotice,
            smartResume: pane.smartResume ?? prevPane.smartResume,
          };
        } else {
          mergedPanes[paneId] = pane;
        }
      }
      // Keep only panes present in the updated layout
      const leafIds = new Set(getLeafPaneIds(incoming.layout));
      for (const key of Object.keys(mergedPanes)) {
        if (!leafIds.has(key)) {
          delete mergedPanes[key];
        }
      }

      next[existingIdx] = {
        ...existing,
        title: incoming.title || existing.title,
        layout: incoming.layout,
        focusedPaneId: leafIds.has(incoming.focusedPaneId)
          ? incoming.focusedPaneId
          : getFirstLeafPaneId(incoming.layout),
        zoomedPaneId:
          existing.zoomedPaneId && leafIds.has(existing.zoomedPaneId)
            ? existing.zoomedPaneId
            : null,
        lastAccessedAt: Math.max(existing.lastAccessedAt, incoming.lastAccessedAt),
        panes: mergedPanes,
      };
    }
  }

  return next;
}

function isNotFoundError(err: unknown): boolean {
  if (err instanceof DaemonRpcError) {
    return err.code === "not_found";
  }
  return (
    typeof err === "object" &&
    err !== null &&
    "code" in err &&
    (err as { code?: unknown }).code === "not_found"
  );
}

function removePaneFromLayout(node: LayoutNode, paneId: string): LayoutNode | null {
  if (node.type === "leaf") {
    return node.pane_id === paneId ? null : node;
  }
  const nextFirst = removePaneFromLayout(node.first, paneId);
  const nextSecond = removePaneFromLayout(node.second, paneId);
  if (!nextFirst && !nextSecond) return null;
  if (!nextFirst) return nextSecond;
  if (!nextSecond) return nextFirst;
  if (nextFirst === node.first && nextSecond === node.second) return node;
  return {
    ...node,
    first: nextFirst,
    second: nextSecond,
  };
}

function isLiveRunningCommand(cmd: CommandLogItem): boolean {
  return (
    !cmd.isPreviousSession &&
    !cmd.was_fg_at_close &&
    cmd.ended_at === null &&
    cmd.exit_code === null
  );
}

function paneHasActiveProcess(pane: PaneState): boolean {
  if (pane.activeFgCmd && pane.activeFgCmd.trim().length > 0) {
    return true;
  }
  return pane.commands.some(isLiveRunningCommand);
}

function collectActiveCommands(sessions: OpenSession[]): {
  activeSessionCount: number;
  activeCommands: string[];
} {
  let activeSessionCount = 0;
  const activeCommands: string[] = [];

  for (const session of sessions) {
    let sessionActive = false;
    for (const pane of Object.values(session.panes)) {
      if (pane.activeFgCmd && pane.activeFgCmd.trim().length > 0) {
        sessionActive = true;
        activeCommands.push(pane.activeFgCmd.trim());
        continue;
      }
      const running = pane.commands.find(isLiveRunningCommand);
      if (running) {
        sessionActive = true;
        activeCommands.push(running.command_text);
      }
    }
    if (sessionActive) {
      activeSessionCount += 1;
    }
  }

  return { activeSessionCount, activeCommands };
}

export function App() {
  const [windowLabel, setWindowLabel] = useState<string>("main");
  const [incognito, setIncognito] = useState<boolean>(() => parseIncognitoFromUrl());
  const [config, setConfig] = useState<Config>(DEFAULT_CONFIG);
  const [initialized, setInitialized] = useState<boolean>(false);

  const [sessions, setSessions] = useState<OpenSession[]>([]);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [crashedSessions, setCrashedSessions] = useState<SessionRecord[]>([]);
  const [closedStack, setClosedStack] = useState<ClosedStackEntry[]>([]);

  const [historyTabOpen, setHistoryTabOpen] = useState<boolean>(false);
  const [historyTabActive, setHistoryTabActive] = useState<boolean>(false);
  const [historyRefreshTick, setHistoryRefreshTick] = useState<number>(0);
  const [inspectTarget, setInspectTarget] = useState<(InspectTarget & { seq: number }) | null>(
    null,
  );

  const [commandLogOpenBySession, setCommandLogOpenBySession] = useState<
    Record<string, boolean>
  >({});
  const [settingsTabOpen, setSettingsTabOpen] = useState<boolean>(false);
  const [settingsTabActive, setSettingsTabActive] = useState<boolean>(false);
  const [tabOrder, setTabOrder] = useState<string[]>([]);
  const [confirmCloseOpen, setConfirmCloseOpen] = useState<boolean>(false);
  const [externalDropPreview, setExternalDropPreview] = useState<{
    active: boolean;
    tabTitle: string | null;
  } | null>(null);

  const [findBarOpen, setFindBarOpen] = useState<boolean>(false);
  const [findQuery, setFindQuery] = useState<string>("");
  const [findNotFound, setFindNotFound] = useState<boolean>(false);

  const [contextMenu, setContextMenu] = useState<ContextMenuState>({
    open: false,
    x: 0,
    y: 0,
    sessionId: null,
    paneId: null,
    hasSelection: false,
  });

  const findInputRef = useRef<HTMLInputElement | null>(null);
  const paneHandlesRef = useRef<Map<string, TerminalPaneHandle>>(new Map());
  const ptySubscribersRef = useRef<Map<string, Set<(bytes: Uint8Array) => void>>>(new Map());
  const pendingPtyBuffersRef = useRef<Map<string, Uint8Array[]>>(new Map());
  const inFlightSpawnsRef = useRef<number>(0);
  const autoResumedPanesRef = useRef<Set<string>>(new Set());
  const autoResumeTimersRef = useRef<number[]>([]);
  const unclaimedPtyTimersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  const closingWindowRef = useRef<boolean>(false);
  const hasHadAnyTabRef = useRef<boolean>(false);
  const handleNewTabRef = useRef<
    (explicitCwd?: string | null, launchCommand?: string | null) => Promise<void>
  >(async () => {});

  // Refs synced with latest state for stable event & keyboard handlers
  const sessionsRef = useRef(sessions);
  const activeSessionIdRef = useRef(activeSessionId);
  const windowLabelRef = useRef(windowLabel);
  windowLabelRef.current = windowLabel;
  const incognitoRef = useRef(incognito);
  incognitoRef.current = incognito;
  const configRef = useRef(config);
  configRef.current = config;
  const historyTabOpenRef = useRef(historyTabOpen);
  historyTabOpenRef.current = historyTabOpen;
  const historyTabActiveRef = useRef(historyTabActive);
  historyTabActiveRef.current = historyTabActive;
  const settingsTabOpenRef = useRef(settingsTabOpen);
  settingsTabOpenRef.current = settingsTabOpen;
  const settingsTabActiveRef = useRef(settingsTabActive);
  settingsTabActiveRef.current = settingsTabActive;
  const tabOrderRef = useRef(tabOrder);
  tabOrderRef.current = tabOrder;
  const lagResyncInFlightRef = useRef(false);
  const lagResyncQueuedRef = useRef(false);

  const resolvedTheme = useMemo(() => resolveTheme(config.theme), [config.theme]);

  useEffect(() => {
    applyThemeToDocument(config.theme);
  }, [config.theme]);

  // Browser-style behavior: when all tabs (terminal, History, Settings) are closed in a window
  // while at least one other Termon window is open, automatically close this empty window.
  // When only 1 window remains, keep it open and display "No open terminal sessions. / New Tab".
  useEffect(() => {
    if (sessions.length > 0 || historyTabOpen || settingsTabOpen) {
      hasHadAnyTabRef.current = true;
      return;
    }
    if (
      !initialized ||
      !hasHadAnyTabRef.current ||
      closingWindowRef.current ||
      inFlightSpawnsRef.current > 0
    ) {
      return;
    }
    let cancelled = false;
    void ipc
      .closeWindowIfOthersExist()
      .then((closed) => {
        if (!cancelled && closed) {
          closingWindowRef.current = true;
        }
      })
      .catch(() => {
        // Keep window open showing empty state if close fails
      });
    return () => {
      cancelled = true;
    };
  }, [initialized, sessions.length, historyTabOpen, settingsTabOpen]);

  const bumpHistoryRefresh = useCallback(() => {
    if (!incognitoRef.current) {
      setHistoryRefreshTick((n) => n + 1);
    }
  }, []);

  const updateActiveSessionId = useCallback((nextId: string | null) => {
    activeSessionIdRef.current = nextId;
    setActiveSessionId(nextId);
  }, []);

  const updateTabOrder = useCallback((nextOrder: string[]) => {
    tabOrderRef.current = nextOrder;
    setTabOrder(nextOrder);
  }, []);

  const applySessionsUpdate = useCallback(
    (updater: (prev: OpenSession[]) => OpenSession[]): OpenSession[] => {
      const next = updater(sessionsRef.current);
      sessionsRef.current = next;
      setSessions(next);
      if (autoResumedPanesRef.current.size > 0) {
        const livePaneIds = new Set<string>();
        for (const sess of next) {
          for (const pid of Object.keys(sess.panes)) {
            livePaneIds.add(pid);
          }
        }
        for (const pid of autoResumedPanesRef.current) {
          if (!livePaneIds.has(pid)) {
            autoResumedPanesRef.current.delete(pid);
          }
        }
      }
      const nextSessionIds = new Set(next.map((s) => s.sessionId));
      setCommandLogOpenBySession((prevMap) => {
        let changed = false;
        for (const sid of Object.keys(prevMap)) {
          if (!nextSessionIds.has(sid)) {
            changed = true;
            break;
          }
        }
        if (!changed) return prevMap;
        const cleaned: Record<string, boolean> = {};
        for (const [sid, isOpen] of Object.entries(prevMap)) {
          if (nextSessionIds.has(sid) && isOpen) {
            cleaned[sid] = true;
          }
        }
        return cleaned;
      });
      const nextOrder = reconcileTabOrder(
        tabOrderRef.current,
        next.map((s) => s.sessionId),
        historyTabOpenRef.current,
        settingsTabOpenRef.current,
      );
      updateTabOrder(nextOrder);
      return next;
    },
    [updateTabOrder],
  );

  // -------------------------------------------------------------------------
  // PTY binary stream routing
  // -------------------------------------------------------------------------

  const subscribePtyData = useCallback(
    (paneId: string, listener: (bytes: Uint8Array) => void) => {
      let subs = ptySubscribersRef.current.get(paneId);
      if (!subs) {
        subs = new Set();
        ptySubscribersRef.current.set(paneId, subs);
      }
      subs.add(listener);

      const unclaimedTimer = unclaimedPtyTimersRef.current.get(paneId);
      if (unclaimedTimer) {
        clearTimeout(unclaimedTimer);
        unclaimedPtyTimersRef.current.delete(paneId);
      }

      const pending = pendingPtyBuffersRef.current.get(paneId);
      if (pending && pending.length > 0) {
        pendingPtyBuffersRef.current.delete(paneId);
        for (const chunk of pending) {
          listener(chunk);
        }
      }

      return () => {
        const set = ptySubscribersRef.current.get(paneId);
        if (set) {
          set.delete(listener);
          if (set.size === 0) {
            ptySubscribersRef.current.delete(paneId);
          }
        }
      };
    },
    [],
  );

  const registerPaneHandle = useCallback(
    (paneId: string, handle: TerminalPaneHandle | null) => {
      if (handle) {
        paneHandlesRef.current.set(paneId, handle);
      } else {
        paneHandlesRef.current.delete(paneId);
      }
    },
    [],
  );

  // -------------------------------------------------------------------------
  // Helpers for daemon state synchronization
  // -------------------------------------------------------------------------

  const refreshClosedStack = useCallback(async () => {
    if (incognitoRef.current) return;
    try {
      const entries = await ipc.peekClosedStack(20);
      setClosedStack(entries);
    } catch {
      // Ignore transient daemon error
    }
  }, []);

  const scheduleAltScreenRedraw = useCallback((paneId: string) => {
    window.setTimeout(() => {
      const liveHandle = paneHandlesRef.current.get(paneId);
      const size = liveHandle?.fit();
      if (size && size.cols > 2 && size.rows > 0) {
        void ipc
          .resizePty(paneId, size.cols - 1, size.rows)
          .then(() => ipc.resizePty(paneId, size.cols, size.rows))
          .catch(() => {});
      }
    }, 40);
  }, []);

  const reattachLivePanesScrollback = useCallback(
    (restoredList: RestoredSessionData[], skipPaneIds?: ReadonlySet<string>) => {
      for (const restored of restoredList) {
        for (const rp of restored.panes) {
          if (!rp.reattached_live) continue;
          const paneId = rp.pane.pane_id;
          if (skipPaneIds?.has(paneId)) continue;

          // Modern termond returns live in-memory scrollback inline so TerminalPane fits and
          // replays it atomically on mount (identical to detaching to a new window).
          if (rp.restored_scrollback !== null) {
            if (rp.pane.alt_screen) {
              scheduleAltScreenRedraw(paneId);
            }
            continue;
          }

          // Backwards-compatible fallback when restored_scrollback was omitted.
          void ipc
            .attachPane(paneId)
            .then((attached) => {
              const handle = paneHandlesRef.current.get(paneId);
              if (attached.scrollback_lines && attached.scrollback_lines.length > 0) {
                const joined = sanitizeRestoredScrollback(
                  `${attached.scrollback_lines.join("\r\n")}\r\n`,
                );
                const bytes = textEncoder.encode(joined);
                if (handle) {
                  handle.writeReplay(bytes);
                } else {
                  const subs = ptySubscribersRef.current.get(paneId);
                  if (subs && subs.size > 0) {
                    for (const listener of subs) {
                      listener(bytes);
                    }
                  } else if (sessionsRef.current.some((sess) => paneId in sess.panes)) {
                    const queue = pendingPtyBuffersRef.current.get(paneId) ?? [];
                    queue.unshift(bytes);
                    if (queue.length > MAX_PENDING_PTY_CHUNKS) {
                      queue.length = MAX_PENDING_PTY_CHUNKS;
                    }
                    pendingPtyBuffersRef.current.set(paneId, queue);
                  }
                }
              }

              // Only send SIGWINCH resize wiggle for alt-screen TUIs (vim, htop, claude, agy) so
              // normal REPLs like msfconsole don't overwrite replayed scrollback on reattach.
              if (attached.alt_screen) {
                scheduleAltScreenRedraw(paneId);
              }
            })
            .catch(() => {
              // Ignore transient attach error
            });
        }
      }
    },
    [scheduleAltScreenRedraw],
  );

  const scheduleAutoResumeAiPanes = useCallback((restoredList: RestoredSessionData[]) => {
    for (const restored of restoredList) {
      for (const rp of restored.panes) {
        if (rp.reattached_live || !isAutoResumeAiSuggestion(rp.smart_resume)) continue;
        const paneId = rp.pane.pane_id;
        const cmd = rp.smart_resume?.suggested_command;
        if (!cmd || autoResumedPanesRef.current.has(paneId)) continue;
        autoResumedPanesRef.current.add(paneId);

        let fired = false;
        let settleTimer: number | null = null;
        let fallbackTimer: number | null = null;
        let unsubscribe: (() => void) | null = null;

        const runNow = () => {
          if (fired) return;
          fired = true;
          unsubscribe?.();
          unsubscribe = null;
          if (settleTimer !== null) window.clearTimeout(settleTimer);
          if (fallbackTimer !== null) window.clearTimeout(fallbackTimer);
          // Use CR (`\r`) so Enter submits cleanly in both Windows ConPTY/PowerShell and Unix PTYs.
          void ipc.ptyWrite(paneId, `${cmd}\r`).catch(() => {
            // Ignore if pane closed before resume write
          });
        };

        // Wait for the shell's initial output (or fallback timeout) so Fish/Bash/Zsh is ready
        const subs = ptySubscribersRef.current.get(paneId) ?? new Set();
        const onFirstChunk = () => {
          unsubscribe?.();
          unsubscribe = null;
          if (settleTimer === null) {
            settleTimer = window.setTimeout(runNow, 120);
            autoResumeTimersRef.current.push(settleTimer);
          }
        };
        subs.add(onFirstChunk);
        ptySubscribersRef.current.set(paneId, subs);
        unsubscribe = () => {
          ptySubscribersRef.current.get(paneId)?.delete(onFirstChunk);
        };

        fallbackTimer = window.setTimeout(runNow, 350);
        autoResumeTimersRef.current.push(fallbackTimer);
      }
    }
  }, []);

  const openRestoredSessions = useCallback(
    (restoredList: RestoredSessionData[]) => {
      if (restoredList.length === 0) return;
      const alreadyMountedPaneIds = new Set(paneHandlesRef.current.keys());
      applySessionsUpdate((prev) => mergeRestoredIntoSessions(prev, restoredList));
      const targetSession = restoredList[0];
      if (targetSession) {
        updateActiveSessionId(targetSession.session.id);
        setHistoryTabActive(false);
        setSettingsTabActive(false);
      }
      reattachLivePanesScrollback(restoredList, alreadyMountedPaneIds);
      scheduleAutoResumeAiPanes(restoredList);
    },
    [
      applySessionsUpdate,
      reattachLivePanesScrollback,
      scheduleAutoResumeAiPanes,
      updateActiveSessionId,
    ],
  );

  const adoptLiveSessions = useCallback(
    async (sessionIds: string[], activateSessionId: string | null = null): Promise<number> => {
      const requested = sessionIds.filter(
        (sid) => !sessionsRef.current.some((existing) => existing.sessionId === sid),
      );
      if (requested.length === 0) {
        if (activateSessionId && sessionsRef.current.some((s) => s.sessionId === activateSessionId)) {
          updateActiveSessionId(activateSessionId);
          setHistoryTabActive(false);
          setSettingsTabActive(false);
        }
        return 0;
      }

      let activeSessions: LiveSessionInfo[] = [];
      try {
        activeSessions = await ipc.listActiveSessions();
      } catch {
        return 0;
      }
      const byId = new Map(activeSessions.map((s) => [s.session.id, s]));
      const adopted: OpenSession[] = [];
      const altScreenPaneIds: string[] = [];

      for (const sid of requested) {
        const live = byId.get(sid);
        if (!live) continue;

        const base = openSessionFromLive(live);
        if (!live.incognito) {
          try {
            const inspection = await ipc.inspectSession(sid);
            if (inspection?.commands?.length) {
              for (const cmd of inspection.commands) {
                const pane = base.panes[cmd.pane_id];
                if (pane) {
                  pane.commands.push(cmd);
                }
              }
            }
          } catch {
            // Ignore transient inspect error
          }
        }

        await Promise.all(
          Object.values(base.panes).map(async (pane) => {
            try {
              const attached = await ipc.attachPane(pane.paneId);
              pane.cwd = attached.cwd || pane.cwd;
              pane.title = attached.title || pane.title;
              pane.altScreen = attached.alt_screen;
              if (attached.scrollback_lines && attached.scrollback_lines.length > 0) {
                pane.restoredScrollback = attached.scrollback_lines.join("\r\n");
                pane.liveReattach = true;
              }
              if (attached.alt_screen) {
                altScreenPaneIds.push(pane.paneId);
              }
            } catch {
              // Ignore transient attach error
            }
          }),
        );

        adopted.push(base);
      }

      if (adopted.length === 0) {
        return 0;
      }

      applySessionsUpdate((prev) => {
        const existingIds = new Set(prev.map((s) => s.sessionId));
        const toAdd = adopted.filter((s) => !existingIds.has(s.sessionId));
        return toAdd.length > 0 ? [...prev, ...toAdd] : prev;
      });

      const targetActivate =
        (activateSessionId && adopted.some((s) => s.sessionId === activateSessionId)
          ? activateSessionId
          : null) ?? (!activeSessionIdRef.current ? adopted[0].sessionId : null);

      if (targetActivate) {
        updateActiveSessionId(targetActivate);
        setHistoryTabActive(false);
        setSettingsTabActive(false);
      }

      for (const paneId of altScreenPaneIds) {
        window.setTimeout(() => {
          const liveHandle = paneHandlesRef.current.get(paneId);
          const size = liveHandle?.fit();
          if (size && size.cols > 2 && size.rows > 0) {
            void ipc
              .resizePty(paneId, size.cols - 1, size.rows)
              .then(() => ipc.resizePty(paneId, size.cols, size.rows))
              .catch(() => {});
          }
        }, 60);
      }

      return adopted.length;
    },
    [applySessionsUpdate, updateActiveSessionId],
  );

  const removeSessionAndSelectNext = useCallback(
    (sessionId: string) => {
      const prev = sessionsRef.current;
      const idx = prev.findIndex((s) => s.sessionId === sessionId);
      if (idx === -1) return;
      const removed = prev[idx];
      for (const paneId of Object.keys(removed.panes)) {
        pendingPtyBuffersRef.current.delete(paneId);
      }
      const prevOrder = reconcileTabOrder(
        tabOrderRef.current,
        prev.map((s) => s.sessionId),
        historyTabOpenRef.current,
        settingsTabOpenRef.current,
      );
      const closedTabIdx = prevOrder.indexOf(sessionId);

      const next = prev.filter((s) => s.sessionId !== sessionId);
      sessionsRef.current = next;
      setSessions(next);

      const nextOrder = prevOrder.filter((id) => id !== sessionId);
      updateTabOrder(nextOrder);

      const wasShowingThisSession =
        !historyTabActiveRef.current &&
        !settingsTabActiveRef.current &&
        activeSessionIdRef.current === sessionId;

      if (wasShowingThisSession) {
        const replacementTabId =
          nextOrder[Math.min(Math.max(0, closedTabIdx), nextOrder.length - 1)] ?? null;
        if (replacementTabId === HISTORY_TAB_ID) {
          setHistoryTabActive(true);
          setSettingsTabActive(false);
          const fallbackSess = next[Math.min(idx, next.length - 1)] ?? null;
          updateActiveSessionId(fallbackSess ? fallbackSess.sessionId : null);
        } else if (replacementTabId === SETTINGS_TAB_ID) {
          setSettingsTabActive(true);
          setHistoryTabActive(false);
          const fallbackSess = next[Math.min(idx, next.length - 1)] ?? null;
          updateActiveSessionId(fallbackSess ? fallbackSess.sessionId : null);
        } else {
          updateActiveSessionId(replacementTabId);
        }
      } else if (activeSessionIdRef.current === sessionId) {
        const replacement = next[Math.min(idx, next.length - 1)] ?? null;
        updateActiveSessionId(replacement ? replacement.sessionId : null);
      }
    },
    [updateActiveSessionId, updateTabOrder],
  );

  const prunePaneFromSession = useCallback(
    (sessionId: string, paneId: string) => {
      pendingPtyBuffersRef.current.delete(paneId);
      const sess = sessionsRef.current.find((s) => s.sessionId === sessionId);
      if (!sess) return;
      const nextLayout = removePaneFromLayout(sess.layout, paneId);
      if (!nextLayout) {
        removeSessionAndSelectNext(sessionId);
        return;
      }
      const remainingLeafIds = new Set(getLeafPaneIds(nextLayout));
      applySessionsUpdate((prev) =>
        prev.map((item) => {
          if (item.sessionId !== sessionId) return item;
          const nextPanes: Record<string, PaneState> = {};
          for (const [id, pane] of Object.entries(item.panes)) {
            if (id !== paneId && remainingLeafIds.has(id)) {
              nextPanes[id] = pane;
            } else {
              pendingPtyBuffersRef.current.delete(id);
            }
          }
          const nextFocused =
            item.focusedPaneId !== paneId && remainingLeafIds.has(item.focusedPaneId)
              ? item.focusedPaneId
              : getFirstLeafPaneId(nextLayout);
          return {
            ...item,
            layout: nextLayout,
            focusedPaneId: nextFocused,
            zoomedPaneId:
              item.zoomedPaneId &&
              item.zoomedPaneId !== paneId &&
              remainingLeafIds.has(item.zoomedPaneId)
                ? item.zoomedPaneId
                : null,
            panes: nextPanes,
          };
        }),
      );
    },
    [applySessionsUpdate, removeSessionAndSelectNext],
  );

  // -------------------------------------------------------------------------
  // Startup: window mode, config, crash recovery, initial session
  // -------------------------------------------------------------------------

  useEffect(() => {
    let cancelled = false;

    async function bootstrap() {
      const urlIncognito = parseIncognitoFromUrl();
      let resolvedLabel = "main";
      let resolvedIncognito = urlIncognito;
      let launchCwd: string | null = null;
      let launchCommand: string | null = null;
      let explicitLaunch = false;
      let adoptSessionIds: string[] = [];

      try {
        const mode = await ipc.getWindowMode();
        if (cancelled) return;
        resolvedLabel = mode.label || "main";
        resolvedIncognito = Boolean(mode.incognito || urlIncognito);
      } catch {
        // Fallback for non-Tauri browser/test runtime
      }

      try {
        if (typeof ipc.getLaunchOptions === "function") {
          const launch = await ipc.getLaunchOptions();
          if (cancelled) return;
          launchCwd = launch.cwd ?? null;
          launchCommand = launch.command ?? null;
          explicitLaunch = Boolean(launch.explicit_launch || launch.command);
          adoptSessionIds = Array.isArray(launch.adopt_session_ids)
            ? launch.adopt_session_ids.filter(Boolean)
            : [];
          if (launch.incognito) {
            resolvedIncognito = true;
          }
        }
      } catch {
        // Ignore outside Tauri runtime
      }

      if (cancelled) return;
      setWindowLabel(resolvedLabel);
      windowLabelRef.current = resolvedLabel;
      setIncognito(resolvedIncognito);
      incognitoRef.current = resolvedIncognito;

      let loadedConfig = DEFAULT_CONFIG;
      try {
        loadedConfig = await ipc.getConfig();
      } catch {
        // Keep DEFAULT_CONFIG
      }
      if (cancelled) return;
      setConfig(loadedConfig);
      configRef.current = loadedConfig;

      let stackEntries: ClosedStackEntry[] = [];
      if (!resolvedIncognito) {
        try {
          const crashed = await ipc.checkCrashedSessions();
          if (!cancelled && crashed.length > 0) {
            setCrashedSessions(crashed);
          }
        } catch {
          // Ignore crash check failure on startup
        }

        try {
          stackEntries = await ipc.peekClosedStack(20);
          if (!cancelled) {
            setClosedStack(stackEntries);
          }
        } catch {
          // Ignore closed stack error
        }
      }

      if (cancelled) return;

      // Optionally adopt detached live session(s) when spawned via "Move Tab to New Window" or drag-out
      let initialOpened = false;
      if (adoptSessionIds.length > 0 && !cancelled) {
        const adoptedCount = await adoptLiveSessions(adoptSessionIds, adoptSessionIds[0] ?? null);
        if (adoptedCount > 0) {
          initialOpened = true;
        }
      }

      // Optionally restore last closed batch on startup when configured (only on the first window,
      // never on a secondary Ctrl+N window while another Termon window is already open).
      if (
        !initialOpened &&
        !resolvedIncognito &&
        !explicitLaunch &&
        loadedConfig.startup_mode === "restore_last_session"
      ) {
        let hasOtherOpenWindow = false;
        if (typeof ipc.listWindows === "function") {
          try {
            const openWindows = await ipc.listWindows();
            hasOtherOpenWindow = openWindows.some((w) => w.label !== resolvedLabel);
          } catch {
            // Ignore outside Tauri runtime
          }
        }
        const latestUnrestored = hasOtherOpenWindow
          ? undefined
          : stackEntries.find(
              (entry) => entry.restored_at === null && entry.kind === "session_batch",
            );
        if (latestUnrestored) {
          try {
            const restored = await ipc.restoreBatch({ stack_id: latestUnrestored.id });
            if (!cancelled && restored.length > 0) {
              applySessionsUpdate(() => restored.map(openSessionFromRestored));
              updateActiveSessionId(restored[0].session.id);
              reattachLivePanesScrollback(restored);
              scheduleAutoResumeAiPanes(restored);
              initialOpened = true;
              try {
                const updatedStack = await ipc.peekClosedStack(20);
                if (!cancelled) {
                  setClosedStack(updatedStack);
                }
              } catch {
                // Ignore refresh failure
              }
            }
          } catch {
            // Fall through to fresh session creation
          }
        }
      }

      if (!initialOpened && !cancelled) {
        inFlightSpawnsRef.current += 1;
        try {
          const live = await ipc.createSession({
            cwd: launchCwd,
            incognito: resolvedIncognito,
          });
          if (!cancelled) {
            const openSess = openSessionFromLive(live);
            applySessionsUpdate(() => [openSess]);
            updateActiveSessionId(openSess.sessionId);
            if (launchCommand && openSess.focusedPaneId) {
              void ipc.ptyWrite(openSess.focusedPaneId, `${launchCommand}\r`).catch(() => {
                // Ignore transient write error
              });
            }
          }
        } catch {
          // Leave empty workspace if daemon is unavailable
        } finally {
          inFlightSpawnsRef.current = Math.max(0, inFlightSpawnsRef.current - 1);
        }
      }

      if (!cancelled) {
        setInitialized(true);
      }
    }

    void bootstrap();

    return () => {
      cancelled = true;
      for (const timer of autoResumeTimersRef.current) {
        window.clearTimeout(timer);
      }
      autoResumeTimersRef.current = [];
    };
  }, []);

  // Keep Tauri window -> open sessions registry & display titles up to date
  useEffect(() => {
    if (!initialized) return;
    const ids = sessions.map((s) => s.sessionId);
    const titles = sessions.map((s) => {
      const focused = s.panes[s.focusedPaneId] ?? Object.values(s.panes)[0];
      return basenameOfPath(focused?.cwd ?? "") || s.title || "shell";
    });
    void ipc.registerWindowSessions(windowLabel, ids, titles).catch(() => {
      // Ignore outside Tauri runtime
    });
  }, [initialized, windowLabel, sessions]);

  // -------------------------------------------------------------------------
  // Live daemon & Tauri event subscriptions
  // -------------------------------------------------------------------------

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    const register = (promise: Promise<() => void>) => {
      void promise
        .then((unlisten) => {
          if (disposed) {
            unlisten();
          } else {
            unlisteners.push(unlisten);
          }
        })
        .catch(() => {
          // Ignore when running without Tauri event bus
        });
    };

    register(
      ipc.onPtyData((event) => {
        const subs = ptySubscribersRef.current.get(event.pane_id);
        const handle = paneHandlesRef.current.get(event.pane_id);
        const ownedInWindow =
          (subs && subs.size > 0) ||
          Boolean(handle) ||
          sessionsRef.current.some((sess) => event.pane_id in sess.panes);
        if (!ownedInWindow && inFlightSpawnsRef.current === 0) {
          return;
        }
        let bytes: Uint8Array;
        try {
          bytes = base64ToBytes(event.data_b64);
        } catch {
          return;
        }
        if (subs && subs.size > 0) {
          for (const listener of subs) {
            listener(bytes);
          }
          return;
        }
        if (handle) {
          handle.write(bytes);
          return;
        }
        const queue = pendingPtyBuffersRef.current.get(event.pane_id) ?? [];
        if (queue.length < MAX_PENDING_PTY_CHUNKS) {
          queue.push(bytes);
          pendingPtyBuffersRef.current.set(event.pane_id, queue);
        }
        if (!ownedInWindow && !unclaimedPtyTimersRef.current.has(event.pane_id)) {
          const paneId = event.pane_id;
          const timer = setTimeout(() => {
            unclaimedPtyTimersRef.current.delete(paneId);
            const claimed =
              paneHandlesRef.current.has(paneId) ||
              (ptySubscribersRef.current.get(paneId)?.size ?? 0) > 0 ||
              sessionsRef.current.some((sess) => paneId in sess.panes);
            if (!claimed) {
              pendingPtyBuffersRef.current.delete(paneId);
            }
          }, 3000);
          unclaimedPtyTimersRef.current.set(paneId, timer);
        }
      }),
    );

    register(
      ipc.onDaemonEvent((ev: DaemonEvent) => {
        switch (ev.type) {
          case "pane_cwd_changed":
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const pane = sess.panes[ev.pane_id];
                if (!pane) return sess;
                return {
                  ...sess,
                  lastAccessedAt: Math.max(sess.lastAccessedAt, ev.accessed_at),
                  panes: {
                    ...sess.panes,
                    [ev.pane_id]: {
                      ...pane,
                      cwd: ev.cwd,
                    },
                  },
                };
              }),
            );
            break;

          case "pane_title_changed":
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const pane = sess.panes[ev.pane_id];
                if (!pane) return sess;
                const nextTitle =
                  ev.pane_id === sess.focusedPaneId && ev.title ? ev.title : sess.title;
                return {
                  ...sess,
                  title: nextTitle,
                  panes: {
                    ...sess.panes,
                    [ev.pane_id]: {
                      ...pane,
                      title: ev.title,
                    },
                  },
                };
              }),
            );
            break;

          case "command_started":
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const pane = sess.panes[ev.pane_id];
                if (!pane) return sess;
                const exists = pane.commands.some((c) => c.id === ev.command.id);
                const nextCommands = exists
                  ? pane.commands.map((c) => (c.id === ev.command.id ? { ...c, ...ev.command } : c))
                  : [...pane.commands, ev.command];
                return {
                  ...sess,
                  lastAccessedAt: Math.max(sess.lastAccessedAt, ev.command.started_at),
                  panes: {
                    ...sess.panes,
                    [ev.pane_id]: {
                      ...pane,
                      activeFgCmd: ev.command.command_text,
                      commands: nextCommands,
                    },
                  },
                };
              }),
            );
            break;

          case "command_finished":
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const pane = sess.panes[ev.pane_id];
                if (!pane) return sess;
                const nextCommands = pane.commands.map((cmd) =>
                  cmd.id === ev.command_id
                    ? {
                        ...cmd,
                        ended_at: ev.ended_at,
                        exit_code: ev.exit_code,
                        output_preview: ev.output_preview,
                        output_truncated: ev.output_truncated,
                      }
                    : cmd,
                );
                const stillRunning = nextCommands.find(isLiveRunningCommand);
                return {
                  ...sess,
                  lastAccessedAt: Math.max(sess.lastAccessedAt, ev.ended_at),
                  panes: {
                    ...sess.panes,
                    [ev.pane_id]: {
                      ...pane,
                      activeFgCmd: stillRunning ? stillRunning.command_text : null,
                      commands: nextCommands,
                    },
                  },
                };
              }),
            );
            break;

          case "alt_screen_changed":
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const pane = sess.panes[ev.pane_id];
                if (!pane) return sess;
                return {
                  ...sess,
                  panes: {
                    ...sess.panes,
                    [ev.pane_id]: {
                      ...pane,
                      altScreen: ev.active,
                    },
                  },
                };
              }),
            );
            break;

          case "pane_foreground_changed":
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const pane = sess.panes[ev.pane_id];
                if (!pane) return sess;
                return {
                  ...sess,
                  panes: {
                    ...sess.panes,
                    [ev.pane_id]: {
                      ...pane,
                      activeFgCmd: ev.active_fg_cmd,
                    },
                  },
                };
              }),
            );
            break;

          case "pane_exited":
            prunePaneFromSession(ev.session_id, ev.pane_id);
            void refreshClosedStack();
            bumpHistoryRefresh();
            break;

          case "undo_grace_started":
            bumpHistoryRefresh();
            break;

          case "undo_grace_expired":
            bumpHistoryRefresh();
            break;

          case "session_layout_updated": {
            const missingPaneIds: string[] = [];
            applySessionsUpdate((prev) =>
              prev.map((sess) => {
                if (sess.sessionId !== ev.session_id) return sess;
                const leafIds = new Set(getLeafPaneIds(ev.layout));
                const nextPanes: Record<string, PaneState> = {};
                for (const [paneId, pane] of Object.entries(sess.panes)) {
                  if (leafIds.has(paneId)) {
                    nextPanes[paneId] = pane;
                  } else {
                    pendingPtyBuffersRef.current.delete(paneId);
                  }
                }
                for (const leafId of leafIds) {
                  if (!(leafId in nextPanes)) {
                    missingPaneIds.push(leafId);
                  }
                }
                const nextFocused =
                  ev.focused_pane_id && leafIds.has(ev.focused_pane_id)
                    ? ev.focused_pane_id
                    : leafIds.has(sess.focusedPaneId)
                      ? sess.focusedPaneId
                      : getFirstLeafPaneId(ev.layout);
                return {
                  ...sess,
                  layout: ev.layout,
                  focusedPaneId: nextFocused,
                  zoomedPaneId:
                    sess.zoomedPaneId && leafIds.has(sess.zoomedPaneId)
                      ? sess.zoomedPaneId
                      : null,
                  panes: nextPanes,
                };
              }),
            );
            // If another window restored a split pane into a session open in THIS window,
            // hydrate the missing live pane(s) from termond so they render immediately.
            if (missingPaneIds.length > 0 && typeof ipc.listActiveSessions === "function") {
              void ipc
                .listActiveSessions()
                .then(async (activeList) => {
                  const live = activeList.find((s) => s.session.id === ev.session_id);
                  if (!live) return;
                  const hydrated: Record<string, PaneState> = {};
                  for (const lp of live.panes) {
                    if (!missingPaneIds.includes(lp.pane_id)) continue;
                    const ps = paneStateFromLive(lp);
                    try {
                      const attached = await ipc.attachPane(lp.pane_id);
                      ps.cwd = attached.cwd || ps.cwd;
                      ps.title = attached.title || ps.title;
                      ps.altScreen = attached.alt_screen;
                      if (attached.scrollback_lines && attached.scrollback_lines.length > 0) {
                        ps.restoredScrollback = attached.scrollback_lines.join("\r\n");
                        ps.liveReattach = true;
                      }
                    } catch {
                      // Ignore transient attach error
                    }
                    hydrated[lp.pane_id] = ps;
                  }
                  if (Object.keys(hydrated).length === 0) return;
                  applySessionsUpdate((prev) =>
                    prev.map((sess) => {
                      if (sess.sessionId !== ev.session_id) return sess;
                      return {
                        ...sess,
                        panes: {
                          ...sess.panes,
                          ...hydrated,
                        },
                      };
                    }),
                  );
                })
                .catch(() => {});
            }
            break;
          }

          case "session_closed":
            if (sessionsRef.current.some((s) => s.sessionId === ev.session_id)) {
              removeSessionAndSelectNext(ev.session_id);
            }
            void refreshClosedStack();
            bumpHistoryRefresh();
            break;

          case "history_changed":
            void refreshClosedStack();
            bumpHistoryRefresh();
            break;

          case "config_updated":
            setConfig(ev.config);
            break;

          case "pty_output_lagged": {
            const runResync = async () => {
              if (lagResyncInFlightRef.current) {
                lagResyncQueuedRef.current = true;
                return;
              }
              lagResyncInFlightRef.current = true;
              try {
                const activePaneIds: string[] = [];
                for (const sess of sessionsRef.current) {
                  for (const paneId of Object.keys(sess.panes)) {
                    activePaneIds.push(paneId);
                  }
                }
                await Promise.all(
                  activePaneIds.map(async (paneId) => {
                    try {
                      const attached = await ipc.attachPane(paneId);
                      if (attached.alt_screen) {
                        scheduleAltScreenRedraw(paneId);
                        return;
                      }
                      const handle = paneHandlesRef.current.get(paneId);
                      if (handle && attached.scrollback_lines.length > 0) {
                        handle.resetAndReplay(attached.scrollback_lines.join("\r\n"));
                      }
                    } catch {
                      // Ignore panes closed while resync was in flight
                    }
                  }),
                );
              } finally {
                lagResyncInFlightRef.current = false;
                if (lagResyncQueuedRef.current) {
                  lagResyncQueuedRef.current = false;
                  void runResync();
                }
              }
            };
            void runResync();
            break;
          }
        }
      }),
    );

    register(
      ipc.onFocusSession((event) => {
        if (event.target_window && event.target_window !== windowLabelRef.current) {
          return;
        }
        const target = sessionsRef.current.find((s) => s.sessionId === event.session_id);
        if (target) {
          updateActiveSessionId(event.session_id);
          setHistoryTabActive(false);
          setSettingsTabActive(false);
          if (target.focusedPaneId) {
            void ipc.focusPane(target.sessionId, target.focusedPaneId).catch(() => {});
          }
        }
      }),
    );

    if (typeof ipc.onOpenNewTab === "function") {
      register(
        ipc.onOpenNewTab((event) => {
          if (event.target_window && event.target_window !== windowLabelRef.current) {
            return;
          }
          void handleNewTabRef.current(event.cwd ?? null, event.command ?? null);
        }),
      );
    }

    if (typeof ipc.onAdoptSessions === "function") {
      register(
        ipc.onAdoptSessions((event) => {
          if (event.target_window && event.target_window !== windowLabelRef.current) {
            return;
          }
          void adoptLiveSessions(event.session_ids, event.activate_session_id ?? null);
        }),
      );
    }

    if (typeof ipc.onDetachSessions === "function") {
      register(
        ipc.onDetachSessions((event) => {
          if (event.target_window && event.target_window !== windowLabelRef.current) {
            return;
          }
          for (const sid of event.session_ids) {
            removeSessionAndSelectNext(sid);
          }
          const hasAnyRemainingTabs =
            sessionsRef.current.length > 0 ||
            historyTabOpenRef.current ||
            settingsTabOpenRef.current;
          if (event.force_close_window || (event.close_if_empty && !hasAnyRemainingTabs)) {
            closingWindowRef.current = true;
            if (isTauriRuntime()) {
              try {
                const win = getCurrentWindow();
                void win.destroy().catch(() => {});
              } catch {
                // Ignore if window is already closing
              }
            }
          }
        }),
      );
    }

    if (typeof ipc.onTabDropPreview === "function") {
      register(
        ipc.onTabDropPreview((event) => {
          if (event.target_window && event.target_window !== windowLabelRef.current) {
            return;
          }
          setExternalDropPreview(
            event.active ? { active: true, tabTitle: event.tab_title ?? null } : null,
          );
        }),
      );
    }

    if (typeof ipc.onFilesDropped === "function") {
      register(
        ipc.onFilesDropped((event) => {
          if (event.target_window && event.target_window !== windowLabelRef.current) {
            return;
          }
          if (historyTabActiveRef.current || settingsTabActiveRef.current) {
            return;
          }
          const formatted = formatDroppedPathsForShell(event.paths ?? []);
          if (!formatted) return;
          const activeId = activeSessionIdRef.current;
          const active =
            (activeId ? sessionsRef.current.find((s) => s.sessionId === activeId) : null) ??
            sessionsRef.current[0] ??
            null;
          const paneId = active?.focusedPaneId ?? null;
          if (!paneId) return;
          const handle = paneHandlesRef.current.get(paneId);
          if (handle) {
            handle.paste(formatted);
            handle.focus();
          } else {
            void ipc.ptyWrite(paneId, formatted).catch(() => {});
          }
        }),
      );
    }

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
      for (const timer of unclaimedPtyTimersRef.current.values()) {
        clearTimeout(timer);
      }
      unclaimedPtyTimersRef.current.clear();
    };
  }, [
    adoptLiveSessions,
    applySessionsUpdate,
    bumpHistoryRefresh,
    prunePaneFromSession,
    refreshClosedStack,
    removeSessionAndSelectNext,
    updateActiveSessionId,
  ]);

  // -------------------------------------------------------------------------
  // Window close interception (Tauri)
  // -------------------------------------------------------------------------

  const performWindowClose = useCallback(async () => {
    if (closingWindowRef.current) return;
    closingWindowRef.current = true;
    setConfirmCloseOpen(false);

    const openIds = sessionsRef.current.map((s) => s.sessionId);
    if (openIds.length > 0) {
      try {
        await ipc.closeWindowBatch(openIds);
      } catch {
        // Proceed with window close even if daemon batch call fails
      }
    }

    if (isTauriRuntime()) {
      try {
        const win = getCurrentWindow();
        await win.destroy();
      } catch {
        // Ignore if window is already closing
      }
    }
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlistenFn: (() => void) | null = null;

    try {
      const win = getCurrentWindow();
      void win
        .onCloseRequested((event) => {
          if (closingWindowRef.current) {
            return;
          }
          event.preventDefault();
          const { activeCommands } = collectActiveCommands(sessionsRef.current);
          if (!incognitoRef.current && activeCommands.length > 0) {
            setConfirmCloseOpen(true);
            return;
          }
          void performWindowClose();
        })
        .then((unlisten) => {
          if (disposed) {
            unlisten();
          } else {
            unlistenFn = unlisten;
          }
        })
        .catch(() => {
          // Ignore outside Tauri
        });
    } catch {
      // Ignore outside Tauri
    }

    return () => {
      disposed = true;
      unlistenFn?.();
    };
  }, [performWindowClose]);

  // -------------------------------------------------------------------------
  // Core session & pane actions
  // -------------------------------------------------------------------------

  const getActiveSession = useCallback((): OpenSession | null => {
    const id = activeSessionIdRef.current;
    if (!id) return sessionsRef.current[0] ?? null;
    return sessionsRef.current.find((s) => s.sessionId === id) ?? sessionsRef.current[0] ?? null;
  }, []);

  const handleNewTab = useCallback(
    async (explicitCwd?: string | null, launchCommand?: string | null) => {
      const active = getActiveSession();
      const focusedPane = active ? active.panes[active.focusedPaneId] : null;
      inFlightSpawnsRef.current += 1;
      try {
        const live = await ipc.createSession({
          cwd: explicitCwd ?? focusedPane?.cwd ?? null,
          incognito: incognitoRef.current,
        });
        const openSess = openSessionFromLive(live);
        applySessionsUpdate((prev) => [...prev, openSess]);
        updateActiveSessionId(openSess.sessionId);
        setHistoryTabActive(false);
        setSettingsTabActive(false);
        bumpHistoryRefresh();
        if (launchCommand && openSess.focusedPaneId) {
          void ipc.ptyWrite(openSess.focusedPaneId, `${launchCommand}\r`).catch(() => {
            // Ignore transient write error
          });
        }
      } catch {
        // Ignore transient daemon error
      } finally {
        inFlightSpawnsRef.current = Math.max(0, inFlightSpawnsRef.current - 1);
      }
    },
    [applySessionsUpdate, bumpHistoryRefresh, getActiveSession, updateActiveSessionId],
  );

  handleNewTabRef.current = handleNewTab;

  const handleListTransferTargets = useCallback(async (): Promise<WindowInfo[]> => {
    if (typeof ipc.listWindows !== "function") return [];
    try {
      const all = await ipc.listWindows();
      return all.filter((w) => !w.is_current && w.incognito === incognitoRef.current);
    } catch {
      return [];
    }
  }, []);

  const handleMoveTabToWindow = useCallback(
    async (sessionId: string, targetWindowLabel: string) => {
      if (typeof ipc.moveSessionToWindow !== "function") return;
      try {
        await ipc.moveSessionToWindow(sessionId, targetWindowLabel);
      } catch {
        // Ignore transient IPC error
      }
    },
    [],
  );

  const handleDetachTabToNewWindow = useCallback(async (sessionId: string) => {
    if (sessionsRef.current.length < 2) return;
    if (typeof ipc.detachSessionToNewWindow !== "function") return;
    try {
      await ipc.detachSessionToNewWindow(sessionId);
    } catch {
      // Ignore transient IPC error
    }
  }, []);

  const handleMergeAllWindows = useCallback(async () => {
    if (typeof ipc.mergeAllWindows !== "function") return;
    try {
      await ipc.mergeAllWindows();
    } catch {
      // Ignore transient IPC error
    }
  }, []);

  const handleUpdateTabDragHover = useCallback(
    async (
      tabTitle: string,
      clientX: number,
      clientY: number,
    ): Promise<TabDropHoverTarget | null> => {
      if (typeof ipc.updateTabDragHover !== "function") return null;
      try {
        return await ipc.updateTabDragHover(tabTitle, clientX, clientY);
      } catch {
        return null;
      }
    },
    [],
  );

  const handleClearTabDragHover = useCallback(() => {
    if (typeof ipc.clearTabDragHover !== "function") return;
    void ipc.clearTabDragHover().catch(() => {});
  }, []);

  const handleCompleteCrossWindowTabDrag = useCallback(
    async (
      sessionId: string,
      canDetachNewWindow: boolean,
      clientX: number,
      clientY: number,
    ): Promise<CrossWindowDropResult> => {
      if (typeof ipc.completeCrossWindowTabDrag === "function") {
        try {
          return await ipc.completeCrossWindowTabDrag(
            sessionId,
            canDetachNewWindow,
            clientX,
            clientY,
          );
        } catch {
          return { action: "none", target_label: null };
        }
      }
      if (canDetachNewWindow && typeof ipc.detachSessionToNewWindow === "function") {
        try {
          const target = await ipc.detachSessionToNewWindow(sessionId);
          return { action: "detached", target_label: target };
        } catch {
          return { action: "none", target_label: null };
        }
      }
      return { action: "none", target_label: null };
    },
    [],
  );

  const handleReorderTabs = useCallback(
    (fromIndex: number, toIndex: number) => {
      const currentOrder = reconcileTabOrder(
        tabOrderRef.current,
        sessionsRef.current.map((s) => s.sessionId),
        historyTabOpenRef.current,
        settingsTabOpenRef.current,
      );
      if (
        fromIndex === toIndex ||
        fromIndex < 0 ||
        toIndex < 0 ||
        fromIndex >= currentOrder.length ||
        toIndex >= currentOrder.length
      ) {
        return;
      }
      const nextOrder = [...currentOrder];
      const [moved] = nextOrder.splice(fromIndex, 1);
      nextOrder.splice(toIndex, 0, moved);
      updateTabOrder(nextOrder);

      // Keep sessionsRef order aligned with the relative order of terminal tabs in nextOrder
      const byId = new Map(sessionsRef.current.map((s) => [s.sessionId, s]));
      const reorderedSessions: OpenSession[] = [];
      for (const id of nextOrder) {
        const sess = byId.get(id);
        if (sess) reorderedSessions.push(sess);
      }
      if (reorderedSessions.length === sessionsRef.current.length) {
        sessionsRef.current = reorderedSessions;
        setSessions(reorderedSessions);
      }
    },
    [updateTabOrder],
  );

  const handleSplitPane = useCallback(
    async (
      direction: SplitDirection,
      explicitSessionId?: string | null,
      explicitPaneId?: string | null,
      explicitCwd?: string | null,
    ) => {
      const targetSession = explicitSessionId
        ? sessionsRef.current.find((s) => s.sessionId === explicitSessionId) ?? null
        : getActiveSession();
      if (!targetSession) return;
      const targetPaneId = explicitPaneId ?? targetSession.focusedPaneId;
      const targetPane = targetSession.panes[targetPaneId];

      inFlightSpawnsRef.current += 1;
      try {
        const resp = await ipc.splitPane({
          session_id: targetSession.sessionId,
          target_pane_id: targetPaneId,
          direction,
          cwd: explicitCwd ?? targetPane?.cwd ?? null,
          incognito: incognitoRef.current,
        });

        applySessionsUpdate((prev) =>
          prev.map((sess) => {
            if (sess.sessionId !== resp.session_id) return sess;
            return {
              ...sess,
              layout: resp.layout,
              focusedPaneId: resp.focused_pane_id,
              zoomedPaneId: null,
              panes: {
                ...sess.panes,
                [resp.pane.pane_id]: paneStateFromLive(resp.pane),
              },
            };
          }),
        );
        updateActiveSessionId(resp.session_id);
        setHistoryTabActive(false);
        setSettingsTabActive(false);
        bumpHistoryRefresh();
      } catch {
        // Ignore transient daemon error
      } finally {
        inFlightSpawnsRef.current = Math.max(0, inFlightSpawnsRef.current - 1);
      }
    },
    [applySessionsUpdate, bumpHistoryRefresh, getActiveSession, updateActiveSessionId],
  );

  const handleFocusPane = useCallback(
    (sessionId: string, paneId: string) => {
      applySessionsUpdate((prev) =>
        prev.map((sess) => {
          if (sess.sessionId !== sessionId) return sess;
          if (sess.focusedPaneId === paneId) return sess;
          const pane = sess.panes[paneId];
          return {
            ...sess,
            focusedPaneId: paneId,
            title: pane?.title || sess.title,
          };
        }),
      );
      void ipc.focusPane(sessionId, paneId).catch(() => {
        // Ignore transient error
      });
    },
    [applySessionsUpdate],
  );

  const handleResizeSplit = useCallback(
    (sessionId: string, firstPaneId: string, secondPaneId: string, ratio: number) => {
      void ipc
        .resizeSplit(sessionId, firstPaneId, secondPaneId, ratio)
        .then((resp) => {
          applySessionsUpdate((prev) =>
            prev.map((sess) =>
              sess.sessionId === resp.session_id ? { ...sess, layout: resp.layout } : sess,
            ),
          );
        })
        .catch(() => {
          // Ignore transient error
        });
    },
    [applySessionsUpdate],
  );

  const handleClosePane = useCallback(
    async (sessionId: string, paneId: string) => {
      try {
        const resp = await ipc.closePane(sessionId, paneId);
        if (resp.session_closed) {
          removeSessionAndSelectNext(sessionId);
        } else {
          prunePaneFromSession(sessionId, paneId);
        }
        void refreshClosedStack();
        bumpHistoryRefresh();
      } catch (err) {
        if (isNotFoundError(err)) {
          prunePaneFromSession(sessionId, paneId);
          void refreshClosedStack();
          bumpHistoryRefresh();
        }
      }
    },
    [bumpHistoryRefresh, prunePaneFromSession, refreshClosedStack, removeSessionAndSelectNext],
  );

  const handleCloseTab = useCallback(
    async (sessionId: string) => {
      try {
        await ipc.closeSession(sessionId);
        removeSessionAndSelectNext(sessionId);
        void refreshClosedStack();
        bumpHistoryRefresh();
      } catch (err) {
        if (isNotFoundError(err)) {
          removeSessionAndSelectNext(sessionId);
          void refreshClosedStack();
          bumpHistoryRefresh();
        }
      }
    },
    [bumpHistoryRefresh, refreshClosedStack, removeSessionAndSelectNext],
  );

  const handleCloseAndDeleteSession = useCallback(
    async (sessionId: string) => {
      try {
        await ipc.closeSession(sessionId);
      } catch (err) {
        if (!isNotFoundError(err)) {
          throw err;
        }
      }
      removeSessionAndSelectNext(sessionId);
      await ipc.deleteHistory({ target: "session", session_id: sessionId });
      void refreshClosedStack();
      bumpHistoryRefresh();
    },
    [bumpHistoryRefresh, refreshClosedStack, removeSessionAndSelectNext],
  );

  const handleUndoClose = useCallback(
    async (stackId: number | null = null) => {
      if (incognitoRef.current) return;
      try {
        const resp = await ipc.undoClose(stackId);
        if (resp.sessions.length > 0) {
          openRestoredSessions(resp.sessions);
        }
        void refreshClosedStack();
      } catch {
        // Ignore transient undo error
      }
    },
    [openRestoredSessions, refreshClosedStack],
  );

  const handleRestoreClosedEntry = useCallback(
    async (entry: ClosedStackEntry) => {
      if (incognitoRef.current) return;
      if (entry.kind === "session_batch" && entry.target_ids.length > 1) {
        try {
          const restored = await ipc.restoreBatch({
            stack_id: entry.id,
            session_ids: entry.target_ids,
          });
          openRestoredSessions(restored);
          void refreshClosedStack();
        } catch {
          // Ignore transient error
        }
        return;
      }
      await handleUndoClose(entry.id);
    },
    [handleUndoClose, openRestoredSessions, refreshClosedStack],
  );

  const handleRestoreCrashedSessions = useCallback(async () => {
    const ids = crashedSessions.map((s) => s.id);
    if (ids.length === 0) return;
    try {
      const restored = await ipc.restoreCrashedSessions({ session_ids: ids });
      setCrashedSessions([]);
      openRestoredSessions(restored);
      void refreshClosedStack();
    } catch {
      // Keep banner visible if restore fails
    }
  }, [crashedSessions, openRestoredSessions, refreshClosedStack]);

  const handleDismissCrashedSessions = useCallback(async () => {
    const ids = crashedSessions.map((s) => s.id);
    setCrashedSessions([]);
    if (ids.length === 0) return;
    try {
      if (typeof ipc.dismissCrashedSessions === "function") {
        await ipc.dismissCrashedSessions(ids);
      }
    } catch {
      // Ignore transient daemon error when dismissing crash banner
    }
  }, [crashedSessions]);

  const handleToggleZoom = useCallback(
    (explicitSessionId?: string | null, explicitPaneId?: string | null) => {
      const targetSession = explicitSessionId
        ? sessionsRef.current.find((s) => s.sessionId === explicitSessionId) ?? null
        : getActiveSession();
      if (!targetSession) return;
      const paneId = explicitPaneId ?? targetSession.focusedPaneId;
      applySessionsUpdate((prev) =>
        prev.map((sess) => {
          if (sess.sessionId !== targetSession.sessionId) return sess;
          if (sess.zoomedPaneId === paneId) {
            return { ...sess, zoomedPaneId: null };
          }
          if (countPanes(sess.layout) <= 1) {
            return { ...sess, zoomedPaneId: null };
          }
          return { ...sess, zoomedPaneId: paneId };
        }),
      );
    },
    [applySessionsUpdate, getActiveSession],
  );

  const handleCopyFromPane = useCallback((paneId: string | null) => {
    if (!paneId) return;
    const handle = paneHandlesRef.current.get(paneId);
    const selected = handle?.getSelection() ?? "";
    if (!selected) return;
    if (typeof ipc.writeClipboardText === "function") {
      void ipc.writeClipboardText(selected).catch(() => {
        // Ignore clipboard failure
      });
    } else if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(selected).catch(() => {
        // Ignore clipboard failure
      });
    }
  }, []);

  const handlePasteToPane = useCallback(async (paneId: string | null) => {
    if (!paneId) return;
    let text = "";
    try {
      if (typeof ipc.readClipboardText === "function") {
        text = await ipc.readClipboardText();
      } else if (typeof navigator !== "undefined" && navigator.clipboard?.readText) {
        text = await navigator.clipboard.readText();
      }
    } catch {
      // Clipboard may hold non-text data (e.g. image/png on X11/Wayland)
      text = "";
    }

    if (text) {
      try {
        const handle = paneHandlesRef.current.get(paneId);
        if (handle) {
          handle.paste(text);
        } else {
          await ipc.ptyWrite(paneId, text);
        }
      } catch {
        // Ignore transient write error
      }
      return;
    }

    // No clipboard text: if the clipboard holds an image (e.g. screenshot copied for `agy` or
    // `claude`) AND the pane is currently running a foreground app or alt-screen TUI (not an idle
    // shell prompt where Alt+V in fish triggers `edit_command_buffer`), forward the native CLI
    // image-paste keystroke (Alt+V `\x1bv` on Linux/Windows, Ctrl+V `\x16` on macOS).
    let targetPane: PaneState | null = null;
    for (const sess of sessionsRef.current) {
      if (sess.panes[paneId]) {
        targetPane = sess.panes[paneId];
        break;
      }
    }
    if (!targetPane || (!targetPane.altScreen && !paneHasActiveProcess(targetPane))) {
      return;
    }

    try {
      const hasImage =
        typeof ipc.clipboardHasImage === "function" ? await ipc.clipboardHasImage() : false;
      if (hasImage) {
        const imagePasteSeq = detectIsMac() ? "\x16" : "\x1bv";
        await ipc.ptyWrite(paneId, imagePasteSeq);
      }
    } catch {
      // Ignore clipboard/PTY error
    }
  }, []);

  const selectSessionTab = useCallback(
    (sessionId: string) => {
      const target = sessionsRef.current.find((s) => s.sessionId === sessionId);
      updateActiveSessionId(sessionId);
      setHistoryTabActive(false);
      setSettingsTabActive(false);
      if (target?.focusedPaneId) {
        void ipc.focusPane(target.sessionId, target.focusedPaneId).catch(() => {
          // Ignore transient error
        });
      }
    },
    [updateActiveSessionId],
  );

  const activateTabById = useCallback(
    (tabId: string | null) => {
      if (tabId === HISTORY_TAB_ID) {
        setHistoryTabActive(true);
        setSettingsTabActive(false);
      } else if (tabId === SETTINGS_TAB_ID) {
        setSettingsTabActive(true);
        setHistoryTabActive(false);
      } else if (tabId) {
        selectSessionTab(tabId);
      } else {
        updateActiveSessionId(null);
        setHistoryTabActive(false);
        setSettingsTabActive(false);
      }
    },
    [selectSessionTab, updateActiveSessionId],
  );

  const handleOpenHistory = useCallback(() => {
    if (incognitoRef.current) return;
    const prevOrder = reconcileTabOrder(
      tabOrderRef.current,
      sessionsRef.current.map((s) => s.sessionId),
      historyTabOpenRef.current,
      settingsTabOpenRef.current,
    );
    if (!prevOrder.includes(HISTORY_TAB_ID)) {
      updateTabOrder([...prevOrder, HISTORY_TAB_ID]);
    }
    historyTabOpenRef.current = true;
    setHistoryTabOpen(true);
    setHistoryTabActive(true);
    setSettingsTabActive(false);
    void refreshClosedStack();
  }, [refreshClosedStack, updateTabOrder]);

  const handleCloseHistoryTab = useCallback(() => {
    const prevOrder = reconcileTabOrder(
      tabOrderRef.current,
      sessionsRef.current.map((s) => s.sessionId),
      historyTabOpenRef.current,
      settingsTabOpenRef.current,
    );
    const closedIdx = prevOrder.indexOf(HISTORY_TAB_ID);
    const nextOrder = prevOrder.filter((id) => id !== HISTORY_TAB_ID);
    const wasActive = historyTabActiveRef.current;

    historyTabOpenRef.current = false;
    setHistoryTabOpen(false);
    setHistoryTabActive(false);
    setInspectTarget(null);
    updateTabOrder(nextOrder);

    if (wasActive) {
      const replacementId =
        nextOrder[Math.min(Math.max(0, closedIdx), nextOrder.length - 1)] ?? null;
      activateTabById(replacementId);
    }
  }, [activateTabById, updateTabOrder]);

  const handleOpenSettings = useCallback(() => {
    const prevOrder = reconcileTabOrder(
      tabOrderRef.current,
      sessionsRef.current.map((s) => s.sessionId),
      historyTabOpenRef.current,
      settingsTabOpenRef.current,
    );
    if (!prevOrder.includes(SETTINGS_TAB_ID)) {
      updateTabOrder([...prevOrder, SETTINGS_TAB_ID]);
    }
    settingsTabOpenRef.current = true;
    setSettingsTabOpen(true);
    setSettingsTabActive(true);
    setHistoryTabActive(false);
  }, [updateTabOrder]);

  const handleCloseSettingsTab = useCallback(() => {
    const prevOrder = reconcileTabOrder(
      tabOrderRef.current,
      sessionsRef.current.map((s) => s.sessionId),
      historyTabOpenRef.current,
      settingsTabOpenRef.current,
    );
    const closedIdx = prevOrder.indexOf(SETTINGS_TAB_ID);
    const nextOrder = prevOrder.filter((id) => id !== SETTINGS_TAB_ID);
    const wasActive = settingsTabActiveRef.current;

    settingsTabOpenRef.current = false;
    setSettingsTabOpen(false);
    setSettingsTabActive(false);
    updateTabOrder(nextOrder);

    if (wasActive) {
      const replacementId =
        nextOrder[Math.min(Math.max(0, closedIdx), nextOrder.length - 1)] ?? null;
      activateTabById(replacementId);
    }
  }, [activateTabById, updateTabOrder]);

  const handleCycleTab = useCallback(
    (delta: 1 | -1) => {
      const order = reconcileTabOrder(
        tabOrderRef.current,
        sessionsRef.current.map((s) => s.sessionId),
        historyTabOpenRef.current,
        settingsTabOpenRef.current,
      );
      if (order.length <= 1) return;

      const currentId = historyTabActiveRef.current
        ? HISTORY_TAB_ID
        : settingsTabActiveRef.current
          ? SETTINGS_TAB_ID
          : activeSessionIdRef.current;
      let currentIdx = currentId ? order.indexOf(currentId) : 0;
      if (currentIdx < 0) currentIdx = 0;

      const nextId = order[(currentIdx + delta + order.length) % order.length];
      activateTabById(nextId);
    },
    [activateTabById],
  );

  const handleSwitchTabIndex = useCallback(
    (index: number) => {
      const order = reconcileTabOrder(
        tabOrderRef.current,
        sessionsRef.current.map((s) => s.sessionId),
        historyTabOpenRef.current,
        settingsTabOpenRef.current,
      );
      if (order.length === 0) return;
      const targetId = index === 8 && order.length > 9 ? order[order.length - 1] : order[index];
      if (targetId) {
        activateTabById(targetId);
      }
    },
    [activateTabById],
  );

  const fontZoomSeqRef = useRef(0);

  const handleAdjustFontSize = useCallback((delta: number | "reset") => {
    const current = configRef.current;
    const currentTheme = normalizeThemeConfig(current.theme);
    const nextSize =
      delta === "reset"
        ? DEFAULT_THEME_CONFIG.font_size
        : Math.max(10, Math.min(28, currentTheme.font_size + delta));
    if (nextSize === currentTheme.font_size) return;

    const nextConfig: Config = {
      ...current,
      theme: {
        ...currentTheme,
        font_size: nextSize,
      },
    };
    const seq = ++fontZoomSeqRef.current;
    configRef.current = nextConfig;
    setConfig(nextConfig);
    void ipc
      .updateConfig(nextConfig)
      .then((saved) => {
        if (seq === fontZoomSeqRef.current) {
          configRef.current = saved;
          setConfig(saved);
        }
      })
      .catch(() => {
        // Keep optimistic font size if daemon rejects transiently
      });
  }, []);

  // -------------------------------------------------------------------------
  // Unified ShortcutAction dispatcher
  // -------------------------------------------------------------------------

  const handleShortcutAction = useCallback(
    (action: ShortcutAction, sourcePaneId?: string) => {
      const activeSession = getActiveSession();
      const targetPaneId = sourcePaneId ?? activeSession?.focusedPaneId ?? null;

      switch (action.type) {
        case "NewTab":
          void handleNewTab();
          break;
        case "ClosePane":
          if (historyTabActiveRef.current) {
            handleCloseHistoryTab();
          } else if (settingsTabActiveRef.current) {
            handleCloseSettingsTab();
          } else if (activeSession && targetPaneId) {
            void handleClosePane(activeSession.sessionId, targetPaneId);
          }
          break;
        case "SplitVertical":
          void handleSplitPane("vertical", activeSession?.sessionId, targetPaneId);
          break;
        case "SplitHorizontal":
          void handleSplitPane("horizontal", activeSession?.sessionId, targetPaneId);
          break;
        case "FocusPaneDirection":
          if (activeSession && !historyTabActiveRef.current && !settingsTabActiveRef.current) {
            const nextPaneId = findAdjacentPane(
              activeSession.layout,
              activeSession.focusedPaneId,
              action.direction,
            );
            if (nextPaneId) {
              handleFocusPane(activeSession.sessionId, nextPaneId);
            }
          }
          break;
        case "ToggleZoomPane":
          if (!historyTabActiveRef.current && !settingsTabActiveRef.current) {
            handleToggleZoom(activeSession?.sessionId, targetPaneId);
          }
          break;
        case "NewWindow": {
          const active = getActiveSession();
          const focusedPane = active ? active.panes[active.focusedPaneId] : null;
          void ipc.openNewWindow(false, focusedPane?.cwd ?? null).catch(() => {});
          break;
        }
        case "NewAnonymousWindow":
          void ipc.openNewWindow(true).catch(() => {});
          break;
        case "UndoClose":
          void handleUndoClose();
          break;
        case "OpenHistory":
          handleOpenHistory();
          break;
        case "OpenSettings":
          handleOpenSettings();
          break;
        case "ToggleCommandLog":
          if (
            !historyTabActiveRef.current &&
            !settingsTabActiveRef.current &&
            sessionsRef.current.length > 0
          ) {
            const targetSid =
              activeSessionIdRef.current ?? sessionsRef.current[0]?.sessionId ?? null;
            if (targetSid) {
              setCommandLogOpenBySession((prev) => ({
                ...prev,
                [targetSid]: !prev[targetSid],
              }));
            }
          }
          break;
        case "NextTab":
          handleCycleTab(1);
          break;
        case "PrevTab":
          handleCycleTab(-1);
          break;
        case "SwitchTabIndex":
          handleSwitchTabIndex(action.index);
          break;
        case "Copy":
          if (!sourcePaneId) {
            handleCopyFromPane(targetPaneId);
          }
          break;
        case "Paste":
          void handlePasteToPane(targetPaneId);
          break;
        case "FindInPane":
          if (!historyTabActiveRef.current && !settingsTabActiveRef.current && targetPaneId) {
            setFindBarOpen(true);
            setFindNotFound(false);
            setTimeout(() => {
              findInputRef.current?.focus();
              findInputRef.current?.select();
            }, 0);
          }
          break;
        case "ZoomIn":
          handleAdjustFontSize(1);
          break;
        case "ZoomOut":
          handleAdjustFontSize(-1);
          break;
        case "ZoomReset":
          handleAdjustFontSize("reset");
          break;
        case "PtySequence":
          if (targetPaneId) {
            void ipc.ptyWrite(targetPaneId, action.data).catch(() => {});
          }
          break;
      }
    },
    [
      getActiveSession,
      handleAdjustFontSize,
      handleCloseHistoryTab,
      handleClosePane,
      handleCloseSettingsTab,
      handleCopyFromPane,
      handleCycleTab,
      handleFocusPane,
      handleNewTab,
      handleOpenHistory,
      handleOpenSettings,
      handlePasteToPane,
      handleSplitPane,
      handleSwitchTabIndex,
      handleToggleZoom,
      handleUndoClose,
    ],
  );

  // Global keyboard listener (for shortcuts outside xterm focus or in HistoryTab/TabBar)
  useEffect(() => {
    const handleGlobalKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;

      const activeSession = getActiveSession();
      const focusedPane = activeSession ? activeSession.panes[activeSession.focusedPaneId] : null;
      const focusedHandle = focusedPane ? paneHandlesRef.current.get(focusedPane.paneId) : null;

      const action = resolveShortcut(
        event,
        configRef.current.keymap_preset,
        focusedPane?.altScreen ?? false,
        configRef.current.alt_screen_passthrough,
        focusedHandle?.hasSelection() ?? false,
      );
      if (!action) return;

      // Preserve native editing shortcuts inside search inputs / settings fields
      if (
        isEditableElement(event.target) &&
        (action.type === "Copy" || action.type === "Paste" || action.type === "PtySequence")
      ) {
        return;
      }

      event.preventDefault();
      handleShortcutAction(action);
    };

    window.addEventListener("keydown", handleGlobalKeyDown);
    return () => window.removeEventListener("keydown", handleGlobalKeyDown);
  }, [getActiveSession, handleShortcutAction]);

  // -------------------------------------------------------------------------
  // TerminalPane callbacks & ContextMenu wiring
  // -------------------------------------------------------------------------

  const handleTerminalInput = useCallback((paneId: string, data: string) => {
    void ipc.ptyWrite(paneId, data).catch(() => {});
  }, []);

  const handleTerminalResize = useCallback((paneId: string, cols: number, rows: number) => {
    void ipc.resizePty(paneId, cols, rows).catch(() => {});
  }, []);

  const handleDismissSmartResume = useCallback(
    (sessionId: string, paneId: string) => {
      applySessionsUpdate((prev) =>
        prev.map((sess) => {
          if (sess.sessionId !== sessionId) return sess;
          const pane = sess.panes[paneId];
          if (!pane) return sess;
          return {
            ...sess,
            panes: {
              ...sess.panes,
              [paneId]: { ...pane, smartResume: null },
            },
          };
        }),
      );
    },
    [applySessionsUpdate],
  );

  const handleDismissNotice = useCallback(
    (sessionId: string, paneId: string) => {
      applySessionsUpdate((prev) =>
        prev.map((sess) => {
          if (sess.sessionId !== sessionId) return sess;
          const pane = sess.panes[paneId];
          if (!pane) return sess;
          return {
            ...sess,
            panes: {
              ...sess.panes,
              [paneId]: { ...pane, cwdFallbackNotice: null },
            },
          };
        }),
      );
    },
    [applySessionsUpdate],
  );

  const handlePaneContextMenu = useCallback(
    (
      event: ReactMouseEvent<HTMLDivElement>,
      sessionId: string,
      paneId: string,
      hasSelection: boolean,
    ) => {
      if (!shouldOpenContextMenu(event.nativeEvent)) {
        return;
      }
      setContextMenu({
        open: true,
        x: event.clientX,
        y: event.clientY,
        sessionId,
        paneId,
        hasSelection,
      });
    },
    [],
  );

  // -------------------------------------------------------------------------
  // Find-in-pane handlers
  // -------------------------------------------------------------------------

  const activeSession = useMemo(
    () => sessions.find((s) => s.sessionId === activeSessionId) ?? sessions[0] ?? null,
    [sessions, activeSessionId],
  );

  const focusedPane = useMemo(
    () => (activeSession ? activeSession.panes[activeSession.focusedPaneId] ?? null : null),
    [activeSession],
  );

  const runFind = useCallback(
    (direction: "next" | "prev", queryOverride?: string) => {
      const q = queryOverride ?? findQuery;
      if (!q || !focusedPane) {
        setFindNotFound(false);
        return;
      }
      const handle = paneHandlesRef.current.get(focusedPane.paneId);
      if (!handle) return;
      const found = direction === "next" ? handle.findNext(q) : handle.findPrevious(q);
      setFindNotFound(!found);
    },
    [findQuery, focusedPane],
  );

  const handleCloseFindBar = useCallback(() => {
    setFindBarOpen(false);
    setFindNotFound(false);
    if (focusedPane) {
      paneHandlesRef.current.get(focusedPane.paneId)?.focus();
    }
  }, [focusedPane]);

  const handleFindInputKeyDown = useCallback(
    (event: ReactKeyboardEvent<HTMLInputElement>) => {
      if (event.key === "Escape") {
        event.preventDefault();
        handleCloseFindBar();
      } else if (event.key === "Enter") {
        event.preventDefault();
        runFind(event.shiftKey ? "prev" : "next");
      }
    },
    [handleCloseFindBar, runFind],
  );

  // -------------------------------------------------------------------------
  // Derived UI props
  // -------------------------------------------------------------------------

  const tabItems: TabItem[] = useMemo(() => {
    const byId = new Map(sessions.map((s) => [s.sessionId, s]));
    const orderedIds = reconcileTabOrder(
      tabOrder,
      sessions.map((s) => s.sessionId),
      historyTabOpen,
      settingsTabOpen,
    );
    const items: TabItem[] = [];
    for (const id of orderedIds) {
      if (id === HISTORY_TAB_ID) {
        items.push({
          sessionId: HISTORY_TAB_ID,
          kind: "history",
          title: "⏱ History",
          paneCount: 0,
        });
        continue;
      }
      if (id === SETTINGS_TAB_ID) {
        items.push({
          sessionId: SETTINGS_TAB_ID,
          kind: "settings",
          title: "⚙ Settings",
          paneCount: 0,
        });
        continue;
      }
      const sess = byId.get(id);
      if (!sess) continue;
      const paneList = Object.values(sess.panes);
      const focused = sess.panes[sess.focusedPaneId] ?? paneList[0];
      const title = focused?.cwd
        ? basenameOfPath(focused.cwd)
        : sess.title || focused?.title || "shell";
      items.push({
        sessionId: sess.sessionId,
        kind: "session",
        title,
        cwd: focused?.cwd,
        paneCount: countPanes(sess.layout),
        hasActiveProcess: paneList.some(paneHasActiveProcess),
        incognito: sess.incognito,
      });
    }
    return items;
  }, [sessions, tabOrder, historyTabOpen, settingsTabOpen]);

  const focusedPaneLabel = useMemo(() => {
    if (!activeSession || !focusedPane) return null;
    const leafIds = getLeafPaneIds(activeSession.layout);
    const idx = leafIds.indexOf(focusedPane.paneId);
    const num = idx >= 0 ? idx + 1 : 1;
    return `Pane ${num} (${basenameOfPath(focusedPane.cwd)})`;
  }, [activeSession, focusedPane]);

  const { activeSessionCount, activeCommands } = useMemo(
    () => collectActiveCommands(sessions),
    [sessions],
  );

  const contextMenuSession = contextMenu.sessionId
    ? sessions.find((s) => s.sessionId === contextMenu.sessionId) ?? null
    : activeSession;
  const contextMenuPane =
    contextMenuSession && contextMenu.paneId
      ? contextMenuSession.panes[contextMenu.paneId] ?? null
      : focusedPane;

  // -------------------------------------------------------------------------
  // HistoryTab handlers
  // -------------------------------------------------------------------------

  const handleReopenHistorySession = useCallback(
    async (sessionId: string, cwdOverride?: string | null) => {
      const existingOpen = sessionsRef.current.find((s) => s.sessionId === sessionId);
      if (existingOpen) {
        if (cwdOverride) {
          // Session is already open — open a fresh terminal tab directly in the requested folder
          await handleNewTab(cwdOverride);
        } else {
          selectSessionTab(sessionId);
        }
        return;
      }

      if (!cwdOverride && typeof ipc.listWindows === "function") {
        try {
          const openWindows = await ipc.listWindows();
          if (openWindows.some((w) => w.label !== windowLabelRef.current)) {
            const focusedOther = await ipc.focusOpenSession(sessionId);
            if (focusedOther) {
              return;
            }
          }
        } catch {
          // Ignore outside Tauri runtime
        }
      }

      const restored = await ipc.restoreSession({
        session_id: sessionId,
        cwd_override: cwdOverride ?? null,
      });
      openRestoredSessions(restored);
      void refreshClosedStack();
    },
    [handleNewTab, openRestoredSessions, refreshClosedStack, selectSessionTab],
  );

  const handleJumpToOpenSession = useCallback(
    async (sessionId: string, paneId?: string | null) => {
      const local = sessionsRef.current.find((s) => s.sessionId === sessionId);
      if (local) {
        updateActiveSessionId(sessionId);
        setHistoryTabActive(false);
        setSettingsTabActive(false);
        const targetPaneId =
          paneId && containsPane(local.layout, paneId) ? paneId : local.focusedPaneId;
        if (targetPaneId) {
          handleFocusPane(sessionId, targetPaneId);
        }
        return;
      }
      const focused = await ipc.focusOpenSession(sessionId);
      if (!focused) {
        // Session may be live in termond (adopt it) or crashed/closed (restore it cleanly).
        const adopted = await adoptLiveSessions([sessionId], sessionId);
        if (adopted === 0) {
          await handleReopenHistorySession(sessionId);
        }
      }
    },
    [adoptLiveSessions, handleFocusPane, handleReopenHistorySession, updateActiveSessionId],
  );

  const handleReopenHistorySplit = useCallback(
    async (sessionId: string, pane: PaneRecord) => {
      if (typeof ipc.restorePane === "function") {
        const restored = await ipc.restorePane({ pane_id: pane.id });
        const ownedHere = sessionsRef.current.some((s) => s.sessionId === sessionId);
        if (!ownedHere) {
          const focusedOther = await ipc.focusOpenSession(sessionId);
          if (focusedOther) {
            void refreshClosedStack();
            bumpHistoryRefresh();
            return;
          }
        }
        openRestoredSessions(restored);
        void refreshClosedStack();
        bumpHistoryRefresh();
        return;
      }

      const restored = await ipc.restoreSession({
        session_id: sessionId,
        cwd_override: pane.last_cwd,
      });
      openRestoredSessions(restored);
      void refreshClosedStack();
    },
    [bumpHistoryRefresh, openRestoredSessions, refreshClosedStack],
  );

  const handleRestoreHistoryBatch = useCallback(
    async (stackId: number, sessionIds?: string[]) => {
      const restored = await ipc.restoreBatch({
        stack_id: stackId,
        session_ids: sessionIds,
      });
      openRestoredSessions(restored);
      void refreshClosedStack();
    },
    [openRestoredSessions, refreshClosedStack],
  );

  const handleUpdateConfig = useCallback(async (nextConfig: Config) => {
    setConfig(nextConfig);
    try {
      const saved = await ipc.updateConfig(nextConfig);
      setConfig(saved);
    } catch {
      // Keep optimistic state if daemon rejects transiently
    }
  }, []);

  const activeCommandLogOpen = Boolean(
    activeSession && commandLogOpenBySession[activeSession.sessionId],
  );

  const toggleActiveCommandLog = useCallback(() => {
    const targetSid = activeSessionIdRef.current ?? sessionsRef.current[0]?.sessionId ?? null;
    if (!targetSid) return;
    setCommandLogOpenBySession((prev) => ({
      ...prev,
      [targetSid]: !prev[targetSid],
    }));
  }, []);

  const closeActiveCommandLog = useCallback(() => {
    const targetSid = activeSessionIdRef.current ?? sessionsRef.current[0]?.sessionId ?? null;
    if (!targetSid) return;
    setCommandLogOpenBySession((prev) => {
      if (!prev[targetSid]) return prev;
      const next = { ...prev };
      delete next[targetSid];
      return next;
    });
  }, []);

  // -------------------------------------------------------------------------
  // Render
  // -------------------------------------------------------------------------

  return (
    <div className={`app-shell${incognito ? " app-shell--incognito" : ""}`}>
      <TabBar
        tabs={tabItems}
        activeSessionId={activeSession?.sessionId ?? null}
        incognito={incognito}
        historyTabOpen={historyTabOpen}
        historyTabActive={historyTabActive}
        settingsTabOpen={settingsTabOpen}
        settingsTabActive={settingsTabActive}
        commandLogOpen={activeCommandLogOpen}
        closedStack={incognito ? [] : closedStack}
        onSelectTab={selectSessionTab}
        onCloseTab={(sessionId) => {
          void handleCloseTab(sessionId);
        }}
        onReorderTabs={handleReorderTabs}
        onNewTab={() => {
          void handleNewTab();
        }}
        onSelectHistoryTab={() => {
          setHistoryTabActive(true);
          setSettingsTabActive(false);
          void refreshClosedStack();
        }}
        onCloseHistoryTab={handleCloseHistoryTab}
        onOpenHistory={handleOpenHistory}
        onSelectSettingsTab={handleOpenSettings}
        onCloseSettingsTab={handleCloseSettingsTab}
        onToggleCommandLog={toggleActiveCommandLog}
        onToggleSettings={handleOpenSettings}
        onRestoreClosedEntry={
          incognito
            ? undefined
            : (entry) => {
                void handleRestoreClosedEntry(entry);
              }
        }
        onUndoClose={
          incognito
            ? undefined
            : () => {
                void handleUndoClose();
              }
        }
        onListTransferTargets={handleListTransferTargets}
        onMoveTabToWindow={(sessionId, targetWindowLabel) => {
          void handleMoveTabToWindow(sessionId, targetWindowLabel);
        }}
        onDetachTabToNewWindow={(sessionId) => {
          void handleDetachTabToNewWindow(sessionId);
        }}
        onMergeAllWindows={() => {
          void handleMergeAllWindows();
        }}
        onUpdateTabDragHover={handleUpdateTabDragHover}
        onClearTabDragHover={handleClearTabDragHover}
        onCompleteCrossWindowTabDrag={handleCompleteCrossWindowTabDrag}
        externalDropPreview={externalDropPreview}
      />

      {!incognito && crashedSessions.length > 0 && (
        <div className="crash-banner" role="alert">
          <span className="crash-banner__text">
            Termon closed unexpectedly with {crashedSessions.length} active{" "}
            {crashedSessions.length === 1 ? "session" : "sessions"}.
          </span>
          <div className="crash-banner__actions">
            <button
              type="button"
              className="crash-banner__btn crash-banner__btn--primary"
              onClick={() => {
                void handleRestoreCrashedSessions();
              }}
            >
              Restore Previous Sessions ({crashedSessions.length})
            </button>
            <button
              type="button"
              className="crash-banner__btn crash-banner__btn--ghost"
              onClick={() => {
                void handleDismissCrashedSessions();
              }}
            >
              Dismiss
            </button>
          </div>
        </div>
      )}

      <main className="app-workspace">
        <div className="app-workspace__main">
          {findBarOpen && !historyTabActive && !settingsTabActive && (
            <div className="find-bar" role="search" aria-label="Find in pane">
              <input
                ref={findInputRef}
                type="search"
                className="find-bar__input"
                aria-label="Find in pane"
                placeholder="Find in pane…"
                value={findQuery}
                onChange={(e) => {
                  const val = e.target.value;
                  setFindQuery(val);
                  runFind("next", val);
                }}
                onKeyDown={handleFindInputKeyDown}
              />
              {findNotFound && findQuery.length > 0 && (
                <span className="find-bar__status">No matches</span>
              )}
              <button
                type="button"
                className="find-bar__btn"
                aria-label="Previous match"
                title="Previous match (Shift+Enter)"
                onClick={() => runFind("prev")}
              >
                ↑
              </button>
              <button
                type="button"
                className="find-bar__btn"
                aria-label="Next match"
                title="Next match (Enter)"
                onClick={() => runFind("next")}
              >
                ↓
              </button>
              <button
                type="button"
                className="find-bar__close"
                aria-label="Close find bar"
                onClick={handleCloseFindBar}
              >
                ×
              </button>
            </div>
          )}

          {!incognito && historyTabOpen && (
            <div
              className={`app-workspace__session${historyTabActive ? "" : " app-workspace__session--hidden"}`}
              aria-hidden={!historyTabActive || undefined}
            >
              <HistoryTab
                isVisible={historyTabActive}
                refreshTick={historyRefreshTick}
                closedStack={incognito ? [] : closedStack}
                initialInspectSessionId={inspectTarget?.sessionId ?? null}
                initialInspectPaneId={inspectTarget?.paneId ?? null}
                initialInspectSeq={inspectTarget?.seq ?? 0}
                onJumpToOpenSession={handleJumpToOpenSession}
                onReopenSession={handleReopenHistorySession}
                onReopenSplit={handleReopenHistorySplit}
                onRestoreBatch={handleRestoreHistoryBatch}
                onCloseAndDeleteSession={handleCloseAndDeleteSession}
                onRefreshClosedStack={refreshClosedStack}
                onClose={handleCloseHistoryTab}
              />
            </div>
          )}

          {settingsTabOpen && (
            <div
              className={`app-workspace__session${settingsTabActive ? "" : " app-workspace__session--hidden"}`}
              aria-hidden={!settingsTabActive || undefined}
            >
              <SettingsTab
                config={config}
                onUpdateConfig={handleUpdateConfig}
                onOpenConfigFile={() => ipc.openConfigFile()}
                onClose={handleCloseSettingsTab}
              />
            </div>
          )}

          {sessions.length === 0 && !historyTabActive && !settingsTabActive && initialized && (
            <div className="app-workspace__empty">
              <p>No open terminal sessions.</p>
              <button
                type="button"
                className="btn btn--secondary"
                onClick={() => {
                  void handleNewTab();
                }}
              >
                New Tab
              </button>
            </div>
          )}

          {sessions.map((sess) => {
            const isVisible =
              !historyTabActive && !settingsTabActive && sess.sessionId === activeSession?.sessionId;
            return (
              <div
                key={sess.sessionId}
                className={`app-workspace__session${isVisible ? "" : " app-workspace__session--hidden"}`}
                aria-hidden={!isVisible || undefined}
              >
                <SplitContainer
                  layout={sess.layout}
                  zoomedPaneId={sess.zoomedPaneId}
                  onResizeSplit={(firstPaneId, secondPaneId, ratio) =>
                    handleResizeSplit(sess.sessionId, firstPaneId, secondPaneId, ratio)
                  }
                  onUnzoom={() => handleToggleZoom(sess.sessionId, sess.zoomedPaneId)}
                  renderPane={(paneId) => {
                    const pane = sess.panes[paneId];
                    if (!pane) return null;
                    return (
                      <TerminalPane
                        key={paneId}
                        ref={(handle) => registerPaneHandle(paneId, handle)}
                        paneId={paneId}
                        sessionId={sess.sessionId}
                        cwd={pane.cwd}
                        title={pane.title}
                        focused={isVisible && sess.focusedPaneId === paneId}
                        altScreen={pane.altScreen}
                        keymapPreset={config.keymap_preset}
                        altScreenPassthrough={config.alt_screen_passthrough}
                        smoothScrolling={config.smooth_scrolling ?? true}
                        terminalTheme={resolvedTheme.xtermTheme}
                        fontSize={resolvedTheme.config.font_size}
                        windowOpacityPct={resolvedTheme.config.window_opacity_pct}
                        restoredScrollback={pane.restoredScrollback}
                        liveReattach={pane.liveReattach}
                        cwdFallbackNotice={pane.cwdFallbackNotice}
                        smartResume={pane.smartResume}
                        onInput={handleTerminalInput}
                        onResize={handleTerminalResize}
                        onFocus={(focusedId) => handleFocusPane(sess.sessionId, focusedId)}
                        onDismissSmartResume={() =>
                          handleDismissSmartResume(sess.sessionId, paneId)
                        }
                        onDismissNotice={() => handleDismissNotice(sess.sessionId, paneId)}
                        onContextMenu={(event, targetPaneId, hasSelection) =>
                          handlePaneContextMenu(event, sess.sessionId, targetPaneId, hasSelection)
                        }
                        onShortcutAction={handleShortcutAction}
                        subscribePtyData={subscribePtyData}
                      />
                    );
                  }}
                />
              </div>
            );
          })}
        </div>

        {!historyTabActive && !settingsTabActive && sessions.length > 0 && (
          <CommandLogSidebar
            open={activeCommandLogOpen}
            commands={focusedPane?.commands ?? []}
            focusedPaneId={focusedPane?.paneId ?? null}
            focusedPaneLabel={focusedPaneLabel}
            paneCount={activeSession ? countPanes(activeSession.layout) : 1}
            previousSessionCount={focusedPane?.previousSessionCount ?? 0}
            onClose={closeActiveCommandLog}
            onJumpToLine={(line) => {
              if (focusedPane) {
                paneHandlesRef.current.get(focusedPane.paneId)?.scrollToLine(line);
              }
            }}
          />
        )}
      </main>

      <ContextMenu
        open={contextMenu.open}
        x={contextMenu.x}
        y={contextMenu.y}
        hasSelection={contextMenu.hasSelection}
        isZoomed={Boolean(
          contextMenuSession &&
            contextMenuPane &&
            contextMenuSession.zoomedPaneId === contextMenuPane.paneId,
        )}
        commandLogOpen={activeCommandLogOpen}
        incognito={incognito}
        keymapPreset={config.keymap_preset}
        onClose={() => setContextMenu((prev) => ({ ...prev, open: false }))}
        onCopy={() => handleCopyFromPane(contextMenuPane?.paneId ?? null)}
        onPaste={() => {
          void handlePasteToPane(contextMenuPane?.paneId ?? null);
        }}
        onSplit={(direction) => {
          void handleSplitPane(
            direction,
            contextMenuSession?.sessionId ?? null,
            contextMenuPane?.paneId ?? null,
          );
        }}
        onToggleZoom={() =>
          handleToggleZoom(
            contextMenuSession?.sessionId ?? null,
            contextMenuPane?.paneId ?? null,
          )
        }
        onClosePane={() => {
          if (contextMenuSession && contextMenuPane) {
            void handleClosePane(contextMenuSession.sessionId, contextMenuPane.paneId);
          }
        }}
        onClear={() => {
          if (contextMenuPane) {
            paneHandlesRef.current.get(contextMenuPane.paneId)?.clear();
          }
        }}
        onFindInPane={() => {
          setFindBarOpen(true);
          setFindNotFound(false);
          setTimeout(() => {
            findInputRef.current?.focus();
            findInputRef.current?.select();
          }, 0);
        }}
        onOpenFolder={() => {
          if (contextMenuPane?.cwd) {
            void ipc.openFolderInFileManager(contextMenuPane.cwd).catch(() => {});
          }
        }}
        onCopyPath={() => {
          if (!contextMenuPane?.cwd) return;
          if (typeof ipc.writeClipboardText === "function") {
            void ipc.writeClipboardText(contextMenuPane.cwd).catch(() => {});
          } else if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
            void navigator.clipboard.writeText(contextMenuPane.cwd).catch(() => {});
          }
        }}
        onToggleCommandLog={toggleActiveCommandLog}
        onOpenHistory={handleOpenHistory}
        onInspectPaneHistory={() => {
          if (contextMenuSession) {
            setInspectTarget((prev) => ({
              sessionId: contextMenuSession.sessionId,
              paneId: contextMenuPane?.paneId ?? null,
              seq: (prev?.seq ?? 0) + 1,
            }));
          }
          handleOpenHistory();
        }}
        onNewTab={() => {
          void handleNewTab();
        }}
        onNewWindow={() => {
          const active = getActiveSession();
          const focusedPane = active ? active.panes[active.focusedPaneId] : null;
          void ipc.openNewWindow(incognitoRef.current, focusedPane?.cwd ?? null).catch(() => {});
        }}
        onNewAnonymousWindow={() => {
          void ipc.openNewWindow(true).catch(() => {});
        }}
        onOpenPreferences={handleOpenSettings}
      />

      <ConfirmCloseModal
        open={confirmCloseOpen}
        activeSessionCount={activeSessionCount || sessions.length}
        activeCommands={activeCommands}
        undoGraceSecs={config.undo_grace_secs}
        onConfirm={() => {
          void performWindowClose();
        }}
        onCancel={() => setConfirmCloseOpen(false)}
      />
    </div>
  );
}

export default App;
