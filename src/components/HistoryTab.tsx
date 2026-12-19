import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ipc,
  type ClosedStackEntry,
  type CommandRecord,
  type DeleteHistoryTarget,
  type HistoryFilter,
  type HistorySessionSummary,
  type HistoryStatusFilter,
  type PaneRecord,
  type SessionInspection,
} from "../lib/ipc";
import { shortenCwd, stripAnsi } from "./CommandLogSidebar";

export type HistoryDateRange = "all" | "today" | "7d" | "30d";
export type ClearHistoryRange = "last_hour" | "today" | "all";

export interface HistoryCommandItem extends CommandRecord {
  output_preview?: string | null;
}

export interface HistoryTabProps {
  /** Whether the History tab is currently visible (stays mounted while hidden to preserve inspect/filter state). */
  isVisible?: boolean;
  /** Monotonic tick bumped by parent when daemon grace/close events occur so visible History updates live. */
  refreshTick?: number;
  /** Preloaded or controlled sessions list; when omitted, fetched via `onListHistory` / `ipc.listHistory`. */
  sessions?: HistorySessionSummary[];
  /** Closed stack entries used to render multi-session Closed-Together Batches. */
  closedStack?: ClosedStackEntry[];
  /** Optional home directory path used to shorten CWDs with `~`. */
  homeDir?: string | null;
  /** Optional session ID to immediately open in the Inspect drawer (e.g. from right-click "Inspect Pane History"). */
  initialInspectSessionId?: string | null;
  /** Optional pane ID to highlight/filter within the Inspect drawer. */
  initialInspectPaneId?: string | null;
  /** Monotonic sequence bumped by parent whenever an external Inspect request fires. */
  initialInspectSeq?: number;
  /** Loader for filtered history queries (defaults to `ipc.listHistory` in uncontrolled mode). */
  onListHistory?: (filter: HistoryFilter) => Promise<HistorySessionSummary[]>;
  /** Loader for full session inspection (defaults to `ipc.inspectSession`). */
  onInspectSession?: (sessionId: string) => Promise<SessionInspection | null>;
  /** Jumps to an active session (and optionally focuses a specific pane). Defaults to `ipc.focusOpenSession`. */
  onJumpToOpenSession?: (sessionId: string, paneId?: string | null) => void | Promise<void>;
  /** Reopens a closed session or opens a session in a specific folder override. Defaults to `ipc.restoreSession`. */
  onReopenSession?: (sessionId: string, cwdOverride?: string | null) => void | Promise<void>;
  /** Optional handler for reopening a closed split pane from the Inspect drawer (falls back to `onReopenSession(sessionId, pane.last_cwd)`). */
  onReopenSplit?: (sessionId: string, pane: PaneRecord) => void | Promise<void>;
  /** Restores a multi-session closed-together batch. Defaults to `ipc.restoreBatch`. */
  onRestoreBatch?: (stackId: number, sessionIds?: string[]) => void | Promise<void>;
  /** Deletes a command, pane, session, or clears history by time range. Defaults to `ipc.deleteHistory`. */
  onDeleteHistory?: (target: DeleteHistoryTarget) => void | Promise<void>;
  /** Closes an active open session tab and permanently deletes it (including linked AI chats). */
  onCloseAndDeleteSession?: (sessionId: string) => void | Promise<void>;
  /** Optional custom handler for deleting a closed-together batch entry. */
  onDeleteBatch?: (entry: ClosedStackEntry) => void | Promise<void>;
  /** Optional callback to refresh the closed stack after restore/delete mutations. */
  onRefreshClosedStack?: () => void | Promise<void>;
  /** Optional handler for closing the History tab. */
  onClose?: () => void;
}

const SEARCH_DEBOUNCE_MS = 100;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;

const textDecoder = new TextDecoder("utf-8", { fatal: false });

const STATUS_PILLS: Array<{ value: HistoryStatusFilter; label: string }> = [
  { value: "all", label: "All" },
  { value: "open", label: "Open" },
  { value: "closed", label: "Closed" },
  { value: "failed", label: "Failed" },
];

const DATE_RANGE_OPTIONS: Array<{ value: HistoryDateRange; label: string }> = [
  { value: "all", label: "All Time" },
  { value: "today", label: "Today" },
  { value: "7d", label: "Last 7 Days" },
  { value: "30d", label: "Last 30 Days" },
];

const CLEAR_RANGE_OPTIONS: Array<{ value: ClearHistoryRange; label: string }> = [
  { value: "last_hour", label: "Last Hour" },
  { value: "today", label: "Today" },
  { value: "all", label: "All Time" },
];

function startOfTodayMs(nowMs: number = Date.now()): number {
  const d = new Date(nowMs);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

export function computeDateRangeSinceTs(
  range: HistoryDateRange,
  nowMs: number = Date.now(),
): number | null {
  switch (range) {
    case "today":
      return startOfTodayMs(nowMs);
    case "7d":
      return nowMs - 7 * DAY_MS;
    case "30d":
      return nowMs - 30 * DAY_MS;
    case "all":
    default:
      return null;
  }
}

export function computeClearSinceTs(
  range: ClearHistoryRange,
  nowMs: number = Date.now(),
): number | null {
  switch (range) {
    case "last_hour":
      return nowMs - HOUR_MS;
    case "today":
      return startOfTodayMs(nowMs);
    case "all":
    default:
      return null;
  }
}

function isGzipBytes(blob: number[]): boolean {
  return blob.length >= 2 && blob[0] === 0x1f && blob[1] === 0x8b;
}

function decodeCommandOutputSync(cmd: HistoryCommandItem): {
  text: string | null;
  needsAsyncGzip: boolean;
} {
  if (typeof cmd.output_preview === "string") {
    return { text: stripAnsi(cmd.output_preview), needsAsyncGzip: false };
  }
  if (!cmd.output_blob || cmd.output_blob.length === 0) {
    return { text: null, needsAsyncGzip: false };
  }
  if (isGzipBytes(cmd.output_blob)) {
    return { text: null, needsAsyncGzip: true };
  }
  return {
    text: stripAnsi(textDecoder.decode(new Uint8Array(cmd.output_blob))),
    needsAsyncGzip: false,
  };
}

async function decompressCommandGzip(blob: number[]): Promise<string | null> {
  if (typeof DecompressionStream === "undefined") {
    return null;
  }
  try {
    const bytes = new Uint8Array(blob);
    const ds = new DecompressionStream("gzip");
    const writer = ds.writable.getWriter();
    const reader = ds.readable.getReader();

    const writeTask = (async () => {
      await writer.write(bytes);
      await writer.close();
    })();
    writeTask.catch(() => {
      // Guard against unhandled rejection if readTask rejects first on malformed gzip bytes
    });

    const readTask = (async () => {
      const chunks: Uint8Array[] = [];
      let totalLen = 0;
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        if (value) {
          chunks.push(value);
          totalLen += value.byteLength;
        }
      }
      const merged = new Uint8Array(totalLen);
      let offset = 0;
      for (const chunk of chunks) {
        merged.set(chunk, offset);
        offset += chunk.byteLength;
      }
      return merged;
    })();
    readTask.catch(() => {
      // Guard against unhandled rejection if writeTask rejects first
    });

    const [merged] = await Promise.all([readTask, writeTask]);
    return stripAnsi(textDecoder.decode(merged));
  } catch {
    return null;
  }
}

