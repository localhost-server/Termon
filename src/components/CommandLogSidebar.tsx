import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { writeClipboardText, type CommandRecord } from "../lib/ipc";

export const COMMAND_LOG_WIDTH_STORAGE_KEY = "termon.commandLogWidth";
export const COMMAND_LOG_OPEN_STORAGE_KEY = "termon.commandLogOpen";
export const DEFAULT_COMMAND_LOG_WIDTH = 320;
export const MIN_COMMAND_LOG_WIDTH = 220;
export const MAX_COMMAND_LOG_WIDTH = 640;

export interface CommandLogItem extends CommandRecord {
  /** Optional plain-text output preview populated from live `command_finished` events. */
  output_preview?: string | null;
  /** Optional marker indicating this command was restored from a previous session. */
  isPreviousSession?: boolean;
}

export interface CommandLogSidebarProps {
  open: boolean;
  commands: CommandLogItem[];
  focusedPaneId: string | null;
  /** Optional short label for the focused pane badge (shown when `paneCount > 1`). */
  focusedPaneLabel?: string | null;
  /** Number of panes in the active session. Pane indicator badge appears when `> 1`. */
  paneCount?: number;
  /**
   * Number of leading commands (for the focused pane) that belong to a previous restored session.
   * A subtle "Previous session" divider is rendered between restored commands and live commands.
   */
  previousSessionCount?: number;
  /** Optional home directory path (e.g. `/home/alice`) used to shorten `cwd` with `~`. */
  homeDir?: string | null;
  /** Read-only mode (e.g. when embedded in the History session inspector). */
  readOnly?: boolean;
  onClose?: () => void;
  onJumpToLine?: (line: number, command: CommandLogItem) => void;
  onCopyText?: (text: string, kind: "command" | "output") => void;
}

const textDecoder = new TextDecoder("utf-8", { fatal: false });
const ANSI_ESCAPE_RE =
  // eslint-disable-next-line no-control-regex
  /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[PX^_][\s\S]*?(?:\x1b\\|\x07)|\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[ -/]+[0-~]|\x1b[0-~]|[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

export function clampCommandLogWidth(width: number): number {
  if (!Number.isFinite(width)) return DEFAULT_COMMAND_LOG_WIDTH;
  return Math.round(Math.min(MAX_COMMAND_LOG_WIDTH, Math.max(MIN_COMMAND_LOG_WIDTH, width)));
}

export function loadCommandLogWidth(): number {
  try {
    if (typeof window === "undefined" || !window.localStorage) {
      return DEFAULT_COMMAND_LOG_WIDTH;
    }
    const raw = window.localStorage.getItem(COMMAND_LOG_WIDTH_STORAGE_KEY);
    if (!raw) return DEFAULT_COMMAND_LOG_WIDTH;
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) return DEFAULT_COMMAND_LOG_WIDTH;
    return clampCommandLogWidth(parsed);
  } catch {
    return DEFAULT_COMMAND_LOG_WIDTH;
  }
}

export function saveCommandLogWidth(width: number): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    window.localStorage.setItem(COMMAND_LOG_WIDTH_STORAGE_KEY, String(clampCommandLogWidth(width)));
  } catch {
    // Ignore storage quota / privacy mode errors
  }
}

export function loadCommandLogOpen(defaultOpen = false): boolean {
  try {
    if (typeof window === "undefined" || !window.localStorage) {
      return defaultOpen;
    }
    const raw = window.localStorage.getItem(COMMAND_LOG_OPEN_STORAGE_KEY);
    if (raw === "true") return true;
    if (raw === "false") return false;
    return defaultOpen;
  } catch {
    return defaultOpen;
  }
}

export function saveCommandLogOpen(open: boolean): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    window.localStorage.setItem(COMMAND_LOG_OPEN_STORAGE_KEY, open ? "true" : "false");
  } catch {
    // Ignore storage errors
  }
}

