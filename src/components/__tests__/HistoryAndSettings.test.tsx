import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { StrictMode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ClosedStackEntry,
  CommandRecord,
  Config,
  FolderVisitRecord,
  HistorySessionSummary,
  PaneRecord,
  SessionInspection,
  SessionRecord,
} from "../../lib/ipc";
import { HistoryTab, type HistoryTabProps } from "../HistoryTab";
import { SettingsTab, type SettingsTabProps } from "../SettingsTab";

const encoder = new TextEncoder();

async function gzipEncode(text: string): Promise<number[]> {
  const cs = new CompressionStream("gzip");
  const writer = cs.writable.getWriter();
  const writeDone = writer.write(encoder.encode(text)).then(() => writer.close());
  const reader = cs.readable.getReader();
  const bytes: number[] = [];
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    if (value) {
      for (const byte of value) {
        bytes.push(byte);
      }
    }
  }
  await writeDone;
  return bytes;
}

function makeSessionRecord(overrides: Partial<SessionRecord> = {}): SessionRecord {
  const t0 = new Date(2026, 11, 5, 14, 10, 0).getTime();
  return {
    id: "sess-1",
    title: "api-server",
    layout: { type: "leaf", pane_id: "pane-1" },
    focused_pane_id: "pane-1",
    opened_at: t0,
    last_accessed_at: t0 + 30 * 60_000,
    closed_at: t0 + 35 * 60_000,
    state: "closed",
    ...overrides,
  };
}

function makeHistorySummary(
  overrides: Omit<Partial<HistorySessionSummary>, "session"> & {
    session?: Partial<SessionRecord>;
  } = {},
): HistorySessionSummary {
  const { session: sessionOverrides, ...rest } = overrides;
  return {
    session: makeSessionRecord(sessionOverrides),
    total_pane_count: 1,
    active_pane_count: 0,
    closed_pane_count: 1,
    command_count: 3,
    failed_command_count: 0,
    folder_trail: ["/home/alice/projects/api", "/home/alice/projects/api/src"],
    ...rest,
  };
}

function makePaneRecord(overrides: Partial<PaneRecord> = {}): PaneRecord {
  const t0 = new Date(2026, 11, 5, 14, 10, 0).getTime();
  return {
    id: "pane-1",
    session_id: "sess-1",
    parent_pane_id: null,
    split_direction: null,
    split_ratio: null,
    shell: "/bin/zsh",
    initial_cwd: "/home/alice/projects/api",
    last_cwd: "/home/alice/projects/api/src",
    opened_at: t0,
    last_accessed_at: t0 + 15 * 60_000,
    closed_at: null,
    state: "active",
    last_fg_cmd: null,
    last_fg_argv: null,
    ...overrides,
  };
}

function makeCommandRecord(overrides: Partial<CommandRecord> = {}): CommandRecord {
  const t0 = new Date(2026, 11, 5, 14, 15, 0).getTime();
  return {
    id: 101,
    pane_id: "pane-1",
    session_id: "sess-1",
    cwd: "/home/alice/projects/api/src",
    command_text: "cargo test --workspace",
    started_at: t0,
    ended_at: t0 + 1200,
    exit_code: 0,
    was_fg_at_close: false,
    output_blob: Array.from(encoder.encode("running 5 tests\ntest result: ok.\n")),
    output_truncated: false,
    scrollback_line_anchor: 10,
    ...overrides,
  };
}

function makeFolderVisit(overrides: Partial<FolderVisitRecord> = {}): FolderVisitRecord {
  const t0 = new Date(2026, 11, 5, 14, 10, 0).getTime();
  return {
    id: 1,
    pane_id: "pane-1",
    session_id: "sess-1",
    path: "/home/alice/projects/api",
    entered_at: t0,
    left_at: t0 + 5 * 60_000,
    ...overrides,
  };
}

function makeConfig(overrides: Partial<Config> = {}): Config {
  return {
    shell: "/bin/zsh",
    keymap_preset: "browser",
    undo_grace_secs: 20,
    retention_days: 90,
    output_capture_cap_bytes: 65_536,
    startup_mode: "fresh_tab",
    alt_screen_passthrough: false,
    shell_integration: true,
    smart_resume_rules: [],
    custom_keybindings: {},
    ...overrides,
  };
}

function makeHistoryProps(overrides: Partial<HistoryTabProps> = {}): HistoryTabProps {
  return {
    sessions: [],
    closedStack: [],
    homeDir: "/home/alice",
    onJumpToOpenSession: vi.fn(),
    onReopenSession: vi.fn(),
    onRestoreBatch: vi.fn(),
    onDeleteHistory: vi.fn(),
    onInspectSession: vi.fn().mockResolvedValue(null),
    ...overrides,
  };
}

function makeSettingsProps(overrides: Partial<SettingsTabProps> = {}): SettingsTabProps {
  return {
    config: makeConfig(),
    platform: "linux",
    onClose: vi.fn(),
    onUpdateConfig: vi.fn(),
    onOpenConfigFile: vi.fn(),
    ...overrides,
  };
}

