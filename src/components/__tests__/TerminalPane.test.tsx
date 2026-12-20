import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ClosedStackEntry, LayoutNode, ResumeSuggestion } from "../../lib/ipc";
import { ConfirmCloseModal } from "../ConfirmCloseModal";
import { SplitContainer } from "../SplitContainer";
import { TabBar } from "../TabBar";
import {
  extractHttpUrls,
  isSafeHttpUrl,
  sanitizeRestoredScrollback,
  shouldUseWebglRenderer,
  TerminalPane,
  trimTrailingEmptyPrompt,
  type TerminalPaneHandle,
} from "../TerminalPane";

const mockTerminalState = vi.hoisted(() => ({
  writes: [] as Array<string | Uint8Array>,
  pastes: [] as string[],
  scrolledToLines: [] as number[],
  disposeCount: 0,
  fitCount: 0,
  instances: [] as Array<{ cols: number; rows: number }>,
}));

vi.mock("@xterm/xterm", () => {
  class MockTerminal {
    cols = 80;
    rows = 24;
    constructor() {
      mockTerminalState.instances.push(this);
    }
    open = vi.fn();
    loadAddon = vi.fn();
    onData = vi.fn(() => ({ dispose: vi.fn() }));
    attachCustomKeyEventHandler = vi.fn();
    write = vi.fn((data: string | Uint8Array, callback?: () => void) => {
      mockTerminalState.writes.push(data);
      callback?.();
    });
    paste = vi.fn((text: string) => {
      mockTerminalState.pastes.push(text);
    });
    scrollToLine = vi.fn((line: number) => {
      mockTerminalState.scrolledToLines.push(line);
    });
    clear = vi.fn();
    focus = vi.fn();
    hasSelection = vi.fn(() => false);
    getSelection = vi.fn(() => "");
    dispose = vi.fn(() => {
      mockTerminalState.disposeCount += 1;
    });
  }
  return { Terminal: MockTerminal };
});

vi.mock("@xterm/addon-fit", () => {
  class MockFitAddon {
    fit = vi.fn(() => {
      mockTerminalState.fitCount += 1;
    });
    dispose = vi.fn();
  }
  return { FitAddon: MockFitAddon };
});

vi.mock("@xterm/addon-search", () => {
  class MockSearchAddon {
    findNext = vi.fn(() => true);
    findPrevious = vi.fn(() => true);
    dispose = vi.fn();
  }
  return { SearchAddon: MockSearchAddon };
});

vi.mock("@xterm/addon-webgl", () => {
  class MockWebglAddon {
    constructor() {
      // Simulate headless/unsupported WebGL environment to verify graceful fallback
      throw new Error("WebGL2 context unavailable in jsdom");
    }
    onContextLoss = vi.fn();
    dispose = vi.fn();
  }
  return { WebglAddon: MockWebglAddon };
});

const originalResizeObserver = globalThis.ResizeObserver;

afterEach(() => {
  cleanup();
  globalThis.ResizeObserver = originalResizeObserver;
  mockTerminalState.writes = [];
  mockTerminalState.pastes = [];
  mockTerminalState.scrolledToLines = [];
  mockTerminalState.disposeCount = 0;
  mockTerminalState.fitCount = 0;
  mockTerminalState.instances = [];
});