const SHORT_MONTHS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
];

function formatClock(timestampMs: number): string {
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) return "--:--";
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  return `${hours}:${minutes}`;
}

function formatDateTime(timestampMs: number): string {
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) return "--:--";
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  const clock = formatClock(timestampMs);
  if (sameDay) return clock;
  return `${SHORT_MONTHS[date.getMonth()]} ${date.getDate()}, ${clock}`;
}

function formatDuration(startedAt: number, endedAt: number | null): string | null {
  if (endedAt === null) return null;
  const diffMs = Math.max(0, endedAt - startedAt);
  if (diffMs < 1000) return `${diffMs}ms`;
  if (diffMs < 60_000) return `${(diffMs / 1000).toFixed(1)}s`;
  const totalSec = Math.floor(diffMs / 1000);
  if (totalSec < 3600) {
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    return `${mins}m ${secs}s`;
  }
  const hrs = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  return `${hrs}h ${mins}m`;
}

function formatPaneCountSummary(summary: HistorySessionSummary): string {
  const { total_pane_count, active_pane_count, closed_pane_count } = summary;
  if (total_pane_count <= 1) {
    return `1 pane (${active_pane_count > 0 ? "open" : "closed"})`;
  }
  if (active_pane_count > 0 && closed_pane_count > 0) {
    return `${total_pane_count} panes total: ${active_pane_count} open, ${closed_pane_count} closed`;
  }
  if (active_pane_count > 0) {
    return `${total_pane_count} panes total: ${active_pane_count} open`;
  }
  return `${total_pane_count} panes total: ${closed_pane_count} closed`;
}

function formatPaneSplitLabel(pane: PaneRecord): string {
  if (!pane.parent_pane_id || !pane.split_direction) {
    return "Main";
  }
  return pane.split_direction === "vertical" ? "Split ◫" : "Split ⬓";
}

function getCommandStatusBadge(
  cmd: CommandRecord,
  canBeRunning: boolean,
): {
  label: string;
  title: string;
  modifier: "success" | "error" | "running" | "stopped";
} {
  if (cmd.exit_code === 0) {
    return { label: "✓", title: "Exited with code 0", modifier: "success" };
  }
  if (cmd.exit_code !== null) {
    return {
      label: `✗ ${cmd.exit_code}`,
      title: `Exited with code ${cmd.exit_code}`,
      modifier: "error",
    };
  }
  if (cmd.was_fg_at_close) {
    return { label: "⏹", title: "Active when session closed", modifier: "stopped" };
  }
  if (cmd.ended_at === null && canBeRunning) {
    return { label: "▶", title: "Running", modifier: "running" };
  }
  return { label: "⏹", title: "Ended", modifier: "stopped" };
}

function formatSessionDisplayTitle(raw: string | null | undefined): string {
  const trimmed = (raw ?? "").trim();
  if (!trimmed) return "shell";
  if (/^[A-Za-z]:[\\/]/.test(trimmed)) {
    const base = trimmed.split(/[\\/]/).pop() ?? trimmed;
    if (/^(?:powershell|pwsh)\.exe$/i.test(base)) return "PowerShell";
    if (/^cmd\.exe$/i.test(base)) return "Command Prompt";
  }
  return trimmed;
}

function matchesClientFilter(
  summary: HistorySessionSummary,
  query: string,
  status: HistoryStatusFilter,
  sinceTs: number | null,
  homeDir: string | null,
): boolean {
  if (status === "open" && summary.session.state !== "active") {
    return false;
  }
  if (status === "closed" && summary.session.state !== "closed") {
    return false;
  }
  if (status === "failed" && summary.failed_command_count <= 0) {
    return false;
  }
  if (sinceTs !== null && summary.session.last_accessed_at < sinceTs) {
    return false;
  }
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if (summary.session.title.toLowerCase().includes(q)) return true;
  return summary.folder_trail.some(
    (folder) =>
      folder.toLowerCase().includes(q) || shortenCwd(folder, homeDir).toLowerCase().includes(q),
  );
}

