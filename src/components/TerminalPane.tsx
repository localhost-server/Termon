import "@xterm/xterm/css/xterm.css";

import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal, type ITheme } from "@xterm/xterm";
import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
} from "react";
import {
  openExternalUrl,
  writeClipboardText,
  type KeymapPreset,
  type ResumeSuggestion,
} from "../lib/ipc";
import { resolveShortcut, type ShortcutAction } from "../lib/shortcuts";

export interface TerminalPaneHandle {
  write: (data: string | Uint8Array) => void;
  writeReplay: (data: string | Uint8Array) => void;
  resetAndReplay: (data: string | Uint8Array) => void;
  paste: (text: string) => void;
  scrollToLine: (line: number) => void;
  findNext: (query: string) => boolean;
  findPrevious: (query: string) => boolean;
  clear: () => void;
  focus: () => void;
  getSelection: () => string;
  hasSelection: () => boolean;
  fit: () => { cols: number; rows: number } | null;
}

/**
 * Strip terminal query escape sequences (OSC color queries, DA1/DA2/DA3, DSR, DECRQM,
 * XTVERSION, Kitty keyboard queries, XTWINOPS, DCS) and alt-screen buffer toggles before
 * replaying saved scrollback into xterm.js so xterm never emits unsolicited replies into
 * the newly spawned shell's stdin.
 */
