import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type {
  ClosedStackEntry,
  CrossWindowDropResult,
  TabDropHoverTarget,
  WindowInfo,
} from "../lib/ipc";
import { detectIsMac } from "../lib/shortcuts";

export const HISTORY_TAB_ID = "__termon_history__" as const;
export const SETTINGS_TAB_ID = "__termon_settings__" as const;

export type TabKind = "session" | "history" | "settings";

export interface TabItem {
  sessionId: string;
  title: string;
  kind?: TabKind;
  cwd?: string;
  paneCount: number;
  hasActiveProcess?: boolean;
  incognito?: boolean;
}

export interface TabBarProps {
  tabs: TabItem[];
  activeSessionId: string | null;
  incognito: boolean;
  historyTabOpen?: boolean;
  historyTabActive?: boolean;
  settingsTabOpen?: boolean;
  settingsTabActive?: boolean;
  commandLogOpen?: boolean;
  closedStack?: ClosedStackEntry[];
  onSelectTab: (sessionId: string) => void;
  onCloseTab: (sessionId: string) => void;
  onReorderTabs?: (fromIndex: number, toIndex: number) => void;
  onNewTab: () => void;
  onSelectHistoryTab?: () => void;
  onCloseHistoryTab?: () => void;
  onOpenHistory: () => void;
  onSelectSettingsTab?: () => void;
  onCloseSettingsTab?: () => void;
  onToggleCommandLog: () => void;
  onToggleSettings: () => void;
  onRestoreClosedEntry?: (entry: ClosedStackEntry) => void;
  onUndoClose?: () => void;
  onListTransferTargets?: () => Promise<WindowInfo[]>;
  onMoveTabToWindow?: (sessionId: string, targetWindowLabel: string) => void;
  onDetachTabToNewWindow?: (sessionId: string) => void;
  onMergeAllWindows?: () => void;
  onUpdateTabDragHover?: (
    tabTitle: string,
    clientX: number,
    clientY: number,
  ) => Promise<TabDropHoverTarget | null>;
  onClearTabDragHover?: () => void;
  onCompleteCrossWindowTabDrag?: (
    sessionId: string,
    canDetachNewWindow: boolean,
    clientX: number,
    clientY: number,
  ) => Promise<CrossWindowDropResult>;
  externalDropPreview?: { active: boolean; tabTitle: string | null } | null;
}

function formatClosedEntryLabel(entry: ClosedStackEntry): string {
  if (entry.kind === "pane") {
    return "Closed split pane";
  }
  const count = entry.target_ids.length;
  if (count <= 1) {
    return "1 closed tab";
  }
  return `${count} tabs closed together`;
}

function formatRelativeTime(timestampMs: number): string {
  const diffSec = Math.max(0, Math.floor((Date.now() - timestampMs) / 1000));
  if (diffSec < 60) return `${diffSec}s ago`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  return `${Math.floor(diffHr / 24)}d ago`;
}

interface TabDragState {
  sessionId: string;
  fromIndex: number;
  targetIndex: number;
  slotDelta: number;
  willDetach: boolean;
  mergeTarget: TabDropHoverTarget | null;
  pointerX: number;
  pointerY: number;
}

interface TabContextMenuState {
  sessionId: string;
  title: string;
  x: number;
  y: number;
}

const DETACH_VERTICAL_THRESHOLD_PX = 56;
const DETACH_CANCEL_VERTICAL_PX = 42;

interface TabSlotSnapshot {
  sessionId: string;
  left: number;
  width: number;
  midX: number;
}