export function HistoryTab({
  isVisible = true,
  refreshTick = 0,
  sessions,
  closedStack = [],
  homeDir = null,
  initialInspectSessionId = null,
  initialInspectPaneId = null,
  initialInspectSeq = 0,
  onListHistory,
  onInspectSession,
  onJumpToOpenSession,
  onReopenSession,
  onReopenSplit,
  onRestoreBatch,
  onDeleteHistory,
  onCloseAndDeleteSession,
  onDeleteBatch,
  onRefreshClosedStack,
  onClose,
}: HistoryTabProps) {
  const [searchInput, setSearchInput] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
  const [statusFilter, setStatusFilter] = useState<HistoryStatusFilter>("all");
  const [dateRange, setDateRange] = useState<HistoryDateRange>("all");

  const [fetchedSessions, setFetchedSessions] = useState<HistorySessionSummary[] | null>(null);
  const [loadingList, setLoadingList] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [deletedSessionIds, setDeletedSessionIds] = useState<Set<string>>(() => new Set());
  const [dismissedBatchIds, setDismissedBatchIds] = useState<Set<number>>(() => new Set());

  // Clear History dropdown & inline confirmation state
  const [clearMenuOpen, setClearMenuOpen] = useState(false);
  const [pendingClearRange, setPendingClearRange] = useState<ClearHistoryRange | null>(null);
  const clearMenuRef = useRef<HTMLDivElement | null>(null);

  // Caution confirmation modal when deleting a still-open session from History
  const [pendingDeleteOpenSession, setPendingDeleteOpenSession] = useState<{
    sessionId: string;
    title: string;
  } | null>(null);
  const [deletingOpenSession, setDeletingOpenSession] = useState(false);

  // Slide-over Inspect Drawer state
  const [inspectedSessionId, setInspectedSessionId] = useState<string | null>(
    initialInspectSessionId,
  );
  const [highlightedPaneId, setHighlightedPaneId] = useState<string | null>(initialInspectPaneId);
  const [inspectPaneFilter, setInspectPaneFilter] = useState<string | "all">(
    initialInspectPaneId ?? "all",
  );
  const [inspection, setInspection] = useState<SessionInspection | null>(null);
  const [loadingInspect, setLoadingInspect] = useState(false);
  const [inspectError, setInspectError] = useState<string | null>(null);
  const [expandedCommandIds, setExpandedCommandIds] = useState<Set<number>>(() => new Set());
  const [decodedGzipCache, setDecodedGzipCache] = useState<Record<string, string | null>>({});
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const lastControlledFilterKeyRef = useRef<string>("\0all\0all");
  const listRequestIdRef = useRef(0);
  const inspectRequestIdRef = useRef(0);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const onListHistoryRef = useRef(onListHistory);
  onListHistoryRef.current = onListHistory;
  const onInspectSessionRef = useRef(onInspectSession);
  onInspectSessionRef.current = onInspectSession;

  const isControlledSessions = sessions !== undefined;

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  // Debounce search input by 100ms
  useEffect(() => {
    if (searchInput === debouncedQuery) return;
    const timer = setTimeout(() => {
      setDebouncedQuery(searchInput);
    }, SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [searchInput, debouncedQuery]);

  const buildFilter = useCallback((): HistoryFilter => {
    const trimmed = debouncedQuery.trim();
    return {
      query: trimmed.length > 0 ? trimmed : null,
      status: statusFilter,
      since_ts: computeDateRangeSinceTs(dateRange),
      until_ts: null,
      limit: null,
    };
  }, [debouncedQuery, statusFilter, dateRange]);

  const refreshHistoryList = useCallback(
    async (silent = false) => {
      const loader = onListHistoryRef.current ?? (!isControlledSessions ? ipc.listHistory : null);
      if (!loader) return;

      const reqId = ++listRequestIdRef.current;
      if (!silent) {
        setLoadingList(true);
        setListError(null);
      }
      try {
        const next = await loader(buildFilter());
        if (listRequestIdRef.current === reqId) {
          setFetchedSessions(next);
          setListError(null);
        }
      } catch (err) {
        if (listRequestIdRef.current === reqId && !silent) {
          setListError(err instanceof Error ? err.message : "Failed to load history");
        }
      } finally {
        if (listRequestIdRef.current === reqId) {
          setLoadingList(false);
        }
      }
    },
    [isControlledSessions, buildFilter],
  );

  // Fetch history on mount (uncontrolled) and whenever filter inputs change.
  // Tracks the last controlled filter key so <StrictMode> double-invocation and
  // parent callback identity changes never trigger spurious fetches.
  useEffect(() => {
    const filterKey = `${debouncedQuery}\0${statusFilter}\0${dateRange}`;
    if (isControlledSessions) {
      if (lastControlledFilterKeyRef.current === filterKey) {
        return;
      }
      lastControlledFilterKeyRef.current = filterKey;
      if (onListHistoryRef.current) {
        void refreshHistoryList();
      }
      return;
    }

    void refreshHistoryList();
  }, [isControlledSessions, debouncedQuery, statusFilter, dateRange, refreshHistoryList]);

  const loadInspection = useCallback(async (sessionId: string, paneId: string | null = null) => {
    const reqId = ++inspectRequestIdRef.current;
    setInspectedSessionId(sessionId);
    setHighlightedPaneId(paneId);
    setInspectPaneFilter(paneId ?? "all");
    setExpandedCommandIds(new Set());
    setInspectError(null);
    setLoadingInspect(true);

    try {
      const loader = onInspectSessionRef.current ?? ipc.inspectSession;
      const result = await loader(sessionId);
      if (inspectRequestIdRef.current === reqId) {
        setInspection(result);
        if (paneId && result && !result.panes.some((p) => p.id === paneId)) {
          setInspectPaneFilter("all");
        }
      }
    } catch (err) {
      if (inspectRequestIdRef.current === reqId) {
        setInspection(null);
        setInspectError(err instanceof Error ? err.message : "Failed to inspect session");
      }
    } finally {
      if (inspectRequestIdRef.current === reqId) {
        setLoadingInspect(false);
      }
    }
  }, []);

  const refreshInspectionSilent = useCallback(async (sessionId: string) => {
    const reqId = ++inspectRequestIdRef.current;
    try {
      const loader = onInspectSessionRef.current ?? ipc.inspectSession;
      const result = await loader(sessionId);
      if (inspectRequestIdRef.current === reqId) {
        if (!result) {
          setInspectedSessionId(null);
          setHighlightedPaneId(null);
          setInspection(null);
        } else {
          setInspection(result);
        }
      }
    } catch {
      // Keep existing inspection snapshot visible if background refresh fails
    }
  }, []);

  // Sync external initialInspectSessionId / initialInspectPaneId (e.g., right-click "Inspect Pane History")
  useEffect(() => {
    if (initialInspectSessionId) {
      void loadInspection(initialInspectSessionId, initialInspectPaneId ?? null);
    }
  }, [initialInspectSessionId, initialInspectPaneId, initialInspectSeq, loadInspection]);

  // When switching back to the already-mounted History tab, silently refresh data in place
  // so the open Inspect drawer, search/filters, pane filter, expanded commands, and scroll stay intact.
  const wasVisibleRef = useRef<boolean>(isVisible);
  useEffect(() => {
    const becameVisible = isVisible && !wasVisibleRef.current;
    wasVisibleRef.current = isVisible;
    if (!becameVisible) return;

    void refreshHistoryList(true);
    if (inspectedSessionId) {
      void refreshInspectionSilent(inspectedSessionId);
    }
  }, [isVisible, inspectedSessionId, refreshHistoryList, refreshInspectionSilent]);

  // Also silently refresh while visible whenever daemon lifecycle events (e.g. undo_grace_expired) arrive
  const lastRefreshTickRef = useRef<number>(refreshTick);
  useEffect(() => {
    if (refreshTick === lastRefreshTickRef.current) return;
    lastRefreshTickRef.current = refreshTick;
    if (!isVisible) return;

    void refreshHistoryList(true);
    if (inspectedSessionId) {
      void refreshInspectionSilent(inspectedSessionId);
    }
  }, [refreshTick, isVisible, inspectedSessionId, refreshHistoryList, refreshInspectionSilent]);

  // Close Caution modal / Clear History dropdown / Inspect drawer on outside click or Escape (capture phase)
  useEffect(() => {
    if (!isVisible || (!clearMenuOpen && !inspectedSessionId && !pendingDeleteOpenSession)) return;

    const handleMouseDown = (event: MouseEvent) => {
      if (
        clearMenuOpen &&
        clearMenuRef.current &&
        !clearMenuRef.current.contains(event.target as Node)
      ) {
        setClearMenuOpen(false);
        setPendingClearRange(null);
      }
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (pendingDeleteOpenSession) {
        event.preventDefault();
        event.stopPropagation();
        if (!deletingOpenSession) {
          setPendingDeleteOpenSession(null);
        }
      } else if (clearMenuOpen) {
        event.preventDefault();
        event.stopPropagation();
        setClearMenuOpen(false);
        setPendingClearRange(null);
      } else if (inspectedSessionId) {
        event.preventDefault();
        event.stopPropagation();
        setInspectedSessionId(null);
        setHighlightedPaneId(null);
        setInspection(null);
      }
    };

    window.addEventListener("mousedown", handleMouseDown, true);
    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      window.removeEventListener("mousedown", handleMouseDown, true);
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [isVisible, clearMenuOpen, inspectedSessionId, pendingDeleteOpenSession, deletingOpenSession]);

  // Lazily decompress gzipped command outputs only when expanded in the Inspect drawer
  useEffect(() => {
    if (!inspection || expandedCommandIds.size === 0) return;

    let cancelled = false;
    for (const cmd of inspection.commands) {
      if (!expandedCommandIds.has(cmd.id)) continue;
      const cacheKey = `${cmd.id}:${cmd.output_blob?.length ?? 0}`;
      if (cacheKey in decodedGzipCache) continue;
      const sync = decodeCommandOutputSync(cmd);
      if (sync.needsAsyncGzip && cmd.output_blob) {
        const blob = cmd.output_blob;
        void decompressCommandGzip(blob).then((decoded) => {
          if (!cancelled) {
            setDecodedGzipCache((prev) => ({ ...prev, [cacheKey]: decoded }));
          }
        });
      }
    }

    return () => {
      cancelled = true;
    };
  }, [inspection, expandedCommandIds, decodedGzipCache]);

  const multiSessionBatches = useMemo(
    () =>
      closedStack.filter(
        (entry) =>
          entry.kind === "session_batch" &&
          entry.target_ids.length > 1 &&
          entry.restored_at === null &&
          !dismissedBatchIds.has(entry.id),
      ),
    [closedStack, dismissedBatchIds],
  );

  // Visible session summaries sorted by last_accessed_at DESC (client-side fallback guaranteed)
  const visibleSessions = useMemo(() => {
    const base = fetchedSessions ?? sessions ?? [];
    const sinceTs = computeDateRangeSinceTs(dateRange);
    const shouldClientFilter = fetchedSessions === null && isControlledSessions && !onListHistory;

    return base
      .filter((summary) => !deletedSessionIds.has(summary.session.id))
      .filter((summary) =>
        shouldClientFilter
          ? matchesClientFilter(summary, debouncedQuery, statusFilter, sinceTs, homeDir)
          : true,
      )
      .slice()
      .sort(
        (a, b) =>
          b.session.last_accessed_at - a.session.last_accessed_at ||
          b.session.opened_at - a.session.opened_at,
      );
  }, [
    fetchedSessions,
    sessions,
    deletedSessionIds,
    isControlledSessions,
    onListHistory,
    debouncedQuery,
    statusFilter,
    dateRange,
    homeDir,
  ]);

  const handleJump = useCallback(
    async (sessionId: string, paneId?: string | null) => {
      try {
        if (onJumpToOpenSession) {
          if (paneId !== undefined) {
            await onJumpToOpenSession(sessionId, paneId);
          } else {
            await onJumpToOpenSession(sessionId);
          }
        } else {
          await ipc.focusOpenSession(sessionId);
        }
      } catch (err) {
        setListError(err instanceof Error ? err.message : "Failed to focus open session");
      }
    },
    [onJumpToOpenSession],
  );

  const handleReopen = useCallback(
    async (sessionId: string, cwdOverride?: string | null) => {
      try {
        if (onReopenSession) {
          if (cwdOverride !== undefined) {
            await onReopenSession(sessionId, cwdOverride);
          } else {
            await onReopenSession(sessionId);
          }
        } else {
          await ipc.restoreSession({ session_id: sessionId, cwd_override: cwdOverride ?? null });
        }
      } catch (err) {
        setListError(err instanceof Error ? err.message : "Failed to reopen session");
      }
    },
    [onReopenSession],
  );

  const handleReopenSplit = useCallback(
    async (sessionId: string, pane: PaneRecord) => {
      if (onReopenSplit) {
        try {
          await onReopenSplit(sessionId, pane);
        } catch (err) {
          setListError(err instanceof Error ? err.message : "Failed to reopen split");
        }
        return;
      }
      await handleReopen(sessionId, pane.last_cwd);
    },
    [onReopenSplit, handleReopen],
  );

  const handleRestoreBatch = useCallback(
    async (entry: ClosedStackEntry) => {
      try {
        if (onRestoreBatch) {
          await onRestoreBatch(entry.id, entry.target_ids);
        } else {
          await ipc.restoreBatch({ stack_id: entry.id });
        }
        setDismissedBatchIds((prev) => new Set(prev).add(entry.id));
        await onRefreshClosedStack?.();
        if (!isControlledSessions || onListHistory) {
          await refreshHistoryList(true);
        }
      } catch (err) {
        setListError(err instanceof Error ? err.message : "Failed to restore batch");
      }
    },
    [onRestoreBatch, onRefreshClosedStack, isControlledSessions, onListHistory, refreshHistoryList],
  );

  const performDelete = useCallback(
    async (target: DeleteHistoryTarget) => {
      try {
        const deleter = onDeleteHistory ?? ipc.deleteHistory;
        await deleter(target);

        if (target.target === "session") {
          setDeletedSessionIds((prev) => new Set(prev).add(target.session_id));
          if (inspectedSessionId === target.session_id) {
            setInspectedSessionId(null);
            setInspection(null);
          }
        } else if (target.target === "pane") {
          setInspection((prev) => {
            if (!prev) return prev;
            return {
              ...prev,
              panes: prev.panes.filter((p) => p.id !== target.pane_id),
              commands: prev.commands.filter((c) => c.pane_id !== target.pane_id),
              folder_visits: prev.folder_visits.filter((f) => f.pane_id !== target.pane_id),
            };
          });
        } else if (target.target === "command") {
          setInspection((prev) => {
            if (!prev) return prev;
            return {
              ...prev,
              commands: prev.commands.filter((c) => c.id !== target.command_id),
            };
          });
        } else if (target.target === "clear_since") {
          if (target.min_ts === null) {
            setInspectedSessionId(null);
            setInspection(null);
          }
          await onRefreshClosedStack?.();
        }

        if (!isControlledSessions || onListHistory) {
          await refreshHistoryList(true);
        }
      } catch (err) {
        setListError(err instanceof Error ? err.message : "Failed to delete history entry");
      }
    },
    [
      onDeleteHistory,
      inspectedSessionId,
      onRefreshClosedStack,
      isControlledSessions,
      onListHistory,
      refreshHistoryList,
    ],
  );

  const handleDeleteBatch = useCallback(
    async (entry: ClosedStackEntry) => {
      try {
        if (onDeleteBatch) {
          await onDeleteBatch(entry);
        } else {
          const deleter = onDeleteHistory ?? ipc.deleteHistory;
          for (const sessionId of entry.target_ids) {
            await deleter({ target: "session", session_id: sessionId });
          }
        }
        setDismissedBatchIds((prev) => new Set(prev).add(entry.id));
        setDeletedSessionIds((prev) => {
          const next = new Set(prev);
          for (const id of entry.target_ids) {
            next.add(id);
          }
          return next;
        });
        await onRefreshClosedStack?.();
        if (!isControlledSessions || onListHistory) {
          await refreshHistoryList(true);
        }
      } catch (err) {
        setListError(err instanceof Error ? err.message : "Failed to delete batch");
      }
    },
    [
      onDeleteBatch,
      onDeleteHistory,
      onRefreshClosedStack,
      isControlledSessions,
      onListHistory,
      refreshHistoryList,
    ],
  );

  const handleConfirmDeleteOpenSession = useCallback(async () => {
    if (!pendingDeleteOpenSession || deletingOpenSession) return;
    const { sessionId } = pendingDeleteOpenSession;
    setDeletingOpenSession(true);
    try {
      if (onCloseAndDeleteSession) {
        await onCloseAndDeleteSession(sessionId);
      } else {
        await ipc.closeSession(sessionId);
        const deleter = onDeleteHistory ?? ipc.deleteHistory;
        await deleter({ target: "session", session_id: sessionId });
      }
      setPendingDeleteOpenSession(null);
      setDeletedSessionIds((prev) => new Set(prev).add(sessionId));
      if (inspectedSessionId === sessionId) {
        setInspectedSessionId(null);
        setHighlightedPaneId(null);
        setInspection(null);
      }
      await onRefreshClosedStack?.();
      if (!isControlledSessions || onListHistory) {
        await refreshHistoryList(true);
      }
    } catch (err) {
      setPendingDeleteOpenSession(null);
      setListError(err instanceof Error ? err.message : "Failed to close and delete session");
    } finally {
      setDeletingOpenSession(false);
    }
  }, [
    pendingDeleteOpenSession,
    deletingOpenSession,
    onCloseAndDeleteSession,
    onDeleteHistory,
    inspectedSessionId,
    onRefreshClosedStack,
    isControlledSessions,
    onListHistory,
    refreshHistoryList,
  ]);

  const handleConfirmClear = useCallback(async () => {
    if (!pendingClearRange) return;
    const minTs = computeClearSinceTs(pendingClearRange);
    setPendingClearRange(null);
    setClearMenuOpen(false);
    await performDelete({ target: "clear_since", min_ts: minTs });
  }, [pendingClearRange, performDelete]);

  const toggleExpandCommand = useCallback((commandId: number) => {
    setExpandedCommandIds((prev) => {
      const next = new Set(prev);
      if (next.has(commandId)) {
        next.delete(commandId);
      } else {
        next.add(commandId);
      }
      return next;
    });
  }, []);

  const handleCopyText = useCallback((text: string, kind: "command" | "output", cmdId: number) => {
    if (typeof ipc.writeClipboardText === "function") {
      void ipc.writeClipboardText(text).catch(() => {
        // Clipboard write may fail in restricted contexts
      });
    } else if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(text).catch(() => {
        // Clipboard write may fail in restricted contexts
      });
    }
    const key = `${cmdId}:${kind}`;
    setCopiedKey(key);
    if (copyTimerRef.current !== null) {
      clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = setTimeout(() => {
      setCopiedKey((current) => (current === key ? null : current));
    }, 1500);
  }, []);

  // Derived data for Inspect Drawer
  const inspectedPanes = useMemo(() => {
    if (!inspection) return [];
    return [...inspection.panes].sort((a, b) => a.opened_at - b.opened_at);
  }, [inspection]);

  const commandCountsByPane = useMemo(() => {
    const counts = new Map<string, number>();
    if (!inspection) return counts;
    for (const cmd of inspection.commands) {
      counts.set(cmd.pane_id, (counts.get(cmd.pane_id) ?? 0) + 1);
    }
    return counts;
  }, [inspection]);

  const inspectedFolders = useMemo(() => {
    if (!inspection) return [];
    const sorted = [...inspection.folder_visits].sort((a, b) => a.entered_at - b.entered_at);
    const deduped: typeof sorted = [];
    for (const visit of sorted) {
      if (deduped.length === 0 || deduped[deduped.length - 1].path !== visit.path) {
        deduped.push(visit);
      }
    }
    return deduped;
  }, [inspection]);

  const inspectedCommands = useMemo(() => {
    if (!inspection) return [];
    const filtered =
      inspectPaneFilter === "all"
        ? inspection.commands
        : inspection.commands.filter((cmd) => cmd.pane_id === inspectPaneFilter);
    return [...filtered].sort((a, b) => a.started_at - b.started_at || a.id - b.id);
  }, [inspection, inspectPaneFilter]);

  const openPaneIds = useMemo(() => {
    const open = new Set<string>();
    if (!inspection) return open;
    for (const pane of inspection.panes) {
      if (pane.state === "active") {
        open.add(pane.id);
      }
    }
    return open;
  }, [inspection]);

  const latestCommandIdByPane = useMemo(() => {
    const latest = new Map<string, number>();
    if (!inspection) return latest;
    const sorted = [...inspection.commands].sort((a, b) => a.started_at - b.started_at || a.id - b.id);
    for (const cmd of sorted) {
      latest.set(cmd.pane_id, cmd.id);
    }
    return latest;
  }, [inspection]);

  const pendingClearLabel =
    CLEAR_RANGE_OPTIONS.find((opt) => opt.value === pendingClearRange)?.label ?? "";

  return (
    <div className="history-tab" aria-label="Session History Explorer">
      <div className="history-tab__main">
        <header className="history-tab__header">
          <div className="history-tab__title-group">
            <h1 className="history-tab__title">Session History</h1>
            <span className="history-tab__subtitle">Sorted by last accessed</span>
          </div>

          <div className="history-tab__header-actions">
            <div className="history-tab__clear-wrap" ref={clearMenuRef}>
              <button
                type="button"
                className="btn btn--secondary history-tab__clear-btn"
                aria-haspopup="menu"
                aria-expanded={clearMenuOpen}
                onClick={() => {
                  setClearMenuOpen((open) => !open);
                  setPendingClearRange(null);
                }}
              >
                Clear History ▾
              </button>

              {clearMenuOpen && (
                <div className="history-clear-menu" role="menu" aria-label="Clear history range">
                  {CLEAR_RANGE_OPTIONS.map((option) => (
                    <button
                      key={option.value}
                      type="button"
                      role="menuitem"
                      className={`history-clear-menu__item${
                        pendingClearRange === option.value
                          ? " history-clear-menu__item--selected"
                          : ""
                      }`}
                      onClick={() => setPendingClearRange(option.value)}
                    >
                      {option.label}
                    </button>
                  ))}

                  {pendingClearRange && (
                    <div className="history-clear-menu__confirm" role="alertdialog">
                      <p className="history-clear-menu__confirm-text">
                        Clear history for <strong>{pendingClearLabel}</strong>? Active open
                        sessions stay running.
                      </p>
                      <div className="history-clear-menu__confirm-actions">
                        <button
                          type="button"
                          className="btn btn--secondary history-btn-sm"
                          onClick={() => setPendingClearRange(null)}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          className="btn btn--danger history-btn-sm"
                          onClick={() => void handleConfirmClear()}
                        >
                          Confirm Clear
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              )}
            </div>

            {onClose && (
              <button
                type="button"
                className="history-tab__close-btn"
                aria-label="Close History"
                title="Close History"
                onClick={onClose}
              >
                ×
              </button>
            )}
          </div>
        </header>

        <div className="history-tab__toolbar">
          <div className="history-tab__search-wrap">
            <input
              type="search"
              className="history-tab__search-input"
              value={searchInput}
              onChange={(e) => setSearchInput(e.target.value)}
              placeholder="Search commands, folders, outputs…"
              aria-label="Search history"
            />
            {searchInput.length > 0 && (
              <button
                type="button"
                className="history-tab__search-clear"
                aria-label="Clear search"
                onClick={() => {
                  setSearchInput("");
                  setDebouncedQuery("");
                }}
              >
                ×
              </button>
            )}
          </div>

          <div className="history-tab__filters" role="group" aria-label="Status filter">
            {STATUS_PILLS.map((pill) => (
              <button
                key={pill.value}
                type="button"
                className={`history-pill${statusFilter === pill.value ? " history-pill--active" : ""}`}
                aria-pressed={statusFilter === pill.value}
                onClick={() => setStatusFilter(pill.value)}
              >
                {pill.label}
              </button>
            ))}
          </div>

          <select
            className="history-tab__date-select"
            aria-label="Date range"
            value={dateRange}
            onChange={(e) => setDateRange(e.target.value as HistoryDateRange)}
          >
            {DATE_RANGE_OPTIONS.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>

        <div className="history-tab__scroll">
          {multiSessionBatches.length > 0 && (
            <section className="history-batches" aria-label="Closed-together batches">
              <div className="history-section-label">Closed-Together Batches</div>
              <div className="history-batches__list">
                {multiSessionBatches.map((entry) => {
                  const count = entry.target_ids.length;
                  return (
                    <div
                      key={entry.id}
                      className="history-batch-card"
                      data-testid={`history-batch-${entry.id}`}
                    >
                      <div className="history-batch-card__info">
                        <span className="history-batch-card__title">
                          {count} sessions closed together
                        </span>
                        <span className="history-batch-card__time">
                          {formatDateTime(entry.closed_at)}
                        </span>
                      </div>
                      <div className="history-batch-card__actions">
                        <button
                          type="button"
                          className="history-action-btn history-action-btn--primary"
                          onClick={() => void handleRestoreBatch(entry)}
                        >
                          ↺ Restore All {count}
                        </button>
                        <button
                          type="button"
                          className="history-icon-delete"
                          aria-label={`Delete batch of ${count} sessions`}
                          title="Delete batch from history"
                          onClick={() => void handleDeleteBatch(entry)}
                        >
                          ✕
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          <section className="history-sessions" aria-label="Sessions">
            {listError && (
              <div className="history-tab__error" role="alert">
                {listError}
              </div>
            )}

            {loadingList && fetchedSessions === null && visibleSessions.length === 0 ? (
              <div className="history-tab__empty">Loading session history…</div>
            ) : visibleSessions.length === 0 ? (
              <div className="history-tab__empty">No matching sessions in history</div>
            ) : (
              <ul className="history-session-list">
                {visibleSessions.map((summary) => {
                  const { session } = summary;
                  const isOpen = session.state === "active";
                  const isUndoGrace = session.state === "undo_grace";
                  const isSelected = inspectedSessionId === session.id;
                  const title = formatSessionDisplayTitle(session.title);
                  const shortFolders = summary.folder_trail.map((p) => shortenCwd(p, homeDir));

                  return (
                    <li
                      key={session.id}
                      data-testid={`history-session-${session.id}`}
                      className={`history-session-card${
                        isOpen ? " history-session-card--open" : ""
                      }${isSelected ? " history-session-card--selected" : ""}`}
                      onClick={() => {
                        if (isOpen) {
                          void handleJump(session.id);
                        } else {
                          void handleReopen(session.id);
                        }
                      }}
                    >
                      <div className="history-session-card__top">
                        <div className="history-session-card__identity">
                          <span
                            className={`history-badge ${
                              isOpen
                                ? "history-badge--open"
                                : isUndoGrace
                                  ? "history-badge--grace"
                                  : "history-badge--closed"
                            }`}
                          >
                            {isOpen ? "Open" : isUndoGrace ? "Closing" : "Closed"}
                          </span>
                          <span className="history-session-card__title" title={title}>
                            {title}
                          </span>
                        </div>

                        <div
                          className="history-session-card__actions"
                          onClick={(e) => e.stopPropagation()}
                        >
                          {!isOpen && (
                            <button
                              type="button"
                              className="history-action-btn history-action-btn--primary"
                              onClick={() => handleReopen(session.id)}
                            >
                              Reopen
                            </button>
                          )}

                          <button
                            type="button"
                            className="history-action-btn"
                            onClick={() => void loadInspection(session.id, null)}
                          >
                            Inspect
                          </button>

                          <button
                            type="button"
                            className="history-icon-delete"
                            aria-label={`Delete session ${title}`}
                            title={
                              isOpen
                                ? "Close tab and delete session"
                                : "Delete session from history"
                            }
                            onClick={() => {
                              if (isOpen) {
                                setPendingDeleteOpenSession({ sessionId: session.id, title });
                              } else {
                                void performDelete({ target: "session", session_id: session.id });
                              }
                            }}
                          >
                            ✕
                          </button>
                        </div>
                      </div>

                      <div className="history-session-card__meta">
                        <span className="history-meta-item">
                          Opened {formatDateTime(session.opened_at)}
                          {session.closed_at !== null
                            ? ` · Closed ${formatDateTime(session.closed_at)}`
                            : " · Active"}
                        </span>
                        <span className="history-meta-sep">•</span>
                        <span className="history-meta-item">{formatPaneCountSummary(summary)}</span>
                        <span className="history-meta-sep">•</span>
                        <span className="history-meta-item">
                          {summary.command_count}{" "}
                          {summary.command_count === 1 ? "command" : "commands"}
                        </span>
                        {summary.failed_command_count > 0 && (
                          <span className="history-failed-pill">
                            {summary.failed_command_count} failed
                          </span>
                        )}
                      </div>

                      {shortFolders.length > 0 && (
                        <div className="history-folder-trail" title={summary.folder_trail.join(" → ")}>
                          {shortFolders.map((folder, idx) => (
                            <span key={`${folder}-${idx}`} className="history-folder-trail__seg">
                              {idx > 0 && <span className="history-folder-trail__arrow">→</span>}
                              <code className="history-folder-trail__path">{folder}</code>
                            </span>
                          ))}
                        </div>
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
          </section>
        </div>
      </div>

      {inspectedSessionId && (
        <aside className="history-drawer" role="region" aria-label="Session Inspector">
          <div className="history-drawer__header">
            <div className="history-drawer__title-group">
              <h2 className="history-drawer__title">
                {inspection ? formatSessionDisplayTitle(inspection.session.title) : "Session Inspector"}
              </h2>
              {inspection && (
                <span
                  className={`history-badge ${
                    inspection.session.state === "active"
                      ? "history-badge--open"
                      : inspection.session.state === "undo_grace"
                        ? "history-badge--grace"
                        : "history-badge--closed"
                  }`}
                >
                  {inspection.session.state === "active"
                    ? "Open"
                    : inspection.session.state === "undo_grace"
                      ? "Closing"
                      : "Closed"}
                </span>
              )}
            </div>

            <div className="history-drawer__header-actions">
              {inspection && inspection.session.state !== "active" && (
                <button
                  type="button"
                  className="history-action-btn history-action-btn--primary"
                  onClick={() => handleReopen(inspection.session.id)}
                >
                  Reopen
                </button>
              )}
              {inspection && (
                <button
                  type="button"
                  className="history-action-btn history-action-btn--danger"
                  onClick={() => {
                    if (inspection.session.state === "active") {
                      setPendingDeleteOpenSession({
                        sessionId: inspection.session.id,
                        title: inspection.session.title || "shell",
                      });
                    } else {
                      void performDelete({ target: "session", session_id: inspection.session.id });
                    }
                  }}
                >
                  Delete
                </button>
              )}
              <button
                type="button"
                className="history-tab__close-btn"
                aria-label="Close inspector"
                onClick={() => {
                  setInspectedSessionId(null);
                  setHighlightedPaneId(null);
                  setInspection(null);
                }}
              >
                ×
              </button>
            </div>
          </div>

          <div className="history-drawer__body">
            {loadingInspect ? (
              <div className="history-tab__empty">Loading session details…</div>
            ) : inspectError ? (
              <div className="history-tab__error" role="alert">
                {inspectError}
              </div>
            ) : !inspection ? (
              <div className="history-tab__empty">Session details are no longer available.</div>
            ) : (
              <>
                <div className="history-drawer__timestamps">
                  Opened {formatDateTime(inspection.session.opened_at)}
                  {inspection.session.closed_at !== null
                    ? ` · Closed ${formatDateTime(inspection.session.closed_at)}`
                    : " · Active"}
                  {` · Last accessed ${formatDateTime(inspection.session.last_accessed_at)}`}
                </div>

                {/* Section 1: Pane Time-Flow Lineage */}
                <section className="history-drawer__section" aria-label="Pane time-flow lineage">
                  <div className="history-section-label">
                    Pane Time-Flow Lineage ({inspectedPanes.length})
                  </div>

                  {inspectedPanes.length === 0 ? (
                    <div className="history-drawer__empty-inline">No panes recorded</div>
                  ) : (
                    <ul className="history-pane-list">
                      {inspectedPanes.map((pane) => {
                        const paneIsOpen = pane.state === "active";
                        const paneIsUndoGrace = pane.state === "undo_grace";
                        const cmdCount = commandCountsByPane.get(pane.id) ?? 0;
                        const isHighlighted = highlightedPaneId === pane.id;
                        const splitLabel = formatPaneSplitLabel(pane);
                        const shortCwd = shortenCwd(pane.last_cwd, homeDir);

                        return (
                          <li
                            key={pane.id}
                            data-testid={`inspect-pane-${pane.id}`}
                            className={`history-pane-card${
                              paneIsOpen ? " history-pane-card--open" : ""
                            }${isHighlighted ? " history-pane-card--highlighted" : ""}`}
                            onClick={
                              paneIsOpen
                                ? () => {
                                    void handleJump(inspection.session.id, pane.id);
                                  }
                                : undefined
                            }
                          >
                            <div className="history-pane-card__top">
                              <div className="history-pane-card__labels">
                                <span className="history-pane-card__split">{splitLabel}</span>
                                <span
                                  className={`history-badge ${
                                    paneIsOpen
                                      ? "history-badge--open"
                                      : paneIsUndoGrace
                                        ? "history-badge--grace"
                                        : "history-badge--closed"
                                  }`}
                                >
                                  {paneIsOpen ? "Open" : paneIsUndoGrace ? "Closing" : "Closed"}
                                </span>
                                <span className="history-pane-card__times">
                                  {formatClock(pane.opened_at)} →{" "}
                                  {pane.closed_at !== null ? formatClock(pane.closed_at) : "now"}
                                </span>
                              </div>

                              {!paneIsOpen && (
                                <button
                                  type="button"
                                  className="history-icon-delete"
                                  aria-label={`Delete pane ${pane.id}`}
                                  title="Delete pane from history"
                                  onClick={() =>
                                    void performDelete({ target: "pane", pane_id: pane.id })
                                  }
                                >
                                  ✕
                                </button>
                              )}
                            </div>

                            <div className="history-pane-card__meta">
                              <code className="history-pane-card__cwd" title={pane.last_cwd}>
                                {shortCwd || pane.last_cwd}
                              </code>
                              <span className="history-pane-card__cmd-count">
                                {cmdCount} {cmdCount === 1 ? "cmd" : "cmds"}
                              </span>
                              {pane.last_fg_cmd && (
                                <span className="history-pane-card__fg" title="Last foreground command">
                                  fg: {pane.last_fg_cmd}
                                </span>
                              )}
                            </div>

                            {!paneIsOpen && (
                              <div
                                className="history-pane-card__actions"
                                onClick={(e) => e.stopPropagation()}
                              >
                                <button
                                  type="button"
                                  className="history-action-btn history-action-btn--primary"
                                  onClick={() => handleReopenSplit(inspection.session.id, pane)}
                                >
                                  Reopen Split
                                </button>
                                <button
                                  type="button"
                                  className="history-action-btn"
                                  onClick={() =>
                                    handleReopen(inspection.session.id, pane.last_cwd)
                                  }
                                >
                                  Reopen in this folder
                                </button>
                              </div>
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </section>

                {/* Section 2: Folder Trail */}
                {inspectedFolders.length > 0 && (
                  <section className="history-drawer__section" aria-label="Folder trail">
                    <div className="history-section-label">
                      Folder Trail ({inspectedFolders.length})
                    </div>
                    <ul className="history-folder-list">
                      {inspectedFolders.map((visit) => {
                        const shortPath = shortenCwd(visit.path, homeDir);
                        return (
                          <li key={visit.id} className="history-folder-item">
                            <div className="history-folder-item__info">
                              <code className="history-folder-item__path" title={visit.path}>
                                {shortPath}
                              </code>
                              <span className="history-folder-item__time">
                                {formatClock(visit.entered_at)}
                              </span>
                            </div>
                            <button
                              type="button"
                              className="history-action-btn"
                              onClick={() => handleReopen(inspection.session.id, visit.path)}
                            >
                              Reopen in this folder
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  </section>
                )}

                {/* Section 3: Commands & Expandable Outputs */}
                <section className="history-drawer__section" aria-label="Commands">
                  <div className="history-drawer__commands-header">
                    <div className="history-section-label">
                      Commands ({inspectedCommands.length})
                    </div>
                    {inspectedPanes.length > 1 && (
                      <div className="history-pane-filter">
                        <button
                          type="button"
                          className={`history-pill history-pill--sm${
                            inspectPaneFilter === "all" ? " history-pill--active" : ""
                          }`}
                          onClick={() => setInspectPaneFilter("all")}
                        >
                          All Panes
                        </button>
                        {inspectedPanes.map((pane, idx) => (
                          <button
                            key={pane.id}
                            type="button"
                            className={`history-pill history-pill--sm${
                              inspectPaneFilter === pane.id ? " history-pill--active" : ""
                            }`}
                            onClick={() => setInspectPaneFilter(pane.id)}
                          >
                            {pane.parent_pane_id ? `Split ${idx}` : "Main"}
                          </button>
                        ))}
                      </div>
                    )}
                  </div>

                  {inspectedCommands.length === 0 ? (
                    <div className="history-drawer__empty-inline">No commands recorded</div>
                  ) : (
                    <ul className="history-cmd-list">
                      {inspectedCommands.map((cmd) => {
                        const isExpanded = expandedCommandIds.has(cmd.id);
                        const canBeRunning =
                          openPaneIds.has(cmd.pane_id) &&
                          latestCommandIdByPane.get(cmd.pane_id) === cmd.id;
                        const status = getCommandStatusBadge(cmd, canBeRunning);
                        const duration =
                          cmd.exit_code !== null
                            ? formatDuration(cmd.started_at, cmd.ended_at)
                            : null;
                        const timeMeta = duration
                          ? `${formatClock(cmd.started_at)} · ${duration}`
                          : formatClock(cmd.started_at);

                        const syncOutput = isExpanded ? decodeCommandOutputSync(cmd) : null;
                        const cacheKey = `${cmd.id}:${cmd.output_blob?.length ?? 0}`;
                        const hasCachedGzip = cacheKey in decodedGzipCache;
                        const outputText =
                          syncOutput?.text ?? (hasCachedGzip ? decodedGzipCache[cacheKey] : null);
                        const isLoadingOutput = Boolean(
                          syncOutput?.needsAsyncGzip && !hasCachedGzip,
                        );

                        const cleanCmdText = stripAnsi(cmd.command_text);
                        const copiedCommand = copiedKey === `${cmd.id}:command`;
                        const copiedOutput = copiedKey === `${cmd.id}:output`;

                        return (
                          <li
                            key={cmd.id}
                            data-testid={`inspect-cmd-${cmd.id}`}
                            className={`history-cmd-item${
                              isExpanded ? " history-cmd-item--expanded" : ""
                            }`}
                          >
                            <div className="history-cmd-item__row">
                              <button
                                type="button"
                                className={`command-log__chevron${
                                  isExpanded ? " command-log__chevron--open" : ""
                                }`}
                                aria-expanded={isExpanded}
                                aria-label={isExpanded ? "Collapse output" : "Expand output"}
                                onClick={() => toggleExpandCommand(cmd.id)}
                              >
                                ▸
                              </button>

                              <div className="history-cmd-item__content">
                                <div className="history-cmd-item__top">
                                  <code className="history-cmd-item__text" title={cleanCmdText}>
                                    {cleanCmdText}
                                  </code>
                                  <span
                                    className={`command-log__status command-log__status--${status.modifier}`}
                                    title={status.title}
                                  >
                                    {status.label}
                                  </span>
                                </div>
                                <div className="history-cmd-item__meta">
                                  <span className="command-log__cwd" title={cmd.cwd}>
                                    {shortenCwd(cmd.cwd, homeDir)}
                                  </span>
                                  <span className="command-log__time">{timeMeta}</span>
                                </div>
                              </div>

                              <button
                                type="button"
                                className="history-icon-delete"
                                aria-label={`Delete command ${cleanCmdText}`}
                                title="Delete command from history"
                                onClick={() =>
                                  void performDelete({ target: "command", command_id: cmd.id })
                                }
                              >
                                ✕
                              </button>
                            </div>

                            {isExpanded && (
                              <div className="command-log__drawer">
                                <div className="command-log__drawer-actions">
                                  <button
                                    type="button"
                                    className="command-log__action-btn"
                                    onClick={() =>
                                      handleCopyText(cleanCmdText, "command", cmd.id)
                                    }
                                  >
                                    {copiedCommand ? "Copied!" : "Copy Command"}
                                  </button>
                                  <button
                                    type="button"
                                    className="command-log__action-btn"
                                    disabled={!outputText}
                                    onClick={() => {
                                      if (outputText) {
                                        handleCopyText(outputText, "output", cmd.id);
                                      }
                                    }}
                                  >
                                    {copiedOutput ? "Copied!" : "Copy Output"}
                                  </button>
                                </div>

                                {cmd.output_truncated && (
                                  <div className="command-log__truncated" role="note">
                                    Output truncated — showing captured head &amp; tail
                                  </div>
                                )}

                                {isLoadingOutput ? (
                                  <div className="command-log__output-empty">
                                    Loading captured output…
                                  </div>
                                ) : outputText && outputText.length > 0 ? (
                                  <pre className="command-log__output">{outputText}</pre>
                                ) : (
                                  <div className="command-log__output-empty">No output captured</div>
                                )}
                              </div>
                            )}
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </section>
              </>
            )}
          </div>
        </aside>
      )}

      {pendingDeleteOpenSession && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={(e) => {
            if (e.target === e.currentTarget && !deletingOpenSession) {
              setPendingDeleteOpenSession(null);
            }
          }}
        >
          <div
            className="modal-card"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="delete-open-session-title"
          >
            <h2 id="delete-open-session-title" className="modal-card__title">
              Session still open
            </h2>
            <p className="modal-card__body">
              <strong>{pendingDeleteOpenSession.title}</strong> is currently open in a tab.
              Deleting it will close the tab, stop any running processes (including{" "}
              <code>agy</code> or Claude Code), and permanently delete its history, scrollback,
              and linked AI conversations.
            </p>
            <div className="modal-card__actions">
              <button
                type="button"
                className="btn btn--secondary"
                disabled={deletingOpenSession}
                onClick={() => setPendingDeleteOpenSession(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn--danger"
                disabled={deletingOpenSession}
                onClick={() => void handleConfirmDeleteOpenSession()}
                autoFocus
              >
                {deletingOpenSession ? "Deleting…" : "Close & Delete"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