export function shortenCwd(cwd: string, homeDir?: string | null): string {
  if (!cwd) return "";
  const isWinDrive = /^[A-Za-z]:[\\/]/.test(cwd);
  // Strip trailing separators on non-root paths (`/` or `C:\` / `C:/`).
  const stripped =
    cwd === "/" || /^[A-Za-z]:[\\/]$/.test(cwd) ? cwd : cwd.replace(/[\\/]+$/, "");

  if (homeDir && homeDir.length > 0) {
    const normalizedHome = homeDir.replace(/[\\/]+$/, "");
    const cmpCwd = isWinDrive ? stripped.replace(/\//g, "\\").toLowerCase() : stripped;
    const cmpHome = isWinDrive
      ? normalizedHome.replace(/\//g, "\\").toLowerCase()
      : normalizedHome;
    if (cmpCwd === cmpHome) return "~";
    if (cmpCwd.startsWith(`${cmpHome}\\`) || cmpCwd.startsWith(`${cmpHome}/`)) {
      const rest = stripped.slice(normalizedHome.length);
      return `~${isWinDrive ? rest.replace(/\//g, "\\") : rest}`;
    }
  }
  const posixMatch = /^\/(?:home|Users)\/[^/]+(?=\/|$)/.exec(stripped);
  if (posixMatch) {
    return `~${stripped.slice(posixMatch[0].length)}`;
  }
  const winMatch = /^[A-Za-z]:[\\/]Users[\\/][^\\/]+(?=[\\/]|$)/.exec(stripped);
  if (winMatch) {
    const rest = stripped.slice(winMatch[0].length).replace(/\//g, "\\");
    return `~${rest}`;
  }
  return isWinDrive ? stripped.replace(/\//g, "\\") : stripped;
}

export function stripAnsi(text: string): string {
  return text.replace(ANSI_ESCAPE_RE, "");
}

function isGzipBytes(blob: number[]): boolean {
  return blob.length >= 2 && blob[0] === 0x1f && blob[1] === 0x8b;
}

function decodeOutputSync(cmd: CommandLogItem): { text: string | null; needsAsyncGzip: boolean } {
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

async function decompressGzipBytes(blob: number[]): Promise<string | null> {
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

function formatTime(timestampMs: number): string {
  const date = new Date(timestampMs);
  if (Number.isNaN(date.getTime())) return "--:--";
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  const now = new Date();
  const isToday =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  if (isToday) {
    return `${hours}:${minutes}`;
  }
  return `${SHORT_MONTHS[date.getMonth()]} ${date.getDate()}, ${hours}:${minutes}`;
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

function formatShortPaneId(paneId: string): string {
  if (paneId.length <= 10) return paneId;
  return `Pane ${paneId.slice(0, 6)}`;
}

interface StatusInfo {
  label: string;
  title: string;
  modifier: "success" | "error" | "running" | "stopped";
}

function getCommandStatus(cmd: CommandLogItem, canBeRunning: boolean): StatusInfo {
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

interface AnnotatedCommand {
  command: CommandLogItem;
  shortCwd: string;
  isPrevious: boolean;
  isLatestInPane: boolean;
}

export function CommandLogSidebar({
  open,
  commands,
  focusedPaneId,
  focusedPaneLabel = null,
  paneCount = 1,
  previousSessionCount = 0,
  homeDir = null,
  readOnly = false,
  onClose,
  onJumpToLine,
  onCopyText,
}: CommandLogSidebarProps) {
  const [width, setWidth] = useState<number>(() => loadCommandLogWidth());
  const [dragging, setDragging] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [expandedIds, setExpandedIds] = useState<Set<number>>(() => new Set());
  const [decodedGzipCache, setDecodedGzipCache] = useState<Record<string, string | null>>({});
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const widthRef = useRef(width);
  widthRef.current = width;
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const dragCleanupRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    if (!readOnly) {
      saveCommandLogOpen(open);
    }
  }, [open, readOnly]);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
      dragCleanupRef.current?.();
      dragCleanupRef.current = null;
    };
  }, []);

  // Filter commands for focusedPaneId (when specified) and preserve chronological order
  const paneCommands = useMemo<AnnotatedCommand[]>(() => {
    const relevant =
      focusedPaneId !== null
        ? commands.filter((cmd) => cmd.pane_id === focusedPaneId)
        : [...commands];
    relevant.sort((a, b) => a.started_at - b.started_at || a.id - b.id);

    const lastIdxByPane = new Map<string, number>();
    relevant.forEach((cmd, idx) => {
      lastIdxByPane.set(cmd.pane_id, idx);
    });

    return relevant.map((cmd, idx) => ({
      command: cmd,
      shortCwd: shortenCwd(cmd.cwd, homeDir),
      isPrevious: Boolean(cmd.isPreviousSession) || idx < previousSessionCount,
      isLatestInPane: lastIdxByPane.get(cmd.pane_id) === idx,
    }));
  }, [commands, focusedPaneId, homeDir, previousSessionCount]);

  // Apply live search across cleaned command text, raw cwd, and shortened cwd
  const filteredCommands = useMemo<AnnotatedCommand[]>(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return paneCommands;
    return paneCommands.filter(
      ({ command, shortCwd }) =>
        stripAnsi(command.command_text).toLowerCase().includes(q) ||
        command.cwd.toLowerCase().includes(q) ||
        shortCwd.toLowerCase().includes(q),
    );
  }, [paneCommands, searchQuery]);

  // Lazily decompress gzipped output blobs only for expanded commands
  useEffect(() => {
    if (!open || expandedIds.size === 0) return;

    let cancelled = false;
    for (const { command } of filteredCommands) {
      if (!expandedIds.has(command.id)) continue;
      const cacheKey = `${command.id}:${command.output_blob?.length ?? 0}`;
      if (cacheKey in decodedGzipCache) continue;
      const sync = decodeOutputSync(command);
      if (sync.needsAsyncGzip && command.output_blob) {
        const blob = command.output_blob;
        void decompressGzipBytes(blob).then((decoded) => {
          if (!cancelled) {
            setDecodedGzipCache((prev) => ({ ...prev, [cacheKey]: decoded }));
          }
        });
      }
    }

    return () => {
      cancelled = true;
    };
  }, [open, expandedIds, filteredCommands, decodedGzipCache]);

  const handleResizeStart = useCallback((event: ReactMouseEvent<HTMLDivElement>) => {
    event.preventDefault();
    dragCleanupRef.current?.();

    const startX = event.clientX;
    const startWidth = widthRef.current;
    setDragging(true);
    const prevUserSelect = document.body.style.userSelect;
    document.body.style.userSelect = "none";

    const handleMouseMove = (moveEvent: MouseEvent) => {
      const nextWidth = clampCommandLogWidth(startWidth + (startX - moveEvent.clientX));
      widthRef.current = nextWidth;
      setWidth(nextWidth);
    };

    const cleanupDrag = () => {
      setDragging(false);
      document.body.style.userSelect = prevUserSelect;
      window.removeEventListener("mousemove", handleMouseMove);
      window.removeEventListener("mouseup", handleMouseUp);
      dragCleanupRef.current = null;
    };

    const handleMouseUp = () => {
      cleanupDrag();
      saveCommandLogWidth(widthRef.current);
    };

    dragCleanupRef.current = cleanupDrag;
    window.addEventListener("mousemove", handleMouseMove);
    window.addEventListener("mouseup", handleMouseUp);
  }, []);

  const handleResizeKeyDown = useCallback((event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      const delta = event.key === "ArrowLeft" ? 16 : -16;
      const nextWidth = clampCommandLogWidth(widthRef.current + delta);
      widthRef.current = nextWidth;
      setWidth(nextWidth);
      saveCommandLogWidth(nextWidth);
    }
  }, []);

  const toggleExpand = useCallback((commandId: number) => {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (next.has(commandId)) {
        next.delete(commandId);
      } else {
        next.add(commandId);
      }
      return next;
    });
  }, []);

  const handleCopy = useCallback(
    (text: string, kind: "command" | "output", commandId: number) => {
      if (onCopyText) {
        onCopyText(text, kind);
      } else {
        void writeClipboardText(text).catch(() => {
          // Clipboard write may fail in restricted contexts
        });
      }

      const key = `${commandId}:${kind}`;
      setCopiedKey(key);
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = setTimeout(() => {
        setCopiedKey((current) => (current === key ? null : current));
      }, 1500);
    },
    [onCopyText],
  );

  if (!open) {
    return null;
  }

  // Locate the boundary after the last visible previous-session command
  let lastPreviousIdx = -1;
  for (let i = 0; i < filteredCommands.length; i += 1) {
    if (filteredCommands[i].isPrevious) {
      lastPreviousIdx = i;
    }
  }

  const paneBadgeText =
    paneCount > 1 && focusedPaneId ? focusedPaneLabel || formatShortPaneId(focusedPaneId) : null;

  return (
    <aside
      className={`command-log${dragging ? " command-log--dragging" : ""}`}
      aria-label="Command Log"
      style={{ width: `${width}px` }}
    >
      <div
        className="command-log__resize-handle"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize command log"
        aria-valuenow={width}
        aria-valuemin={MIN_COMMAND_LOG_WIDTH}
        aria-valuemax={MAX_COMMAND_LOG_WIDTH}
        tabIndex={0}
        onMouseDown={handleResizeStart}
        onKeyDown={handleResizeKeyDown}
      />

      <div className="command-log__header">
        <div className="command-log__title-group">
          <span className="command-log__title">Command Log</span>
          {paneBadgeText && (
            <span
              className="command-log__pane-badge"
              data-testid="command-log-pane-badge"
              title={`Following focused pane (${focusedPaneId})`}
            >
              {paneBadgeText}
            </span>
          )}
        </div>
        {!readOnly && onClose && (
          <button
            type="button"
            className="command-log__close-btn"
            aria-label="Close Command Log"
            title="Close Command Log"
            onClick={onClose}
          >
            ×
          </button>
        )}
      </div>

      <div className="command-log__search">
        <input
          type="search"
          className="command-log__search-input"
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
          placeholder="Filter commands & folders…"
          aria-label="Filter commands and folders"
        />
        {searchQuery.length > 0 && (
          <button
            type="button"
            className="command-log__search-clear"
            aria-label="Clear filter"
            onClick={() => setSearchQuery("")}
          >
            ×
          </button>
        )}
      </div>

      <div className="command-log__body">
        {filteredCommands.length === 0 ? (
          <div className="command-log__empty">
            {paneCommands.length === 0 ? "No commands recorded yet" : "No matching commands"}
          </div>
        ) : (
          <ul className="command-log__list" aria-label="Command log">
            {filteredCommands.map(({ command, shortCwd, isPrevious, isLatestInPane }, index) => {
              const isExpanded = expandedIds.has(command.id);
              const status = getCommandStatus(command, !isPrevious && isLatestInPane);
              const duration =
                command.exit_code !== null
                  ? formatDuration(command.started_at, command.ended_at)
                  : null;
              const timeText = formatTime(command.started_at);
              const metaTime = duration
                ? `${timeText} · ${duration}`
                : status.modifier === "running"
                  ? `${timeText} · running`
                  : timeText;
              const canJump = command.scrollback_line_anchor !== null && Boolean(onJumpToLine);

              const syncOutput = isExpanded ? decodeOutputSync(command) : null;
              const cacheKey = `${command.id}:${command.output_blob?.length ?? 0}`;
              const hasCachedGzip = cacheKey in decodedGzipCache;
              const outputText =
                syncOutput?.text ?? (hasCachedGzip ? decodedGzipCache[cacheKey] : null);
              const isLoadingOutput = Boolean(syncOutput?.needsAsyncGzip && !hasCachedGzip);

              const cleanCommandText = stripAnsi(command.command_text);
              const copiedCommand = copiedKey === `${command.id}:command`;
              const copiedOutput = copiedKey === `${command.id}:output`;

              return (
                <li
                  key={command.id}
                  className={`command-log__item${isPrevious ? " command-log__item--previous" : ""}${isExpanded ? " command-log__item--expanded" : ""}`}
                >
                  <div
                    className={`command-log__row${canJump ? " command-log__row--jumpable" : ""}`}
                    onClick={() => {
                      if (command.scrollback_line_anchor !== null) {
                        onJumpToLine?.(command.scrollback_line_anchor, command);
                      }
                    }}
                    onDoubleClick={() => toggleExpand(command.id)}
                  >
                    <button
                      type="button"
                      className={`command-log__chevron${isExpanded ? " command-log__chevron--open" : ""}`}
                      aria-expanded={isExpanded}
                      aria-label={isExpanded ? "Collapse output" : "Expand output"}
                      title={isExpanded ? "Collapse output" : "Expand output"}
                      onClick={(e) => {
                        e.stopPropagation();
                        toggleExpand(command.id);
                      }}
                    >
                      ▸
                    </button>

                    <div className="command-log__content">
                      <div className="command-log__top">
                        <code
                          className={`command-log__cmd${isExpanded ? " command-log__cmd--expanded" : ""}`}
                          title={cleanCommandText}
                        >
                          {cleanCommandText}
                        </code>
                        <span
                          className={`command-log__status command-log__status--${status.modifier}`}
                          title={status.title}
                        >
                          {status.label}
                        </span>
                      </div>

                      <div className="command-log__meta">
                        <span className="command-log__cwd" title={command.cwd}>
                          {shortCwd}
                        </span>
                        <span className="command-log__time">{metaTime}</span>
                      </div>
                    </div>
                  </div>

                  {isExpanded && (
                    <div className="command-log__drawer">
                      <div className="command-log__drawer-actions">
                        <button
                          type="button"
                          className="command-log__action-btn"
                          aria-label="Copy Command"
                          onClick={(e) => {
                            e.stopPropagation();
                            handleCopy(cleanCommandText, "command", command.id);
                          }}
                        >
                          {copiedCommand ? "Copied!" : "Copy Command"}
                        </button>
                        <button
                          type="button"
                          className="command-log__action-btn"
                          aria-label="Copy Output"
                          disabled={!outputText}
                          onClick={(e) => {
                            e.stopPropagation();
                            if (outputText) {
                              handleCopy(outputText, "output", command.id);
                            }
                          }}
                        >
                          {copiedOutput ? "Copied!" : "Copy Output"}
                        </button>
                      </div>

                      {command.output_truncated && (
                        <div className="command-log__truncated" role="note">
                          Output truncated — showing captured head &amp; tail
                        </div>
                      )}

                      {isLoadingOutput ? (
                        <div className="command-log__output-empty">Loading captured output…</div>
                      ) : outputText && outputText.length > 0 ? (
                        <pre className="command-log__output">{outputText}</pre>
                      ) : (
                        <div className="command-log__output-empty">No output captured</div>
                      )}
                    </div>
                  )}

                  {index === lastPreviousIdx && (
                    <div className="command-log__divider" role="separator">
                      <span>↑ Previous session · Current session ↓</span>
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </aside>
  );
}
