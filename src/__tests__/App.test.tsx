import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App, { formatDroppedPathsForShell } from "../App";
import {
  DaemonRpcError,
  type AdoptSessionsEvent,
  type Config,
  type DaemonEvent,
  type DetachSessionsEvent,
  type FilesDroppedEvent,
  type FocusSessionEvent,
  type LiveSessionInfo,
  type OpenNewTabEvent,
  type PtyDataEvent,
  type RestoredSessionData,
  type SessionRecord,
  type TabDropPreviewEvent,
  type WindowInfo,
} from "../lib/ipc";

// ---------------------------------------------------------------------------
// Mock xterm.js & addons for jsdom
// ---------------------------------------------------------------------------

const mockWindowState = vi.hoisted(() => ({
  closeHandler: null as ((event: { preventDefault: () => void }) => void) | null,
  destroy: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: vi.fn((cb: (event: { preventDefault: () => void }) => void) => {
      mockWindowState.closeHandler = cb;
      return Promise.resolve(() => {
        if (mockWindowState.closeHandler === cb) {
          mockWindowState.closeHandler = null;
        }
      });
    }),
    destroy: mockWindowState.destroy,
  }),
}));

const mockTerminalState = vi.hoisted(() => ({
  writes: [] as Array<string | Uint8Array>,
  pastes: [] as string[],
  findNextCalls: [] as string[],
  findPreviousCalls: [] as string[],
  resetCount: 0,
}));

vi.mock("@xterm/xterm", () => {
  class MockTerminal {
    cols = 80;
    rows = 24;
    open = vi.fn();
    loadAddon = vi.fn();
    onData = vi.fn(() => ({ dispose: vi.fn() }));
    attachCustomKeyEventHandler = vi.fn();
    write = vi.fn((data: string | Uint8Array) => {
      mockTerminalState.writes.push(data);
    });
    paste = vi.fn((text: string) => {
      mockTerminalState.pastes.push(text);
    });
    scrollToLine = vi.fn();
    clear = vi.fn();
    reset = vi.fn(() => {
      mockTerminalState.resetCount += 1;
    });
    focus = vi.fn();
    hasSelection = vi.fn(() => false);
    getSelection = vi.fn(() => "");
    dispose = vi.fn();
  }
  return { Terminal: MockTerminal };
});

vi.mock("@xterm/addon-fit", () => {
  class MockFitAddon {
    fit = vi.fn();
    dispose = vi.fn();
  }
  return { FitAddon: MockFitAddon };
});

vi.mock("@xterm/addon-search", () => {
  class MockSearchAddon {
    findNext = vi.fn((q: string) => {
      mockTerminalState.findNextCalls.push(q);
      return true;
    });
    findPrevious = vi.fn((q: string) => {
      mockTerminalState.findPreviousCalls.push(q);
      return true;
    });
    dispose = vi.fn();
  }
  return { SearchAddon: MockSearchAddon };
});

vi.mock("@xterm/addon-webgl", () => {
  class MockWebglAddon {
    constructor() {
      throw new Error("WebGL unavailable in jsdom");
    }
    onContextLoss = vi.fn();
    dispose = vi.fn();
  }
  return { WebglAddon: MockWebglAddon };
});

// ---------------------------------------------------------------------------
// Mock IPC layer
// ---------------------------------------------------------------------------

const ipcMocks = vi.hoisted(() => {
  const listeners = {
    ptyData: new Set<(ev: PtyDataEvent) => void>(),
    daemonEvent: new Set<(ev: DaemonEvent) => void>(),
    focusSession: new Set<(ev: FocusSessionEvent) => void>(),
    openNewTab: new Set<(ev: OpenNewTabEvent) => void>(),
    adoptSessions: new Set<(ev: AdoptSessionsEvent) => void>(),
    detachSessions: new Set<(ev: DetachSessionsEvent) => void>(),
    tabDropPreview: new Set<(ev: TabDropPreviewEvent) => void>(),
    filesDropped: new Set<(ev: FilesDroppedEvent) => void>(),
  };

  return {
    listeners,
    getWindowMode: vi.fn(),
    getLaunchOptions: vi.fn(),
    getConfig: vi.fn(),
    updateConfig: vi.fn(),
    checkCrashedSessions: vi.fn(),
    restoreCrashedSessions: vi.fn(),
    peekClosedStack: vi.fn(),
    createSession: vi.fn(),
    splitPane: vi.fn(),
    focusPane: vi.fn(),
    resizePty: vi.fn(),
    resizeSplit: vi.fn(),
    closePane: vi.fn(),
    closeSession: vi.fn(),
    closeWindowBatch: vi.fn(),
    undoClose: vi.fn(),
    killGracePane: vi.fn(),
    listHistory: vi.fn(),
    listActiveSessions: vi.fn(),
    inspectSession: vi.fn(),
    deleteHistory: vi.fn(),
    restoreSession: vi.fn(),
    restorePane: vi.fn(),
    restoreBatch: vi.fn(),
    attachPane: vi.fn(),
    registerWindowSessions: vi.fn(),
    focusOpenSession: vi.fn(),
    focusWindowWithSession: vi.fn(),
    openNewWindow: vi.fn(),
    closeWindowIfOthersExist: vi.fn(),
    listWindows: vi.fn(),
    moveSessionToWindow: vi.fn(),
    detachSessionToNewWindow: vi.fn(),
    mergeAllWindows: vi.fn(),
    updateTabDragHover: vi.fn(),
    clearTabDragHover: vi.fn(),
    completeCrossWindowTabDrag: vi.fn(),
    openFolderInFileManager: vi.fn(),
    openConfigFile: vi.fn(),
    readClipboardText: vi.fn(),
    clipboardHasImage: vi.fn(),
    ptyWrite: vi.fn(),
    onPtyData: vi.fn((handler: (ev: PtyDataEvent) => void) => {
      listeners.ptyData.add(handler);
      return Promise.resolve(() => {
        listeners.ptyData.delete(handler);
      });
    }),
    onDaemonEvent: vi.fn((handler: (ev: DaemonEvent) => void) => {
      listeners.daemonEvent.add(handler);
      return Promise.resolve(() => {
        listeners.daemonEvent.delete(handler);
      });
    }),
    onFocusSession: vi.fn((handler: (ev: FocusSessionEvent) => void) => {
      listeners.focusSession.add(handler);
      return Promise.resolve(() => {
        listeners.focusSession.delete(handler);
      });
    }),
    onOpenNewTab: vi.fn((handler: (ev: OpenNewTabEvent) => void) => {
      listeners.openNewTab.add(handler);
      return Promise.resolve(() => {
        listeners.openNewTab.delete(handler);
      });
    }),
    onAdoptSessions: vi.fn((handler: (ev: AdoptSessionsEvent) => void) => {
      listeners.adoptSessions.add(handler);
      return Promise.resolve(() => {
        listeners.adoptSessions.delete(handler);
      });
    }),
    onDetachSessions: vi.fn((handler: (ev: DetachSessionsEvent) => void) => {
      listeners.detachSessions.add(handler);
      return Promise.resolve(() => {
        listeners.detachSessions.delete(handler);
      });
    }),
    onTabDropPreview: vi.fn((handler: (ev: TabDropPreviewEvent) => void) => {
      listeners.tabDropPreview.add(handler);
      return Promise.resolve(() => {
        listeners.tabDropPreview.delete(handler);
      });
    }),
    onFilesDropped: vi.fn((handler: (ev: FilesDroppedEvent) => void) => {
      listeners.filesDropped.add(handler);
      return Promise.resolve(() => {
        listeners.filesDropped.delete(handler);
      });
    }),
  };
});

vi.mock("../lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/ipc")>();
  return {
    ...actual,
    ipc: {
      ...actual.ipc,
      getWindowMode: ipcMocks.getWindowMode,
      getLaunchOptions: ipcMocks.getLaunchOptions,
      getConfig: ipcMocks.getConfig,
      updateConfig: ipcMocks.updateConfig,
      checkCrashedSessions: ipcMocks.checkCrashedSessions,
      restoreCrashedSessions: ipcMocks.restoreCrashedSessions,
      peekClosedStack: ipcMocks.peekClosedStack,
      createSession: ipcMocks.createSession,
      splitPane: ipcMocks.splitPane,
      focusPane: ipcMocks.focusPane,
      resizePty: ipcMocks.resizePty,
      resizeSplit: ipcMocks.resizeSplit,
      closePane: ipcMocks.closePane,
      closeSession: ipcMocks.closeSession,
      closeWindowBatch: ipcMocks.closeWindowBatch,
      undoClose: ipcMocks.undoClose,
      killGracePane: ipcMocks.killGracePane,
      listHistory: ipcMocks.listHistory,
      listActiveSessions: ipcMocks.listActiveSessions,
      inspectSession: ipcMocks.inspectSession,
      deleteHistory: ipcMocks.deleteHistory,
      restoreSession: ipcMocks.restoreSession,
      restorePane: ipcMocks.restorePane,
      restoreBatch: ipcMocks.restoreBatch,
      attachPane: ipcMocks.attachPane,
      registerWindowSessions: ipcMocks.registerWindowSessions,
      focusOpenSession: ipcMocks.focusOpenSession,
      focusWindowWithSession: ipcMocks.focusWindowWithSession,
      openNewWindow: ipcMocks.openNewWindow,
      closeWindowIfOthersExist: ipcMocks.closeWindowIfOthersExist,
      listWindows: ipcMocks.listWindows,
      moveSessionToWindow: ipcMocks.moveSessionToWindow,
      detachSessionToNewWindow: ipcMocks.detachSessionToNewWindow,
      mergeAllWindows: ipcMocks.mergeAllWindows,
      updateTabDragHover: ipcMocks.updateTabDragHover,
      clearTabDragHover: ipcMocks.clearTabDragHover,
      completeCrossWindowTabDrag: ipcMocks.completeCrossWindowTabDrag,
      openFolderInFileManager: ipcMocks.openFolderInFileManager,
      openConfigFile: ipcMocks.openConfigFile,
      readClipboardText: ipcMocks.readClipboardText,
      clipboardHasImage: ipcMocks.clipboardHasImage,
      ptyWrite: ipcMocks.ptyWrite,
      onPtyData: ipcMocks.onPtyData,
      onDaemonEvent: ipcMocks.onDaemonEvent,
      onFocusSession: ipcMocks.onFocusSession,
      onOpenNewTab: ipcMocks.onOpenNewTab,
      onAdoptSessions: ipcMocks.onAdoptSessions,
      onDetachSessions: ipcMocks.onDetachSessions,
      onTabDropPreview: ipcMocks.onTabDropPreview,
      onFilesDropped: ipcMocks.onFilesDropped,
    },
  };
});

