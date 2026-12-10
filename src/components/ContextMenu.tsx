import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { KeymapPreset, SplitDirection } from "../lib/ipc";
import { detectIsMac } from "../lib/shortcuts";

const MENU_VIEWPORT_MARGIN = 8;
const FALLBACK_MENU_WIDTH = 264;
const FALLBACK_MENU_HEIGHT = 440;

export interface ContextMenuProps {
  open: boolean;
  x: number;
  y: number;
  hasSelection: boolean;
  isZoomed?: boolean;
  commandLogOpen?: boolean;
  incognito?: boolean;
  keymapPreset?: KeymapPreset;
  isMac?: boolean;
  onClose: () => void;
  onCopy: () => void;
  onPaste: () => void;
  onSplit: (direction: SplitDirection) => void;
  onToggleZoom: () => void;
  onClosePane: () => void;
  onClear: () => void;
  onFindInPane: () => void;
  onOpenFolder: () => void;
  onCopyPath: () => void;
  onToggleCommandLog: () => void;
  onOpenHistory: () => void;
  onInspectPaneHistory: () => void;
  onNewTab: () => void;
  onNewWindow: () => void;
  onNewAnonymousWindow: () => void;
  onOpenPreferences: () => void;
}

/**
 * Returns `false` when `Shift+Right-Click` is held so mouse-aware TUIs
 * (`vim`, `tmux`, `htop`) receive the native mouse event without opening Termon's menu.
 */
export function shouldOpenContextMenu(e: Pick<MouseEvent, "shiftKey">): boolean {
  return !e.shiftKey;
}

/**
 * Clamps floating context menu coordinates inside the current viewport.
 */
export function clampMenuPosition(
  x: number,
  y: number,
  menuWidth: number,
  menuHeight: number,
  viewportWidth: number,
  viewportHeight: number,
  margin: number = MENU_VIEWPORT_MARGIN,
): { left: number; top: number } {
  const maxLeft = Math.max(margin, viewportWidth - menuWidth - margin);
  const maxTop = Math.max(margin, viewportHeight - menuHeight - margin);
  const left = Math.min(Math.max(margin, x), maxLeft);
  const top = Math.min(Math.max(margin, y), maxTop);
  return { left: Math.round(left), top: Math.round(top) };
}

interface MenuActionItem {
  type: "item";
  id: string;
  label: string;
  shortcut?: string;
  disabled?: boolean;
  danger?: boolean;
  checked?: boolean;
  onSelect: () => void;
}

interface MenuSeparatorItem {
  type: "separator";
  id: string;
}

type MenuEntry = MenuActionItem | MenuSeparatorItem;

function getViewportSize(): { width: number; height: number } {
  if (typeof window === "undefined") {
    return { width: 1024, height: 768 };
  }
  return {
    width: window.innerWidth || 1024,
    height: window.innerHeight || 768,
  };
}