const RESTORE_UNSAFE_ESCAPE_RE =
  // eslint-disable-next-line no-control-regex
  /\x1b\]\d+;[^\x07\x1b]*\?(?:\x07|\x1b\\)|\x1bP[\s\S]*?(?:\x1b\\|\x07)|\x1b\[[>=]?0?c|\x1b\[\??[56]n|\x1b\[\??[0-9;]*\$p|\x1b\[(?:>0?q|\?u)|\x1b\[1[4689]t|\x1b\[\?(?:1049|1047|47|2026)[hl]/g;

const TERMINAL_QUERY_REPLY_RE =
  // eslint-disable-next-line no-control-regex
  /^\x1b(?:\]\d+;rgb:|\[[?>=]?[0-9;]*[cR]|\[[?]?[0-9;]*\$y)/;

export function sanitizeRestoredScrollback(text: string): string {
  return text.replace(RESTORE_UNSAFE_ESCAPE_RE, "");
}

/**
 * macOS WKWebView (Apple Silicon / Metal) can initialize xterm's WebglAddon silently
 * without throwing or firing onContextLoss while rendering a completely blank black
 * terminal canvas. Skip WebglAddon on macOS WebKit so xterm uses its built-in DOM
 * renderer there, while keeping WebGL GPU acceleration on Linux and Windows.
 */
export function shouldUseWebglRenderer(
  windowOpacityPct: number,
  userAgent: string = typeof navigator !== "undefined" ? navigator.userAgent : "",
  platform: string = typeof navigator !== "undefined" ? navigator.platform : "",
): boolean {
  if (windowOpacityPct < 100) return false;
  if (/mac/i.test(platform) || /Macintosh|Mac OS X/i.test(userAgent)) {
    return false;
  }
  return true;
}

const HTTP_URL_RE = /https?:\/\/[^\s"'<>`\\]+/gi;
const UNCONDITIONAL_TRAILING_PUNCT = new Set([".", ",", ";", ":", "!", "?", "'", '"']);
const BALANCED_TRAILING_PAIRS: Record<string, string> = {
  ")": "(",
  "]": "[",
  "}": "{",
};

export interface ExtractedTerminalUrl {
  url: string;
  startIndex: number;
  endIndex: number;
}

/**
 * Extract `http://` and `https://` URLs from a single terminal buffer line, trimming
 * trailing sentence punctuation while preserving balanced parentheses/brackets (e.g. Wikipedia URLs).
 */
export function extractHttpUrls(line: string): ExtractedTerminalUrl[] {
  const results: ExtractedTerminalUrl[] = [];
  HTTP_URL_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = HTTP_URL_RE.exec(line)) !== null) {
    let raw = match[0];
    while (raw.length > 0) {
      const last = raw[raw.length - 1];
      if (UNCONDITIONAL_TRAILING_PUNCT.has(last)) {
        raw = raw.slice(0, -1);
        continue;
      }
      const openChar = BALANCED_TRAILING_PAIRS[last];
      if (openChar) {
        let openCount = 0;
        let closeCount = 0;
        for (let i = 0; i < raw.length; i += 1) {
          if (raw[i] === openChar) openCount += 1;
          else if (raw[i] === last) closeCount += 1;
        }
        if (closeCount > openCount) {
          raw = raw.slice(0, -1);
          continue;
        }
      }
      break;
    }
    if (/^https?:\/\/[^/\s]+/i.test(raw)) {
      results.push({
        url: raw,
        startIndex: match.index,
        endIndex: match.index + raw.length,
      });
    }
  }
  return results;
}

export function isSafeHttpUrl(uri: string): boolean {
  const trimmed = uri.trim();
  // eslint-disable-next-line no-control-regex
  return /^https?:\/\/[^\s\x00-\x1f]+$/i.test(trimmed);
}

function activateTerminalLink(event: MouseEvent, uri: string): void {
  // Require Ctrl+Click (Linux/Windows) or Cmd+Click (macOS) so normal mouse selection never triggers browser launches.
  if (!event.ctrlKey && !event.metaKey) {
    return;
  }
  if (!isSafeHttpUrl(uri)) {
    return;
  }
  void openExternalUrl(uri.trim()).catch(() => {
    // Ignore OS opener failures
  });
}

const STRIP_TERMINAL_ESCAPES_RE =
  // eslint-disable-next-line no-control-regex
  /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[P_^X][\s\S]*?(?:\x1b\\|\x07)|\x1b[ -/]+[@-~]|\x1b[@-Z\\-_]/g;

function hasVisibleTerminalText(segment: string): boolean {
  // Ignore content cleared on the same line by `\r\x1b[K`, `\r\x1b[0K`, or `\x1b[2K`
  // (e.g. Fish's `⏎   ...\r⏎ \r\x1b[K` partial-line probe before a fresh prompt).
  let effectiveStart = 0;
  // eslint-disable-next-line no-control-regex
  for (const marker of ["\r\x1b[K", "\r\x1b[0K", "\x1b[2K"]) {
    const pos = segment.lastIndexOf(marker);
    if (pos !== -1) {
      effectiveStart = Math.max(effectiveStart, pos + marker.length);
    }
  }
  const tail = segment.slice(effectiveStart);
  return (
    // eslint-disable-next-line no-control-regex
    tail.replace(STRIP_TERMINAL_ESCAPES_RE, "").replace(/[\x00-\x1f\x7f\s]/g, "").length > 0
  );
}

/**
 * Strip a trailing unexecuted prompt (`OSC 133;A` with no subsequent `OSC 133;C`) and any
 * invisible escape-sequence-only prefix on that same line from cold-restored scrollback so the
 * newly spawned shell's live prompt doesn't appear twice back-to-back or after a blank line.
 */
export function trimTrailingEmptyPrompt(text: string): string {
  // eslint-disable-next-line no-control-regex
  const lastPromptIdx = text.lastIndexOf("\x1b]133;A");
  if (lastPromptIdx === -1) {
    return text;
  }
  const tail = text.slice(lastPromptIdx);
  // eslint-disable-next-line no-control-regex
  if (tail.includes("\x1b]133;C")) {
    return text;
  }
  const before = text.slice(0, lastPromptIdx);
  const lastNewlineIdx = before.lastIndexOf("\n");
  const cut =
    lastNewlineIdx === -1
      ? hasVisibleTerminalText(before)
        ? before
        : ""
      : hasVisibleTerminalText(before.slice(lastNewlineIdx + 1))
        ? before
        : before.slice(0, lastNewlineIdx);
  return cut.replace(/[\r\n]+$/, "");
}

export interface TerminalPaneProps {
  paneId: string;
  sessionId: string;
  cwd: string;
  title?: string;
  focused: boolean;
  altScreen?: boolean;
  keymapPreset?: KeymapPreset;
  altScreenPassthrough?: boolean;
  smoothScrolling?: boolean;
  terminalTheme?: ITheme;
  fontSize?: number;
  windowOpacityPct?: number;
  restoredScrollback?: string | null;
  liveReattach?: boolean;
  cwdFallbackNotice?: string | null;
  smartResume?: ResumeSuggestion | null;
  onInput: (paneId: string, data: string) => void;
  onResize?: (paneId: string, cols: number, rows: number) => void;
  onFocus?: (paneId: string) => void;
  onRunCommand?: (command: string) => void;
  onDismissSmartResume?: () => void;
  onDismissNotice?: () => void;
  onContextMenu?: (
    event: ReactMouseEvent<HTMLDivElement>,
    paneId: string,
    hasSelection: boolean,
  ) => void;
  onShortcutAction?: (action: ShortcutAction, paneId: string) => void;
  subscribePtyData?: (paneId: string, listener: (bytes: Uint8Array) => void) => () => void;
}

const TERMON_THEME = {
  background: "#0f1117",
  foreground: "#e2e8f0",
  cursor: "#818cf8",
  cursorAccent: "#0f1117",
  selectionBackground: "rgba(99, 102, 241, 0.35)",
  black: "#181c26",
  red: "#f87171",
  green: "#4ade80",
  yellow: "#facc15",
  blue: "#60a5fa",
  magenta: "#c084fc",
  cyan: "#22d3ee",
  white: "#e2e8f0",
  brightBlack: "#64748b",
  brightRed: "#fca5a5",
  brightGreen: "#86efac",
  brightYellow: "#fde047",
  brightBlue: "#93c5fd",
  brightMagenta: "#d8b4fe",
  brightCyan: "#67e8f9",
  brightWhite: "#f8fafc",
};

export const TerminalPane = forwardRef<TerminalPaneHandle, TerminalPaneProps>(function TerminalPane(
  {
    paneId,
    sessionId,
    cwd,
    focused,
    altScreen = false,
    keymapPreset = "browser",
    altScreenPassthrough = false,
    smoothScrolling = true,
    terminalTheme,
    fontSize = 14,
    windowOpacityPct = 100,
    restoredScrollback = null,
    liveReattach = false,
    cwdFallbackNotice = null,
    smartResume = null,
    onInput,
    onResize,
    onFocus,
    onRunCommand,
    onDismissSmartResume,
    onDismissNotice,
    onContextMenu,
    onShortcutAction,
    subscribePtyData,
  },
  ref,
) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const terminalRef = useRef<Terminal | null>(null);
  const webglAddonRef = useRef<WebglAddon | null>(null);
  const fitAddonRef = useRef<FitAddon | null>(null);
  const searchAddonRef = useRef<SearchAddon | null>(null);
  const lastSizeRef = useRef<{ cols: number; rows: number } | null>(null);

  const onInputRef = useRef(onInput);
  const onResizeRef = useRef(onResize);
  const onShortcutActionRef = useRef(onShortcutAction);
  const altScreenRef = useRef(altScreen);
  const keymapPresetRef = useRef<KeymapPreset>(keymapPreset);
  const altPassthroughRef = useRef(altScreenPassthrough);
  const smoothScrollingRef = useRef(smoothScrolling);
  const restoredScrollbackRef = useRef(restoredScrollback);
  const liveReattachRef = useRef(liveReattach);
  const terminalThemeRef = useRef(terminalTheme);
  const fontSizeRef = useRef(fontSize);
  const windowOpacityRef = useRef(windowOpacityPct);
  const pendingScrollbackRef = useRef<string | null>(null);
  const deferredLiveChunksRef = useRef<Uint8Array[]>([]);
  const replayingScrollbackRef = useRef(0);
  const replayTimersRef = useRef<number[]>([]);

  onInputRef.current = onInput;
  onResizeRef.current = onResize;
  onShortcutActionRef.current = onShortcutAction;
  altScreenRef.current = altScreen;
  keymapPresetRef.current = keymapPreset;
  altPassthroughRef.current = altScreenPassthrough;
  smoothScrollingRef.current = smoothScrolling;
  restoredScrollbackRef.current = restoredScrollback;
  liveReattachRef.current = liveReattach;
  terminalThemeRef.current = terminalTheme;
  fontSizeRef.current = fontSize;
  windowOpacityRef.current = windowOpacityPct;

  const [resumeDismissed, setResumeDismissed] = useState(false);
  const [noticeDismissed, setNoticeDismissed] = useState(false);

  // Reset dismissal state when a new suggestion or notice arrives
  useEffect(() => {
    setResumeDismissed(false);
  }, [smartResume?.command, smartResume?.suggested_command, smartResume?.kind, paneId]);

  useEffect(() => {
    setNoticeDismissed(false);
  }, [cwdFallbackNotice, paneId]);

  useImperativeHandle(
    ref,
    () => ({
      write: (data: string | Uint8Array) => {
        terminalRef.current?.write(data);
      },
      writeReplay: (data: string | Uint8Array) => {
        const term = terminalRef.current;
        if (!term) return;
        const text =
          typeof data === "string"
            ? data
            : new TextDecoder("utf-8", { fatal: false }).decode(data);
        const safe = sanitizeRestoredScrollback(text);
        replayingScrollbackRef.current += 1;
        let cleared = false;
        const done = () => {
          if (cleared) return;
          cleared = true;
          replayingScrollbackRef.current = Math.max(0, replayingScrollbackRef.current - 1);
        };
        term.write(safe, done);
        const timer = window.setTimeout(done, 150);
        replayTimersRef.current.push(timer);
      },
      resetAndReplay: (data: string | Uint8Array) => {
        const term = terminalRef.current;
        if (!term) return;
        const text =
          typeof data === "string"
            ? data
            : new TextDecoder("utf-8", { fatal: false }).decode(data);
        const safe = sanitizeRestoredScrollback(text);
        replayingScrollbackRef.current += 1;
        let cleared = false;
        const done = () => {
          if (cleared) return;
          cleared = true;
          replayingScrollbackRef.current = Math.max(0, replayingScrollbackRef.current - 1);
        };
        term.reset();
        term.write(safe, done);
        const timer = window.setTimeout(done, 150);
        replayTimersRef.current.push(timer);
      },
      paste: (text: string) => {
        terminalRef.current?.paste(text);
      },
      scrollToLine: (line: number) => {
        terminalRef.current?.scrollToLine(Math.max(0, line));
      },
      findNext: (query: string) => {
        if (!query) return false;
        return searchAddonRef.current?.findNext(query) ?? false;
      },
      findPrevious: (query: string) => {
        if (!query) return false;
        return searchAddonRef.current?.findPrevious(query) ?? false;
      },
      clear: () => {
        terminalRef.current?.clear();
      },
      focus: () => {
        terminalRef.current?.focus();
      },
      getSelection: () => terminalRef.current?.getSelection() ?? "",
      hasSelection: () => terminalRef.current?.hasSelection() ?? false,
      fit: () => {
        const container = containerRef.current;
        const term = terminalRef.current;
        const fitAddon = fitAddonRef.current;
        if (!container || !term || !fitAddon) return null;
        if (container.clientWidth === 0 || container.clientHeight === 0) return null;
        try {
          fitAddon.fit();
          return { cols: term.cols, rows: term.rows };
        } catch {
          return null;
        }
      },
    }),
    [],
  );

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const isWindowsHost =
      typeof navigator !== "undefined" &&
      /win/i.test(`${navigator.platform ?? ""} ${navigator.userAgent ?? ""}`);
    const terminal = new Terminal({
      cursorBlink: true,
      cursorStyle: "block",
      fontFamily: '"JetBrains Mono", "Fira Code", "Cascadia Code", Menlo, Consolas, monospace',
      fontSize: fontSizeRef.current,
      lineHeight: 1.25,
      scrollback: 10_000,
      smoothScrollDuration: 0,
      allowProposedApi: true,
      allowTransparency: windowOpacityRef.current < 100,
      ...(isWindowsHost ? { windowsPty: { backend: "conpty" as const, buildNumber: 22621 } } : {}),
      theme: terminalThemeRef.current ?? TERMON_THEME,
      linkHandler: {
        activate: (event, uri) => {
          activateTerminalLink(event, uri);
        },
      },
    });

    const fitAddon = new FitAddon();
    const searchAddon = new SearchAddon();
    terminal.loadAddon(fitAddon);
    terminal.loadAddon(searchAddon);
    terminal.open(container);

    const linkProviderDisposable =
      typeof terminal.registerLinkProvider === "function"
        ? terminal.registerLinkProvider({
            provideLinks(bufferLineNumber, callback) {
              const line = terminal.buffer?.active?.getLine(bufferLineNumber - 1);
              if (!line) {
                callback(undefined);
                return;
              }
              const text = line.translateToString(true);
              const matches = extractHttpUrls(text);
              if (matches.length === 0) {
                callback(undefined);
                return;
              }
              callback(
                matches.map((m) => ({
                  range: {
                    start: { x: m.startIndex + 1, y: bufferLineNumber },
                    end: { x: m.endIndex, y: bufferLineNumber },
                  },
                  text: m.url,
                  decorations: { pointerCursor: true, underline: true },
                  activate: (event: MouseEvent, linkText: string) => {
                    activateTerminalLink(event, linkText);
                  },
                })),
              );
            },
          })
        : null;

    // Attempt WebGL GPU rendering when fully opaque (WebGL addon does not render alpha translucency)
    const attachWebgl = () => {
      if (webglAddonRef.current) return;
      try {
        const addon = new WebglAddon();
        addon.onContextLoss(() => {
          try {
            addon.dispose();
          } catch {
            // Ignore disposal errors after context loss
          }
          if (webglAddonRef.current === addon) {
            webglAddonRef.current = null;
          }
        });
        terminal.loadAddon(addon);
        webglAddonRef.current = addon;
      } catch {
        webglAddonRef.current = null;
      }
    };
    if (shouldUseWebglRenderer(windowOpacityRef.current)) {
      attachWebgl();
    }

    terminalRef.current = terminal;
    fitAddonRef.current = fitAddon;
    searchAddonRef.current = searchAddon;
    lastSizeRef.current = null;

    pendingScrollbackRef.current = restoredScrollbackRef.current;
    deferredLiveChunksRef.current = [];

    const drainDeferredLiveChunks = () => {
      const queued = deferredLiveChunksRef.current;
      if (queued.length === 0) return;
      deferredLiveChunksRef.current = [];
      for (const chunk of queued) {
        terminal.write(chunk);
      }
    };

    const flushInitialScrollback = () => {
      const toWrite = pendingScrollbackRef.current;
      if (toWrite === null) return;
      pendingScrollbackRef.current = null;
      if (toWrite.length === 0) {
        drainDeferredLiveChunks();
        return;
      }
      const isLiveReattach = liveReattachRef.current;
      const body = isLiveReattach ? toWrite : trimTrailingEmptyPrompt(toWrite);
      if (body.length === 0) {
        drainDeferredLiveChunks();
        return;
      }
      const sanitized = sanitizeRestoredScrollback(body);
      const normalized = sanitized.replace(/\r?\n/g, "\r\n");
      const output = isLiveReattach ? normalized : `${normalized}\r\n`;
      replayingScrollbackRef.current += 1;
      let cleared = false;
      const done = () => {
        if (cleared) return;
        cleared = true;
        replayingScrollbackRef.current = Math.max(0, replayingScrollbackRef.current - 1);
        // Drain live PTY output only AFTER scrollback replay finishes so xterm query replies
        // (e.g. Windows ConPTY / TUI DSR `\x1b[6n` -> `\x1b[1;1R`) are never swallowed.
        drainDeferredLiveChunks();
      };
      terminal.write(output, done);
      const timer = window.setTimeout(done, 150);
      replayTimersRef.current.push(timer);
    };

    const fitAndNotify = () => {
      if (container.clientWidth === 0 || container.clientHeight === 0) {
        return false;
      }
      try {
        fitAddon.fit();
        if (terminal.cols > 0 && terminal.rows > 0) {
          const prev = lastSizeRef.current;
          if (!prev || prev.cols !== terminal.cols || prev.rows !== terminal.rows) {
            lastSizeRef.current = { cols: terminal.cols, rows: terminal.rows };
            onResizeRef.current?.(paneId, terminal.cols, terminal.rows);
          }
        }
        // Flush deferred restored scrollback only AFTER xterm is fitted to the real viewport
        // width so wide shell right-prompts (e.g. Fish `(base)`) never wrap at default 80 cols.
        flushInitialScrollback();
        return true;
      } catch {
        // Container may be hidden or zero-sized during layout transition
        return false;
      }
    };

    // Fit BEFORE writing restored scrollback so Fish/Zsh right-prompts align at full width.
    const fitted = fitAndNotify();
    if (!fitted && !container.closest(".app-workspace__session--hidden")) {
      // Fallback for non-layout environments (e.g. jsdom tests where clientWidth is 0)
      flushInitialScrollback();
    }

    const dataDisposable = terminal.onData((data) => {
      if (replayingScrollbackRef.current > 0 && TERMINAL_QUERY_REPLY_RE.test(data)) {
        return;
      }
      onInputRef.current(paneId, data);
    });

    terminal.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown") {
        return true;
      }
      const action = resolveShortcut(
        event,
        keymapPresetRef.current,
        altScreenRef.current,
        altPassthroughRef.current,
        terminal.hasSelection(),
      );
      if (!action) {
        return true;
      }

      if (action.type === "PtySequence") {
        event.preventDefault();
        event.stopPropagation();
        onInputRef.current(paneId, action.data);
        return false;
      }

      if (action.type === "Copy") {
        event.preventDefault();
        event.stopPropagation();
        const selected = terminal.getSelection();
        if (selected) {
          void writeClipboardText(selected).catch(() => {
            // Clipboard write may require permission in restricted contexts
          });
        }
        onShortcutActionRef.current?.(action, paneId);
        return false;
      }

      if (onShortcutActionRef.current) {
        event.preventDefault();
        event.stopPropagation();
        onShortcutActionRef.current(action, paneId);
      }
      return false;
    });

    // Silky fidget-spinner inertial wheel scrolling using fractional-row physics + crisp WebGL
    // integer row stepping (zero CSS transform -> zero ghosting/blink; 0% CPU when idle;
    // passes straight through in alt-screen TUIs like vim/htop/agy/claude)
    let scrollVelocity = 0; // rows per 16.67ms frame
    let virtualRow = 0;
    let scrollRafId: number | null = null;
    let lastScrollFrameTs = 0;
    let lastWheelTs = 0;
    let wheelAnchorX = 0;
    let wheelAnchorY = 0;
    let cursorBraking = false;

    const getExactRowHeight = (): number => {
      const screenEl = container.querySelector<HTMLElement>(".xterm-screen");
      if (screenEl && terminal.rows > 0) {
        const h = screenEl.getBoundingClientRect().height;
        if (h > 0) {
          return h / terminal.rows;
        }
      }
      return Math.max(14, fontSizeRef.current * 1.25);
    };

    const stopInertiaScroll = () => {
      scrollVelocity = 0;
      cursorBraking = false;
      if (scrollRafId !== null) {
        window.cancelAnimationFrame(scrollRafId);
        scrollRafId = null;
      }
    };

    const applyVirtualRow = (rowPos: number, maxRow: number): number => {
      const clampedRow = Math.max(0, Math.min(maxRow, rowPos));
      const targetRow = Math.max(0, Math.min(maxRow, Math.round(clampedRow)));
      if (terminal.buffer.active.viewportY !== targetRow) {
        terminal.scrollToLine(targetRow);
      }
      return clampedRow;
    };

    const stepInertiaScroll = (now: number) => {
      if (
        !smoothScrollingRef.current ||
        altScreenRef.current ||
        terminal.buffer?.active?.type === "alternate"
      ) {
        stopInertiaScroll();
        return;
      }

      const maxRow = terminal.buffer?.active?.baseY ?? 0;
      if (maxRow <= 0) {
        stopInertiaScroll();
        return;
      }

      const dtFactor =
        lastScrollFrameTs > 0
          ? Math.max(0.2, Math.min(2.2, (now - lastScrollFrameTs) / 16.6667))
          : 1;
      lastScrollFrameTs = now;

      virtualRow = Math.max(0, Math.min(maxRow, virtualRow + scrollVelocity * dtFactor));
      applyVirtualRow(virtualRow, maxRow);

      const hitTop = virtualRow <= 0 && scrollVelocity <= 0;
      const hitBottom = virtualRow >= maxRow && scrollVelocity >= 0;
      if (hitTop || hitBottom) {
        stopInertiaScroll();
        return;
      }

      // Silky low-friction fidget-spinner exponential decay (~750ms coast),
      // or smooth rapid cushion brake when the user deliberately moves the cursor (>30px)
      const decay = cursorBraking ? 0.64 : 0.935;
      scrollVelocity *= Math.pow(decay, dtFactor);

      const stopThreshold = cursorBraking ? 0.08 : 0.025;
      if (Math.abs(scrollVelocity) < stopThreshold) {
        stopInertiaScroll();
        return;
      }

      scrollRafId = window.requestAnimationFrame(stepInertiaScroll);
    };

    const handleSmoothWheel = (event: WheelEvent) => {
      if (!smoothScrollingRef.current) {
        stopInertiaScroll();
        return;
      }
      if (event.ctrlKey || event.metaKey) return;
      if (altScreenRef.current || terminal.buffer?.active?.type === "alternate") {
        stopInertiaScroll();
        return;
      }
      if (Math.abs(event.deltaX) > Math.abs(event.deltaY) || event.deltaY === 0) return;

      const maxRow = terminal.buffer?.active?.baseY ?? 0;
      if (maxRow <= 0) return;

      event.preventDefault();
      event.stopPropagation();

      lastWheelTs = performance.now();
      wheelAnchorX = event.clientX;
      wheelAnchorY = event.clientY;
      cursorBraking = false;

      const rowHeight = getExactRowHeight();
      const isMicroTouchpad = event.deltaMode === 0 && Math.abs(event.deltaY) < 22;
      let deltaRows: number;
      if (event.deltaMode === 1) {
        deltaRows = event.deltaY * 1.35;
      } else if (event.deltaMode === 2) {
        deltaRows = event.deltaY * Math.max(4, terminal.rows * 0.85);
      } else if (isMicroTouchpad) {
        deltaRows = (event.deltaY / rowHeight) * 1.15;
      } else {
        deltaRows = (event.deltaY / rowHeight) * 1.05;
      }
      if (event.shiftKey) {
        deltaRows *= 2.5;
      }

      if (scrollRafId === null) {
        virtualRow = terminal.buffer.active.viewportY;
      }

      // Snappy instant reversal if user flips scroll direction mid-spin
      if (scrollVelocity !== 0 && Math.sign(scrollVelocity) !== Math.sign(deltaRows)) {
        scrollVelocity = 0;
        virtualRow = terminal.buffer.active.viewportY;
      }

      // Micro touchpad gestures glide gently; discrete wheel flicks spin up smoothly like a fidget spinner
      const impulseFactor = isMicroTouchpad ? 0.22 : 0.145;
      const spinBoost = isMicroTouchpad ? 1.0 : 1 + Math.min(1.75, Math.abs(scrollVelocity) / 4.5);
      const maxSpeedRows = event.shiftKey ? 24 : 16;
      scrollVelocity = Math.max(
        -maxSpeedRows,
        Math.min(maxSpeedRows, scrollVelocity + deltaRows * impulseFactor * spinBoost),
      );

      // Step immediately on the input tick for crisp zero-latency response
      virtualRow = applyVirtualRow(virtualRow + scrollVelocity * 0.5, maxRow);

      if (scrollRafId === null) {
        lastScrollFrameTs = performance.now();
        scrollRafId = window.requestAnimationFrame(stepInertiaScroll);
      }
    };

    const handleSmoothPointerMove = (event: PointerEvent) => {
      if (scrollRafId === null || cursorBraking) return;
      const now = performance.now();
      // Ignore accidental hand/finger wobble during the active wheel flick (<90ms)
      if (now - lastWheelTs < 90) {
        wheelAnchorX = event.clientX;
        wheelAnchorY = event.clientY;
        return;
      }
      const dist = Math.hypot(event.clientX - wheelAnchorX, event.clientY - wheelAnchorY);
      if (dist > 30) {
        cursorBraking = true;
      }
    };

    container.addEventListener("wheel", handleSmoothWheel, { capture: true, passive: false });
    container.addEventListener("pointermove", handleSmoothPointerMove, {
      capture: true,
      passive: true,
    });
    container.addEventListener("pointerdown", stopInertiaScroll, { capture: true, passive: true });
    container.addEventListener("keydown", stopInertiaScroll, { capture: true, passive: true });

    let resizeObserver: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      resizeObserver = new ResizeObserver(() => {
        fitAndNotify();
      });
      resizeObserver.observe(container);
    }

    return () => {
      stopInertiaScroll();
      container.removeEventListener("wheel", handleSmoothWheel, { capture: true });
      container.removeEventListener("pointermove", handleSmoothPointerMove, { capture: true });
      container.removeEventListener("pointerdown", stopInertiaScroll, { capture: true });
      container.removeEventListener("keydown", stopInertiaScroll, { capture: true });
      for (const timer of replayTimersRef.current) {
        window.clearTimeout(timer);
      }
      replayTimersRef.current = [];
      pendingScrollbackRef.current = null;
      deferredLiveChunksRef.current = [];
      replayingScrollbackRef.current = 0;
      resizeObserver?.disconnect();
      linkProviderDisposable?.dispose();
      dataDisposable.dispose();
      try {
        webglAddonRef.current?.dispose();
      } catch {
        // Ignore teardown error
      }
      webglAddonRef.current = null;
      terminal.dispose();
      terminalRef.current = null;
      fitAddonRef.current = null;
      searchAddonRef.current = null;
    };
  }, [paneId]);

  // Apply live theme, window translucency & font-size updates without recreating the terminal instance
  useEffect(() => {
    const term = terminalRef.current;
    if (!term || !term.options) return;
    const wantsTransparent = windowOpacityPct < 100;
    const allowWebgl = shouldUseWebglRenderer(windowOpacityPct);
    if (!allowWebgl && webglAddonRef.current) {
      try {
        webglAddonRef.current.dispose();
      } catch {
        // Ignore dispose error
      }
      webglAddonRef.current = null;
    }
    term.options.allowTransparency = wantsTransparent;
    const nextTheme = terminalTheme ?? TERMON_THEME;
    term.options.theme = nextTheme;
    if (allowWebgl && !webglAddonRef.current) {
      try {
        const addon = new WebglAddon();
        addon.onContextLoss(() => {
          try {
            addon.dispose();
          } catch {
            // Ignore disposal errors
          }
          if (webglAddonRef.current === addon) {
            webglAddonRef.current = null;
          }
        });
        term.loadAddon(addon);
        webglAddonRef.current = addon;
      } catch {
        webglAddonRef.current = null;
      }
    }
    if (term.options.fontSize !== fontSize) {
      term.options.fontSize = fontSize;
      const container = containerRef.current;
      const fitAddon = fitAddonRef.current;
      if (container && fitAddon && container.clientWidth > 0 && container.clientHeight > 0) {
        try {
          fitAddon.fit();
          if (term.cols > 0 && term.rows > 0) {
            const prev = lastSizeRef.current;
            if (!prev || prev.cols !== term.cols || prev.rows !== term.rows) {
              lastSizeRef.current = { cols: term.cols, rows: term.rows };
              onResizeRef.current?.(paneId, term.cols, term.rows);
            }
          }
        } catch {
          // Ignore fit errors during hidden/transition layout states
        }
      }
    }
  }, [terminalTheme, fontSize, windowOpacityPct, paneId]);

  useEffect(() => {
    if (!subscribePtyData) return;
    return subscribePtyData(paneId, (bytes) => {
      // If restored scrollback is still waiting for a hidden tab to become visible and fit,
      // queue live PTY output behind it so restored lines never overwrite or land below the
      // live shell prompt.
      if (pendingScrollbackRef.current !== null) {
        deferredLiveChunksRef.current.push(bytes);
        return;
      }
      terminalRef.current?.write(bytes);
    });
  }, [paneId, subscribePtyData]);

  useEffect(() => {
    if (focused) {
      terminalRef.current?.focus();
    }
  }, [focused]);

  const handleSmartResumeClick = () => {
    if (!smartResume || smartResume.kind !== "relaunch") return;
    // Use CR (`\r`) so Enter submits cleanly in both Windows ConPTY/PowerShell and Unix PTYs.
    const commandWithEnter = `${smartResume.suggested_command}\r`;
    if (onRunCommand) {
      onRunCommand(commandWithEnter);
    } else {
      onInputRef.current(paneId, commandWithEnter);
    }
    setResumeDismissed(true);
    onDismissSmartResume?.();
    terminalRef.current?.focus();
  };

  const handleDismissResume = () => {
    setResumeDismissed(true);
    onDismissSmartResume?.();
  };

  const handleDismissNotice = () => {
    setNoticeDismissed(true);
    onDismissNotice?.();
  };

  const handleMouseDown = () => {
    onFocus?.(paneId);
    terminalRef.current?.focus();
  };

  const handleContextMenu = (event: ReactMouseEvent<HTMLDivElement>) => {
    // Shift+Right-Click passes through to mouse-aware TUIs (vim/tmux/htop)
    if (event.shiftKey) {
      return;
    }
    if (!onContextMenu) {
      return;
    }
    event.preventDefault();
    onFocus?.(paneId);
    onContextMenu(event, paneId, terminalRef.current?.hasSelection() ?? false);
  };

  const showSmartResume = smartResume !== null && !resumeDismissed;
  const showFallbackNotice = Boolean(cwdFallbackNotice) && !noticeDismissed;

  return (
    <div
      className={`terminal-pane${focused ? " terminal-pane--focused" : ""}`}
      data-pane-id={paneId}
      data-session-id={sessionId}
      data-cwd={cwd}
      onMouseDown={handleMouseDown}
      onContextMenu={handleContextMenu}
    >
      {showFallbackNotice && (
        <div className="pane-banner pane-banner--notice" role="status">
          <span className="pane-banner__text">{cwdFallbackNotice}</span>
          <button
            type="button"
            className="pane-banner__dismiss"
            aria-label="Dismiss folder notice"
            onClick={handleDismissNotice}
          >
            ×
          </button>
        </div>
      )}

      {showSmartResume && smartResume && (
        <div className="pane-banner pane-banner--resume" role="region" aria-label="Smart Resume">
          {smartResume.kind === "already_running" ? (
            <div className="pane-banner__content">
              <span className="pane-banner__badge pane-banner__badge--running">
                Already running
              </span>
              <span className="pane-banner__text">
                <code>{smartResume.command}</code> is active on your desktop.
              </span>
            </div>
          ) : (
            <div className="pane-banner__content">
              <span className="pane-banner__label">Resume previous command:</span>
              <button
                type="button"
                className="pane-banner__chip"
                onClick={handleSmartResumeClick}
              >
                ▶ {smartResume.suggested_command}
              </button>
            </div>
          )}
          <button
            type="button"
            className="pane-banner__dismiss"
            aria-label="Dismiss Smart Resume"
            onClick={handleDismissResume}
          >
            ×
          </button>
        </div>
      )}

      <div className="terminal-pane__viewport" ref={containerRef} />
    </div>
  );
});