describe("TerminalPane", () => {
  it("renders Smart Resume chip for claude --continue and executes only on click (never auto-executes on mount)", async () => {
    const user = userEvent.setup();
    const onInput = vi.fn();
    const onRunCommand = vi.fn();
    const smartResume: ResumeSuggestion = {
      command: "claude",
      suggested_command: "claude --continue",
      kind: "relaunch",
    };

    render(
      <TerminalPane
        paneId="pane-1"
        sessionId="sess-1"
        cwd="/home/user/project"
        focused={true}
        smartResume={smartResume}
        onInput={onInput}
        onRunCommand={onRunCommand}
      />,
    );

    // Must never auto-execute on mount
    expect(onRunCommand).not.toHaveBeenCalled();
    expect(onInput).not.toHaveBeenCalled();

    // Renders actionable 1-click chip for `claude --continue`
    const resumeButton = screen.getByRole("button", { name: /claude --continue/i });
    expect(resumeButton).toBeTruthy();

    await user.click(resumeButton);
    expect(onRunCommand).toHaveBeenCalledTimes(1);
    expect(onRunCommand).toHaveBeenCalledWith("claude --continue\r");
  });

  it("renders Already running status without relaunch auto-execution when kind is already_running", () => {
    const onRunCommand = vi.fn();
    const smartResume: ResumeSuggestion = {
      command: "antigravity-ide",
      suggested_command: "antigravity-ide",
      kind: "already_running",
    };

    render(
      <TerminalPane
        paneId="pane-2"
        sessionId="sess-1"
        cwd="/home/user/project"
        focused={true}
        smartResume={smartResume}
        onInput={vi.fn()}
        onRunCommand={onRunCommand}
      />,
    );

    expect(screen.getByText(/already running/i)).toBeTruthy();
    expect(onRunCommand).not.toHaveBeenCalled();
  });

  it("renders sanitized restored scrollback as-is and exposes scrollToLine & paste via ref", () => {
    const ref = createRef<TerminalPaneHandle>();

    render(
      <TerminalPane
        ref={ref}
        paneId="pane-3"
        sessionId="sess-1"
        cwd="/tmp"
        focused={true}
        restoredScrollback={"\x1b[32mgreen\x1b[0m plain\x1b[m tail"}
        onInput={vi.fn()}
      />,
    );

    expect(mockTerminalState.writes.length).toBeGreaterThan(0);
    const combined = mockTerminalState.writes.map((w) => String(w)).join("");
    expect(combined).toContain("\x1b[32mgreen\x1b[0m plain\x1b[m tail\r\n");
    expect(combined).not.toContain("Restored session");

    ref.current?.scrollToLine(42);
    expect(mockTerminalState.scrolledToLines).toEqual([42]);

    ref.current?.paste("echo bracketed");
    expect(mockTerminalState.pastes).toEqual(["echo bracketed"]);
  });

  it("skips fit when container is zero-sized and deduplicates identical (cols, rows) resize notifications", () => {
    let resizeCallback: ResizeObserverCallback | null = null;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        resizeCallback = cb;
      }
      observe = vi.fn();
      unobserve = vi.fn();
      disconnect = vi.fn();
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    const onResize = vi.fn();
    const { container } = render(
      <TerminalPane
        paneId="pane-resize"
        sessionId="sess-1"
        cwd="/tmp"
        focused={true}
        onInput={vi.fn()}
        onResize={onResize}
      />,
    );

    // jsdom defaults clientWidth/clientHeight to 0 -> must skip fit & onResize
    expect(mockTerminalState.fitCount).toBe(0);
    expect(onResize).not.toHaveBeenCalled();

    const viewport = container.querySelector(".terminal-pane__viewport") as HTMLDivElement;
    let width = 0;
    let height = 0;
    Object.defineProperty(viewport, "clientWidth", { get: () => width, configurable: true });
    Object.defineProperty(viewport, "clientHeight", { get: () => height, configurable: true });

    // Still zero-sized on observer tick -> still skipped
    act(() => {
      resizeCallback?.([], {} as ResizeObserver);
    });
    expect(mockTerminalState.fitCount).toBe(0);
    expect(onResize).not.toHaveBeenCalled();

    // Now visible with non-zero size -> fits and notifies once
    width = 800;
    height = 400;
    act(() => {
      resizeCallback?.([], {} as ResizeObserver);
    });
    expect(mockTerminalState.fitCount).toBe(1);
    expect(onResize).toHaveBeenCalledTimes(1);
    expect(onResize).toHaveBeenLastCalledWith("pane-resize", 80, 24);

    // Another observer tick with identical (80, 24) -> deduplicated
    act(() => {
      resizeCallback?.([], {} as ResizeObserver);
    });
    expect(mockTerminalState.fitCount).toBe(2);
    expect(onResize).toHaveBeenCalledTimes(1);

    // Dimension change -> notifies with new (cols, rows)
    mockTerminalState.instances[0].cols = 110;
    mockTerminalState.instances[0].rows = 32;
    act(() => {
      resizeCallback?.([], {} as ResizeObserver);
    });
    expect(onResize).toHaveBeenCalledTimes(2);
    expect(onResize).toHaveBeenLastCalledWith("pane-resize", 110, 32);
  });
});