beforeEach(() => {
  vi.useRealTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("HistoryTab", () => {
  it("displays sessions sorted by last_accessed_at DESC with Open badge, pane counts, folder trail, times, and Inspect/Reopen actions", async () => {
    const user = userEvent.setup();
    const base = new Date(2026, 11, 5, 14, 0, 0).getTime();

    const olderClosed = makeHistorySummary({
      session: {
        id: "sess-old",
        title: "legacy-build",
        opened_at: base,
        last_accessed_at: base + 10 * 60_000,
        closed_at: base + 12 * 60_000,
        state: "closed",
      },
      total_pane_count: 4,
      active_pane_count: 1,
      closed_pane_count: 3,
      command_count: 14,
      failed_command_count: 2,
      folder_trail: ["/home/alice/work/legacy", "/home/alice/work/legacy/dist"],
    });

    const newestOpen = makeHistorySummary({
      session: {
        id: "sess-live",
        title: "termon-dev",
        opened_at: base + 5 * 60_000,
        last_accessed_at: base + 50 * 60_000,
        closed_at: null,
        state: "active",
      },
      total_pane_count: 2,
      active_pane_count: 2,
      closed_pane_count: 0,
      command_count: 7,
      failed_command_count: 0,
      folder_trail: ["/home/alice/projects/termon"],
    });

    const middleClosed = makeHistorySummary({
      session: {
        id: "sess-mid",
        title: "db-migrations",
        opened_at: base + 15 * 60_000,
        last_accessed_at: base + 30 * 60_000,
        closed_at: base + 32 * 60_000,
        state: "closed",
      },
      total_pane_count: 1,
      active_pane_count: 0,
      closed_pane_count: 1,
      command_count: 4,
      folder_trail: ["/home/alice/db"],
    });

    const onJumpToOpenSession = vi.fn();
    const onReopenSession = vi.fn();

    render(
      <HistoryTab
        {...makeHistoryProps({
          // Intentionally unsorted to verify client-side last_accessed_at DESC sort
          sessions: [olderClosed, middleClosed, newestOpen],
          onJumpToOpenSession,
          onReopenSession,
        })}
      />,
    );

    const items = screen.getAllByTestId(/^history-session-/);
    expect(items.map((el) => el.getAttribute("data-testid"))).toEqual([
      "history-session-sess-live",
      "history-session-sess-mid",
      "history-session-sess-old",
    ]);

    // Live session shows Open badge; clicking jumps directly to it
    const liveCard = items[0];
    expect(within(liveCard).getByText("Open")).toBeTruthy();
    await user.click(within(liveCard).getByText("termon-dev"));
    expect(onJumpToOpenSession).toHaveBeenCalledWith("sess-live");

    // Closed session displays pane count breakdown, folder trail, command count, Inspect & Reopen
    const oldCard = items[2];
    expect(within(oldCard).getByText("Closed")).toBeTruthy();
    expect(within(oldCard).getByText(/4 panes total: 1 open, 3 closed/i)).toBeTruthy();
    expect(within(oldCard).getByText("~/work/legacy")).toBeTruthy();
    expect(within(oldCard).getByText("~/work/legacy/dist")).toBeTruthy();
    expect(within(oldCard).getByText(/14 commands/i)).toBeTruthy();
    expect(within(oldCard).getByText(/14:00/)).toBeTruthy();
    expect(within(oldCard).getByText(/14:12/)).toBeTruthy();

    await user.click(within(oldCard).getByRole("button", { name: /^Reopen$/i }));
    expect(onReopenSession).toHaveBeenCalledWith("sess-old");
  });

  it("renders Closed-Together Batches strip with Restore All N button and delete action", async () => {
    const user = userEvent.setup();
    const t0 = new Date(2026, 11, 5, 16, 20, 0).getTime();

    const closedStack: ClosedStackEntry[] = [
      {
        id: 42,
        kind: "session_batch",
        target_ids: ["s1", "s2", "s3", "s4"],
        closed_at: t0,
        restored_at: null,
      },
      {
        id: 43,
        kind: "session_batch",
        target_ids: ["b1", "b2", "b3"],
        closed_at: t0 - 30_000,
        restored_at: null,
      },
      {
        // Single-session entry should NOT appear in closed-together multi-session strip
        id: 41,
        kind: "session_batch",
        target_ids: ["s-single"],
        closed_at: t0 - 60_000,
        restored_at: null,
      },
      {
        // Already-restored batch should NOT appear
        id: 40,
        kind: "session_batch",
        target_ids: ["s9", "s10"],
        closed_at: t0 - 120_000,
        restored_at: t0 - 30_000,
      },
      {
        // Pane entry should NOT appear in session batch strip
        id: 39,
        kind: "pane",
        target_ids: ["p1", "p2"],
        closed_at: t0 - 180_000,
        restored_at: null,
      },
    ];

    const onRestoreBatch = vi.fn();
    const onDeleteHistory = vi.fn();

    render(
      <HistoryTab
        {...makeHistoryProps({
          closedStack,
          onRestoreBatch,
          onDeleteHistory,
        })}
      />,
    );

    const restoreBtn = screen.getByRole("button", { name: /↺ Restore All 4/i });
    expect(restoreBtn).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Restore All 2/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /Restore All 1/i })).toBeNull();

    await user.click(restoreBtn);
    expect(onRestoreBatch).toHaveBeenCalledWith(42, ["s1", "s2", "s3", "s4"]);

    const deleteBatchBtn = screen.getByRole("button", { name: /Delete batch of 3 sessions/i });
    await user.click(deleteBatchBtn);
    await waitFor(() => {
      expect(onDeleteHistory).toHaveBeenCalledTimes(3);
    });
    expect(onDeleteHistory).toHaveBeenCalledWith({ target: "session", session_id: "b1" });
    expect(onDeleteHistory).toHaveBeenCalledWith({ target: "session", session_id: "b3" });
  });

  it("debounces FTS5 search by 100ms and passes status pills & date range to onListHistory", async () => {
    vi.useFakeTimers();
    const onListHistory = vi.fn().mockResolvedValue([]);

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [makeHistorySummary()],
          onListHistory,
        })}
      />,
    );

    const searchInput = screen.getByRole("searchbox", { name: /search history/i });

    fireEvent.change(searchInput, { target: { value: "car" } });
    act(() => {
      vi.advanceTimersByTime(50);
    });
    expect(onListHistory).not.toHaveBeenCalled();

    fireEvent.change(searchInput, { target: { value: "cargo" } });
    act(() => {
      vi.advanceTimersByTime(99);
    });
    expect(onListHistory).not.toHaveBeenCalled();

    await act(async () => {
      vi.advanceTimersByTime(1);
    });
    expect(onListHistory).toHaveBeenCalledTimes(1);
    expect(onListHistory).toHaveBeenLastCalledWith(
      expect.objectContaining({
        query: "cargo",
        status: "all",
        since_ts: null,
      }),
    );

    // Click "Failed" status pill
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /^Failed$/i }));
    });
    expect(onListHistory).toHaveBeenLastCalledWith(
      expect.objectContaining({
        query: "cargo",
        status: "failed",
      }),
    );

    // Change date range to Last 7 Days
    await act(async () => {
      fireEvent.change(screen.getByLabelText(/date range/i), { target: { value: "7d" } });
    });
    const lastCallArg = onListHistory.mock.calls[onListHistory.mock.calls.length - 1][0];
    expect(lastCallArg.status).toBe("failed");
    expect(typeof lastCallArg.since_ts).toBe("number");
  });

  it("opens Inspect drawer showing full pane time-flow lineage, expandable plain & gzip outputs, folder trail, and Reopen in this folder", async () => {
    const user = userEvent.setup();
    const t0 = new Date(2026, 11, 5, 14, 10, 0).getTime();
    const gzippedOutput = await gzipEncode("\x1b[32mPASS\x1b[0m all 18 checks passed");

    const session = makeSessionRecord({
      id: "sess-inspect",
      title: "workspace-main",
      opened_at: t0,
      last_accessed_at: t0 + 40 * 60_000,
      closed_at: null,
      state: "active",
    });

    const inspection: SessionInspection = {
      session,
      panes: [
        makePaneRecord({
          id: "pane-main",
          session_id: "sess-inspect",
          parent_pane_id: null,
          split_direction: null,
          last_cwd: "/home/alice/app",
          opened_at: t0,
          closed_at: null,
          state: "active",
        }),
        makePaneRecord({
          id: "pane-vsplit",
          session_id: "sess-inspect",
          parent_pane_id: "pane-main",
          split_direction: "vertical",
          last_cwd: "/home/alice/app/server",
          opened_at: t0 + 5 * 60_000,
          closed_at: t0 + 25 * 60_000,
          state: "closed",
          last_fg_cmd: "claude",
        }),
        makePaneRecord({
          id: "pane-hsplit",
          session_id: "sess-inspect",
          parent_pane_id: "pane-vsplit",
          split_direction: "horizontal",
          last_cwd: "/home/alice/app/web",
          opened_at: t0 + 10 * 60_000,
          closed_at: t0 + 20 * 60_000,
          state: "closed",
        }),
      ],
      events: [],
      folder_visits: [
        makeFolderVisit({
          id: 1,
          pane_id: "pane-main",
          session_id: "sess-inspect",
          path: "/home/alice/app",
          entered_at: t0,
        }),
        makeFolderVisit({
          id: 2,
          pane_id: "pane-vsplit",
          session_id: "sess-inspect",
          path: "/home/alice/app/server",
          entered_at: t0 + 5 * 60_000,
        }),
      ],
      commands: [
        makeCommandRecord({
          id: 201,
          pane_id: "pane-main",
          session_id: "sess-inspect",
          cwd: "/home/alice/app",
          command_text: "git status",
          started_at: t0 + 60_000,
          ended_at: t0 + 60_300,
          exit_code: 0,
          output_blob: Array.from(encoder.encode("On branch feat/termon-v1\n")),
        }),
        makeCommandRecord({
          id: 202,
          pane_id: "pane-vsplit",
          session_id: "sess-inspect",
          cwd: "/home/alice/app/server",
          command_text: "cargo test",
          started_at: t0 + 6 * 60_000,
          ended_at: t0 + 6 * 60_000 + 2400,
          exit_code: 0,
          output_blob: gzippedOutput,
          output_truncated: true,
        }),
        makeCommandRecord({
          id: 203,
          pane_id: "pane-hsplit",
          session_id: "sess-inspect",
          cwd: "/home/alice/app/web",
          command_text: "npm run lint",
          started_at: t0 + 11 * 60_000,
          ended_at: t0 + 11 * 60_000 + 500,
          exit_code: 1,
          // Malformed gzip header to verify graceful fallback with zero unhandled rejection
          output_blob: [0x1f, 0x8b, 0x00, 0xde, 0xad],
        }),
      ],
    };

    const onInspectSession = vi.fn().mockResolvedValue(inspection);
    const onJumpToOpenSession = vi.fn();
    const onReopenSession = vi.fn();

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [
            makeHistorySummary({
              session,
              total_pane_count: 3,
              active_pane_count: 1,
              closed_pane_count: 2,
              command_count: 3,
            }),
          ],
          onInspectSession,
          onJumpToOpenSession,
          onReopenSession,
        })}
      />,
    );

    await user.click(screen.getByRole("button", { name: /^Inspect$/i }));
    expect(onInspectSession).toHaveBeenCalledWith("sess-inspect");

    const drawer = await screen.findByRole("region", { name: /session inspector/i });

    // Full pane time-flow lineage renders all 3 panes (open + closed splits)
    const mainPane = within(drawer).getByTestId("inspect-pane-pane-main");
    const vSplitPane = within(drawer).getByTestId("inspect-pane-pane-vsplit");
    const hSplitPane = within(drawer).getByTestId("inspect-pane-pane-hsplit");

    expect(within(mainPane).getByText("Main")).toBeTruthy();
    expect(within(vSplitPane).getByText(/Split ◫/)).toBeTruthy();
    expect(within(hSplitPane).getByText(/Split ⬓/)).toBeTruthy();

    // Clicking active pane card jumps straight to it (no redundant Jump button)
    expect(within(mainPane).queryByRole("button", { name: /^Jump$/i })).toBeNull();
    await user.click(mainPane);
    expect(onJumpToOpenSession).toHaveBeenCalledWith("sess-inspect", "pane-main");

    // Reopen in this folder on closed split pane
    await user.click(within(vSplitPane).getByRole("button", { name: /Reopen in this folder/i }));
    expect(onReopenSession).toHaveBeenCalledWith("sess-inspect", "/home/alice/app/server");

    // Expand gzipped command output and verify ANSI stripped & decoded
    const cargoRow = within(drawer).getByTestId("inspect-cmd-202");
    await user.click(within(cargoRow).getByRole("button", { name: /expand output/i }));
    await waitFor(() => {
      expect(within(cargoRow).getByText(/PASS all 18 checks passed/)).toBeTruthy();
    });
    expect(within(cargoRow).getByText(/output truncated/i)).toBeTruthy();

    // Expand malformed gzip command output and verify graceful empty message
    const lintRow = within(drawer).getByTestId("inspect-cmd-203");
    await user.click(within(lintRow).getByRole("button", { name: /expand output/i }));
    await waitFor(() => {
      expect(within(lintRow).getByText(/no output captured/i)).toBeTruthy();
    });
  });

  it("opens directly into Inspect drawer when initialInspectSessionId and initialInspectPaneId are passed", async () => {
    const t0 = new Date(2026, 11, 5, 14, 10, 0).getTime();
    const session = makeSessionRecord({ id: "sess-direct", title: "direct-tab", state: "active", closed_at: null });
    const inspection: SessionInspection = {
      session,
      panes: [
        makePaneRecord({ id: "pane-a", session_id: "sess-direct", opened_at: t0 }),
        makePaneRecord({
          id: "pane-b",
          session_id: "sess-direct",
          parent_pane_id: "pane-a",
          split_direction: "vertical",
          opened_at: t0 + 1000,
        }),
      ],
      events: [],
      folder_visits: [],
      commands: [
        makeCommandRecord({ id: 1, pane_id: "pane-a", session_id: "sess-direct", command_text: "echo a" }),
        makeCommandRecord({ id: 2, pane_id: "pane-b", session_id: "sess-direct", command_text: "echo b" }),
      ],
    };

    const onInspectSession = vi.fn().mockResolvedValue(inspection);

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [makeHistorySummary({ session })],
          initialInspectSessionId: "sess-direct",
          initialInspectPaneId: "pane-b",
          onInspectSession,
        })}
      />,
    );

    expect(onInspectSession).toHaveBeenCalledWith("sess-direct");
    const drawer = await screen.findByRole("region", { name: /session inspector/i });
    const highlightedPane = within(drawer).getByTestId("inspect-pane-pane-b");
    expect(highlightedPane.className).toContain("highlighted");
    expect(within(drawer).getByText("echo b")).toBeTruthy();
  });

  it("preserves open Inspect drawer, search filter, and expanded commands across tab switches while refreshing live data", async () => {
    const user = userEvent.setup();
    const session = makeSessionRecord({ id: "sess-keep", title: "dev-shell", state: "active", closed_at: null });
    const initialInspection: SessionInspection = {
      session,
      panes: [
        makePaneRecord({ id: "pane-1", session_id: "sess-keep", state: "active" }),
        makePaneRecord({
          id: "pane-2",
          session_id: "sess-keep",
          parent_pane_id: "pane-1",
          split_direction: "vertical",
          state: "closed",
        }),
      ],
      events: [],
      folder_visits: [],
      commands: [
        makeCommandRecord({
          id: 401,
          pane_id: "pane-1",
          session_id: "sess-keep",
          command_text: "echo before",
          output_blob: Array.from(encoder.encode("before output\n")),
        }),
      ],
    };
    const updatedInspection: SessionInspection = {
      ...initialInspection,
      panes: [
        initialInspection.panes[0],
        makePaneRecord({
          id: "pane-2",
          session_id: "sess-keep",
          parent_pane_id: "pane-1",
          split_direction: "vertical",
          state: "active",
          closed_at: null,
        }),
      ],
    };

    const onListHistory = vi.fn().mockResolvedValue([makeHistorySummary({ session })]);
    const onInspectSession = vi
      .fn()
      .mockResolvedValueOnce(initialInspection)
      .mockResolvedValueOnce(updatedInspection);

    const { rerender } = render(
      <HistoryTab
        isVisible={true}
        onListHistory={onListHistory}
        onInspectSession={onInspectSession}
      />,
    );

    const inspectBtn = await screen.findByRole("button", { name: /^Inspect$/i });
    await user.click(inspectBtn);

    const drawer = await screen.findByRole("region", { name: /session inspector/i });
    expect(within(within(drawer).getByTestId("inspect-pane-pane-2")).getByText("Closed")).toBeTruthy();

    // Expand a command and type a search query
    const cmdRow = within(drawer).getByTestId("inspect-cmd-401");
    await user.click(within(cmdRow).getByRole("button", { name: /expand output/i }));
    expect(within(cmdRow).getByText("before output")).toBeTruthy();

    const searchInput = screen.getByRole("searchbox", { name: /search history/i });
    await user.type(searchInput, "dev");

    // Simulate switching away to a terminal tab (isVisible -> false) and pressing Escape in terminal
    rerender(
      <HistoryTab
        isVisible={false}
        onListHistory={onListHistory}
        onInspectSession={onInspectSession}
      />,
    );
    fireEvent.keyDown(window, { key: "Escape" });

    // Switch back to the History tab (isVisible -> true)
    rerender(
      <HistoryTab
        isVisible={true}
        onListHistory={onListHistory}
        onInspectSession={onInspectSession}
      />,
    );

    // Inspect drawer, search text, and expanded output are all preserved AND pane-2 silently updated to Open
    await waitFor(() => {
      const refreshedDrawer = screen.getByRole("region", { name: /session inspector/i });
      expect(within(within(refreshedDrawer).getByTestId("inspect-pane-pane-2")).getByText("Open")).toBeTruthy();
    });
    expect((screen.getByRole("searchbox", { name: /search history/i }) as HTMLInputElement).value).toBe("dev");
    expect(screen.getByText("before output")).toBeTruthy();
  });

  it("invokes onDeleteHistory for commands, panes, sessions, and Clear History dropdown with confirmation", async () => {
    const user = userEvent.setup();
    const session = makeSessionRecord({ id: "sess-del", title: "cleanup-me", state: "closed" });
    const inspection: SessionInspection = {
      session,
      panes: [makePaneRecord({ id: "pane-del", session_id: "sess-del", state: "closed" })],
      events: [],
      folder_visits: [],
      commands: [
        makeCommandRecord({
          id: 505,
          pane_id: "pane-del",
          session_id: "sess-del",
          command_text: "rm -rf tmp",
        }),
      ],
    };

    const onDeleteHistory = vi.fn().mockResolvedValue(undefined);
    const onInspectSession = vi.fn().mockResolvedValue(inspection);

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [makeHistorySummary({ session })],
          onDeleteHistory,
          onInspectSession,
        })}
      />,
    );

    // Open Inspect to delete command and pane
    await user.click(screen.getByRole("button", { name: /^Inspect$/i }));
    const drawer = await screen.findByRole("region", { name: /session inspector/i });

    await user.click(within(drawer).getByRole("button", { name: /delete command rm -rf tmp/i }));
    expect(onDeleteHistory).toHaveBeenCalledWith({ target: "command", command_id: 505 });

    await user.click(within(drawer).getByRole("button", { name: /delete pane pane-del/i }));
    expect(onDeleteHistory).toHaveBeenCalledWith({ target: "pane", pane_id: "pane-del" });

    // Delete session from main list
    const sessionCard = screen.getByTestId("history-session-sess-del");
    await user.click(within(sessionCard).getByRole("button", { name: /delete session cleanup-me/i }));
    expect(onDeleteHistory).toHaveBeenCalledWith({ target: "session", session_id: "sess-del" });

    // Clear History dropdown -> Last Hour -> Cancel should not call
    await user.click(screen.getByRole("button", { name: /clear history/i }));
    await user.click(screen.getByRole("menuitem", { name: /last hour/i }));
    expect(screen.getByRole("button", { name: /confirm clear/i })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: /cancel/i }));
    expect(onDeleteHistory).toHaveBeenCalledTimes(3);

    // Clear History dropdown -> All Time -> Confirm Clear
    await user.click(screen.getByRole("menuitem", { name: /all time/i }));
    await user.click(screen.getByRole("button", { name: /confirm clear/i }));
    expect(onDeleteHistory).toHaveBeenLastCalledWith({ target: "clear_since", min_ts: null });
  });

  it("shows a caution modal before closing and deleting an Open session from History", async () => {
    const user = userEvent.setup();
    const openSession = makeSessionRecord({
      id: "sess-open-del",
      title: "agy /home/kali",
      state: "active",
      closed_at: null,
    });
    const onCloseAndDeleteSession = vi.fn().mockResolvedValue(undefined);

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [makeHistorySummary({ session: openSession })],
          onCloseAndDeleteSession,
        })}
      />,
    );

    const card = screen.getByTestId("history-session-sess-open-del");
    await user.click(within(card).getByRole("button", { name: /delete session agy \/home\/kali/i }));

    // Caution modal must appear and must NOT delete immediately
    const dialog = screen.getByRole("alertdialog");
    expect(within(dialog).getByText(/session still open/i)).toBeTruthy();
    expect(onCloseAndDeleteSession).not.toHaveBeenCalled();

    // Cancel dismisses without deleting
    await user.click(within(dialog).getByRole("button", { name: /cancel/i }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(onCloseAndDeleteSession).not.toHaveBeenCalled();

    // Click Delete again -> confirm Close & Delete
    await user.click(within(card).getByRole("button", { name: /delete session agy \/home\/kali/i }));
    const dialog2 = screen.getByRole("alertdialog");
    await user.click(within(dialog2).getByRole("button", { name: /close & delete/i }));

    expect(onCloseAndDeleteSession).toHaveBeenCalledTimes(1);
    expect(onCloseAndDeleteSession).toHaveBeenCalledWith("sess-open-del");
    expect(screen.queryByTestId("history-session-sess-open-del")).toBeNull();
    // Deleting the last session must show the empty state, never get stuck on "Loading session history…"
    expect(screen.queryByText(/loading session history/i)).toBeNull();
    expect(screen.getByText(/no matching sessions in history/i)).toBeTruthy();
  });

  it("supports client-side status filtering when sessions are controlled without onListHistory", async () => {
    const user = userEvent.setup();
    const t0 = new Date(2026, 11, 5, 14, 0, 0).getTime();

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [
            makeHistorySummary({
              session: { id: "s-open", title: "live-shell", state: "active", last_accessed_at: t0 + 2000, closed_at: null },
              failed_command_count: 0,
            }),
            makeHistorySummary({
              session: { id: "s-fail", title: "broken-build", state: "closed", last_accessed_at: t0 + 1000 },
              failed_command_count: 3,
            }),
          ],
        })}
      />,
    );

    expect(screen.getAllByTestId(/^history-session-/)).toHaveLength(2);

    await user.click(screen.getByRole("button", { name: /^Open$/i }));
    expect(screen.getAllByTestId(/^history-session-/).map((el) => el.getAttribute("data-testid"))).toEqual([
      "history-session-s-open",
    ]);

    await user.click(screen.getByRole("button", { name: /^Failed$/i }));
    expect(screen.getAllByTestId(/^history-session-/).map((el) => el.getAttribute("data-testid"))).toEqual([
      "history-session-s-fail",
    ]);
  });

  it("displays an error without unhandled rejection when onReopenSession fails, and keeps closed Inspect drawer stable across callback identity changes and StrictMode", async () => {
    const user = userEvent.setup();
    const session = makeSessionRecord({ id: "sess-stable", title: "stable-tab", state: "closed" });
    const summary = makeHistorySummary({ session });
    const inspection: SessionInspection = {
      session,
      panes: [makePaneRecord({ id: "pane-stable", session_id: "sess-stable", state: "closed" })],
      events: [],
      folder_visits: [],
      commands: [],
    };

    const onListHistory1 = vi.fn().mockResolvedValue([summary]);
    const onListHistory2 = vi.fn().mockResolvedValue([summary]);
    const onInspect1 = vi.fn().mockResolvedValue(inspection);
    const onInspect2 = vi.fn().mockResolvedValue(inspection);
    const onReopenSession = vi.fn().mockRejectedValue(new Error("Daemon unreachable"));

    const { rerender } = render(
      <StrictMode>
        <HistoryTab
          {...makeHistoryProps({
            sessions: [summary],
            initialInspectSessionId: "sess-stable",
            onListHistory: onListHistory1,
            onInspectSession: onInspect1,
            onReopenSession,
          })}
        />
      </StrictMode>,
    );

    // Controlled sessions + StrictMode must not trigger spurious initial onListHistory fetch
    expect(onListHistory1).not.toHaveBeenCalled();

    // Wait for initial Inspect drawer, then close it
    await screen.findByRole("region", { name: /session inspector/i });
    await user.click(screen.getByRole("button", { name: /close inspector/i }));
    expect(screen.queryByRole("region", { name: /session inspector/i })).toBeNull();

    // Re-render with brand-new callback identities (same initialInspectSessionId)
    rerender(
      <StrictMode>
        <HistoryTab
          {...makeHistoryProps({
            sessions: [summary],
            initialInspectSessionId: "sess-stable",
            onListHistory: onListHistory2,
            onInspectSession: onInspect2,
            onReopenSession,
          })}
        />
      </StrictMode>,
    );

    // Closed Inspect drawer must stay closed, and neither callback should re-fire
    expect(screen.queryByRole("region", { name: /session inspector/i })).toBeNull();
    expect(onInspect2).not.toHaveBeenCalled();
    expect(onListHistory2).not.toHaveBeenCalled();

    // Trigger failing Reopen and verify error alert is rendered cleanly
    await user.click(screen.getByRole("button", { name: /^Reopen$/i }));
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "Daemon unreachable");
  });

  it("hides delete buttons for active sessions and panes while allowing deletion of closing (undo_grace) and closed entries", async () => {
    const user = userEvent.setup();
    const activeSession = makeSessionRecord({
      id: "sess-active",
      title: "live-tab",
      state: "active",
      closed_at: null,
    });
    const graceSession = makeSessionRecord({
      id: "sess-grace",
      title: "closing-tab",
      state: "undo_grace",
    });
    const closedSession = makeSessionRecord({
      id: "sess-closed",
      title: "closed-tab",
      state: "closed",
    });

    const inspection: SessionInspection = {
      session: activeSession,
      panes: [
        makePaneRecord({ id: "pane-live", session_id: "sess-active", state: "active" }),
        makePaneRecord({ id: "pane-grace", session_id: "sess-active", state: "undo_grace" }),
        makePaneRecord({ id: "pane-closed", session_id: "sess-active", state: "closed" }),
      ],
      events: [],
      folder_visits: [],
      commands: [],
    };

    render(
      <HistoryTab
        {...makeHistoryProps({
          sessions: [
            makeHistorySummary({ session: activeSession }),
            makeHistorySummary({ session: graceSession }),
            makeHistorySummary({ session: closedSession }),
          ],
          onInspectSession: vi.fn().mockResolvedValue(inspection),
        })}
      />,
    );

    expect(
      within(screen.getByTestId("history-session-sess-active")).getByRole("button", {
        name: /delete session live-tab/i,
      }),
    ).toBeTruthy();
    expect(
      within(screen.getByTestId("history-session-sess-grace")).getByRole("button", {
        name: /delete session closing-tab/i,
      }),
    ).toBeTruthy();
    expect(
      within(screen.getByTestId("history-session-sess-closed")).getByRole("button", {
        name: /delete session closed-tab/i,
      }),
    ).toBeTruthy();

    await user.click(
      within(screen.getByTestId("history-session-sess-active")).getByRole("button", {
        name: /^Inspect$/i,
      }),
    );
    const drawer = await screen.findByRole("region", { name: /session inspector/i });

    expect(
      within(within(drawer).getByTestId("inspect-pane-pane-live")).queryByRole("button", {
        name: /delete pane/i,
      }),
    ).toBeNull();
    expect(
      within(within(drawer).getByTestId("inspect-pane-pane-grace")).getByRole("button", {
        name: /delete pane pane-grace/i,
      }),
    ).toBeTruthy();
    expect(
      within(within(drawer).getByTestId("inspect-pane-pane-closed")).getByRole("button", {
        name: /delete pane pane-closed/i,
      }),
    ).toBeTruthy();
  });
});

