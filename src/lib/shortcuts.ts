import type { KeymapPreset } from "./ipc";

export type FocusDirection = "left" | "right" | "up" | "down";

export interface ShortcutKeyEvent {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
}

export type ShortcutAction =
  | { type: "NewTab" }
  | { type: "ClosePane" }
  | { type: "SplitVertical" }
  | { type: "SplitHorizontal" }
  | { type: "FocusPaneDirection"; direction: FocusDirection }
  | { type: "ToggleZoomPane" }
  | { type: "NewWindow" }
  | { type: "NewAnonymousWindow" }
  | { type: "UndoClose" }
  | { type: "OpenHistory" }
  | { type: "OpenSettings" }
  | { type: "ToggleCommandLog" }
  | { type: "NextTab" }
  | { type: "PrevTab" }
  | { type: "SwitchTabIndex"; index: number }
  | { type: "Copy" }
  | { type: "Paste" }
  | { type: "FindInPane" }
  | { type: "ZoomIn" }
  | { type: "ZoomOut" }
  | { type: "ZoomReset" }
  | { type: "PtySequence"; data: string };

const ARROW_TO_DIRECTION: Record<string, FocusDirection> = {
  ArrowLeft: "left",
  ArrowRight: "right",
  ArrowUp: "up",
  ArrowDown: "down",
};

export function detectIsMac(): boolean {
  if (typeof navigator === "undefined") {
    return false;
  }
  const platform = navigator.platform ?? "";
  const userAgent = navigator.userAgent ?? "";
  return /mac|iphone|ipad|ipod/i.test(platform) || /mac os x/i.test(userAgent);
}

/**
 * Resolve a DOM keyboard event to a Termon ShortcutAction, or `null` to let the
 * event pass through to xterm.js / the running shell.
 */
export function resolveShortcut(
  e: KeyboardEvent | ShortcutKeyEvent,
  preset: KeymapPreset,
  altScreen: boolean,
  altPassthrough: boolean,
  hasSelection: boolean,
  isMac: boolean = detectIsMac(),
): ShortcutAction | null {
  const key = e.key;
  const lower = key.toLowerCase();
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;

  // 1. Always-active Ctrl+Shift+C / Ctrl+Shift+V copy & paste
  if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey) {
    if (lower === "c") {
      return { type: "Copy" };
    }
    if (lower === "v") {
      return { type: "Paste" };
    }
  }

  // 2. Modern word editing (VS Code / OS standard)
  // Linux/Win: Ctrl+Backspace / Ctrl+Delete / Ctrl+Left / Ctrl+Right
  // macOS:     Alt+Backspace  / Alt+Delete  / Alt+Left  / Alt+Right
  const wordEditMod = isMac
    ? e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey
    : e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey;

  if (wordEditMod) {
    if (key === "Backspace") {
      return { type: "PtySequence", data: "\x17" };
    }
    if (key === "Delete") {
      return { type: "PtySequence", data: "\x1bd" };
    }
    if (key === "ArrowLeft") {
      return { type: "PtySequence", data: "\x1b[1;5D" };
    }
    if (key === "ArrowRight") {
      return { type: "PtySequence", data: "\x1b[1;5C" };
    }
  }

  // 3. Directional pane focus navigation
  // Linux/Win: Alt+Arrow
  // macOS:     Cmd+Alt+Arrow (all directions) or Alt+Up/Down (Alt+Left/Right is word jump on macOS)
  const arrowDir = ARROW_TO_DIRECTION[key];
  if (arrowDir) {
    if (!isMac && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
      return { type: "FocusPaneDirection", direction: arrowDir };
    }
    if (isMac && e.altKey && !e.ctrlKey && !e.shiftKey) {
      if (e.metaKey || arrowDir === "up" || arrowDir === "down") {
        return { type: "FocusPaneDirection", direction: arrowDir };
      }
    }
  }

  // 4. Tab cycling: Ctrl+Tab / Ctrl+Shift+Tab
  if (e.ctrlKey && !e.altKey && !e.metaKey && key === "Tab") {
    return e.shiftKey ? { type: "PrevTab" } : { type: "NextTab" };
  }

  // 4b. Mod+, opens Settings tab (works in both Browser and Classic Terminal presets)
  if (mod && !e.altKey && !e.shiftKey && key === ",") {
    if (!(altScreen && altPassthrough && !isMac)) {
      return { type: "OpenSettings" };
    }
  }

  // 4c. Terminal font zoom: Mod++ / Mod+= (zoom in), Mod+- (zoom out), Mod+0 (reset)
  if (mod && !e.altKey) {
    if (key === "+" || key === "=") {
      return { type: "ZoomIn" };
    }
    if (key === "-" || key === "_") {
      return { type: "ZoomOut" };
    }
    if (!e.shiftKey && key === "0") {
      return { type: "ZoomReset" };
    }
  }

  // 5. Mod+Shift+<letter> shortcuts (always handled, including under altScreen + altPassthrough)
  if (mod && e.shiftKey && !e.altKey) {
    switch (lower) {
      case "t":
        return { type: "UndoClose" };
      case "n":
        return { type: "NewAnonymousWindow" };
      case "e":
        return { type: "SplitVertical" };
      case "o":
        return { type: "SplitHorizontal" };
      case "l":
        return { type: "ToggleCommandLog" };
      case "x":
        return { type: "ToggleZoomPane" };
      case "f":
        return { type: "FindInPane" };
      default:
        break;
    }
  }

  // 6. Platform Copy / Interrupt / Paste
  if (isMac) {
    if (e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey) {
      if (lower === "c") {
        return { type: "Copy" };
      }
      if (lower === "v") {
        return { type: "Paste" };
      }
    }
    if (e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && lower === "c") {
      return { type: "PtySequence", data: "\x03" };
    }
  } else if (e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
    if (lower === "c") {
      return hasSelection ? { type: "Copy" } : { type: "PtySequence", data: "\x03" };
    }
    if (lower === "v") {
      if (altScreen && altPassthrough) {
        return null;
      }
      return { type: "Paste" };
    }
  }

  // 7. Plain Mod+1..9 tab switching
  if (mod && !e.altKey && !e.shiftKey && key >= "1" && key <= "9") {
    return { type: "SwitchTabIndex", index: Number(key) - 1 };
  }

  // 8. Plain Mod+<letter> browser-style shortcuts
  if (mod && !e.shiftKey && !e.altKey) {
    // Optional config.toml alternate-screen pass-through lets full-screen TUIs receive Ctrl+W/T/H
    if (altScreen && altPassthrough && !isMac) {
      return null;
    }

    switch (lower) {
      case "t":
        return { type: "NewTab" };
      case "w":
        return { type: "ClosePane" };
      case "n":
        return { type: "NewWindow" };
      case "h":
        return { type: "OpenHistory" };
      case "y":
        return isMac ? { type: "OpenHistory" } : null;
      default:
        return null;
    }
  }

  // Keep `preset` referenced for signature compatibility with callers reading config.toml
  void preset;
  return null;
}