// ---------------------------------------------------------------------------
// Test fixture helpers
// ---------------------------------------------------------------------------

const DEFAULT_CONFIG: Config = {
  shell: "/bin/bash",
  keymap_preset: "browser",
  undo_grace_secs: 15,
  retention_days: 90,
  output_capture_cap_bytes: 524288,
  startup_mode: "fresh_tab",
  alt_screen_passthrough: false,
  shell_integration: true,
  smart_resume_rules: [],
  custom_keybindings: {},
};

function makeLiveSession(
  sessionId: string,
  paneId: string,
  title: string,
  cwd = "/home/user/project",
  incognito = false,
): LiveSessionInfo {
  const now = 1_700_000_000_000;
  return {
    session: {
      id: sessionId,
      title,
      layout: { type: "leaf", pane_id: paneId },
      focused_pane_id: paneId,
      opened_at: now,
      last_accessed_at: now,
      closed_at: null,
      state: "active",
    },
    panes: [
      {
        pane_id: paneId,
        session_id: sessionId,
        parent_pane_id: null,
        split_direction: null,
        split_ratio: null,
        shell: "/bin/bash",
        cwd,
        title,
        alt_screen: false,
        in_undo_grace: false,
        active_fg_cmd: null,
      },
    ],
    incognito,
  };
}

function makeRestoredSession(
  sessionId: string,
  paneId: string,
  title: string,
  cwd = "/home/user/work",
): RestoredSessionData {
  const live = makeLiveSession(sessionId, paneId, title, cwd, false);
  return {
    session: live.session,
    incognito: false,
    panes: [
      {
        pane: live.panes[0],
        restored_scrollback: "previous output line\n",
        previous_commands: [],
        smart_resume: null,
        cwd_fallback_notice: null,
        reattached_live: false,
      },
    ],
  };
}

function makeCrashedRecord(sessionId: string, title: string): SessionRecord {
  const now = 1_700_000_000_000;
  return {
    id: sessionId,
    title,
    layout: { type: "leaf", pane_id: `${sessionId}-p1` },
    focused_pane_id: `${sessionId}-p1`,
    opened_at: now - 60_000,
    last_accessed_at: now - 10_000,
    closed_at: null,
    state: "active",
  };
}

let sessionCounter = 0;