describe("TabBar, SplitContainer, and ConfirmCloseModal", () => {
  it("TabBar hides History/Recently Closed in incognito mode and restores from Recently Closed in normal mode", async () => {
    const user = userEvent.setup();
    const onRestoreClosedEntry = vi.fn();
    const closedEntry: ClosedStackEntry = {
      id: 7,
      kind: "session_batch",
      target_ids: ["s-1", "s-2", "s-3"],
      closed_at: Date.now() - 5000,
      restored_at: null,
    };

    const { rerender } = render(
      <TabBar
        tabs={[{ sessionId: "s-live", title: "TerManager", cwd: "/repo", paneCount: 2 }]}
        activeSessionId="s-live"
        incognito={true}
        closedStack={[closedEntry]}
        onSelectTab={vi.fn()}
        onCloseTab={vi.fn()}
        onNewTab={vi.fn()}
        onOpenHistory={vi.fn()}
        onToggleCommandLog={vi.fn()}
        onToggleSettings={vi.fn()}
        onRestoreClosedEntry={onRestoreClosedEntry}
      />,
    );

    expect(screen.getByText("Anonymous")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /recently closed/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /^history$/i })).toBeNull();

    rerender(
      <TabBar
        tabs={[{ sessionId: "s-live", title: "TerManager", cwd: "/repo", paneCount: 2 }]}
        activeSessionId="s-live"
        incognito={false}
        closedStack={[closedEntry]}
        onSelectTab={vi.fn()}
        onCloseTab={vi.fn()}
        onNewTab={vi.fn()}
        onOpenHistory={vi.fn()}
        onToggleCommandLog={vi.fn()}
        onToggleSettings={vi.fn()}
        onRestoreClosedEntry={onRestoreClosedEntry}
      />,
    );

    await user.click(screen.getByRole("button", { name: /recently closed/i }));
    const item = screen.getByRole("menuitem", { name: /3 tabs closed together/i });
    await user.click(item);
    expect(onRestoreClosedEntry).toHaveBeenCalledWith(closedEntry);
  });

  it("SplitContainer zooms via CSS without unmounting or disposing TerminalPanes", () => {
    const onResizeSplit = vi.fn();
    const onUnzoom = vi.fn();
    const layout: LayoutNode = {
      type: "split",
      direction: "vertical",
      ratio: 0.35,
      first: { type: "leaf", pane_id: "p1" },
      second: { type: "leaf", pane_id: "p2" },
    };

    const renderTerminalPane = (id: string) => (
      <TerminalPane paneId={id} sessionId="sess-1" cwd="/repo" focused={id === "p2"} onInput={vi.fn()} />
    );

    const { container, rerender } = render(
      <SplitContainer
        layout={layout}
        renderPane={renderTerminalPane}
        onResizeSplit={onResizeSplit}
      />,
    );

    expect(mockTerminalState.instances).toHaveLength(2);
    expect(mockTerminalState.disposeCount).toBe(0);

    const separator = screen.getByRole("separator");
    fireEvent.doubleClick(separator);
    expect(onResizeSplit).toHaveBeenCalledWith("p1", "p2", 0.5);

    // Zoom p2: neither p1 nor p2 should be unmounted or disposed
    rerender(
      <SplitContainer
        layout={layout}
        zoomedPaneId="p2"
        renderPane={renderTerminalPane}
        onResizeSplit={onResizeSplit}
        onUnzoom={onUnzoom}
      />,
    );

    expect(mockTerminalState.instances).toHaveLength(2);
    expect(mockTerminalState.disposeCount).toBe(0);

    const p1Leaf = container.querySelector('.split-leaf[data-pane-id="p1"]') as HTMLElement;
    const p2Leaf = container.querySelector('.split-leaf[data-pane-id="p2"]') as HTMLElement;
    expect(p1Leaf).toBeTruthy();
    expect(p2Leaf).toBeTruthy();
    expect(p1Leaf.classList.contains("split-hidden")).toBe(true);
    expect(p1Leaf.hidden).toBe(true);
    expect(p2Leaf.classList.contains("split-hidden")).toBe(false);
    expect(p2Leaf.hidden).toBe(false);

    expect(p2Leaf.style.width).toBe("calc(100% - 0px)");
    expect(p2Leaf.style.height).toBe("calc(100% - 0px)");

    const hiddenDivider = container.querySelector(".split-divider") as HTMLElement;
    expect(hiddenDivider.classList.contains("split-hidden")).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: /unzoom/i }));
    expect(onUnzoom).toHaveBeenCalledTimes(1);

    // Unzoom: still no remounts or disposals
    rerender(
      <SplitContainer
        layout={layout}
        zoomedPaneId={null}
        renderPane={renderTerminalPane}
        onResizeSplit={onResizeSplit}
        onUnzoom={onUnzoom}
      />,
    );
    expect(mockTerminalState.instances).toHaveLength(2);
    expect(mockTerminalState.disposeCount).toBe(0);
    expect(p1Leaf.classList.contains("split-hidden")).toBe(false);
    expect(hiddenDivider.classList.contains("split-hidden")).toBe(false);
  });

  it("SplitContainer keeps active drag ratio across parent re-renders and avoids snap-back on mouseup", () => {
    const onResizeSplit = vi.fn();
    const makeLayout = (ratio: number): LayoutNode => ({
      type: "split",
      direction: "vertical",
      ratio,
      first: { type: "leaf", pane_id: "p1" },
      second: { type: "leaf", pane_id: "p2" },
    });

    const { container, rerender } = render(
      <SplitContainer
        layout={makeLayout(0.35)}
        renderPane={(id) => <div data-testid={`pane-${id}`}>{id}</div>}
        onResizeSplit={onResizeSplit}
      />,
    );

    const splitNode = container.querySelector(".split-container") as HTMLElement;
    vi.spyOn(splitNode, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: 0,
      left: 0,
      top: 0,
      right: 1000,
      bottom: 500,
      width: 1000,
      height: 500,
      toJSON: () => ({}),
    });

    const separator = screen.getByRole("separator");
    fireEvent.mouseDown(separator, { button: 0, clientX: 350, clientY: 200 });
    fireEvent.mouseMove(window, { clientX: 700, clientY: 200 });
    expect(splitNode.getAttribute("data-split-ratio")).toBe("0.700");

    // Parent re-renders with a new object reference mid-drag (same ratio 0.35): must NOT cancel drag
    rerender(
      <SplitContainer
        layout={makeLayout(0.35)}
        renderPane={(id) => <div data-testid={`pane-${id}`}>{id}</div>}
        onResizeSplit={onResizeSplit}
      />,
    );
    expect(splitNode.getAttribute("data-split-ratio")).toBe("0.700");

    // Mouseup commits 0.7 and preserves visual ratio until async parent updates node.ratio
    fireEvent.mouseUp(window);
    expect(onResizeSplit).toHaveBeenCalledTimes(1);
    expect(onResizeSplit).toHaveBeenCalledWith("p1", "p2", 0.7);
    expect(splitNode.getAttribute("data-split-ratio")).toBe("0.700");

    // Parent async RPC completes and updates node.ratio to 0.7
    rerender(
      <SplitContainer
        layout={makeLayout(0.7)}
        renderPane={(id) => <div data-testid={`pane-${id}`}>{id}</div>}
        onResizeSplit={onResizeSplit}
      />,
    );
    expect(splitNode.getAttribute("data-split-ratio")).toBe("0.700");
  });

  it("SplitContainer preserves existing TerminalPane mount without dispose() when splitting and collapsing", () => {
    const leafLayout: LayoutNode = { type: "leaf", pane_id: "p1" };
    const splitLayout: LayoutNode = {
      type: "split",
      direction: "horizontal",
      ratio: 0.5,
      first: { type: "leaf", pane_id: "p1" },
      second: { type: "leaf", pane_id: "p2" },
    };

    const renderTerminalPane = (paneId: string) => (
      <TerminalPane
        sessionId="s1"
        paneId={paneId}
        cwd="/home/kali"
        focused={paneId === "p1"}
        onInput={vi.fn()}
      />
    );

    const { rerender } = render(
      <SplitContainer layout={leafLayout} renderPane={renderTerminalPane} />,
    );
    expect(mockTerminalState.instances).toHaveLength(1);
    expect(mockTerminalState.disposeCount).toBe(0);
    const p1Instance = mockTerminalState.instances[0];

    // Splitting p1 into [p1 / p2] must NOT unmount or dispose p1
    rerender(<SplitContainer layout={splitLayout} renderPane={renderTerminalPane} />);
    expect(mockTerminalState.instances).toHaveLength(2);
    expect(mockTerminalState.disposeCount).toBe(0);
    expect(mockTerminalState.instances[0]).toBe(p1Instance);

    // Collapsing back to p1 disposes only p2 (1 disposal total), keeping p1 alive
    rerender(<SplitContainer layout={leafLayout} renderPane={renderTerminalPane} />);
    expect(mockTerminalState.disposeCount).toBe(1);
  });

  it("TabBar reorders tabs smoothly on left/right pointer drag", () => {
    const onSelectTab = vi.fn();
    const onReorderTabs = vi.fn();

    const { container } = render(
      <TabBar
        tabs={[
          { sessionId: "s1", title: "tab-one", paneCount: 1 },
          { sessionId: "s2", title: "tab-two", paneCount: 1 },
          { sessionId: "s3", title: "tab-three", paneCount: 1 },
        ]}
        activeSessionId="s1"
        incognito={false}
        onSelectTab={onSelectTab}
        onCloseTab={vi.fn()}
        onReorderTabs={onReorderTabs}
        onNewTab={vi.fn()}
        onOpenHistory={vi.fn()}
        onToggleCommandLog={vi.fn()}
        onToggleSettings={vi.fn()}
      />,
    );

    const tab1 = container.querySelector('[data-session-id="s1"]') as HTMLElement;
    const tab2 = container.querySelector('[data-session-id="s2"]') as HTMLElement;
    const tab3 = container.querySelector('[data-session-id="s3"]') as HTMLElement;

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
    vi.spyOn(tab3, "getBoundingClientRect").mockReturnValue(mockRect(200));

    fireEvent.mouseDown(tab1, { button: 0, clientX: 40 });
    fireEvent.mouseMove(window, { clientX: 170 });
    // Dragged tab tracks cursor pixel-by-pixel while displaced sibling glides smoothly out of the way
    expect(tab1.style.transform).toBe("translate3d(130px, 0, 0)");
    expect(tab2.style.transform).toBe("translate3d(-100px, 0, 0)");
    expect(tab3.style.transform).toBe("translate3d(0px, 0, 0)");

    fireEvent.mouseUp(window);
    expect(onReorderTabs).toHaveBeenCalledWith(0, 1);
    fireEvent.click(tab1);
    expect(onSelectTab).not.toHaveBeenCalled();
  });

  it("ConfirmCloseModal shows active commands and wires Confirm / Cancel", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    const onCancel = vi.fn();

    render(
      <ConfirmCloseModal
        open={true}
        activeSessionCount={2}
        activeCommands={["claude", "npm run dev"]}
        onConfirm={onConfirm}
        onCancel={onCancel}
      />,
    );

    expect(screen.getByText(/close 2 active sessions/i)).toBeTruthy();
    expect(screen.getByText("claude")).toBeTruthy();
    expect(screen.getByText("npm run dev")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: /close & save/i }));
    expect(onConfirm).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: /cancel/i }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("sanitizeRestoredScrollback strips terminal query sequences and alt-screen toggles while preserving ANSI colors", () => {
    const dirty =
      "\x1b]11;?\x07\x1b[>c\x1b[c\x1b[?2026$p\x1b[?2027$p\x1b[?1049h\x1b[32mhello\x1b[0m\x1b[?1049l\x1bP+q544e\x1b\\";
    expect(sanitizeRestoredScrollback(dirty)).toBe("\x1b[32mhello\x1b[0m");
  });

  it("trimTrailingEmptyPrompt strips trailing unexecuted prompt and invisible Fish setup prefixes", () => {
    const withOutput =
      "\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07Cargo.toml\r\n\x1b]133;D;0\x07\x1b]7;file://kali/home/dev\x07\x1b[30m\x1b(B\x1b[m\r\x1b]133;A\x07$ \x1b]133;B\x07(base)";
    expect(trimTrailingEmptyPrompt(withOutput)).toBe(
      "\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07Cargo.toml",
    );

    const onlyFishPrompt =
      "\x1b[?2004h\x1b]7;file://kali/home/dev\x07\x1b]0;fish /home/kali\x07\x1b[30m\x1b(B\x1b[m\r\x1b]133;A\x07dev@kali ~> \x1b]133;B\x07(base)";
    expect(trimTrailingEmptyPrompt(onlyFishPrompt)).toBe("");

    const withFishProbe =
      "\x1b]133;A\x07kali> \x1b]133;B\x07ls\r\n\x1b]133;C\x07Cargo.toml\r\n\x1b]133;D;0\x07\x1b[2m⏎\x1b(B\x1b[m      \r⏎ \r\x1b[K\x1b]7;file://kali/home/dev\x07\x1b]133;A\x07kali> \x1b]133;B\x07(base)";
    expect(trimTrailingEmptyPrompt(withFishProbe)).toBe(
      "\x1b]133;A\x07kali> \x1b]133;B\x07ls\r\n\x1b]133;C\x07Cargo.toml",
    );
  });

  it("queues live PTY data behind deferred restored scrollback on hidden tabs until fitted", () => {
    let resizeCallback: ResizeObserverCallback | null = null;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        resizeCallback = cb;
      }
      observe = vi.fn();
      unobserve = vi.fn();
      disconnect = vi.fn();
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    const listenerHolder: { current: ((bytes: Uint8Array) => void) | null } = { current: null };
    const subscribePtyData = vi.fn((_paneId: string, cb: (bytes: Uint8Array) => void) => {
      listenerHolder.current = cb;
      return () => {
        listenerHolder.current = null;
      };
    });

    const { container } = render(
      <div className="app-workspace__session--hidden">
        <TerminalPane
          paneId="pane-hidden"
          sessionId="sess-hidden"
          cwd="/home/kali"
          focused={false}
          restoredScrollback={"old-output"}
          onInput={vi.fn()}
          subscribePtyData={subscribePtyData}
        />
      </div>,
    );

    // Tab is hidden (clientWidth=0): restored scrollback is deferred, and live prompt must wait behind it.
    expect(mockTerminalState.writes).toHaveLength(0);
    listenerHolder.current?.(new TextEncoder().encode("LIVE_PROMPT> "));
    expect(mockTerminalState.writes).toHaveLength(0);

    // User switches to the tab -> container gains dimensions -> ResizeObserver fires fitAndNotify().
    const viewport = container.querySelector(".terminal-pane__viewport") as HTMLDivElement;
    Object.defineProperty(viewport, "clientWidth", { get: () => 900, configurable: true });
    Object.defineProperty(viewport, "clientHeight", { get: () => 500, configurable: true });
    act(() => {
      resizeCallback?.([], {} as ResizeObserver);
    });

    // Restored scrollback MUST land before the live PTY prompt.
    const written = mockTerminalState.writes.map((w) =>
      typeof w === "string" ? w : new TextDecoder().decode(w),
    );
    expect(written).toEqual(["old-output\r\n", "LIVE_PROMPT> "]);
  });

  it("shouldUseWebglRenderer disables WebGL on macOS WKWebView and transparent windows while keeping it on opaque Linux/Windows", () => {
    // Issue #6: macOS WKWebView silently renders blank black canvases with WebglAddon.
    expect(
      shouldUseWebglRenderer(
        100,
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
        "MacIntel",
      ),
    ).toBe(false);
    expect(shouldUseWebglRenderer(100, "", "MacARM64")).toBe(false);
    // Transparent windows must use DOM renderer for alpha translucency on all OSes.
    expect(shouldUseWebglRenderer(95, "Mozilla/5.0 (X11; Linux x86_64)", "Linux x86_64")).toBe(
      false,
    );
    // Opaque Linux and Windows retain WebGL acceleration.
    expect(shouldUseWebglRenderer(100, "Mozilla/5.0 (X11; Linux x86_64)", "Linux x86_64")).toBe(
      true,
    );
    expect(shouldUseWebglRenderer(100, "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", "Win32")).toBe(
      true,
    );
  });

  it("extractHttpUrls detects http/https links, strips trailing punctuation, and preserves balanced parens", () => {
    const line =
      "Docs at (https://en.wikipedia.org/wiki/Rust_(programming_language)), dev http://localhost:5173/app.";
    const found = extractHttpUrls(line);
    expect(found.map((m) => m.url)).toEqual([
      "https://en.wikipedia.org/wiki/Rust_(programming_language)",
      "http://localhost:5173/app",
    ]);

    expect(isSafeHttpUrl("https://example.com/a")).toBe(true);
    expect(isSafeHttpUrl("http://localhost:3000")).toBe(true);
    expect(isSafeHttpUrl("file:///etc/passwd")).toBe(false);
    expect(isSafeHttpUrl("javascript:alert(1)")).toBe(false);
  });
});