describe("SettingsTab", () => {
  it("renders Appearance & Theme studio with BroCode palettes, font size, window opacity, chrome transparency, and custom color controls", async () => {
    const user = userEvent.setup();
    const onUpdateConfig = vi.fn();

    render(
      <SettingsTab
        {...makeSettingsProps({
          onUpdateConfig,
        })}
      />,
    );

    // Live preview and palette cards appear by default in Appearance section
    expect(screen.getByLabelText(/live theme preview/i)).toBeTruthy();
    expect(screen.getByRole("radio", { name: /Termon Obsidian/i })).toBeTruthy();
    expect(screen.getByRole("radio", { name: /BroCU Pitch Black/i })).toBeTruthy();
    expect(screen.getByRole("radio", { name: /Dracula/i })).toBeTruthy();
    expect(screen.getByRole("radio", { name: /Tokyo Night/i })).toBeTruthy();
    expect(screen.getByRole("radio", { name: /Clean Daylight/i })).toBeTruthy();

    // Selecting Dracula updates config.theme.preset and clears overrides
    await user.click(screen.getByRole("radio", { name: /Dracula/i }));
    expect(onUpdateConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        theme: expect.objectContaining({
          preset: "dracula",
          term_bg_hex: null,
          term_fg_hex: null,
        }),
      }),
    );

    // Increase font size via A+
    await user.click(screen.getByRole("button", { name: /increase font size/i }));
    expect(onUpdateConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        theme: expect.objectContaining({ font_size: 15 }),
      }),
    );

    // Adjust Window Opacity via -5% (0..100% range; UI Chrome Transparency slider is removed)
    await user.click(screen.getByRole("button", { name: /decrease window opacity/i }));
    expect(onUpdateConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        theme: expect.objectContaining({ window_opacity_pct: 95 }),
      }),
    );
    expect(screen.queryByLabelText(/ui chrome transparency/i)).toBeNull();

    // Toggle Match Text & Border Color
    await user.click(screen.getByRole("checkbox", { name: /match text & border color/i }));
    expect(onUpdateConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        theme: expect.objectContaining({ sync_text_to_border: true }),
      }),
    );

    // Reset Appearance restores default theme
    await user.click(screen.getByRole("button", { name: /reset appearance/i }));
    expect(onUpdateConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        theme: expect.objectContaining({
          preset: "termon",
          font_size: 14,
          ui_transparency_pct: 0,
          window_opacity_pct: 100,
        }),
      }),
    );
  });

  it("updates General & Shell settings, renders Keyboard Shortcuts reference, and calls onOpenConfigFile", async () => {
    const user = userEvent.setup();
    const config = makeConfig({
      shell: "/bin/zsh",
      keymap_preset: "browser",
      undo_grace_secs: 20,
      startup_mode: "fresh_tab",
    });
    const onUpdateConfig = vi.fn();
    const onOpenConfigFile = vi.fn();

    render(
      <SettingsTab
        {...makeSettingsProps({
          config,
          onUpdateConfig,
          onOpenConfigFile,
        })}
      />,
    );

    // Switch to General & Shell section
    await user.click(screen.getByRole("button", { name: /general & shell/i }));

    // Change shell preset to Bash
    await user.selectOptions(screen.getByLabelText(/default shell/i), "/bin/bash");
    expect(onUpdateConfig).toHaveBeenCalledWith({
      ...config,
      shell: "/bin/bash",
    });

    // Switch to custom shell path and apply
    await user.selectOptions(screen.getByLabelText(/default shell/i), "__custom__");
    const customInput = screen.getByLabelText(/custom shell path/i);
    await user.clear(customInput);
    await user.type(customInput, "/usr/local/bin/nu{Enter}");
    expect(onUpdateConfig).toHaveBeenCalledWith({
      ...config,
      shell: "/usr/local/bin/nu",
    });

    // Change undo grace timeout to 0 (off)
    const graceInput = screen.getByLabelText(/undo grace timeout/i);
    fireEvent.change(graceInput, { target: { value: "0" } });
    expect(onUpdateConfig).toHaveBeenCalledWith({
      ...config,
      undo_grace_secs: 0,
    });

    // Toggle startup mode to Restore Last Session
    await user.click(screen.getByRole("radio", { name: /restore last session/i }));
    expect(onUpdateConfig).toHaveBeenCalledWith({
      ...config,
      startup_mode: "restore_last_session",
    });

    // Switch to Shortcuts section -> shows unified cheatsheet with no Keymap Preset / passthrough toggles
    await user.click(screen.getByRole("button", { name: /shortcuts/i }));
    expect(screen.getByText(/New Tab in current window/i)).toBeTruthy();
    expect(screen.getByText("Ctrl+T")).toBeTruthy();
    expect(screen.queryByText(/Keymap Preset/i)).toBeNull();
    expect(screen.queryByText(/Alternate-Screen Passthrough/i)).toBeNull();
    expect(screen.queryByText(/Shell Integration Hooks/i)).toBeNull();

    // Click Open config.toml in sidebar footer
    await user.click(screen.getByRole("button", { name: /open config\.toml/i }));
    expect(onOpenConfigFile).toHaveBeenCalledTimes(1);
  });

  it("displays default-terminal status and applies Set as Default Terminal on click", async () => {
    const user = userEvent.setup();
    const onGetDefaultTerminalStatus = vi.fn().mockResolvedValue({
      is_default: false,
      summary: "Not set as default terminal",
      detail: "Click to set Termon as default.",
    });
    const onSetDefaultTerminal = vi.fn().mockResolvedValue({
      is_default: true,
      summary: "Default terminal (GNOME, KDE, XDG)",
      detail: "Configured.",
    });

    render(
      <SettingsTab
        {...makeSettingsProps({
          initialSection: "general",
          onGetDefaultTerminalStatus,
          onSetDefaultTerminal,
        })}
      />,
    );

    const btn = await screen.findByRole("button", { name: /set as default terminal/i });
    expect(screen.getByText(/Not set as default terminal/)).toBeTruthy();

    await user.click(btn);
    expect(onSetDefaultTerminal).toHaveBeenCalledTimes(1);
    expect(await screen.findByText(/Default terminal \(GNOME, KDE, XDG\)/)).toBeTruthy();
    expect(screen.getByRole("button", { name: /default terminal ✓/i })).toBeTruthy();
  });

  it("renders Windows shell presets when platform is windows and shows custom input for non-preset shell", () => {
    render(
      <SettingsTab
        {...makeSettingsProps({
          initialSection: "general",
          platform: "windows",
          config: makeConfig({ shell: "C:\\custom\\shell.exe", undo_grace_secs: 0 }),
        })}
      />,
    );

    const select = screen.getByLabelText(/default shell/i) as HTMLSelectElement;
    expect(select.value).toBe("__custom__");
    expect(within(select).getByRole("option", { name: /PowerShell 7/i })).toBeTruthy();
    expect(within(select).getByRole("option", { name: /WSL/i })).toBeTruthy();
    const customInput = screen.getByLabelText(/custom shell path/i) as HTMLInputElement;
    expect(customInput.value).toBe("C:\\custom\\shell.exe");
  });

  it("renders About section with tool info, developer portfolio, Ko-fi, and BTC/ERC20 support switcher", async () => {
    const user = userEvent.setup();
    const onOpenExternalUrl = vi.fn();

    render(
      <SettingsTab
        {...makeSettingsProps({
          initialSection: "appearance",
          onOpenExternalUrl,
        })}
      />,
    );

    await user.click(screen.getByRole("button", { name: /^about$/i }));

    expect(screen.getByRole("heading", { name: /about termon/i })).toBeTruthy();
    expect(screen.getByText(/BroCode Linux \(BroCU\)/i)).toBeTruthy();
    expect(screen.getByText(/TorGrid/i)).toBeTruthy();
    expect(screen.getByText("12ED71no1Xxs7k6DXEpXTexakyisvhtGXf")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: /github repository/i }));
    expect(onOpenExternalUrl).toHaveBeenCalledWith("https://github.com/localhost-server/Termon");

    await user.click(screen.getByRole("button", { name: /buy a coffee on ko-fi/i }));
    expect(onOpenExternalUrl).toHaveBeenCalledWith("https://ko-fi.com/kaliansh");

    await user.click(screen.getByRole("tab", { name: /ethereum \(erc20\)/i }));
    expect(screen.getByText("0x9d7fa4d4b1daad6464d64851fa021f49f6e54836")).toBeTruthy();
  });
});
