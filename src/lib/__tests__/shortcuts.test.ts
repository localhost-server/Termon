import { describe, expect, it } from "vitest";
import { resolveShortcut, type ShortcutKeyEvent } from "../shortcuts";

function makeKeyEvent(overrides: Partial<ShortcutKeyEvent> & { key: string }): ShortcutKeyEvent {
  return {
    key: overrides.key,
    ctrlKey: overrides.ctrlKey ?? false,
    metaKey: overrides.metaKey ?? false,
    shiftKey: overrides.shiftKey ?? false,
    altKey: overrides.altKey ?? false,
  };
}

describe("resolveShortcut", () => {
  describe("Browser preset on Linux/Windows (isMac = false)", () => {
    it("maps browser tab, window, split, history, and sidebar shortcuts", () => {
      expect(
        resolveShortcut(makeKeyEvent({ key: "t", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "NewTab" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "w", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "ClosePane" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "n", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "NewWindow" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "N", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "NewAnonymousWindow" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "T", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "UndoClose" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "h", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "OpenHistory" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "E", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "SplitVertical" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "O", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "SplitHorizontal" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "L", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "ToggleCommandLog" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "X", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "ToggleZoomPane" });
    });

    it("maps modern word editing and smart Ctrl+C / Ctrl+V", () => {
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "Backspace", ctrlKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "PtySequence", data: "\x17" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "Delete", ctrlKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "PtySequence", data: "\x1bd" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "ArrowLeft", ctrlKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "PtySequence", data: "\x1b[1;5D" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "ArrowRight", ctrlKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "PtySequence", data: "\x1b[1;5C" });

      // Smart Ctrl+C: Copy when text is selected, SIGINT (\x03) when nothing is selected
      expect(
        resolveShortcut(makeKeyEvent({ key: "c", ctrlKey: true }), "browser", false, false, true, false),
      ).toEqual({ type: "Copy" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "c", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "PtySequence", data: "\x03" });

      // Ctrl+Shift+C always copies even without selection check
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "C", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "Copy" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "v", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "Paste" });
    });

    it("maps Alt+Arrow to directional pane focus and Ctrl+Tab / Ctrl+1..9 to tab switching", () => {
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "ArrowLeft", altKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "FocusPaneDirection", direction: "left" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "ArrowDown", altKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "FocusPaneDirection", direction: "down" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "Tab", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "NextTab" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "Tab", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "PrevTab" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "3", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "SwitchTabIndex", index: 2 });
    });
  });

  describe("Browser preset on macOS (isMac = true)", () => {
    it("uses Cmd as Mod, supports Cmd+Y for History, Cmd+C for Copy, and Alt for word editing", () => {
      expect(
        resolveShortcut(makeKeyEvent({ key: "t", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "NewTab" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "w", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "ClosePane" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "n", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "NewWindow" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "N", metaKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "NewAnonymousWindow" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "T", metaKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "UndoClose" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "h", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "OpenHistory" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "y", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "OpenHistory" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "E", metaKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "SplitVertical" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "O", metaKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "SplitHorizontal" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "L", metaKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "ToggleCommandLog" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "Backspace", altKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "PtySequence", data: "\x17" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "Delete", altKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "PtySequence", data: "\x1bd" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "ArrowLeft", altKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "PtySequence", data: "\x1b[1;5D" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "ArrowRight", altKey: true }),
          "browser",
          false,
          false,
          false,
          true,
        ),
      ).toEqual({ type: "PtySequence", data: "\x1b[1;5C" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "c", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "Copy" });

      expect(
        resolveShortcut(makeKeyEvent({ key: "c", ctrlKey: true }), "browser", false, false, true, true),
      ).toEqual({ type: "PtySequence", data: "\x03" });
    });
  });

  describe("Unified keymap consistency", () => {
    it("uses one consistent browser-style keymap regardless of legacy keymap_preset config value", () => {
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "t", ctrlKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "NewTab" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "w", ctrlKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "ClosePane" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "h", ctrlKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "OpenHistory" });

      // Redundant Ctrl+Shift+W, Ctrl+Shift+H, and Ctrl+Alt+T are not bound
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "W", ctrlKey: true, shiftKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toBeNull();

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "H", ctrlKey: true, shiftKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toBeNull();

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "t", ctrlKey: true, altKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toBeNull();

      // Ctrl+Shift+T remains UndoClose
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "T", ctrlKey: true, shiftKey: true }),
          "classic_terminal",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "UndoClose" });
    });
  });

  describe("Alternate-screen pass-through", () => {
    it("passes Ctrl+W through when altScreen && altPassthrough while keeping Mod+Shift+T handled", () => {
      expect(
        resolveShortcut(makeKeyEvent({ key: "w", ctrlKey: true }), "browser", true, true, false, false),
      ).toBeNull();

      expect(
        resolveShortcut(makeKeyEvent({ key: "t", ctrlKey: true }), "browser", true, true, false, false),
      ).toBeNull();

      expect(
        resolveShortcut(makeKeyEvent({ key: "n", ctrlKey: true }), "browser", true, true, false, false),
      ).toBeNull();

      expect(
        resolveShortcut(makeKeyEvent({ key: "h", ctrlKey: true }), "browser", true, true, false, false),
      ).toBeNull();

      // Mod+Shift+T stays handled even in altScreen + altPassthrough
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "T", ctrlKey: true, shiftKey: true }),
          "browser",
          true,
          true,
          false,
          false,
        ),
      ).toEqual({ type: "UndoClose" });

      expect(
        resolveShortcut(
          makeKeyEvent({ key: "T", metaKey: true, shiftKey: true }),
          "browser",
          true,
          true,
          false,
          true,
        ),
      ).toEqual({ type: "UndoClose" });

      // When altPassthrough is false, Browser mode still handles Ctrl+W in altScreen
      expect(
        resolveShortcut(makeKeyEvent({ key: "w", ctrlKey: true }), "browser", true, false, false, false),
      ).toEqual({ type: "ClosePane" });
    });
  });

  describe("Terminal text zoom shortcuts", () => {
    it("resolves Ctrl++ / Ctrl+=, Ctrl+-, and Ctrl+0 on Linux/Windows", () => {
      expect(
        resolveShortcut(makeKeyEvent({ key: "=", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "ZoomIn" });
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "+", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "ZoomIn" });
      expect(
        resolveShortcut(makeKeyEvent({ key: "+", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "ZoomIn" });
      expect(
        resolveShortcut(makeKeyEvent({ key: "-", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "ZoomOut" });
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "_", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toEqual({ type: "ZoomOut" });
      expect(
        resolveShortcut(makeKeyEvent({ key: "0", ctrlKey: true }), "browser", false, false, false, false),
      ).toEqual({ type: "ZoomReset" });
      expect(
        resolveShortcut(
          makeKeyEvent({ key: "0", ctrlKey: true, shiftKey: true }),
          "browser",
          false,
          false,
          false,
          false,
        ),
      ).toBeNull();
    });

    it("resolves Cmd++ / Cmd+=, Cmd+-, and Cmd+0 on macOS", () => {
      expect(
        resolveShortcut(makeKeyEvent({ key: "=", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "ZoomIn" });
      expect(
        resolveShortcut(makeKeyEvent({ key: "-", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "ZoomOut" });
      expect(
        resolveShortcut(makeKeyEvent({ key: "0", metaKey: true }), "browser", false, false, false, true),
      ).toEqual({ type: "ZoomReset" });
    });
  });
});
