import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type MouseEvent as ReactMouseEvent } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CommandRecord } from "../../lib/ipc";
import {
  COMMAND_LOG_OPEN_STORAGE_KEY,
  COMMAND_LOG_WIDTH_STORAGE_KEY,
  CommandLogSidebar,
  loadCommandLogOpen,
  loadCommandLogWidth,
  shortenCwd,
  stripAnsi,
  type CommandLogItem,
} from "../CommandLogSidebar";
import {
  ContextMenu,
  clampMenuPosition,
  shouldOpenContextMenu,
  type ContextMenuProps,
} from "../ContextMenu";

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

function makeCommand(overrides: Partial<CommandLogItem> = {}): CommandLogItem {
  const base: CommandRecord = {
    id: 1,
    pane_id: "pane-1",
    session_id: "sess-1",
    cwd: "/home/alice/projects/termon",
    command_text: "cargo test --workspace",
    started_at: new Date(2026, 11, 5, 16, 41, 0).getTime(),
    ended_at: new Date(2026, 11, 5, 16, 41, 1, 200).getTime(),
    exit_code: 0,
    was_fg_at_close: false,
    output_blob: Array.from(encoder.encode("running 12 tests\ntest result: ok. 12 passed\n")),
    output_truncated: false,
    scrollback_line_anchor: 42,
  };
  return { ...base, ...overrides };
}

function makeMenuProps(overrides: Partial<ContextMenuProps> = {}): ContextMenuProps {
  return {
    open: true,
    x: 120,
    y: 140,
    hasSelection: false,
    isZoomed: false,
    commandLogOpen: false,
    keymapPreset: "browser",
    isMac: false,
    onClose: vi.fn(),
    onCopy: vi.fn(),
    onPaste: vi.fn(),
    onSplit: vi.fn(),
    onToggleZoom: vi.fn(),
    onClosePane: vi.fn(),
    onClear: vi.fn(),
    onFindInPane: vi.fn(),
    onOpenFolder: vi.fn(),
    onCopyPath: vi.fn(),
    onToggleCommandLog: vi.fn(),
    onOpenHistory: vi.fn(),
    onInspectPaneHistory: vi.fn(),
    onNewTab: vi.fn(),
    onNewWindow: vi.fn(),
    onNewAnonymousWindow: vi.fn(),
    onOpenPreferences: vi.fn(),
    ...overrides,
  };
}

beforeEach(() => {
  window.localStorage.clear();
});

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