export function ContextMenu({
  open,
  x,
  y,
  hasSelection,
  isZoomed = false,
  commandLogOpen = false,
  incognito = false,
  keymapPreset = "browser",
  isMac = detectIsMac(),
  onClose,
  onCopy,
  onPaste,
  onSplit,
  onToggleZoom,
  onClosePane,
  onClear,
  onFindInPane,
  onOpenFolder,
  onCopyPath,
  onToggleCommandLog,
  onOpenHistory,
  onInspectPaneHistory,
  onNewTab,
  onNewWindow,
  onNewAnonymousWindow,
  onOpenPreferences,
}: ContextMenuProps) {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [position, setPosition] = useState<{ left: number; top: number }>(() => {
    const vp = getViewportSize();
    return clampMenuPosition(x, y, FALLBACK_MENU_WIDTH, FALLBACK_MENU_HEIGHT, vp.width, vp.height);
  });

  useLayoutEffect(() => {
    if (!open) return;
    const vp = getViewportSize();
    const rect = menuRef.current?.getBoundingClientRect();
    const width = rect && rect.width > 0 ? rect.width : FALLBACK_MENU_WIDTH;
    const height = rect && rect.height > 0 ? rect.height : FALLBACK_MENU_HEIGHT;
    setPosition(clampMenuPosition(x, y, width, height, vp.width, vp.height));
  }, [open, x, y]);

  useEffect(() => {
    if (!open) return;

    const handleOutsideMouseDown = (event: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(event.target as Node)) {
        onClose();
      }
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
        return;
      }

      if (
        event.key === "ArrowDown" ||
        event.key === "ArrowUp" ||
        event.key === "Home" ||
        event.key === "End"
      ) {
        event.preventDefault();
        event.stopPropagation();
        const menuEl = menuRef.current;
        if (!menuEl) return;
        const enabledItems = Array.from(
          menuEl.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)'),
        );
        if (enabledItems.length === 0) return;

        const activeIdx = enabledItems.indexOf(document.activeElement as HTMLButtonElement);
        let nextIdx = 0;
        if (event.key === "ArrowDown") {
          nextIdx = activeIdx >= 0 ? (activeIdx + 1) % enabledItems.length : 0;
        } else if (event.key === "ArrowUp") {
          nextIdx =
            activeIdx >= 0
              ? (activeIdx - 1 + enabledItems.length) % enabledItems.length
              : enabledItems.length - 1;
        } else if (event.key === "End") {
          nextIdx = enabledItems.length - 1;
        }
        enabledItems[nextIdx]?.focus();
      }
    };

    const handleWindowBlur = () => {
      onClose();
    };

    window.addEventListener("mousedown", handleOutsideMouseDown, true);
    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("blur", handleWindowBlur);

    return () => {
      window.removeEventListener("mousedown", handleOutsideMouseDown, true);
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("blur", handleWindowBlur);
    };
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  void keymapPreset;

  const entries: MenuEntry[] = [
    {
      type: "item",
      id: "copy",
      label: "Copy",
      shortcut: isMac ? "⌘C" : "Ctrl+Shift+C",
      disabled: !hasSelection,
      onSelect: onCopy,
    },
    {
      type: "item",
      id: "paste",
      label: "Paste",
      shortcut: isMac ? "⌘V" : "Ctrl+Shift+V",
      onSelect: onPaste,
    },
    { type: "separator", id: "sep-clipboard" },
    {
      type: "item",
      id: "split-vertical",
      label: "Split Vertically (Left / Right)",
      shortcut: isMac ? "⌘⇧E" : "Ctrl+Shift+E",
      onSelect: () => onSplit("vertical"),
    },
    {
      type: "item",
      id: "split-horizontal",
      label: "Split Horizontally (Top / Bottom)",
      shortcut: isMac ? "⌘⇧O" : "Ctrl+Shift+O",
      onSelect: () => onSplit("horizontal"),
    },
    {
      type: "item",
      id: "toggle-zoom",
      label: isZoomed ? "Unzoom Pane" : "Zoom / Unzoom Pane",
      shortcut: isMac ? "⌘⇧X" : "Ctrl+Shift+X",
      onSelect: onToggleZoom,
    },
    {
      type: "item",
      id: "close-pane",
      label: "Close Pane",
      shortcut: isMac ? "⌘W" : "Ctrl+W",
      danger: true,
      onSelect: onClosePane,
    },
    { type: "separator", id: "sep-panes" },
    {
      type: "item",
      id: "clear-scrollback",
      label: "Clear Scrollback",
      onSelect: onClear,
    },
    {
      type: "item",
      id: "find-in-pane",
      label: "Find in Pane",
      shortcut: isMac ? "⌘⇧F" : "Ctrl+Shift+F",
      onSelect: onFindInPane,
    },
    { type: "separator", id: "sep-terminal" },
    {
      type: "item",
      id: "open-folder",
      label: "Open Folder in File Manager",
      onSelect: onOpenFolder,
    },
    {
      type: "item",
      id: "copy-path",
      label: "Copy Current Path",
      onSelect: onCopyPath,
    },
    { type: "separator", id: "sep-folder" },
    {
      type: "item",
      id: "toggle-command-log",
      label: "Toggle Command Log",
      shortcut: isMac ? "⌘⇧L" : "Ctrl+Shift+L",
      checked: commandLogOpen,
      onSelect: onToggleCommandLog,
    },
    ...(!incognito
      ? [
          {
            type: "item" as const,
            id: "open-history",
            label: "Open History",
            shortcut: isMac ? "⌘H" : "Ctrl+H",
            onSelect: onOpenHistory,
          },
          {
            type: "item" as const,
            id: "inspect-pane-history",
            label: "Inspect Pane History",
            onSelect: onInspectPaneHistory,
          },
        ]
      : []),
    { type: "separator", id: "sep-history" },
    {
      type: "item",
      id: "new-tab",
      label: "New Tab",
      shortcut: isMac ? "⌘T" : "Ctrl+T",
      onSelect: onNewTab,
    },
    {
      type: "item",
      id: "new-window",
      label: "New Window",
      shortcut: isMac ? "⌘N" : "Ctrl+N",
      onSelect: onNewWindow,
    },
    {
      type: "item",
      id: "new-anonymous-window",
      label: "New Anonymous Window",
      shortcut: isMac ? "⌘⇧N" : "Ctrl+Shift+N",
      onSelect: onNewAnonymousWindow,
    },
    {
      type: "item",
      id: "preferences",
      label: "Preferences",
      onSelect: onOpenPreferences,
    },
  ];

  const handleItemClick = (item: MenuActionItem) => {
    if (item.disabled) return;
    item.onSelect();
    onClose();
  };

  return (
    <div
      ref={menuRef}
      className="context-menu"
      role="menu"
      aria-label="Terminal context menu"
      style={{ left: `${position.left}px`, top: `${position.top}px` }}
      onContextMenu={(e) => e.preventDefault()}
    >
      {entries.map((entry) => {
        if (entry.type === "separator") {
          return <div key={entry.id} className="context-menu__separator" role="separator" />;
        }

        return (
          <button
            key={entry.id}
            type="button"
            role="menuitem"
            className={`context-menu__item${entry.danger ? " context-menu__item--danger" : ""}`}
            disabled={entry.disabled}
            aria-keyshortcuts={entry.shortcut}
            onClick={() => handleItemClick(entry)}
          >
            <span className="context-menu__label-wrap">
              <span className="context-menu__check" aria-hidden="true">
                {entry.checked ? "✓" : ""}
              </span>
              <span className="context-menu__label">{entry.label}</span>
            </span>
            {entry.shortcut && (
              <span className="context-menu__shortcut" aria-hidden="true">
                {entry.shortcut}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}