export function TabBar({
  tabs,
  activeSessionId,
  incognito,
  historyTabOpen = false,
  historyTabActive = false,
  settingsTabOpen = false,
  settingsTabActive = false,
  commandLogOpen = false,
  closedStack = [],
  onSelectTab,
  onCloseTab,
  onReorderTabs,
  onNewTab,
  onSelectHistoryTab,
  onCloseHistoryTab,
  onOpenHistory,
  onSelectSettingsTab,
  onCloseSettingsTab,
  onToggleCommandLog,
  onToggleSettings,
  onRestoreClosedEntry,
  onUndoClose,
  onListTransferTargets,
  onMoveTabToWindow,
  onDetachTabToNewWindow,
  onMergeAllWindows,
  onUpdateTabDragHover,
  onClearTabDragHover,
  onCompleteCrossWindowTabDrag,
  externalDropPreview = null,
}: TabBarProps) {
  const isMac = detectIsMac();
  const [closedMenuOpen, setClosedMenuOpen] = useState(false);
  const [dragState, setDragState] = useState<TabDragState | null>(null);
  const [tabContextMenu, setTabContextMenu] = useState<TabContextMenuState | null>(null);
  const [transferTargets, setTransferTargets] = useState<WindowInfo[]>([]);
  const [loadingTargets, setLoadingTargets] = useState(false);
  const closedMenuRef = useRef<HTMLDivElement | null>(null);
  const tabContextMenuRef = useRef<HTMLDivElement | null>(null);
  const headerRef = useRef<HTMLElement | null>(null);
  const tabElementsRef = useRef<Map<string, HTMLDivElement>>(new Map());
  const tabsRef = useRef<TabItem[]>(tabs);
  const onReorderTabsRef = useRef(onReorderTabs);
  const onDetachTabToNewWindowRef = useRef(onDetachTabToNewWindow);
  const onUpdateTabDragHoverRef = useRef(onUpdateTabDragHover);
  const onClearTabDragHoverRef = useRef(onClearTabDragHover);
  const onCompleteCrossWindowTabDragRef = useRef(onCompleteCrossWindowTabDrag);
  const tabDragCleanupRef = useRef<(() => void) | null>(null);
  const suppressClickSessionRef = useRef<string | null>(null);
  const pendingSettleRef = useRef<{ sessionId: string; offsetX: number } | null>(null);
  const settleTimersRef = useRef<number[]>([]);

  tabsRef.current = tabs;
  onReorderTabsRef.current = onReorderTabs;
  onDetachTabToNewWindowRef.current = onDetachTabToNewWindow;
  onUpdateTabDragHoverRef.current = onUpdateTabDragHover;
  onClearTabDragHoverRef.current = onClearTabDragHover;
  onCompleteCrossWindowTabDragRef.current = onCompleteCrossWindowTabDrag;

  const sessionTabCount = tabs.filter((t) => !t.kind || t.kind === "session").length;

  useEffect(() => {
    return () => {
      tabDragCleanupRef.current?.();
      for (const timer of settleTimersRef.current) {
        window.clearTimeout(timer);
      }
      settleTimersRef.current = [];
    };
  }, []);

  const runSettleAnimation = (el: HTMLDivElement, fromOffsetX: number) => {
    if (Math.abs(fromOffsetX) < 0.5) {
      el.style.transform = "";
      el.style.transition = "";
      return;
    }
    el.style.transition = "none";
    el.style.transform = `translate3d(${fromOffsetX}px, 0, 0)`;
    // Force layout flush so the subsequent transition animates smoothly to 0px
    void el.offsetWidth;
    el.style.transition = "transform 160ms cubic-bezier(0.2, 0, 0, 1)";
    el.style.transform = "translate3d(0px, 0, 0)";

    const clearInline = () => {
      el.style.transition = "";
      el.style.transform = "";
      el.removeEventListener("transitionend", onEnd);
    };
    const onEnd = (ev: TransitionEvent) => {
      if (ev.propertyName === "transform") {
        clearInline();
      }
    };
    el.addEventListener("transitionend", onEnd);
    const timer = window.setTimeout(clearInline, 190);
    settleTimersRef.current.push(timer);
  };

  // FLIP-settle the dropped tab into its new slot without any jump after React commits reorder
  useLayoutEffect(() => {
    if (dragState !== null) return;
    const pending = pendingSettleRef.current;
    if (!pending) return;
    pendingSettleRef.current = null;
    const el = tabElementsRef.current.get(pending.sessionId);
    if (el) {
      runSettleAnimation(el, pending.offsetX);
    }
  }, [tabs, dragState]);

  const handleTabMouseDown = (
    event: React.MouseEvent<HTMLDivElement>,
    sessionId: string,
  ) => {
    if (event.button !== 0) {
      return;
    }
    const target = event.target as HTMLElement | null;
    if (target?.closest(".tabbar__tab-close")) {
      return;
    }

    // Prevent browser text selection on single/double-click or drag on any tab (terminal, History, Settings)
    event.preventDefault();

    const tabMeta = tabsRef.current.find((t) => t.sessionId === sessionId);
    const isSessionTab = !tabMeta?.kind || tabMeta.kind === "session";
    const tabTitle = tabMeta?.title || "shell";
    const currentSessionCount = tabsRef.current.filter(
      (t) => !t.kind || t.kind === "session",
    ).length;
    const canReorder = Boolean(onReorderTabsRef.current) && tabsRef.current.length >= 2;
    const canDetachNewWindow =
      isSessionTab &&
      currentSessionCount >= 2 &&
      Boolean(onDetachTabToNewWindowRef.current || onCompleteCrossWindowTabDragRef.current);
    const canCrossWindowMerge =
      isSessionTab &&
      Boolean(onUpdateTabDragHoverRef.current || onCompleteCrossWindowTabDragRef.current);

    if (!canReorder && !canDetachNewWindow && !canCrossWindowMerge) {
      return;
    }

    tabDragCleanupRef.current?.();
    const startX = event.clientX;
    const startY = event.clientY;
    const headerRect = headerRef.current?.getBoundingClientRect() ?? null;
    let isDragging = false;
    let dragActive = true;
    let slots: TabSlotSnapshot[] = [];
    let fromIndex = -1;
    let targetIndex = -1;
    let slotDelta = 0;
    let minOffset = 0;
    let maxOffset = 0;
    let lastOffsetX = 0;
    let willDetach = false;
    let outsideTabBar = false;
    let mergeTarget: TabDropHoverTarget | null = null;
    let hoverInFlight = false;
    let lastHoverPollAt = 0;
    let lastClientX = startX;
    let lastClientY = startY;

    const detachListeners = () => {
      dragActive = false;
      window.removeEventListener("mousemove", handleMouseMove);
      window.removeEventListener("mouseup", handleMouseUp);
      document.body.style.userSelect = "";
      document.body.style.cursor = "";
      tabDragCleanupRef.current = null;
    };

    const cleanupCancel = () => {
      detachListeners();
      onClearTabDragHoverRef.current?.();
      const draggedEl = tabElementsRef.current.get(sessionId);
      if (draggedEl) {
        draggedEl.style.transform = "";
        draggedEl.style.transition = "";
      }
      setDragState(null);
    };

    const pollCrossWindowHover = (clientX: number, clientY: number) => {
      const hoverFn = onUpdateTabDragHoverRef.current;
      if (!canCrossWindowMerge || !hoverFn || hoverInFlight) {
        return;
      }
      const now = performance.now();
      if (now - lastHoverPollAt < 30) {
        return;
      }
      lastHoverPollAt = now;
      hoverInFlight = true;
      void hoverFn(tabTitle, clientX, clientY)
        .then((nextTarget) => {
          hoverInFlight = false;
          if (!dragActive) return;
          const prevLabel = mergeTarget?.label ?? null;
          const nextLabel = nextTarget?.label ?? null;
          mergeTarget = nextTarget;
          if (prevLabel !== nextLabel) {
            setDragState({
              sessionId,
              fromIndex,
              targetIndex,
              slotDelta,
              willDetach,
              mergeTarget,
              pointerX: lastClientX,
              pointerY: lastClientY,
            });
          }
        })
        .catch(() => {
          hoverInFlight = false;
        });
    };

    const handleMouseMove = (moveEvent: MouseEvent) => {
      const rawDeltaX = moveEvent.clientX - startX;
      const rawDeltaY = moveEvent.clientY - startY;
      lastClientX = moveEvent.clientX;
      lastClientY = moveEvent.clientY;

      if (!isDragging) {
        const thresholdHit =
          Math.abs(rawDeltaX) >= 5 ||
          ((canDetachNewWindow || canCrossWindowMerge) && Math.abs(rawDeltaY) >= 5);
        if (!thresholdHit) {
          return;
        }
        const currentTabs = tabsRef.current;
        const measured: TabSlotSnapshot[] = [];
        for (const tab of currentTabs) {
          const el = tabElementsRef.current.get(tab.sessionId);
          if (!el) continue;
          const rect = el.getBoundingClientRect();
          measured.push({
            sessionId: tab.sessionId,
            left: rect.left,
            width: rect.width,
            midX: rect.left + rect.width / 2,
          });
        }
        const idx = measured.findIndex((s) => s.sessionId === sessionId);
        if (idx === -1) {
          return;
        }

        slots = measured;
        fromIndex = idx;
        targetIndex = idx;
        if (slots.length >= 2) {
          const gap = Math.max(0, slots[1].left - (slots[0].left + slots[0].width));
          slotDelta = slots[idx].width + gap;
          minOffset = slots[0].left - slots[idx].left;
          const lastSlot = slots[slots.length - 1];
          maxOffset = lastSlot.left + lastSlot.width - (slots[idx].left + slots[idx].width);
        } else {
          slotDelta = slots[idx].width;
          minOffset = 0;
          maxOffset = 0;
        }

        isDragging = true;
        suppressClickSessionRef.current = sessionId;
        document.body.style.userSelect = "none";
        document.body.style.cursor = "grabbing";
        setDragState({
          sessionId,
          fromIndex,
          targetIndex,
          slotDelta,
          willDetach: false,
          mergeTarget: null,
          pointerX: moveEvent.clientX,
          pointerY: moveEvent.clientY,
        });
      }

      const horizontalOut =
        headerRect !== null &&
        headerRect.width > 0 &&
        (moveEvent.clientX < headerRect.left - 16 || moveEvent.clientX > headerRect.right + 16);
      const verticalOut =
        Math.abs(rawDeltaY) >= DETACH_VERTICAL_THRESHOLD_PX ||
        (headerRect !== null &&
          headerRect.height > 0 &&
          (moveEvent.clientY > headerRect.bottom + DETACH_CANCEL_VERTICAL_PX ||
            moveEvent.clientY < headerRect.top - DETACH_CANCEL_VERTICAL_PX));
      const verticalReturned =
        Math.abs(rawDeltaY) < DETACH_CANCEL_VERTICAL_PX &&
        !horizontalOut &&
        (headerRect === null ||
          headerRect.height === 0 ||
          (moveEvent.clientY <= headerRect.bottom + 24 &&
            moveEvent.clientY >= headerRect.top - 24));

      const nextOutside =
        (canDetachNewWindow || canCrossWindowMerge) &&
        (outsideTabBar ? !verticalReturned : verticalOut || horizontalOut || !canReorder);
      outsideTabBar = nextOutside;

      const nextWillDetach = canDetachNewWindow && nextOutside && !mergeTarget;

      if (canCrossWindowMerge && (nextOutside || !canReorder)) {
        pollCrossWindowHover(moveEvent.clientX, moveEvent.clientY);
      } else if (mergeTarget) {
        mergeTarget = null;
        onClearTabDragHoverRef.current?.();
      }

      const clampedOffset = canReorder
        ? Math.max(minOffset, Math.min(maxOffset, rawDeltaX))
        : rawDeltaX;
      lastOffsetX = clampedOffset;

      const draggedEl = tabElementsRef.current.get(sessionId);
      if (draggedEl) {
        draggedEl.style.transition = "none";
        if (nextWillDetach || mergeTarget || !canReorder) {
          const clampedY = Math.max(-24, Math.min(40, rawDeltaY));
          draggedEl.style.transform = `translate3d(${rawDeltaX}px, ${clampedY}px, 0) scale(0.97)`;
        } else {
          draggedEl.style.transform = `translate3d(${clampedOffset}px, 0, 0)`;
        }
      }

      let nextTarget = fromIndex;
      if (!nextWillDetach && !mergeTarget && canReorder && slots.length >= 2) {
        const draggedSlot = slots[fromIndex];
        const dragLeft = draggedSlot.left + clampedOffset;
        const dragRight = dragLeft + draggedSlot.width;

        // Compare the dragged tab's leading edge against each neighbor's midpoint so wider tabs
        // (e.g. "⏱ History" or a long folder name) always swap cleanly past narrower tabs (e.g. "kali").
        if (clampedOffset > 0) {
          for (let i = fromIndex + 1; i < slots.length; i += 1) {
            if (dragRight >= slots[i].midX) {
              nextTarget = i;
            }
          }
        } else if (clampedOffset < 0) {
          for (let i = fromIndex - 1; i >= 0; i -= 1) {
            if (dragLeft <= slots[i].midX) {
              nextTarget = i;
            }
          }
        }
      }

      if (
        nextTarget !== targetIndex ||
        nextWillDetach !== willDetach ||
        nextWillDetach ||
        mergeTarget !== null
      ) {
        targetIndex = nextTarget;
        willDetach = nextWillDetach;
        setDragState({
          sessionId,
          fromIndex,
          targetIndex,
          slotDelta,
          willDetach,
          mergeTarget,
          pointerX: moveEvent.clientX,
          pointerY: moveEvent.clientY,
        });
      }
    };

    const handleMouseUp = (upEvent: MouseEvent) => {
      detachListeners();
      if (!isDragging) {
        return;
      }

      const draggedEl = tabElementsRef.current.get(sessionId);
      const shouldTryCrossWindowDrop =
        (canCrossWindowMerge && (outsideTabBar || mergeTarget !== null || !canReorder)) ||
        (canDetachNewWindow && willDetach);

      if (shouldTryCrossWindowDrop) {
        if (draggedEl) {
          draggedEl.style.transform = "";
          draggedEl.style.transition = "";
        }
        setDragState(null);
        const completeFn = onCompleteCrossWindowTabDragRef.current;
        if (completeFn) {
          void completeFn(
            sessionId,
            Boolean(canDetachNewWindow && (willDetach || outsideTabBar)),
            upEvent.clientX,
            upEvent.clientY,
          ).catch(() => {
            onClearTabDragHoverRef.current?.();
          });
        } else if (willDetach && canDetachNewWindow) {
          onDetachTabToNewWindowRef.current?.(sessionId);
        } else {
          onClearTabDragHoverRef.current?.();
        }
      } else {
        onClearTabDragHoverRef.current?.();
        const draggedSlot = slots[fromIndex];
        if (canReorder && targetIndex !== fromIndex && draggedSlot) {
          const targetLeft =
            targetIndex > fromIndex
              ? slots[targetIndex].left + slots[targetIndex].width - draggedSlot.width
              : slots[targetIndex].left;
          const settleOffset = draggedSlot.left + lastOffsetX - targetLeft;
          pendingSettleRef.current = { sessionId, offsetX: settleOffset };
          setDragState(null);
          onReorderTabsRef.current?.(fromIndex, targetIndex);
        } else {
          setDragState(null);
          if (draggedEl) {
            runSettleAnimation(draggedEl, lastOffsetX);
          }
        }
      }

      setTimeout(() => {
        if (suppressClickSessionRef.current === sessionId) {
          suppressClickSessionRef.current = null;
        }
      }, 0);
    };

    tabDragCleanupRef.current = cleanupCancel;
    window.addEventListener("mousemove", handleMouseMove);
    window.addEventListener("mouseup", handleMouseUp);
  };

  const handleOpenTabContextMenu = (
    event: React.MouseEvent<HTMLDivElement>,
    tab: TabItem,
  ) => {
    const kind = tab.kind ?? "session";
    if (kind !== "session") {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    setClosedMenuOpen(false);
    setTabContextMenu({
      sessionId: tab.sessionId,
      title: tab.title || "shell",
      x: event.clientX,
      y: event.clientY,
    });
    if (onListTransferTargets) {
      setLoadingTargets(true);
      void onListTransferTargets()
        .then((windows) => {
          setTransferTargets(windows);
        })
        .catch(() => {
          setTransferTargets([]);
        })
        .finally(() => {
          setLoadingTargets(false);
        });
    } else {
      setTransferTargets([]);
      setLoadingTargets(false);
    }
  };

  useEffect(() => {
    if (!tabContextMenu) return;

    const handleOutsideClick = (event: MouseEvent) => {
      if (
        tabContextMenuRef.current &&
        !tabContextMenuRef.current.contains(event.target as Node)
      ) {
        setTabContextMenu(null);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setTabContextMenu(null);
      }
    };
    const handleBlur = () => setTabContextMenu(null);

    window.addEventListener("mousedown", handleOutsideClick);
    window.addEventListener("keydown", handleKeyDown);
    window.addEventListener("blur", handleBlur);
    return () => {
      window.removeEventListener("mousedown", handleOutsideClick);
      window.removeEventListener("keydown", handleKeyDown);
      window.removeEventListener("blur", handleBlur);
    };
  }, [tabContextMenu]);

  useEffect(() => {
    if (!closedMenuOpen) return;

    const handleOutsideClick = (event: MouseEvent) => {
      if (closedMenuRef.current && !closedMenuRef.current.contains(event.target as Node)) {
        setClosedMenuOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setClosedMenuOpen(false);
      }
    };

    window.addEventListener("mousedown", handleOutsideClick);
    window.addEventListener("keydown", handleKeyDown);
    return () => {
      window.removeEventListener("mousedown", handleOutsideClick);
      window.removeEventListener("keydown", handleKeyDown);
    };
  }, [closedMenuOpen]);

  const clampedMenuX = tabContextMenu
    ? Math.max(8, Math.min(tabContextMenu.x, Math.max(8, window.innerWidth - 260)))
    : 0;
  const clampedMenuY = tabContextMenu
    ? Math.max(8, Math.min(tabContextMenu.y, Math.max(8, window.innerHeight - 260)))
    : 0;

  return (
    <header
      ref={headerRef}
      className={`tabbar${incognito ? " tabbar--incognito" : ""}${externalDropPreview?.active ? " tabbar--drop-target" : ""}`}
    >
      <div
        className={`tabbar__tabs${dragState ? " tabbar__tabs--reordering" : ""}`}
        role="tablist"
        aria-label="Terminal sessions"
      >
        {tabs.map((tab, index) => {
          const kind = tab.kind ?? "session";
          const isHistory = kind === "history";
          const isSettings = kind === "settings";
          const isActive = isHistory
            ? historyTabActive
            : isSettings
              ? settingsTabActive
              : !historyTabActive && !settingsTabActive && tab.sessionId === activeSessionId;
          const isDragging = dragState?.sessionId === tab.sessionId;
          let siblingShiftX = 0;
          if (dragState && !isDragging && !dragState.willDetach && !dragState.mergeTarget) {
            if (index > dragState.fromIndex && index <= dragState.targetIndex) {
              siblingShiftX = -dragState.slotDelta;
            } else if (index < dragState.fromIndex && index >= dragState.targetIndex) {
              siblingShiftX = dragState.slotDelta;
            }
          }
          const siblingStyle =
            dragState && !isDragging
              ? { transform: `translate3d(${siblingShiftX}px, 0, 0)` }
              : undefined;

          const selectThisTab = () => {
            if (isHistory) {
              if (onSelectHistoryTab) {
                onSelectHistoryTab();
              } else {
                onOpenHistory();
              }
            } else if (isSettings) {
              if (onSelectSettingsTab) {
                onSelectSettingsTab();
              } else {
                onToggleSettings();
              }
            } else {
              onSelectTab(tab.sessionId);
            }
          };

          const closeThisTab = () => {
            if (isHistory) {
              onCloseHistoryTab?.();
            } else if (isSettings) {
              onCloseSettingsTab?.();
            } else {
              onCloseTab(tab.sessionId);
            }
          };

          const canClose = isHistory
            ? Boolean(onCloseHistoryTab)
            : isSettings
              ? Boolean(onCloseSettingsTab)
              : true;

          const closeAriaLabel = isHistory
            ? "Close History tab"
            : isSettings
              ? "Close Settings tab"
              : `Close ${tab.title || "tab"}`;

          const kindClass = isHistory
            ? " tabbar__tab--history"
            : isSettings
              ? " tabbar__tab--settings"
              : "";

          return (
            <div
              key={tab.sessionId}
              ref={(el) => {
                if (el) {
                  tabElementsRef.current.set(tab.sessionId, el);
                } else {
                  tabElementsRef.current.delete(tab.sessionId);
                }
              }}
              role="tab"
              aria-selected={isActive}
              tabIndex={isActive ? 0 : -1}
              data-session-id={tab.sessionId}
              data-dragging={isDragging ? "true" : undefined}
              className={`tabbar__tab${kindClass}${isActive ? " tabbar__tab--active" : ""}${isDragging ? " tabbar__tab--dragging" : ""}${isDragging && (dragState?.willDetach || dragState?.mergeTarget) ? " tabbar__tab--detaching" : ""}`}
              style={siblingStyle}
              title={isHistory ? "Session History" : isSettings ? "Settings" : tab.cwd || tab.title}
              onMouseDown={(e) => handleTabMouseDown(e, tab.sessionId)}
              onContextMenu={(e) => handleOpenTabContextMenu(e, tab)}
              onClick={() => {
                if (suppressClickSessionRef.current === tab.sessionId) {
                  suppressClickSessionRef.current = null;
                  return;
                }
                selectThisTab();
              }}
              onAuxClick={(e) => {
                if (e.button === 1 && canClose) {
                  e.preventDefault();
                  closeThisTab();
                }
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  selectThisTab();
                }
              }}
            >
              {!isHistory && !isSettings && tab.hasActiveProcess && (
                <span className="tabbar__active-dot" aria-label="Active process" />
              )}
              <span className="tabbar__tab-title">{tab.title || "shell"}</span>
              {!isHistory && !isSettings && tab.paneCount > 1 && (
                <span className="tabbar__pane-count" title={`${tab.paneCount} panes`}>
                  {tab.paneCount}
                </span>
              )}
              {canClose && (
                <button
                  type="button"
                  className="tabbar__tab-close"
                  aria-label={closeAriaLabel}
                  onClick={(e) => {
                    e.stopPropagation();
                    closeThisTab();
                  }}
                >
                  ×
                </button>
              )}
            </div>
          );
        })}

        {historyTabOpen && !tabs.some((t) => t.kind === "history") && (
          <div
            role="tab"
            aria-selected={historyTabActive}
            tabIndex={historyTabActive ? 0 : -1}
            className={`tabbar__tab tabbar__tab--history${historyTabActive ? " tabbar__tab--active" : ""}`}
            onClick={() => (onSelectHistoryTab ? onSelectHistoryTab() : onOpenHistory())}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                if (onSelectHistoryTab) {
                  onSelectHistoryTab();
                } else {
                  onOpenHistory();
                }
              }
            }}
          >
            <span className="tabbar__tab-title">⏱ History</span>
            {onCloseHistoryTab && (
              <button
                type="button"
                className="tabbar__tab-close"
                aria-label="Close History tab"
                onClick={(e) => {
                  e.stopPropagation();
                  onCloseHistoryTab();
                }}
              >
                ×
              </button>
            )}
          </div>
        )}

        {settingsTabOpen && !tabs.some((t) => t.kind === "settings") && (
          <div
            role="tab"
            aria-selected={settingsTabActive}
            tabIndex={settingsTabActive ? 0 : -1}
            className={`tabbar__tab tabbar__tab--settings${settingsTabActive ? " tabbar__tab--active" : ""}`}
            onClick={() => (onSelectSettingsTab ? onSelectSettingsTab() : onToggleSettings())}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                if (onSelectSettingsTab) {
                  onSelectSettingsTab();
                } else {
                  onToggleSettings();
                }
              }
            }}
          >
            <span className="tabbar__tab-title">⚙ Settings</span>
            {onCloseSettingsTab && (
              <button
                type="button"
                className="tabbar__tab-close"
                aria-label="Close Settings tab"
                onClick={(e) => {
                  e.stopPropagation();
                  onCloseSettingsTab();
                }}
              >
                ×
              </button>
            )}
          </div>
        )}

        <button
          type="button"
          className="tabbar__new-tab"
          title={`New Tab (${isMac ? "⌘T" : "Ctrl+T"})`}
          aria-label="New Tab"
          onClick={onNewTab}
        >
          +
        </button>
      </div>

      <div className="tabbar__actions">
        {incognito && (
          <span className="tabbar__incognito-pill" title="Anonymous window — zero history persisted">
            Anonymous
          </span>
        )}
        {!incognito && (
          <div className="tabbar__dropdown-wrap" ref={closedMenuRef}>
            <button
              type="button"
              className={`tabbar__icon-btn${closedMenuOpen ? " tabbar__icon-btn--active" : ""}`}
              title={`Recently Closed (${isMac ? "⌘⇧T" : "Ctrl+Shift+T"})`}
              aria-label="Recently Closed"
              aria-expanded={closedMenuOpen}
              aria-haspopup="menu"
              onClick={() => setClosedMenuOpen((open) => !open)}
            >
              ↺
            </button>

            {closedMenuOpen && (
              <div className="tabbar__dropdown" role="menu" aria-label="Recently Closed">
                <div className="tabbar__dropdown-header">
                  <span>Recently Closed</span>
                  {onUndoClose && closedStack.length > 0 && (
                    <button
                      type="button"
                      className="tabbar__dropdown-undo"
                      onClick={() => {
                        setClosedMenuOpen(false);
                        onUndoClose();
                      }}
                    >
                      Reopen Latest
                    </button>
                  )}
                </div>

                {closedStack.length === 0 ? (
                  <div className="tabbar__dropdown-empty">No recently closed tabs</div>
                ) : (
                  closedStack.map((entry) => (
                    <button
                      key={entry.id}
                      type="button"
                      role="menuitem"
                      className="tabbar__dropdown-item"
                      onClick={() => {
                        setClosedMenuOpen(false);
                        onRestoreClosedEntry?.(entry);
                      }}
                    >
                      <span className="tabbar__dropdown-label">{formatClosedEntryLabel(entry)}</span>
                      <span className="tabbar__dropdown-time">
                        {formatRelativeTime(entry.closed_at)}
                      </span>
                    </button>
                  ))
                )}
              </div>
            )}
          </div>
        )}

        {!incognito && (
          <button
            type="button"
            className={`tabbar__icon-btn${historyTabActive ? " tabbar__icon-btn--active" : ""}`}
            title={`Session History (${isMac ? "⌘H" : "Ctrl+H"})`}
            aria-label="History"
            onClick={onOpenHistory}
          >
            ⏱
          </button>
        )}

        {!historyTabActive &&
          !settingsTabActive &&
          tabs.some((t) => !t.kind || t.kind === "session") && (
          <button
            type="button"
            className={`tabbar__icon-btn${commandLogOpen ? " tabbar__icon-btn--active" : ""}`}
            title={`Toggle Command Log (${isMac ? "⌘⇧L" : "Ctrl+Shift+L"})`}
            aria-label="Toggle Command Log"
            aria-pressed={commandLogOpen}
            onClick={onToggleCommandLog}
          >
            ◨
          </button>
        )}

        <button
          type="button"
          className={`tabbar__icon-btn${settingsTabActive ? " tabbar__icon-btn--active" : ""}`}
          title={`Settings (${isMac ? "⌘," : "Ctrl+,"})`}
          aria-label="Settings"
          onClick={onToggleSettings}
        >
          ⚙
        </button>
      </div>
      {(dragState?.mergeTarget || dragState?.willDetach) && (
        <div
          className={`tabbar__detach-hint${dragState.mergeTarget ? " tabbar__detach-hint--merge" : ""}`}
          style={{
            left: Math.max(12, Math.min(dragState.pointerX + 14, window.innerWidth - 280)),
            top: Math.max(46, Math.min(dragState.pointerY + 16, window.innerHeight - 40)),
          }}
          role="status"
          aria-live="polite"
        >
          {dragState.mergeTarget
            ? `⤵ Release to merge into ${dragState.mergeTarget.title}`
            : "↗ Release to open in new window"}
        </div>
      )}

      {tabContextMenu && (
        <div
          ref={tabContextMenuRef}
          className="context-menu tabbar__context-menu"
          role="menu"
          aria-label={`Tab actions for ${tabContextMenu.title}`}
          style={{ left: clampedMenuX, top: clampedMenuY }}
        >
          <button
            type="button"
            role="menuitem"
            className="context-menu__item"
            disabled={sessionTabCount < 2 || !onDetachTabToNewWindow}
            title={
              sessionTabCount < 2
                ? "Open another tab before detaching to a new window"
                : "Detach this tab into a separate window without restarting the shell"
            }
            onClick={() => {
              const sid = tabContextMenu.sessionId;
              setTabContextMenu(null);
              onDetachTabToNewWindow?.(sid);
            }}
          >
            <span className="context-menu__label">Move Tab to New Window</span>
          </button>

          {loadingTargets && (
            <div className="tabbar__context-status">Checking open windows…</div>
          )}

          {!loadingTargets && transferTargets.length > 0 && (
            <>
              <div className="context-menu__separator" role="separator" />
              <div className="tabbar__context-heading">Move Tab to Window</div>
              {transferTargets.map((win) => (
                <button
                  key={win.label}
                  type="button"
                  role="menuitem"
                  className="context-menu__item"
                  onClick={() => {
                    const sid = tabContextMenu.sessionId;
                    setTabContextMenu(null);
                    onMoveTabToWindow?.(sid, win.label);
                  }}
                >
                  <span className="context-menu__label">{win.title}</span>
                </button>
              ))}
              {onMergeAllWindows && (
                <>
                  <div className="context-menu__separator" role="separator" />
                  <button
                    type="button"
                    role="menuitem"
                    className="context-menu__item"
                    onClick={() => {
                      setTabContextMenu(null);
                      onMergeAllWindows();
                    }}
                  >
                    <span className="context-menu__label">Merge All Windows</span>
                  </button>
                </>
              )}
            </>
          )}

          <div className="context-menu__separator" role="separator" />
          <button
            type="button"
            role="menuitem"
            className="context-menu__item context-menu__item--danger"
            onClick={() => {
              const sid = tabContextMenu.sessionId;
              setTabContextMenu(null);
              onCloseTab(sid);
            }}
          >
            <span className="context-menu__label">Close Tab</span>
            <span className="context-menu__shortcut">{isMac ? "⌘W" : "Ctrl+W"}</span>
          </button>
        </div>
      )}
    </header>
  );
}