describe("CommandLogSidebar", () => {
  it("renders commands with shortened cwd, timestamp + duration, and status badges (✓ / ✗ 1 / ▶ / ⏹)", () => {
    const t0 = new Date(2026, 11, 5, 16, 41, 0).getTime();
    const commands: CommandLogItem[] = [
      makeCommand({
        id: 1,
        command_text: "git status",
        cwd: "/home/alice/projects/api",
        started_at: t0,
        ended_at: t0 + 1200,
        exit_code: 0,
      }),
      makeCommand({
        id: 2,
        command_text: "npm test",
        cwd: "/home/alice",
        started_at: t0 + 5000,
        ended_at: t0 + 5450,
        exit_code: 1,
      }),
      makeCommand({
        id: 3,
        command_text: "claude --continue",
        cwd: "/home/alice/projects/api",
        started_at: t0 + 10000,
        ended_at: null,
        exit_code: null,
        was_fg_at_close: true,
      }),
      makeCommand({
        id: 4,
        command_text: "tail -f server.log",
        cwd: "/var/log",
        started_at: t0 + 20000,
        ended_at: null,
        exit_code: null,
        was_fg_at_close: false,
      }),
    ];

    render(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-1"
        homeDir="/home/alice"
      />,
    );

    expect(screen.getByText("git status")).toBeTruthy();
    expect(screen.getByText("npm test")).toBeTruthy();
    expect(screen.getByText("tail -f server.log")).toBeTruthy();
    expect(screen.getByText("claude --continue")).toBeTruthy();

    // Shortened cwd with ~ and unchanged non-home path
    expect(screen.getAllByText("~/projects/api").length).toBe(2);
    expect(screen.getByText("~")).toBeTruthy();
    expect(screen.getByText("/var/log")).toBeTruthy();

    // Status badges
    expect(screen.getByText("✓")).toBeTruthy();
    expect(screen.getByText("✗ 1")).toBeTruthy();
    expect(screen.getByText("▶")).toBeTruthy();
    expect(screen.getByText("⏹")).toBeTruthy();

    // Duration formatting
    expect(screen.getByText(/1\.2s/)).toBeTruthy();
    expect(screen.getByText(/450ms/)).toBeTruthy();
  });

  it("filters commands live by command text and folder path via the search box", async () => {
    const user = userEvent.setup();
    const commands: CommandLogItem[] = [
      makeCommand({
        id: 1,
        command_text: "cargo build --release",
        cwd: "/home/alice/projects/termon",
      }),
      makeCommand({
        id: 2,
        command_text: "pytest -q",
        cwd: "/home/alice/services/billing",
      }),
    ];

    render(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-1"
        homeDir="/home/alice"
      />,
    );

    const search = screen.getByRole("searchbox", { name: /filter commands/i });

    // Filter by command text
    await user.type(search, "cargo");
    expect(screen.getByText("cargo build --release")).toBeTruthy();
    expect(screen.queryByText("pytest -q")).toBeNull();

    // Filter by folder path
    await user.clear(search);
    await user.type(search, "billing");
    expect(screen.queryByText("cargo build --release")).toBeNull();
    expect(screen.getByText("pytest -q")).toBeTruthy();

    // Empty state on no matches
    await user.clear(search);
    await user.type(search, "nonexistent-xyz");
    expect(screen.getByText(/no matching commands/i)).toBeTruthy();
  });

  it("calls onJumpToLine(anchor) when clicking a command with a scrollback anchor", async () => {
    const user = userEvent.setup();
    const onJumpToLine = vi.fn();
    const cmdWithAnchor = makeCommand({
      id: 10,
      command_text: "ls -la",
      scrollback_line_anchor: 128,
    });
    const cmdWithoutAnchor = makeCommand({
      id: 11,
      command_text: "pwd",
      scrollback_line_anchor: null,
    });

    render(
      <CommandLogSidebar
        open={true}
        commands={[cmdWithAnchor, cmdWithoutAnchor]}
        focusedPaneId="pane-1"
        onJumpToLine={onJumpToLine}
      />,
    );

    await user.click(screen.getByText("ls -la"));
    expect(onJumpToLine).toHaveBeenCalledTimes(1);
    expect(onJumpToLine).toHaveBeenCalledWith(128, cmdWithAnchor);

    await user.click(screen.getByText("pwd"));
    expect(onJumpToLine).toHaveBeenCalledTimes(1);
  });

  it("expands captured output inline with truncation notice and Copy Command / Copy Output buttons", async () => {
    const user = userEvent.setup();
    const onJumpToLine = vi.fn();
    const onCopyText = vi.fn();
    const cmd = makeCommand({
      id: 20,
      command_text: "cat large.log",
      output_blob: Array.from(
        encoder.encode("first line\n[... 50000 bytes truncated ...]\nlast line\n"),
      ),
      output_truncated: true,
      scrollback_line_anchor: 77,
    });

    render(
      <CommandLogSidebar
        open={true}
        commands={[cmd]}
        focusedPaneId="pane-1"
        onJumpToLine={onJumpToLine}
        onCopyText={onCopyText}
      />,
    );

    // Output is hidden until expanded
    expect(screen.queryByText(/first line/)).toBeNull();
    expect(screen.queryByText(/truncated/i)).toBeNull();

    // Clicking expand chevron expands output without triggering jump-to-line
    const expandBtn = screen.getByRole("button", { name: /expand output/i });
    await user.click(expandBtn);

    expect(onJumpToLine).not.toHaveBeenCalled();
    expect(screen.getByText(/first line/)).toBeTruthy();
    expect(screen.getByText(/output truncated/i)).toBeTruthy();

    // Copy Command button
    const copyCmdBtn = screen.getByRole("button", { name: /copy command/i });
    await user.click(copyCmdBtn);
    expect(onCopyText).toHaveBeenCalledWith("cat large.log", "command");

    // Copy Output button
    const copyOutBtn = screen.getByRole("button", { name: /copy output/i });
    await user.click(copyOutBtn);
    expect(onCopyText).toHaveBeenCalledWith(
      "first line\n[... 50000 bytes truncated ...]\nlast line\n",
      "output",
    );

    // Double-clicking the command row collapses it again
    await user.dblClick(screen.getByText("cat large.log"));
    expect(screen.queryByText(/first line/)).toBeNull();
  });

  it("shows focused pane badge when paneCount > 1 and follows focusedPaneId", () => {
    const commands: CommandLogItem[] = [
      makeCommand({ id: 1, pane_id: "pane-1", command_text: "echo from pane 1" }),
      makeCommand({ id: 2, pane_id: "pane-2", command_text: "echo from pane 2" }),
    ];

    const { rerender } = render(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-1"
        focusedPaneLabel="Pane 1"
        paneCount={2}
      />,
    );

    expect(screen.getByText("Pane 1")).toBeTruthy();
    expect(screen.getByText("echo from pane 1")).toBeTruthy();
    expect(screen.queryByText("echo from pane 2")).toBeNull();

    // Switching focused pane updates displayed commands & badge
    rerender(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-2"
        focusedPaneLabel="Pane 2"
        paneCount={2}
      />,
    );

    expect(screen.getByText("Pane 2")).toBeTruthy();
    expect(screen.queryByText("echo from pane 1")).toBeNull();
    expect(screen.getByText("echo from pane 2")).toBeTruthy();

    // Single-pane session hides pane indicator badge
    rerender(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-2"
        focusedPaneLabel="Pane 2"
        paneCount={1}
      />,
    );
    expect(screen.queryByText("Pane 2")).toBeNull();
  });

  it("renders a subtle 'Previous session' divider between restored and live commands", () => {
    const t0 = new Date(2026, 11, 5, 16, 0, 0).getTime();
    const commands: CommandLogItem[] = [
      makeCommand({ id: 1, command_text: "git pull", started_at: t0, ended_at: t0 + 500 }),
      makeCommand({
        id: 2,
        command_text: "cargo check",
        started_at: t0 + 10_000,
        ended_at: t0 + 11_000,
      }),
    ];

    render(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-1"
        previousSessionCount={1}
      />,
    );

    const divider = screen.getByText(/previous session/i);
    expect(divider).toBeTruthy();

    const list = screen.getByRole("list", { name: /command log/i });
    const items = within(list).getAllByRole("listitem");
    expect(items.length).toBeGreaterThanOrEqual(2);
  });

  it("persists resized width in localStorage under termon.commandLogWidth and hides when closed", () => {
    window.localStorage.setItem(COMMAND_LOG_WIDTH_STORAGE_KEY, "410");

    const { rerender } = render(
      <CommandLogSidebar
        open={true}
        commands={[makeCommand()]}
        focusedPaneId="pane-1"
      />,
    );

    const sidebar = screen.getByRole("complementary", { name: /command log/i });
    expect(sidebar.style.width).toBe("410px");

    // Drag resize handle left by 50px -> width increases by 50px to 460px
    const handle = screen.getByRole("separator", { name: /resize command log/i });
    fireEvent.mouseDown(handle, { clientX: 600 });
    fireEvent.mouseMove(window, { clientX: 550 });
    fireEvent.mouseUp(window);

    expect(sidebar.style.width).toBe("460px");
    expect(window.localStorage.getItem(COMMAND_LOG_WIDTH_STORAGE_KEY)).toBe("460");

    // Collapsed state renders nothing
    rerender(
      <CommandLogSidebar
        open={false}
        commands={[makeCommand()]}
        focusedPaneId="pane-1"
      />,
    );
    expect(screen.queryByRole("complementary", { name: /command log/i })).toBeNull();
    expect(window.localStorage.getItem(COMMAND_LOG_OPEN_STORAGE_KEY)).toBe("false");
    expect(loadCommandLogOpen(true)).toBe(false);

    // Clamps out-of-range stored widths safely
    window.localStorage.setItem(COMMAND_LOG_WIDTH_STORAGE_KEY, "9999");
    expect(loadCommandLogWidth()).toBe(640);
    window.localStorage.setItem(COMMAND_LOG_WIDTH_STORAGE_KEY, "40");
    expect(loadCommandLogWidth()).toBe(220);
  });

  it("decompresses gzipped output_blob, strips ANSI codes, and supports isPreviousSession divider ordering", async () => {
    const user = userEvent.setup();
    const gzipped = await gzipEncode("\x1b[32mALL TESTS PASSED\x1b[0m\n");
    const t0 = new Date(2026, 11, 5, 17, 0, 0).getTime();

    const commands: CommandLogItem[] = [
      makeCommand({
        id: 30,
        command_text: "vitest run",
        started_at: t0,
        ended_at: t0 + 900,
        isPreviousSession: true,
        output_blob: gzipped,
      }),
      makeCommand({
        id: 31,
        command_text: "echo live",
        started_at: t0 + 5000,
        ended_at: t0 + 5050,
        output_blob: null,
        output_preview: "\x1b[1mlive output\x1b[0m",
      }),
    ];

    render(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-1"
      />,
    );

    // Previous session divider sits between the restored command and the live command
    const prevCmdEl = screen.getByText("vitest run");
    const dividerEl = screen.getByText(/previous session/i);
    const liveCmdEl = screen.getByText("echo live");
    expect(
      Boolean(prevCmdEl.compareDocumentPosition(dividerEl) & Node.DOCUMENT_POSITION_FOLLOWING),
    ).toBe(true);
    expect(
      Boolean(dividerEl.compareDocumentPosition(liveCmdEl) & Node.DOCUMENT_POSITION_FOLLOWING),
    ).toBe(true);

    // Expand gzipped output command and verify async decompression + ANSI stripping
    const expandButtons = screen.getAllByRole("button", { name: /expand output/i });
    await user.click(expandButtons[0]);
    await waitFor(() => {
      expect(screen.getByText("ALL TESTS PASSED")).toBeTruthy();
    });

    // Expand live output_preview command and verify ANSI stripping
    await user.click(expandButtons[1]);
    expect(screen.getByText("live output")).toBeTruthy();
  });

  it("never shows stale running state for previous-session or superseded commands and shows dates for earlier days", () => {
    const yesterday = new Date();
    yesterday.setDate(yesterday.getDate() - 1);
    yesterday.setHours(11, 41, 0, 0);

    const today = new Date();
    today.setHours(12, 10, 0, 0);

    const commands: CommandLogItem[] = [
      makeCommand({
        id: 101,
        command_text: "agy --resume old",
        started_at: yesterday.getTime(),
        ended_at: null,
        exit_code: null,
        isPreviousSession: true,
      }),
      makeCommand({
        id: 102,
        command_text: "cls",
        started_at: today.getTime() - 60_000,
        ended_at: null,
        exit_code: null,
      }),
      makeCommand({
        id: 103,
        command_text: "agy --resume live",
        started_at: today.getTime(),
        ended_at: null,
        exit_code: null,
      }),
    ];

    render(
      <CommandLogSidebar
        open={true}
        commands={commands}
        focusedPaneId="pane-1"
      />,
    );

    // Only the latest live command should display "running"
    const runningLabels = screen.getAllByText(/running/i);
    expect(runningLabels).toHaveLength(1);
    expect(runningLabels[0].textContent).toContain("12:10 · running");

    // Previous session divider clearly indicates both directions
    expect(screen.getByText(/↑ Previous session · Current session ↓/)).toBeTruthy();

    // Earlier-day command includes its short month/day prefix instead of raw HH:MM
    const expectedMonths = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const expectedPrefix = `${expectedMonths[yesterday.getMonth()]} ${yesterday.getDate()}, 11:41`;
    expect(screen.getByText(expectedPrefix)).toBeTruthy();

    // Stopped rows without an exit code (e.g. healed legacy rows) never show misleading durations
    const legacyEnded = yesterday.getTime() + 200 * 3600 * 1000;
    const { rerender } = render(
      <CommandLogSidebar
        open={true}
        commands={[
          makeCommand({
            id: 201,
            command_text: "agy --resume legacy",
            started_at: yesterday.getTime(),
            ended_at: legacyEnded,
            exit_code: null,
            was_fg_at_close: true,
          }),
        ]}
        focusedPaneId="pane-1"
      />,
    );
    expect(screen.queryByText(/200h/)).toBeNull();
    void rerender;
  });

  it("strips VT100 charset resets (ESC ( B) and stray control bytes from commands and outputs", () => {
    expect(stripAnsi("\x1b(B\x1b[m 2026-01-07-ZAP-Report-")).toBe(" 2026-01-07-ZAP-Report-");
    expect(stripAnsi("ls\x1b(B\x07\x1b)0\x1b= -la")).toBe("ls -la");

    render(
      <CommandLogSidebar
        open={true}
        commands={[
          makeCommand({
            id: 32,
            command_text: "\x1b(Bls -la\x1b(B",
            output_preview: "\x1b(B 2026-01-07-ZAP-Report-\n",
          }),
        ]}
        focusedPaneId="pane-1"
      />,
    );

    expect(screen.getByText("ls -la")).toBeTruthy();
    expect(screen.queryByText(/\(B/)).toBeNull();
  });

  it("handles malformed/truncated gzip output_blob gracefully without unhandled rejections", async () => {
    const user = userEvent.setup();
    const cmd = makeCommand({
      id: 35,
      command_text: "broken-gzip-cmd",
      output_blob: [0x1f, 0x8b, 0x00],
      output_truncated: false,
    });

    render(
      <CommandLogSidebar
        open={true}
        commands={[cmd]}
        focusedPaneId="pane-1"
      />,
    );

    await user.click(screen.getByRole("button", { name: /expand output/i }));

    await waitFor(() => {
      expect(screen.getByText(/no output captured/i)).toBeTruthy();
    });
    const copyOutBtn = screen.getByRole("button", { name: /copy output/i }) as HTMLButtonElement;
    expect(copyOutBtn.disabled).toBe(true);
  });
});

describe("ContextMenu", () => {
  it("opens at pointer coordinates on right-click with all spec items and ignores Shift+Right-Click", async () => {
    expect(shouldOpenContextMenu({ shiftKey: false })).toBe(true);
    expect(shouldOpenContextMenu({ shiftKey: true })).toBe(false);

    function Harness({ hasSelection }: { hasSelection: boolean }) {
      const [menuState, setMenuState] = useState<{ open: boolean; x: number; y: number }>({
        open: false,
        x: 0,
        y: 0,
      });

      const handleContextMenu = (e: ReactMouseEvent<HTMLDivElement>) => {
        if (!shouldOpenContextMenu(e)) {
          return;
        }
        e.preventDefault();
        setMenuState({ open: true, x: e.clientX, y: e.clientY });
      };

      return (
        <div>
          <div data-testid="terminal-surface" onContextMenu={handleContextMenu}>
            terminal
          </div>
          <ContextMenu
            {...makeMenuProps({
              open: menuState.open,
              x: menuState.x,
              y: menuState.y,
              hasSelection,
              onClose: () => setMenuState((s) => ({ ...s, open: false })),
            })}
          />
        </div>
      );
    }

    const { rerender } = render(<Harness hasSelection={false} />);
    const surface = screen.getByTestId("terminal-surface");

    // Shift+Right-Click passes through and does NOT open menu
    fireEvent.contextMenu(surface, { clientX: 200, clientY: 180, shiftKey: true });
    expect(screen.queryByRole("menu")).toBeNull();

    // Plain Right-Click opens menu at pointer coordinates
    fireEvent.contextMenu(surface, { clientX: 200, clientY: 180, shiftKey: false });
    const menu = screen.getByRole("menu", { name: /terminal context menu/i });
    expect(menu.style.left).toBe("200px");
    expect(menu.style.top).toBe("180px");

    // All required spec items exist
    const expectedLabels = [
      /^Copy$/,
      /^Paste$/,
      /Split Vertically \(Left \/ Right\)/,
      /Split Horizontally \(Top \/ Bottom\)/,
      /Zoom \/ Unzoom Pane/,
      /^Close Pane$/,
      /^Clear Scrollback$/,
      /^Find in Pane$/,
      /^Open Folder in File Manager$/,
      /^Copy Current Path$/,
      /^Toggle Command Log$/,
      /^Open History$/,
      /^Inspect Pane History$/,
      /^New Tab$/,
      /^New Window$/,
      /^New Anonymous Window$/,
      /^Preferences$/,
    ];
    for (const label of expectedLabels) {
      expect(screen.getByRole("menuitem", { name: label })).toBeTruthy();
    }

    // Copy is disabled when hasSelection is false
    const copyDisabled = screen.getByRole("menuitem", { name: /^Copy$/ }) as HTMLButtonElement;
    expect(copyDisabled.disabled).toBe(true);

    // Re-render with hasSelection = true -> Copy is enabled
    rerender(<Harness hasSelection={true} />);
    const copyEnabled = screen.getByRole("menuitem", { name: /^Copy$/ }) as HTMLButtonElement;
    expect(copyEnabled.disabled).toBe(false);
  });

  it("invokes action callbacks and closes on selection, Escape, and outside click", async () => {
    const user = userEvent.setup();
    const props = makeMenuProps({ hasSelection: true });

    const { rerender } = render(<ContextMenu {...props} />);

    // Clicking Split Vertically calls onSplit("vertical") and onClose
    await user.click(screen.getByRole("menuitem", { name: /Split Vertically/i }));
    expect(props.onSplit).toHaveBeenCalledWith("vertical");
    expect(props.onClose).toHaveBeenCalledTimes(1);

    // Clicking Split Horizontally calls onSplit("horizontal")
    await user.click(screen.getByRole("menuitem", { name: /Split Horizontally/i }));
    expect(props.onSplit).toHaveBeenCalledWith("horizontal");

    // Clicking Copy / Paste / Close Pane / Clear / Open Folder / Open History / Inspect Pane History / Preferences
    await user.click(screen.getByRole("menuitem", { name: /^Copy$/ }));
    expect(props.onCopy).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Paste$/ }));
    expect(props.onPaste).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /Zoom/i }));
    expect(props.onToggleZoom).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Close Pane$/ }));
    expect(props.onClosePane).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Clear Scrollback$/ }));
    expect(props.onClear).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Find in Pane$/ }));
    expect(props.onFindInPane).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Open Folder in File Manager$/ }));
    expect(props.onOpenFolder).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Copy Current Path$/ }));
    expect(props.onCopyPath).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Toggle Command Log$/ }));
    expect(props.onToggleCommandLog).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Open History$/ }));
    expect(props.onOpenHistory).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Inspect Pane History$/ }));
    expect(props.onInspectPaneHistory).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^New Tab$/ }));
    expect(props.onNewTab).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^New Window$/ }));
    expect(props.onNewWindow).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^New Anonymous Window$/ }));
    expect(props.onNewAnonymousWindow).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("menuitem", { name: /^Preferences$/ }));
    expect(props.onOpenPreferences).toHaveBeenCalledTimes(1);

    // Escape closes menu
    const onCloseEsc = vi.fn();
    rerender(<ContextMenu {...makeMenuProps({ onClose: onCloseEsc })} />);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onCloseEsc).toHaveBeenCalledTimes(1);

    // Outside mousedown closes menu
    const onCloseOutside = vi.fn();
    rerender(<ContextMenu {...makeMenuProps({ onClose: onCloseOutside })} />);
    fireEvent.mouseDown(document.body);
    expect(onCloseOutside).toHaveBeenCalledTimes(1);
  });

  it("clamps menu position inside viewport bounds and formats OS-appropriate shortcut hints", async () => {
    expect(clampMenuPosition(980, 720, 260, 440, 1024, 768)).toEqual({
      left: 756,
      top: 320,
    });
    expect(clampMenuPosition(-20, -10, 260, 440, 1024, 768)).toEqual({
      left: 8,
      top: 8,
    });

    // Linux/Windows hints use Ctrl+
    const { rerender } = render(<ContextMenu {...makeMenuProps({ isMac: false })} />);
    expect(screen.getByText("Ctrl+H")).toBeTruthy();
    expect(screen.getByText("Ctrl+Shift+E")).toBeTruthy();

    // macOS hints use ⌘
    rerender(<ContextMenu {...makeMenuProps({ isMac: true })} />);
    await waitFor(() => {
      expect(screen.getByText("⌘H")).toBeTruthy();
      expect(screen.getByText("⌘⇧E")).toBeTruthy();
    });

    // Unified shortcut hints, Unzoom label, viewport clamping & disabled Copy does not trigger callbacks
    const unifiedProps = makeMenuProps({
      isMac: false,
      keymapPreset: "classic_terminal",
      isZoomed: true,
      hasSelection: false,
      x: 980,
      y: 720,
    });
    rerender(<ContextMenu {...unifiedProps} />);
    expect(screen.getByText("Ctrl+H")).toBeTruthy();
    expect(screen.getByText("Ctrl+T")).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: /^Unzoom Pane$/ })).toBeTruthy();

    const menu = screen.getByRole("menu", { name: /terminal context menu/i });
    expect(Number.parseInt(menu.style.left, 10)).toBeLessThan(980);
    expect(Number.parseInt(menu.style.top, 10)).toBeLessThan(720);

    fireEvent.click(screen.getByRole("menuitem", { name: /^Copy$/ }));
    expect(unifiedProps.onCopy).not.toHaveBeenCalled();
    expect(unifiedProps.onClose).not.toHaveBeenCalled();
  });

  it("intercepts Escape and navigation keys in capture phase so focused terminal textarea never receives them", () => {
    const onTextareaKeyDown = vi.fn();
    const onClose = vi.fn();

    render(
      <div>
        <textarea data-testid="pty-textarea" onKeyDown={onTextareaKeyDown} />
        <ContextMenu {...makeMenuProps({ open: true, hasSelection: true, onClose })} />
      </div>,
    );

    const textarea = screen.getByTestId("pty-textarea") as HTMLTextAreaElement;
    textarea.focus();
    expect(document.activeElement).toBe(textarea);

    // ArrowDown must be intercepted in capture phase before reaching the focused textarea
    fireEvent.keyDown(textarea, { key: "ArrowDown" });
    expect(onTextareaKeyDown).not.toHaveBeenCalled();
    expect(document.activeElement?.getAttribute("role")).toBe("menuitem");

    // Re-focus textarea and send Escape: menu closes, textarea never receives Escape
    textarea.focus();
    fireEvent.keyDown(textarea, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onTextareaKeyDown).not.toHaveBeenCalled();
  });

  it("shortenCwd normalizes Windows forward/backslash user paths and strips trailing separators", () => {
    expect(shortenCwd("C:\\Users\\Alice\\OneDrive\\Desktop\\Test\\")).toBe(
      "~\\OneDrive\\Desktop\\Test",
    );
    expect(shortenCwd("C:/Users/Alice/OneDrive/Desktop/Test")).toBe(
      "~\\OneDrive\\Desktop\\Test",
    );
    expect(shortenCwd("C:/Users/Alice/")).toBe("~");
    expect(shortenCwd("C:\\Users\\Alice")).toBe("~");
    expect(shortenCwd("C:\\")).toBe("C:\\");
    expect(shortenCwd("/home/dev/projects/termon/")).toBe("~/projects/termon");
    expect(shortenCwd("/")).toBe("/");
  });
});