beforeEach(() => {
  sessionCounter = 0;
  window.history.pushState({}, "", "/");
  window.localStorage.clear();

  ipcMocks.listeners.ptyData.clear();
  ipcMocks.listeners.daemonEvent.clear();
  ipcMocks.listeners.focusSession.clear();
  ipcMocks.listeners.openNewTab.clear();
  ipcMocks.listeners.adoptSessions.clear();
  ipcMocks.listeners.detachSessions.clear();
  ipcMocks.listeners.tabDropPreview.clear();
  ipcMocks.listeners.filesDropped.clear();
  ipcMocks.readClipboardText.mockResolvedValue("");
  ipcMocks.clipboardHasImage.mockResolvedValue(false);
  mockWindowState.closeHandler = null;
  mockWindowState.destroy.mockClear();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  mockTerminalState.writes = [];
  mockTerminalState.pastes = [];
  mockTerminalState.findNextCalls = [];
  mockTerminalState.findPreviousCalls = [];

  ipcMocks.getWindowMode.mockResolvedValue({ label: "main", incognito: false });
  ipcMocks.getLaunchOptions.mockResolvedValue({
    cwd: null,
    command: null,
    incognito: false,
    new_window: false,
    explicit_launch: false,
    adopt_session_ids: [],
  });
  ipcMocks.getConfig.mockResolvedValue({ ...DEFAULT_CONFIG });
  ipcMocks.updateConfig.mockImplementation(async (cfg: Config) => cfg);
  ipcMocks.checkCrashedSessions.mockResolvedValue([]);
  ipcMocks.restoreCrashedSessions.mockResolvedValue([]);
  ipcMocks.peekClosedStack.mockResolvedValue([]);
  ipcMocks.createSession.mockImplementation(async (params?: { incognito?: boolean; cwd?: string | null }) => {
    sessionCounter += 1;
    return makeLiveSession(
      `sess-${sessionCounter}`,
      `pane-${sessionCounter}`,
      `shell-${sessionCounter}`,
      params?.cwd ?? `/home/user/shell-${sessionCounter}`,
      Boolean(params?.incognito),
    );
  });
  ipcMocks.splitPane.mockImplementation(async (params: { session_id: string; target_pane_id: string; direction: "vertical" | "horizontal" }) => {
    const newPaneId = `pane-split-${++sessionCounter}`;
    return {
      type: "pane_split" as const,
      session_id: params.session_id,
      layout: {
        type: "split" as const,
        direction: params.direction,
        ratio: 0.5,
        first: { type: "leaf" as const, pane_id: params.target_pane_id },
        second: { type: "leaf" as const, pane_id: newPaneId },
      },
      focused_pane_id: newPaneId,
      pane: {
        pane_id: newPaneId,
        session_id: params.session_id,
        parent_pane_id: params.target_pane_id,
        split_direction: params.direction,
        split_ratio: 0.5,
        shell: "/bin/bash",
        cwd: "/home/user",
        title: "bash",
        alt_screen: false,
        in_undo_grace: false,
        active_fg_cmd: null,
      },
    };
  });
  ipcMocks.focusPane.mockImplementation(async (sessionId: string, paneId: string) => ({
    type: "layout_updated" as const,
    session_id: sessionId,
    layout: { type: "leaf" as const, pane_id: paneId },
    focused_pane_id: paneId,
  }));
  ipcMocks.resizePty.mockResolvedValue(undefined);
  ipcMocks.resizeSplit.mockResolvedValue({
    type: "layout_updated",
    session_id: "sess-1",
    layout: { type: "leaf", pane_id: "pane-1" },
    focused_pane_id: "pane-1",
  });
  ipcMocks.closePane.mockResolvedValue({
    type: "close_initiated",
    session_id: "sess-1",
    pane_id: "pane-1",
    session_closed: true,
    undo_grace: null,
    stack_entry: null,
  });
  ipcMocks.closeSession.mockResolvedValue({
    type: "close_initiated",
    session_id: "sess-1",
    pane_id: null,
    session_closed: true,
    undo_grace: null,
    stack_entry: null,
  });
  ipcMocks.closeWindowBatch.mockResolvedValue(null);
  ipcMocks.closeWindowIfOthersExist.mockReset();
  ipcMocks.closeWindowIfOthersExist.mockResolvedValue(false);
  ipcMocks.undoClose.mockResolvedValue({
    type: "undo_restored",
    kind: null,
    sessions: [],
    reattached_pane_ids: [],
  });
  ipcMocks.killGracePane.mockResolvedValue(undefined);
  ipcMocks.listHistory.mockResolvedValue([]);
  ipcMocks.listActiveSessions.mockResolvedValue([]);
  ipcMocks.inspectSession.mockResolvedValue(null);
  ipcMocks.deleteHistory.mockResolvedValue(undefined);
  ipcMocks.restoreSession.mockResolvedValue([]);
  ipcMocks.restorePane.mockResolvedValue([]);
  ipcMocks.restoreBatch.mockResolvedValue([]);
  ipcMocks.attachPane.mockImplementation(async (paneId: string) => ({
    type: "pane_attached" as const,
    pane_id: paneId,
    cwd: "/home/user",
    title: "bash",
    alt_screen: false,
    scrollback_lines: [],
  }));
  ipcMocks.registerWindowSessions.mockResolvedValue(undefined);
  ipcMocks.focusOpenSession.mockResolvedValue(true);
  ipcMocks.focusWindowWithSession.mockResolvedValue(true);
  ipcMocks.openNewWindow.mockResolvedValue("window-2");
  ipcMocks.listWindows.mockResolvedValue([]);
  ipcMocks.moveSessionToWindow.mockResolvedValue(true);
  ipcMocks.detachSessionToNewWindow.mockResolvedValue("window-2");
  ipcMocks.mergeAllWindows.mockResolvedValue(0);
  ipcMocks.updateTabDragHover.mockResolvedValue(null);
  ipcMocks.clearTabDragHover.mockResolvedValue(undefined);
  ipcMocks.completeCrossWindowTabDrag.mockResolvedValue({
    action: "detached",
    target_label: "window-2",
  });
  ipcMocks.openFolderInFileManager.mockResolvedValue(undefined);
  ipcMocks.openConfigFile.mockResolvedValue(undefined);
  ipcMocks.ptyWrite.mockResolvedValue(undefined);
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

describe("App integration", () => {
  it("renders crash-recovery banner when daemon reports crashed sessions and restores them as tabs on click", async () => {
    const user = userEvent.setup();
    ipcMocks.checkCrashedSessions.mockResolvedValue([
      makeCrashedRecord("crash-1", "api-server"),
      makeCrashedRecord("crash-2", "frontend-dev"),
    ]);
    ipcMocks.restoreCrashedSessions.mockResolvedValue([
      makeRestoredSession("crash-1-restored", "p-crash-1", "api-server", "/srv/api"),
      makeRestoredSession("crash-2-restored", "p-crash-2", "frontend-dev", "/srv/web"),
    ]);

    render(<App />);

    const restoreBtn = await screen.findByRole("button", {
      name: /Restore Previous Sessions \(2\)/i,
    });
    expect(restoreBtn).toBeTruthy();
    expect(screen.getByRole("button", { name: /Dismiss/i })).toBeTruthy();

    await user.click(restoreBtn);

    await waitFor(() => {
      expect(ipcMocks.restoreCrashedSessions).toHaveBeenCalledWith({
        session_ids: ["crash-1", "crash-2"],
      });
    });

    await waitFor(() => {
      const apiTab = screen.getByRole("tab", { name: /^api\b/i });
      const webTab = screen.getByRole("tab", { name: /^web\b/i });
      expect(apiTab.getAttribute("title")).toBe("/srv/api");
      expect(webTab.getAttribute("title")).toBe("/srv/web");
    });

    // Banner disappears once restored
    expect(
      screen.queryByRole("button", { name: /Restore Previous Sessions \(2\)/i }),
    ).toBeNull();
  });

  it("handles Ctrl+H (History tab), Ctrl+Shift+L (Command Log sidebar), and Ctrl+Shift+T (multi-session undoClose)", async () => {
    ipcMocks.undoClose.mockResolvedValue({
      type: "undo_restored",
      kind: "session_batch",
      sessions: [
        makeRestoredSession("restored-a", "pane-ra", "backend-logs", "/work/backend"),
        makeRestoredSession("restored-b", "pane-rb", "db-console", "/work/db"),
      ],
      reattached_pane_ids: [],
    });

    render(<App />);

    // Wait for initial tab to load
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    // 1. Ctrl+Shift+L toggles the right-side Command Log sidebar open and closed
    expect(screen.queryByRole("complementary", { name: /Command Log/i })).toBeNull();

    fireEvent.keyDown(window, { key: "L", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(screen.getByRole("complementary", { name: /Command Log/i })).toBeTruthy();
    });

    fireEvent.keyDown(window, { key: "L", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(screen.queryByRole("complementary", { name: /Command Log/i })).toBeNull();
    });

    // 2. Ctrl+H opens and focuses the History tab
    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    await waitFor(() => {
      const historyTab = screen.getByRole("tab", { name: /History/i });
      expect(historyTab.getAttribute("aria-selected")).toBe("true");
    });

    // 3. Ctrl+Shift+T invokes undoClose and opens all returned sessions as tabs
    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });

    await waitFor(() => {
      expect(ipcMocks.undoClose).toHaveBeenCalledTimes(1);
      expect(screen.getByRole("tab", { name: /^backend\b/i })).toBeTruthy();
      expect(screen.getByRole("tab", { name: /^db\b/i })).toBeTruthy();
    });
  });

  it("renders Anonymous badge in ?incognito=1 mode and passes incognito: true to all createSession and splitPane calls", async () => {
    window.history.pushState({}, "", "/?incognito=1");
    ipcMocks.getWindowMode.mockResolvedValue({ label: "incognito-1", incognito: true });

    render(<App />);

    // Anonymous badge renders in tab bar
    await waitFor(() => {
      expect(screen.getByText("Anonymous")).toBeTruthy();
    });

    // Crash recovery is skipped in incognito windows
    expect(ipcMocks.checkCrashedSessions).not.toHaveBeenCalled();

    // Initial session created with incognito: true
    await waitFor(() => {
      expect(ipcMocks.createSession).toHaveBeenCalledWith(
        expect.objectContaining({ incognito: true }),
      );
    });

    // New tab via Ctrl+T passes incognito: true
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    await waitFor(() => {
      expect(ipcMocks.createSession).toHaveBeenCalledTimes(2);
      expect(ipcMocks.createSession).toHaveBeenNthCalledWith(
        2,
        expect.objectContaining({ incognito: true }),
      );
    });

    // Split pane via Ctrl+Shift+E passes incognito: true
    fireEvent.keyDown(window, { key: "E", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(ipcMocks.splitPane).toHaveBeenCalledWith(
        expect.objectContaining({
          direction: "vertical",
          incognito: true,
        }),
      );
    });
  });

  it("does not display floating bottom-right Undo Grace Toast popups on daemon undo_grace_started", async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "undo_grace_started",
          session_id: "sess-1",
          pane_id: "pane-grace-1",
          command_name: "npm run dev",
          expires_at_ms: Date.now() + 15_000,
        });
      }
    });

    expect(screen.queryByText(/Closed "npm run dev"/i)).toBeNull();
    expect(screen.queryByRole("button", { name: /Kill Now/i })).toBeNull();
  });

  it("updates tab title, command log, and find bar via live daemon events and Ctrl+Shift+F", async () => {
    const user = userEvent.setup();
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_title_changed",
          session_id: "sess-1",
          pane_id: "pane-1",
          title: "fish /home/user/repo",
        });
        listener({
          type: "pane_cwd_changed",
          session_id: "sess-1",
          pane_id: "pane-1",
          cwd: "/home/user/repo",
          accessed_at: 1_700_000_000_500,
        });
        listener({
          type: "command_started",
          session_id: "sess-1",
          pane_id: "pane-1",
          command: {
            id: 42,
            pane_id: "pane-1",
            session_id: "sess-1",
            cwd: "/home/user/repo",
            command_text: "cargo test --workspace",
            started_at: 1_700_000_001_000,
            ended_at: null,
            exit_code: null,
            was_fg_at_close: false,
            output_blob: null,
            output_truncated: false,
            scrollback_line_anchor: 12,
          },
        });
      }
    });

    await waitFor(() => {
      const repoTab = screen.getByRole("tab", { name: /\brepo\b/i });
      expect(repoTab.querySelector(".tabbar__tab-title")?.textContent).toBe("repo");
      expect(repoTab.getAttribute("title")).toBe("/home/user/repo");
    });

    // Open Command Log and verify live command appears
    fireEvent.keyDown(window, { key: "L", ctrlKey: true, shiftKey: true });
    expect(await screen.findByText("cargo test --workspace")).toBeTruthy();

    // Open Find-in-Pane bar via Ctrl+Shift+F and search
    fireEvent.keyDown(window, { key: "F", ctrlKey: true, shiftKey: true });
    const findInput = await screen.findByRole("searchbox", { name: /Find in pane/i });
    await user.type(findInput, "warning");
    expect(mockTerminalState.findNextCalls).toContain("warning");
  });

  it("intercepts Tauri window close when a process is active, confirms, and saves window batch", async () => {
    const user = userEvent.setup();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};

    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
      expect(mockWindowState.closeHandler).not.toBeNull();
    });

    // Mark a running foreground command on pane-1
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "command_started",
          session_id: "sess-1",
          pane_id: "pane-1",
          command: {
            id: 99,
            pane_id: "pane-1",
            session_id: "sess-1",
            cwd: "/home/user",
            command_text: "npm run dev",
            started_at: 1_700_000_002_000,
            ended_at: null,
            exit_code: null,
            was_fg_at_close: false,
            output_blob: null,
            output_truncated: false,
            scrollback_line_anchor: null,
          },
        });
      }
    });

    const preventDefault = vi.fn();
    act(() => {
      mockWindowState.closeHandler?.({ preventDefault });
    });

    expect(preventDefault).toHaveBeenCalledTimes(1);
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(screen.getByText("npm run dev")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: /Close & Save/i }));

    await waitFor(() => {
      expect(ipcMocks.closeWindowBatch).toHaveBeenCalledWith(["sess-1"]);
      expect(mockWindowState.destroy).toHaveBeenCalledTimes(1);
    });
  });

  it("removes single-pane tab on pane_exited, prunes exited split pane, and cleans up stale not_found tabs", async () => {
    const user = userEvent.setup();
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    // Open a second tab
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
    });

    ipcMocks.peekClosedStack.mockClear();

    // Shell exits in single-pane sess-1 -> tab is removed cleanly and closed stack refreshes
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_exited",
          session_id: "sess-1",
          pane_id: "pane-1",
          exit_code: 0,
        });
      }
    });

    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeNull();
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
      expect(ipcMocks.peekClosedStack).toHaveBeenCalled();
    });

    // Split sess-2 into 2 panes, then exit the new split pane -> sess-2 stays open with 1 pane
    fireEvent.keyDown(window, { key: "E", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(screen.getByTitle("2 panes")).toBeTruthy();
    });

    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_exited",
          session_id: "sess-2",
          pane_id: "pane-split-3",
          exit_code: 0,
        });
      }
    });

    await waitFor(() => {
      expect(screen.queryByTitle("2 panes")).toBeNull();
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
    });

    // Closing a tab whose daemon session is already gone (not_found) still removes it locally
    ipcMocks.closeSession.mockRejectedValueOnce(new DaemonRpcError("not_found", "already gone"));
    const tab2 = document.querySelector('[data-session-id="sess-2"]') as HTMLElement;
    await user.click(tab2.querySelector(".tabbar__tab-close") as HTMLButtonElement);

    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeNull();
    });
  });

  it("does not treat restored previous_commands as live running processes or trigger ConfirmCloseModal", async () => {
    const user = userEvent.setup();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};

    const restoredWithPrevCmd = makeRestoredSession("restored-1", "pane-r1", "dev-env", "/srv/dev");
    restoredWithPrevCmd.panes[0].previous_commands = [
      {
        id: 77,
        pane_id: "pane-r1",
        session_id: "restored-1",
        cwd: "/srv/dev",
        command_text: "claude",
        started_at: 1_700_000_000_000,
        ended_at: null,
        exit_code: null,
        was_fg_at_close: true,
        output_blob: null,
        output_truncated: false,
        scrollback_line_anchor: null,
      },
    ];

    ipcMocks.checkCrashedSessions.mockResolvedValue([makeCrashedRecord("crash-old", "dev-env")]);
    ipcMocks.restoreCrashedSessions.mockResolvedValue([restoredWithPrevCmd]);

    render(<App />);

    const restoreBtn = await screen.findByRole("button", {
      name: /Restore Previous Sessions \(1\)/i,
    });
    await user.click(restoreBtn);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /^dev\b/i })).toBeTruthy();
    });

    // Restored previous command must NOT display an active process indicator
    expect(screen.queryByLabelText("Active process")).toBeNull();

    // Closing the window should NOT open ConfirmCloseModal; it saves batch & destroys directly
    const preventDefault = vi.fn();
    act(() => {
      mockWindowState.closeHandler?.({ preventDefault });
    });

    await waitFor(() => {
      expect(ipcMocks.closeWindowBatch).toHaveBeenCalledWith(["sess-1", "restored-1"]);
      expect(mockWindowState.destroy).toHaveBeenCalledTimes(1);
    });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("ignores undo_grace_started events and Ctrl+Shift+T in Anonymous mode", async () => {
    window.history.pushState({}, "", "/?incognito=1");
    ipcMocks.getWindowMode.mockResolvedValue({ label: "incognito-1", incognito: true });

    render(<App />);

    await waitFor(() => {
      expect(screen.getByText("Anonymous")).toBeTruthy();
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    // Broadcast from a regular window must be ignored by the Anonymous window
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "undo_grace_started",
          session_id: "regular-sess-9",
          pane_id: "regular-pane-9",
          command_name: "python server.py",
          expires_at_ms: Date.now() + 15_000,
        });
      }
    });

    expect(screen.queryByText(/Closed "python server\.py"/i)).toBeNull();

    // Ctrl+Shift+T must be a no-op in Anonymous mode
    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });
    expect(ipcMocks.undoClose).not.toHaveBeenCalled();
  });

  it("closes active tabs quietly without floating toast popups and restores via Ctrl+Shift+T", async () => {
    const user = userEvent.setup();
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    ipcMocks.closeSession.mockResolvedValueOnce({
      type: "close_initiated",
      session_id: "sess-1",
      pane_id: null,
      session_closed: true,
      undo_grace: {
        session_id: "sess-1",
        pane_id: "pane-1",
        command_name: "agy",
        expires_at_ms: Date.now() + 15_000,
      },
      stack_entry: {
        id: 101,
        kind: "session_batch",
        target_ids: ["sess-1"],
        closed_at: Date.now(),
        restored_at: null,
      },
    });
    await user.click(screen.getByRole("button", { name: /Close shell-1/i }));

    expect(screen.queryByText(/Closed "agy"/i)).toBeNull();
    expect(screen.queryByRole("button", { name: /Kill Now/i })).toBeNull();

    ipcMocks.undoClose.mockResolvedValueOnce({
      type: "undo_restored",
      kind: "session_batch",
      sessions: [makeRestoredSession("sess-1", "pane-1", "shell-1", "/home/user/shell-1")],
      reattached_pane_ids: ["pane-1"],
    });
    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });

    await waitFor(() => {
      expect(ipcMocks.undoClose).toHaveBeenCalledWith(null);
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });
  });

  it("invokes ipc.focusPane on tab click, Ctrl+Tab cycling, and Alt+N tab index switching", async () => {
    const user = userEvent.setup();
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    // Open a second tab (sess-2 / pane-2 becomes active)
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
    });

    ipcMocks.focusPane.mockClear();

    // 1. Clicking tab 1 calls focusPane(sess-1, pane-1)
    await user.click(document.querySelector('[data-session-id="sess-1"]') as HTMLElement);
    await waitFor(() => {
      expect(ipcMocks.focusPane).toHaveBeenCalledWith("sess-1", "pane-1");
    });

    ipcMocks.focusPane.mockClear();

    // 2. Ctrl+Tab cycles to tab 2 and calls focusPane(sess-2, pane-2)
    fireEvent.keyDown(window, { key: "Tab", ctrlKey: true });
    await waitFor(() => {
      expect(ipcMocks.focusPane).toHaveBeenCalledWith("sess-2", "pane-2");
    });

    ipcMocks.focusPane.mockClear();

    // 3. Ctrl+1 switches by index back to tab 1 and calls focusPane(sess-1, pane-1)
    fireEvent.keyDown(window, { key: "1", ctrlKey: true });
    await waitFor(() => {
      expect(ipcMocks.focusPane).toHaveBeenCalledWith("sess-1", "pane-1");
    });
  });

  it("calls ipc.attachPane and replays scrollback_lines when reattaching a live Undo Grace PTY", async () => {
    const reattachedSession = makeRestoredSession(
      "sess-grace",
      "pane-grace",
      "dev-server",
      "/home/user/app",
    );
    reattachedSession.panes[0].reattached_live = true;
    reattachedSession.panes[0].restored_scrollback = null;

    ipcMocks.undoClose.mockResolvedValueOnce({
      type: "undo_restored",
      kind: "session_batch",
      sessions: [reattachedSession],
      reattached_pane_ids: ["pane-grace"],
    });
    ipcMocks.attachPane.mockResolvedValueOnce({
      type: "pane_attached",
      pane_id: "pane-grace",
      cwd: "/home/user/app",
      title: "dev-server",
      alt_screen: false,
      scrollback_lines: ["server listening on :3000", "ready in 120ms"],
    });

    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    mockTerminalState.writes = [];

    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });

    await waitFor(() => {
      expect(ipcMocks.attachPane).toHaveBeenCalledWith("pane-grace");
    });

    const decoder = new TextDecoder();
    await waitFor(() => {
      const renderedText = mockTerminalState.writes
        .map((chunk) => (typeof chunk === "string" ? chunk : decoder.decode(chunk)))
        .join("");
      expect(renderedText).toContain("server listening on :3000\r\nready in 120ms\r\n");
    });
  });

  it("drops foreign-window PTY broadcasts without buffering them in pendingPtyBuffersRef", async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    // Emit PTY output for a pane owned by another (e.g., incognito) window
    act(() => {
      for (const listener of ipcMocks.listeners.ptyData) {
        listener({
          pane_id: "foreign-incognito-pane",
          data_b64: btoa("TOP_SECRET_INCOGNITO_BYTES"),
        });
      }
    });

    // Later restore a session that happens to reuse that pane_id; previously dropped bytes must not replay
    mockTerminalState.writes = [];
    ipcMocks.undoClose.mockResolvedValueOnce({
      type: "undo_restored",
      kind: "session_batch",
      sessions: [
        {
          ...makeRestoredSession("sess-later", "foreign-incognito-pane", "later", "/tmp"),
          panes: [
            {
              ...makeRestoredSession("sess-later", "foreign-incognito-pane", "later", "/tmp").panes[0],
              restored_scrollback: null,
            },
          ],
        },
      ],
      reattached_pane_ids: [],
    });

    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /^tmp\b/i })).toBeTruthy();
    });

    const decoder = new TextDecoder();
    const renderedText = mockTerminalState.writes
      .map((chunk) => (typeof chunk === "string" ? chunk : decoder.decode(chunk)))
      .join("");
    expect(renderedText).not.toContain("TOP_SECRET_INCOGNITO_BYTES");
  });

  it("skips ClosedKind::Pane entries on startup restore_last_session and restores latest session_batch", async () => {
    ipcMocks.getConfig.mockResolvedValueOnce({
      ...DEFAULT_CONFIG,
      startup_mode: "restore_last_session",
    });
    ipcMocks.peekClosedStack.mockResolvedValueOnce([
      {
        id: 201,
        kind: "pane",
        target_ids: ["closed-pane-only"],
        closed_at: 1_700_000_002_000,
        restored_at: null,
      },
      {
        id: 200,
        kind: "session_batch",
        target_ids: ["closed-sess-1"],
        closed_at: 1_700_000_001_000,
        restored_at: null,
      },
    ]);
    ipcMocks.restoreBatch.mockResolvedValueOnce([
      makeRestoredSession("closed-sess-1", "pane-restored-1", "restored-batch-tab", "/work"),
    ]);

    render(<App />);

    await waitFor(() => {
      expect(ipcMocks.restoreBatch).toHaveBeenCalledWith({ stack_id: 200 });
      expect(screen.getByRole("tab", { name: /^work\b/i })).toBeTruthy();
    });
    expect(ipcMocks.createSession).not.toHaveBeenCalled();
  });

  it("handles back-to-back pane_exited events in the same tick without resurrecting closed sessions", async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
    });

    // Fire two pane_exited events back-to-back synchronously inside the same act() tick
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_exited",
          session_id: "sess-1",
          pane_id: "pane-1",
          exit_code: 0,
        });
        listener({
          type: "pane_exited",
          session_id: "sess-2",
          pane_id: "pane-2",
          exit_code: 0,
        });
      }
    });

    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeNull();
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeNull();
      expect(screen.getByText(/No open terminal sessions/i)).toBeTruthy();
    });
  });

  it("buffers and delivers early initial PTY output arriving while splitPane RPC is still in flight", async () => {
    render(<App />);

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    let resolveSplit!: (value: unknown) => void;
    ipcMocks.splitPane.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveSplit = resolve;
        }),
    );

    mockTerminalState.writes = [];

    fireEvent.keyDown(window, { key: "E", ctrlKey: true, shiftKey: true });

    await waitFor(() => {
      expect(ipcMocks.splitPane).toHaveBeenCalledTimes(1);
    });

    // Simulate fish emitting "Welcome to fish" BEFORE ipc.splitPane resolves
    act(() => {
      for (const listener of ipcMocks.listeners.ptyData) {
        listener({
          pane_id: "pane-split-early",
          data_b64: btoa("Welcome to fish\r\ndev@kali ~> "),
        });
      }
    });

    act(() => {
      resolveSplit({
        type: "pane_split",
        session_id: "sess-1",
        layout: {
          type: "split",
          direction: "vertical",
          ratio: 0.5,
          first: { type: "leaf", pane_id: "pane-1" },
          second: { type: "leaf", pane_id: "pane-split-early" },
        },
        focused_pane_id: "pane-split-early",
        pane: {
          pane_id: "pane-split-early",
          session_id: "sess-1",
          parent_pane_id: "pane-1",
          split_direction: "vertical",
          split_ratio: 0.5,
          shell: "/usr/bin/fish",
          cwd: "/home/kali",
          title: "fish",
          alt_screen: false,
          in_undo_grace: false,
          active_fg_cmd: null,
        },
      });
    });

    const decoder = new TextDecoder();
    await waitFor(() => {
      expect(document.querySelector('.terminal-pane[data-pane-id="pane-split-early"]')).toBeTruthy();
      const renderedText = mockTerminalState.writes
        .map((chunk) => (typeof chunk === "string" ? chunk : decoder.decode(chunk)))
        .join("");
      expect(renderedText).toContain("Welcome to fish\r\ndev@kali ~> ");
    });
  });

  it("reopens a closed split inside an already-open session via splitPane and opens a new tab for Reopen in this folder without duplicating scrollback", async () => {
    const user = userEvent.setup();
    const now = Date.now();
    const openSessionRecord = {
      id: "sess-1",
      title: "shell-1",
      layout: { type: "leaf" as const, pane_id: "pane-1" },
      created_at: now - 5000,
      last_accessed_at: now,
      closed_at: null,
      state: "active" as const,
    };
    ipcMocks.listHistory.mockResolvedValue([
      {
        session: openSessionRecord,
        total_pane_count: 2,
        active_pane_count: 1,
        closed_pane_count: 1,
        command_count: 0,
        failed_command_count: 0,
        folder_trail: ["/home/user", "/var/log"],
      },
    ]);
    ipcMocks.inspectSession.mockResolvedValue({
      session: openSessionRecord,
      panes: [
        {
          id: "pane-1",
          session_id: "sess-1",
          parent_pane_id: null,
          split_direction: null,
          split_ratio: 0.5,
          opened_at: now - 5000,
          closed_at: null,
          last_cwd: "/home/user",
          last_fg_cmd: null,
          last_fg_argv: null,
          state: "active",
        },
        {
          id: "pane-closed-split",
          session_id: "sess-1",
          parent_pane_id: "pane-1",
          split_direction: "horizontal",
          split_ratio: 0.5,
          opened_at: now - 4000,
          closed_at: now - 1000,
          last_cwd: "/var/log",
          last_fg_cmd: null,
          last_fg_argv: null,
          state: "closed",
        },
      ],
      events: [],
      folder_visits: [{ id: 1, pane_id: "pane-1", session_id: "sess-1", path: "/var/log", entered_at: now - 3000 }],
      commands: [],
    });

    render(<App />);
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    // Open History tab and inspect sess-1
    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    const inspectBtn = await screen.findByRole("button", { name: /^Inspect$/i });
    await user.click(inspectBtn);

    const drawer = await screen.findByRole("region", { name: /session inspector/i });
    const closedCard = within(drawer).getByTestId("inspect-pane-pane-closed-split");

    // Click Reopen Split -> must restore the exact closed pane via restorePane (NOT create a duplicate splitPane!)
    await user.click(within(closedCard).getByRole("button", { name: /^Reopen Split$/i }));
    await waitFor(() => {
      expect(ipcMocks.restorePane).toHaveBeenCalledWith({
        pane_id: "pane-closed-split",
      });
    });
    expect(ipcMocks.splitPane).not.toHaveBeenCalled();
    expect(ipcMocks.restoreSession).not.toHaveBeenCalled();
    expect(ipcMocks.attachPane).not.toHaveBeenCalled();

    // Switch back to History (drawer is still open!) and click Reopen in this folder -> opens a new tab in /var/log
    await user.click(screen.getByRole("tab", { name: /History/i }));
    const drawerAgain = screen.getByRole("region", { name: /session inspector/i });
    const closedCardAgain = within(drawerAgain).getByTestId("inspect-pane-pane-closed-split");
    const createCountBefore = ipcMocks.createSession.mock.calls.length;
    await user.click(within(closedCardAgain).getByRole("button", { name: /^Reopen in this folder$/i }));

    await waitFor(() => {
      expect(ipcMocks.createSession.mock.calls.length).toBe(createCountBefore + 1);
      expect(ipcMocks.createSession).toHaveBeenLastCalledWith(
        expect.objectContaining({ cwd: "/var/log" }),
      );
    });
    expect(ipcMocks.restoreSession).not.toHaveBeenCalled();
  });

  it("auto-resumes detected agy conversation on session restore and skips mangled TUI scrollback", async () => {
    const restoredAgy = makeRestoredSession("sess-agy", "pane-agy", "agy", "/home/kali");
    restoredAgy.panes[0].restored_scrollback = "old mangled agy TUI output\n";
    restoredAgy.panes[0].smart_resume = {
      command: "agy",
      suggested_command: "agy --resume 4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2",
      kind: "relaunch",
    };

    ipcMocks.undoClose.mockResolvedValueOnce({
      type: "undo_restored",
      kind: "session_batch",
      sessions: [restoredAgy],
      reattached_pane_ids: [],
    });

    render(<App />);
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /shell-1/i })).toBeTruthy();
    });

    mockTerminalState.writes = [];
    ipcMocks.ptyWrite.mockClear();

    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });

    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /^kali\b/i })).toBeTruthy();
    });

    // Old mangled TUI scrollback is skipped because agy --resume renders the clean conversation
    const written = mockTerminalState.writes
      .map((chunk) => (typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk)))
      .join("");
    expect(written).not.toContain("old mangled agy TUI output");

    // Auto-resume command is automatically written into the restored pane
    await waitFor(
      () => {
        expect(ipcMocks.ptyWrite).toHaveBeenCalledWith(
          "pane-agy",
          "agy --resume 4f0b2b1a-03d2-4d74-9c9f-5cc3d1ac21d2\r",
        );
      },
      { timeout: 1500 },
    );
  });

  it("allows reordering History and Settings tabs with terminal tabs and auto-activates remaining Settings tab on close", async () => {
    const user = userEvent.setup();
    render(<App />);

    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    // Open Settings first (Mod+,), then History (Mod+H) -> Settings should sit left of History!
    fireEvent.keyDown(window, { key: ",", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /Settings/i })).toBeTruthy();
    });

    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByRole("tab", { name: /History/i })).toBeTruthy();
    });

    const getOrder = () =>
      Array.from(document.querySelectorAll('[role="tab"]')).map((el) =>
        el.getAttribute("data-session-id"),
      );
    expect(getOrder()).toEqual(["sess-1", "__termon_settings__", "__termon_history__"]);

    // Drag History tab to the far left (before sess-1)
    const tabSess = document.querySelector('[data-session-id="sess-1"]') as HTMLElement;
    const tabSettings = document.querySelector(
      '[data-session-id="__termon_settings__"]',
    ) as HTMLElement;
    const tabHistory = document.querySelector(
      '[data-session-id="__termon_history__"]',
    ) as HTMLElement;
    const mockRect = (left: number) => ({
      x: left,
      y: 0,
      left,
      top: 0,
      right: left + 100,
      bottom: 32,
      width: 100,
      height: 32,
      toJSON: () => ({}),
    });
    vi.spyOn(tabSess, "getBoundingClientRect").mockReturnValue(mockRect(0));
    vi.spyOn(tabSettings, "getBoundingClientRect").mockReturnValue(mockRect(100));
    vi.spyOn(tabHistory, "getBoundingClientRect").mockReturnValue(mockRect(200));

    fireEvent.mouseDown(tabHistory, { button: 0, clientX: 250 });
    fireEvent.mouseMove(window, { clientX: 20 });
    fireEvent.mouseUp(window);

    await waitFor(() => {
      expect(getOrder()).toEqual(["__termon_history__", "sess-1", "__termon_settings__"]);
    });

    // Close History tab -> switches to adjacent sess-1
    await user.click(screen.getByRole("button", { name: /Close History tab/i }));
    await waitFor(() => {
      expect(getOrder()).toEqual(["sess-1", "__termon_settings__"]);
      expect(
        document.querySelector('[data-session-id="sess-1"]')?.getAttribute("aria-selected"),
      ).toBe("true");
    });

    // Close last terminal tab sess-1 -> MUST auto-activate remaining Settings tab (NOT empty state!)
    await user.click(screen.getByRole("button", { name: /Close shell-1/i }));
    await waitFor(() => {
      expect(getOrder()).toEqual(["__termon_settings__"]);
      expect(
        document
          .querySelector('[data-session-id="__termon_settings__"]')
          ?.getAttribute("aria-selected"),
      ).toBe("true");
      expect(screen.queryByText(/No open terminal sessions/i)).toBeNull();
    });
  });

  it("live-refreshes an already open History tab when another window triggers history_changed", async () => {
    const initialHistory = [
      {
        session: {
          id: "sess-1",
          title: "project",
          layout: { type: "leaf" as const, pane_id: "pane-1" },
          focused_pane_id: "pane-1",
          opened_at: Date.now() - 10_000,
          last_accessed_at: Date.now() - 5_000,
          closed_at: null,
          state: "active" as const,
        },
        total_pane_count: 1,
        active_pane_count: 1,
        closed_pane_count: 0,
        command_count: 0,
        failed_command_count: 0,
        folder_trail: ["/home/user/project"],
      },
    ];
    const updatedHistory = [
      ...initialHistory,
      {
        session: {
          id: "sess-other-win",
          title: "other-win",
          layout: { type: "leaf" as const, pane_id: "pane-other" },
          focused_pane_id: "pane-other",
          opened_at: Date.now(),
          last_accessed_at: Date.now(),
          closed_at: null,
          state: "active" as const,
        },
        total_pane_count: 1,
        active_pane_count: 1,
        closed_pane_count: 0,
        command_count: 0,
        failed_command_count: 0,
        folder_trail: ["/home/user/other-win"],
      },
    ];

    ipcMocks.listHistory.mockResolvedValueOnce(initialHistory).mockResolvedValue(updatedHistory);

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    // Open History tab in Window 1
    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    await waitFor(() => {
      expect(screen.getByText(/~\/project/)).toBeTruthy();
    });
    expect(screen.queryByText(/~\/other-win/)).toBeNull();

    // Another window creates a session -> daemon broadcasts history_changed
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({ type: "history_changed" });
      }
    });

    await waitFor(() => {
      expect(screen.getByText(/~\/other-win/)).toBeTruthy();
    });
  });

  it("handles external open-new-tab, live adopt-sessions, and detach-sessions without closing PTYs", async () => {
    const adoptedLive = makeLiveSession("sess-adopted", "pane-adopted", "adopted", "/srv/adopted");
    ipcMocks.listActiveSessions.mockResolvedValue([adoptedLive]);
    ipcMocks.attachPane.mockImplementation(async (paneId: string) => ({
      type: "pane_attached" as const,
      pane_id: paneId,
      cwd: "/srv/adopted",
      title: "adopted",
      alt_screen: false,
      scrollback_lines: ["previous command output", "dev@kali /srv/adopted>"],
    }));

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    // External non-home folder launch opens a new tab in this existing window
    act(() => {
      for (const listener of ipcMocks.listeners.openNewTab) {
        listener({ cwd: "/srv/external-dir", command: "ls -la" });
      }
    });

    await waitFor(() => {
      expect(ipcMocks.createSession).toHaveBeenCalledWith({
        cwd: "/srv/external-dir",
        incognito: false,
      });
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
    });
    await waitFor(() => {
      expect(ipcMocks.ptyWrite).toHaveBeenCalledWith("pane-2", "ls -la\r");
    });

    // Adopting a live session from another window attaches its live scrollback
    act(() => {
      for (const listener of ipcMocks.listeners.adoptSessions) {
        listener({ session_ids: ["sess-adopted"], activate_session_id: "sess-adopted" });
      }
    });

    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-adopted"]')).toBeTruthy();
      expect(ipcMocks.attachPane).toHaveBeenCalledWith("pane-adopted");
    });

    const written = mockTerminalState.writes
      .map((chunk) => (typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk)))
      .join("");
    expect(written).toContain("previous command output");
    expect(written).toContain("dev@kali /srv/adopted>");

    // Detaching a session removes it locally WITHOUT calling closeSession (keeps shell alive!)
    ipcMocks.closeSession.mockClear();
    act(() => {
      for (const listener of ipcMocks.listeners.detachSessions) {
        listener({
          session_ids: ["sess-2"],
          close_if_empty: false,
          force_close_window: false,
        });
      }
    });

    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeNull();
    });
    expect(ipcMocks.closeSession).not.toHaveBeenCalled();
  });

  it("supports right-click Move Tab to Window, Merge All Windows, and vertical drag-out to detach", async () => {
    const user = userEvent.setup();
    const otherWindows: WindowInfo[] = [
      {
        label: "main",
        title: "Window 1 — project",
        incognito: false,
        session_count: 2,
        is_current: true,
        is_focused: true,
      },
      {
        label: "window-2",
        title: "Window 2 — kali",
        incognito: false,
        session_count: 1,
        is_current: false,
        is_focused: false,
      },
    ];
    ipcMocks.listWindows.mockResolvedValue(otherWindows);

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    // Open a second tab so detaching to a new window is enabled
    await user.click(screen.getByRole("button", { name: "New Tab" }));
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-2"]')).toBeTruthy();
    });

    const tab1 = document.querySelector('[data-session-id="sess-1"]') as HTMLElement;
    const tab2 = document.querySelector('[data-session-id="sess-2"]') as HTMLElement;

    // Right-click tab 2 -> shows Move Tab to New Window, Move Tab to Window (Window 2 — kali), Merge All Windows
    fireEvent.contextMenu(tab2, { clientX: 160, clientY: 20 });
    const moveTargetBtn = await screen.findByRole("menuitem", { name: "Window 2 — kali" });
    await user.click(moveTargetBtn);
    expect(ipcMocks.moveSessionToWindow).toHaveBeenCalledWith("sess-2", "window-2");

    // Right-click tab 2 -> Merge All Windows
    fireEvent.contextMenu(tab2, { clientX: 160, clientY: 20 });
    const mergeBtn = await screen.findByRole("menuitem", { name: "Merge All Windows" });
    await user.click(mergeBtn);
    expect(ipcMocks.mergeAllWindows).toHaveBeenCalledTimes(1);

    // Drag tab 2 vertically down out of the tab bar -> shows detach hint and calls detachSessionToNewWindow
    const mockRect = (left: number) => ({
      x: left,
      y: 0,
      left,
      top: 0,
      right: left + 100,
      bottom: 32,
      width: 100,
      height: 32,
      toJSON: () => ({}),
    });
    vi.spyOn(tab1, "getBoundingClientRect").mockReturnValue(mockRect(0));
    vi.spyOn(tab2, "getBoundingClientRect").mockReturnValue(mockRect(100));

    fireEvent.mouseDown(tab2, { button: 0, clientX: 150, clientY: 16 });
    fireEvent.mouseMove(window, { clientX: 155, clientY: 110 });
    expect(await screen.findByText(/Release to open in new window/i)).toBeTruthy();
    fireEvent.mouseUp(window, { clientX: 155, clientY: 110 });

    await waitFor(() => {
      expect(ipcMocks.completeCrossWindowTabDrag).toHaveBeenCalledWith("sess-2", true, 155, 110);
    });
  });

  it("allows dragging a single-tab window's tab back onto another window to merge and shows drop preview", async () => {
    ipcMocks.updateTabDragHover.mockResolvedValue({
      label: "main",
      title: "Window 1 — TerManager",
    });
    ipcMocks.completeCrossWindowTabDrag.mockResolvedValue({
      action: "merged",
      target_label: "main",
    });

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    const tab1 = document.querySelector('[data-session-id="sess-1"]') as HTMLElement;
    vi.spyOn(tab1, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: 0,
      left: 0,
      top: 0,
      right: 120,
      bottom: 32,
      width: 120,
      height: 32,
      toJSON: () => ({}),
    });

    // Left mousedown prevents text selection even on a 1-tab window
    const downEvent = new MouseEvent("mousedown", {
      bubbles: true,
      cancelable: true,
      button: 0,
      clientX: 60,
      clientY: 16,
    });
    tab1.dispatchEvent(downEvent);
    expect(downEvent.defaultPrevented).toBe(true);

    // Dragging the sole tab over another Termon window's tab bar shows the merge hint
    fireEvent.mouseMove(window, { clientX: 65, clientY: -40 });
    expect(await screen.findByText(/Release to merge into Window 1 — TerManager/i)).toBeTruthy();

    fireEvent.mouseUp(window, { clientX: 65, clientY: -40 });
    await waitFor(() => {
      expect(ipcMocks.completeCrossWindowTabDrag).toHaveBeenCalledWith("sess-1", false, 65, -40);
    });

    // Receiving window highlights its tab bar ONLY when target_window matches (no drop-pill text)
    act(() => {
      for (const listener of ipcMocks.listeners.tabDropPreview) {
        listener({ target_window: "window-3", active: true, tab_title: "kali" });
      }
    });
    expect(document.querySelector(".tabbar--drop-target")).toBeNull();

    act(() => {
      for (const listener of ipcMocks.listeners.tabDropPreview) {
        listener({ target_window: "main", active: true, tab_title: "kali" });
      }
    });
    expect(document.querySelector(".tabbar--drop-target")).toBeTruthy();
    expect(screen.queryByText(/Drop "kali" here/i)).toBeNull();

    // Detach events targeted at another window MUST NEVER remove tabs from this window
    act(() => {
      for (const listener of ipcMocks.listeners.detachSessions) {
        listener({
          target_window: "window-3",
          session_ids: ["sess-1"],
          close_if_empty: true,
          force_close_window: true,
        });
      }
    });
    expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    expect(mockWindowState.destroy).not.toHaveBeenCalled();
  });

  it("adopts an orphaned live Open session when clicked in History if no window owns it", async () => {
    const user = userEvent.setup();
    const orphanedLive = makeLiveSession("sess-orphan", "pane-orphan", "orphan", "/home/kali");
    ipcMocks.listActiveSessions.mockResolvedValue([orphanedLive]);
    ipcMocks.focusOpenSession.mockResolvedValue(false);
    ipcMocks.listHistory.mockResolvedValue([
      {
        session: {
          id: "sess-orphan",
          title: "fish /home/kali",
          layout: { type: "leaf" as const, pane_id: "pane-orphan" },
          focused_pane_id: "pane-orphan",
          opened_at: Date.now(),
          last_accessed_at: Date.now(),
          closed_at: null,
          state: "active" as const,
        },
        total_pane_count: 1,
        active_pane_count: 1,
        closed_pane_count: 0,
        command_count: 0,
        failed_command_count: 0,
        folder_trail: ["/home/kali"],
      },
    ]);

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    const openSessionBtn = await screen.findByText(/fish \/home\/kali/i);
    await user.click(openSessionBtn);

    await waitFor(() => {
      expect(ipcMocks.focusOpenSession).toHaveBeenCalledWith("sess-orphan");
      expect(document.querySelector('[data-session-id="sess-orphan"]')).toBeTruthy();
    });
  });

  it("reorders a wider History tab right past a narrower terminal tab", async () => {
    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    // Open History tab (starts at index 1: [sess-1, History])
    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="__termon_history__"]')).toBeTruthy();
    });

    const getOrder = () =>
      Array.from(document.querySelectorAll('[role="tab"]')).map((el) =>
        el.getAttribute("data-session-id"),
      );

    const tabSess = document.querySelector('[data-session-id="sess-1"]') as HTMLElement;
    const tabHistory = document.querySelector(
      '[data-session-id="__termon_history__"]',
    ) as HTMLElement;
    const makeRect = (left: number, width: number) => ({
      x: left,
      y: 0,
      left,
      top: 0,
      right: left + width,
      bottom: 32,
      width,
      height: 32,
      toJSON: () => ({}),
    });

    // First drag History (wider: 112px) LEFT past narrower sess-1 (84px)
    vi.spyOn(tabSess, "getBoundingClientRect").mockReturnValue(makeRect(0, 84));
    vi.spyOn(tabHistory, "getBoundingClientRect").mockReturnValue(makeRect(87, 112));

    fireEvent.mouseDown(tabHistory, { button: 0, clientX: 140, clientY: 16 });
    fireEvent.mouseMove(window, { clientX: 60, clientY: 16 });
    fireEvent.mouseUp(window, { clientX: 60, clientY: 16 });

    await waitFor(() => {
      expect(getOrder()).toEqual(["__termon_history__", "sess-1"]);
    });

    // Now History (112px) is LEFT of narrower sess-1 (84px) -> drag History RIGHT past sess-1!
    vi.spyOn(tabHistory, "getBoundingClientRect").mockReturnValue(makeRect(0, 112));
    vi.spyOn(tabSess, "getBoundingClientRect").mockReturnValue(makeRect(115, 84));

    fireEvent.mouseDown(tabHistory, { button: 0, clientX: 56, clientY: 16 });
    fireEvent.mouseMove(window, { clientX: 145, clientY: 16 });
    fireEvent.mouseUp(window, { clientX: 145, clientY: 16 });

    await waitFor(() => {
      expect(getOrder()).toEqual(["sess-1", "__termon_history__"]);
    });
  });

  it("hides History & Recently Closed in Anonymous windows, ignores Ctrl+N/Ctrl+H/Ctrl+Shift+T, and opens anonymous tabs on Ctrl+T", async () => {
    ipcMocks.getWindowMode.mockResolvedValue({ label: "incognito-1", incognito: true });
    ipcMocks.createSession.mockImplementation(async (params?: { incognito?: boolean }) => {
      const idx = ipcMocks.createSession.mock.calls.length;
      return makeLiveSession(`anon-${idx}`, `pane-anon-${idx}`, `anon-${idx}`, "/home/kali", Boolean(params?.incognito));
    });

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="anon-1"]')).toBeTruthy();
    });

    // History and Recently Closed toolbar buttons are hidden in Anonymous windows
    expect(screen.queryByRole("button", { name: "History" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Recently Closed" })).toBeNull();

    // Ctrl+N opens a new normal window in the current folder even when invoked from Anonymous mode
    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expect(ipcMocks.openNewWindow).toHaveBeenCalledWith(false, "/home/kali");
    ipcMocks.openNewWindow.mockClear();

    // Ctrl+Shift+N opens a new Anonymous window
    fireEvent.keyDown(window, { key: "N", ctrlKey: true, shiftKey: true });
    expect(ipcMocks.openNewWindow).toHaveBeenCalledWith(true);

    // Ctrl+H does NOT open History tab in Anonymous window
    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    expect(screen.queryByRole("tab", { name: /History/i })).toBeNull();

    // Ctrl+Shift+T does NOT restore closed normal tabs in Anonymous window
    fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });
    expect(ipcMocks.undoClose).not.toHaveBeenCalled();

    // Ctrl+T opens a new anonymous tab inside this Anonymous window
    fireEvent.keyDown(window, { key: "t", ctrlKey: true });
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="anon-2"]')).toBeTruthy();
    });
    expect(ipcMocks.createSession).toHaveBeenLastCalledWith(
      expect.objectContaining({ incognito: true }),
    );
  });

  it("opens a new window in the active pane's current folder on Ctrl+N and restores exact closed split pane on Reopen Split", async () => {
    const user = userEvent.setup();
    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-1"]')).toBeTruthy();
    });

    // Update active pane's CWD via daemon event -> Ctrl+N opens new window in that exact folder
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_cwd_changed",
          session_id: "sess-1",
          pane_id: "pane-1",
          cwd: "/home/kali/Documents/MyProjects/SApps/TerManager",
          accessed_at: Date.now(),
        });
      }
    });

    fireEvent.keyDown(window, { key: "n", ctrlKey: true });
    expect(ipcMocks.openNewWindow).toHaveBeenCalledWith(
      false,
      "/home/kali/Documents/MyProjects/SApps/TerManager",
    );

    // Inspect an open session with a closed split pane -> Reopen Split calls restorePane (NOT splitPane)
    const closedSplitPane = {
      id: "pane-split-closed",
      session_id: "sess-1",
      parent_pane_id: "pane-1",
      split_direction: "vertical" as const,
      split_ratio: 0.5,
      shell: "/usr/bin/fish",
      initial_cwd: "/home/kali",
      last_cwd: "/home/kali/work",
      opened_at: Date.now() - 20_000,
      last_accessed_at: Date.now() - 5_000,
      closed_at: Date.now() - 4_000,
      state: "closed" as const,
      last_fg_cmd: null,
      last_fg_argv: null,
    };
    const openSessionRecord = {
      id: "sess-1",
      title: "TerManager",
      layout: { type: "leaf" as const, pane_id: "pane-1" },
      focused_pane_id: "pane-1",
      opened_at: Date.now() - 30_000,
      last_accessed_at: Date.now(),
      closed_at: null,
      state: "active" as const,
    };
    ipcMocks.listHistory.mockResolvedValue([
      {
        session: openSessionRecord,
        total_pane_count: 2,
        active_pane_count: 1,
        closed_pane_count: 1,
        command_count: 0,
        failed_command_count: 0,
        folder_trail: ["/home/kali"],
      },
    ]);
    ipcMocks.inspectSession.mockResolvedValue({
      session: openSessionRecord,
      panes: [
        { ...closedSplitPane, id: "pane-1", parent_pane_id: null, split_direction: null, closed_at: null, state: "active" },
        closedSplitPane,
      ],
      events: [],
      folder_visits: [],
      commands: [],
    });
    ipcMocks.restorePane.mockResolvedValue([
      {
        session: {
          ...openSessionRecord,
          layout: {
            type: "split",
            direction: "vertical",
            ratio: 0.5,
            first: { type: "leaf", pane_id: "pane-1" },
            second: { type: "leaf", pane_id: "pane-split-closed" },
          },
          focused_pane_id: "pane-split-closed",
        },
        panes: [
          {
            pane: {
              pane_id: "pane-split-closed",
              session_id: "sess-1",
              parent_pane_id: "pane-1",
              split_direction: "vertical",
              split_ratio: 0.5,
              shell: "/usr/bin/fish",
              cwd: "/home/kali/work",
              title: "work",
              alt_screen: false,
              in_undo_grace: false,
              active_fg_cmd: null,
            },
            restored_scrollback: "restored split history",
            previous_commands: [],
            smart_resume: null,
            cwd_fallback_notice: null,
            reattached_live: false,
          },
        ],
        incognito: false,
      },
    ]);

    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    const inspectBtn = await screen.findByRole("button", { name: /^Inspect$/i });
    await user.click(inspectBtn);

    const reopenSplitBtn = await screen.findByRole("button", { name: /Reopen Split/i });
    await user.click(reopenSplitBtn);

    await waitFor(() => {
      expect(ipcMocks.restorePane).toHaveBeenCalledWith({ pane_id: "pane-split-closed" });
    });
    expect(ipcMocks.splitPane).not.toHaveBeenCalled();
  });

  it("closes an emptied window when other windows exist, and keeps the last remaining window open", async () => {
    const user = userEvent.setup();
    render(<App />);
    await waitFor(() => expect(ipcMocks.createSession).toHaveBeenCalledTimes(1));

    // Open History alongside the terminal tab; closing the terminal tab must NOT close the window yet.
    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    await screen.findByText(/Session History/i);

    await user.click(screen.getByRole("button", { name: /Close shell-1/i }));
    await waitFor(() => expect(ipcMocks.closeSession).toHaveBeenCalledWith("sess-1"));
    expect(ipcMocks.closeWindowIfOthersExist).not.toHaveBeenCalled();

    // Closing the last remaining tab (History) triggers closeWindowIfOthersExist; when it returns
    // false (last remaining window), the empty state with "New Tab" stays visible.
    await user.click(screen.getByRole("button", { name: /Close History tab/i }));
    await waitFor(() => expect(ipcMocks.closeWindowIfOthersExist).toHaveBeenCalledTimes(1));
    expect(await screen.findByText(/No open terminal sessions\./i)).toBeTruthy();
  });

  it("replays inline live scrollback immediately when reopening a Closing (undo_grace) session from History", async () => {
    const user = userEvent.setup();
    const graceSession = makeRestoredSession(
      "sess-msf",
      "pane-msf",
      "msfconsole",
      "/home/kali",
    );
    graceSession.panes[0].reattached_live = true;
    graceSession.panes[0].restored_scrollback =
      "msf6 > search eternalblue\n0  exploit/windows/smb/ms17_010_eternalblue\nmsf6 > ";

    ipcMocks.listHistory.mockResolvedValue([
      {
        session: {
          ...graceSession.session,
          state: "undo_grace",
          closed_at: 1_700_000_005_000,
        },
        pane_count: 1,
        open_pane_count: 0,
        closed_pane_count: 0,
        command_count: 1,
        folder_trail: ["/home/kali"],
        has_failed_commands: false,
      },
    ]);
    ipcMocks.restoreSession.mockResolvedValueOnce([graceSession]);

    render(<App />);
    await waitFor(() => expect(ipcMocks.createSession).toHaveBeenCalledTimes(1));

    mockTerminalState.writes = [];
    ipcMocks.attachPane.mockClear();

    fireEvent.keyDown(window, { key: "h", ctrlKey: true });
    const reopenBtn = await screen.findByRole("button", { name: /^Reopen$/i });
    await user.click(reopenBtn);

    await waitFor(() => {
      expect(ipcMocks.restoreSession).toHaveBeenCalledWith({
        session_id: "sess-msf",
        cwd_override: null,
      });
    });

    const decoder = new TextDecoder();
    await waitFor(() => {
      const rendered = mockTerminalState.writes
        .map((chunk) => (typeof chunk === "string" ? chunk : decoder.decode(chunk)))
        .join("");
      expect(rendered).toContain("msf6 > search eternalblue");
      expect(rendered).toContain("exploit/windows/smb/ms17_010_eternalblue");
      expect(rendered).toContain("msf6 > ");
    });
    expect(ipcMocks.attachPane).not.toHaveBeenCalled();
  });

  it("forwards Alt+V (\\x1bv) on Linux/Windows when clipboard holds an image in an active app (agy/claude), but not on an idle shell prompt", async () => {
    const sess = makeLiveSession("sess-agy", "pane-agy", "/home/kali");
    ipcMocks.createSession.mockResolvedValueOnce(sess);
    ipcMocks.readClipboardText.mockResolvedValue("");
    ipcMocks.clipboardHasImage.mockResolvedValue(true);

    render(<App />);
    await waitFor(() => expect(ipcMocks.createSession).toHaveBeenCalledTimes(1));

    // 1. At an idle shell prompt (no running command / alt-screen), Ctrl+V must NOT send Alt+V
    // (which would trigger fish's edit_command_buffer error).
    ipcMocks.ptyWrite.mockClear();
    ipcMocks.clipboardHasImage.mockClear();
    fireEvent.keyDown(window, { key: "v", ctrlKey: true });
    await new Promise((r) => setTimeout(r, 20));
    expect(ipcMocks.ptyWrite).not.toHaveBeenCalled();

    // 2. Once `agy` (or any foreground app / alt-screen TUI) is running, Ctrl+V forwards \x1bv.
    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "alt_screen_changed",
          session_id: "sess-agy",
          pane_id: "pane-agy",
          active: true,
        });
      }
    });

    fireEvent.keyDown(window, { key: "v", ctrlKey: true });

    await waitFor(() => {
      expect(ipcMocks.clipboardHasImage).toHaveBeenCalledTimes(1);
      expect(ipcMocks.ptyWrite).toHaveBeenCalledWith("pane-agy", "\x1bv");
    });
  });

  it("shell-quotes dropped image/file paths and pastes them into the focused pane", async () => {
    expect(
      formatDroppedPathsForShell([
        "/home/kali/screen.png",
        "/home/kali/My Screenshots/bug's shot.png",
      ]),
    ).toBe("/home/kali/screen.png '/home/kali/My Screenshots/bug'\\''s shot.png' ");

    const sess = makeLiveSession("sess-drop", "pane-drop", "/home/kali");
    ipcMocks.createSession.mockResolvedValueOnce(sess);

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-pane-id="pane-drop"]')).toBeTruthy();
      expect(ipcMocks.listeners.filesDropped.size).toBeGreaterThan(0);
    });
    mockTerminalState.pastes = [];

    act(() => {
      for (const listener of ipcMocks.listeners.filesDropped) {
        listener({
          target_window: "main",
          paths: ["/home/kali/My Screenshots/error.png"],
        });
      }
    });

    await waitFor(() => {
      expect(mockTerminalState.pastes).toContain("'/home/kali/My Screenshots/error.png' ");
    });
  });

  it("shows and clears the green tab indicator on pane_foreground_changed events", async () => {
    const sess = makeLiveSession("sess-fg", "pane-fg", "/home/kali/torcircuits");
    ipcMocks.createSession.mockResolvedValueOnce(sess);

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-fg"]')).toBeTruthy();
    });

    const getDot = () =>
      document.querySelector('[data-session-id="sess-fg"] .tabbar__active-dot');
    expect(getDot()).toBeNull();

    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_foreground_changed",
          session_id: "sess-fg",
          pane_id: "pane-fg",
          active_fg_cmd: "agy",
        });
      }
    });
    expect(getDot()).toBeTruthy();

    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({
          type: "pane_foreground_changed",
          session_id: "sess-fg",
          pane_id: "pane-fg",
          active_fg_cmd: null,
        });
      }
    });
    expect(getDot()).toBeNull();
  });

  it("scopes Command Log sidebar open state per tab instead of showing it across other tabs", async () => {
    const user = userEvent.setup();
    const sess1 = makeLiveSession("sess-tab1", "pane-tab1", "/home/kali/torcircuits");
    const sess2 = makeLiveSession("sess-tab2", "pane-tab2", "/home/kali/TerManager");
    ipcMocks.createSession.mockResolvedValueOnce(sess1).mockResolvedValueOnce(sess2);

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-tab1"]')).toBeTruthy();
    });

    // Open a second tab (becomes active)
    await user.click(screen.getByRole("button", { name: /New tab/i }));
    await waitFor(() => {
      expect(document.querySelector('[data-session-id="sess-tab2"]')).toBeTruthy();
    });

    // Switch to tab 1 and open Command Log
    await user.click(document.querySelector('[data-session-id="sess-tab1"]') as HTMLElement);
    fireEvent.keyDown(window, { key: "L", ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(screen.getByRole("complementary", { name: /Command Log/i })).toBeTruthy();
    });

    // Switch to tab 2 -> Command Log must NOT be shown on tab 2!
    await user.click(document.querySelector('[data-session-id="sess-tab2"]') as HTMLElement);
    await waitFor(() => {
      expect(screen.queryByRole("complementary", { name: /Command Log/i })).toBeNull();
    });

    // Switch back to tab 1 -> Command Log is still open on tab 1
    await user.click(document.querySelector('[data-session-id="sess-tab1"]') as HTMLElement);
    await waitFor(() => {
      expect(screen.getByRole("complementary", { name: /Command Log/i })).toBeTruthy();
    });
  });

  it("skips restore_last_session on secondary windows when another Termon window is already open", async () => {
    ipcMocks.getConfig.mockResolvedValueOnce({
      ...DEFAULT_CONFIG,
      startup_mode: "restore_last_session",
    });
    ipcMocks.peekClosedStack.mockResolvedValue([
      {
        id: 251,
        kind: "session_batch",
        target_ids: ["sess-already-open"],
        closed_at: Date.now() - 10_000,
        restored_at: null,
      },
    ]);
    ipcMocks.listWindows.mockResolvedValue([
      {
        label: "main",
        title: "Termon",
        incognito: false,
        session_count: 1,
        is_current: false,
        is_focused: false,
      },
      {
        label: "window-2",
        title: "Termon",
        incognito: false,
        session_count: 0,
        is_current: true,
        is_focused: true,
      },
    ]);

    render(<App />);

    await waitFor(() => {
      expect(ipcMocks.createSession).toHaveBeenCalledTimes(1);
    });
    expect(ipcMocks.restoreBatch).not.toHaveBeenCalled();
  });

  it("resyncs active non-alt-screen panes from termond scrollback on coalesced pty_output_lagged events", async () => {
    const sess = makeLiveSession("sess-lag", "pane-lag", "/home/kali/app");
    ipcMocks.createSession.mockResolvedValueOnce(sess);
    ipcMocks.attachPane.mockResolvedValue({
      pane_id: "pane-lag",
      cwd: "/home/kali/app",
      title: "app",
      alt_screen: false,
      scrollback_lines: ["LINE_070000_CLEAN", "LINE_070001_CLEAN"],
    });

    render(<App />);
    await waitFor(() => {
      expect(document.querySelector('[data-pane-id="pane-lag"]')).toBeTruthy();
      expect(ipcMocks.listeners.daemonEvent.size).toBeGreaterThan(0);
    });

    mockTerminalState.writes = [];
    mockTerminalState.resetCount = 0;

    act(() => {
      for (const listener of ipcMocks.listeners.daemonEvent) {
        listener({ type: "pty_output_lagged", skipped_frames: 46877 });
      }
    });

    await waitFor(() => {
      expect(ipcMocks.attachPane).toHaveBeenCalledWith("pane-lag");
      expect(mockTerminalState.resetCount).toBe(1);
      expect(mockTerminalState.writes.some((w) => String(w).includes("LINE_070001_CLEAN"))).toBe(
        true,
      );
    });
  });
});
