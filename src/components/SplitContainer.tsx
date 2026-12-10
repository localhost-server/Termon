import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { LayoutNode, SplitDirection } from "../lib/ipc";
import { containsPane, getFirstLeafPaneId, getLeafPaneIds } from "../lib/layoutUtils";

export interface SplitContainerProps {
  layout: LayoutNode;
  zoomedPaneId?: string | null;
  renderPane: (paneId: string) => ReactNode;
  onResizeSplit?: (firstPaneId: string, secondPaneId: string, ratio: number) => void;
  onUnzoom?: () => void;
}

const MIN_RATIO = 0.1;
const MAX_RATIO = 0.9;

function clampRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return 0.5;
  return Math.min(MAX_RATIO, Math.max(MIN_RATIO, ratio));
}

interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface DividerSpec {
  key: string;
  direction: SplitDirection;
  ratio: number;
  propRatio: number;
  firstPaneId: string;
  secondPaneId: string;
  splitRect: Rect;
}

function splitKey(firstPaneId: string, secondPaneId: string): string {
  return `${firstPaneId}::${secondPaneId}`;
}

function computeSplitGeometry(
  node: LayoutNode,
  bounds: Rect,
  dragRatios: Record<string, number>,
  leafRects: Map<string, Rect>,
  dividers: DividerSpec[],
): void {
  if (node.type === "leaf") {
    leafRects.set(node.pane_id, bounds);
    return;
  }

  const firstPaneId = getFirstLeafPaneId(node.first);
  const secondPaneId = getFirstLeafPaneId(node.second);
  const key = splitKey(firstPaneId, secondPaneId);
  const propRatio = clampRatio(node.ratio);
  const ratio = clampRatio(dragRatios[key] ?? propRatio);

  dividers.push({
    key,
    direction: node.direction,
    ratio,
    propRatio,
    firstPaneId,
    secondPaneId,
    splitRect: bounds,
  });

  if (node.direction === "vertical") {
    const firstWidth = bounds.width * ratio;
    const secondWidth = bounds.width - firstWidth;
    computeSplitGeometry(
      node.first,
      { x: bounds.x, y: bounds.y, width: firstWidth, height: bounds.height },
      dragRatios,
      leafRects,
      dividers,
    );
    computeSplitGeometry(
      node.second,
      { x: bounds.x + firstWidth, y: bounds.y, width: secondWidth, height: bounds.height },
      dragRatios,
      leafRects,
      dividers,
    );
  } else {
    const firstHeight = bounds.height * ratio;
    const secondHeight = bounds.height - firstHeight;
    computeSplitGeometry(
      node.first,
      { x: bounds.x, y: bounds.y, width: bounds.width, height: firstHeight },
      dragRatios,
      leafRects,
      dividers,
    );
    computeSplitGeometry(
      node.second,
      { x: bounds.x, y: bounds.y + firstHeight, width: bounds.width, height: secondHeight },
      dragRatios,
      leafRects,
      dividers,
    );
  }
}

function collectPropRatios(node: LayoutNode, out: Record<string, number>): void {
  if (node.type === "leaf") return;
  const key = splitKey(getFirstLeafPaneId(node.first), getFirstLeafPaneId(node.second));
  out[key] = clampRatio(node.ratio);
  collectPropRatios(node.first, out);
  collectPropRatios(node.second, out);
}

export function SplitContainer({
  layout,
  zoomedPaneId = null,
  renderPane,
  onResizeSplit,
  onUnzoom,
}: SplitContainerProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [dragRatios, setDragRatios] = useState<Record<string, number>>({});
  const [draggingKey, setDraggingKey] = useState<string | null>(null);
  const activeDragKeyRef = useRef<string | null>(null);
  const latestRatioRef = useRef<number | null>(null);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const prevPropRatiosRef = useRef<Record<string, number>>({});

  const effectiveZoomedPaneId =
    zoomedPaneId && containsPane(layout, zoomedPaneId) ? zoomedPaneId : null;

  const propRatios = useMemo(() => {
    const map: Record<string, number> = {};
    collectPropRatios(layout, map);
    return map;
  }, [layout]);

  const propRatiosSignature = useMemo(
    () =>
      Object.entries(propRatios)
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([k, v]) => `${k}=${v.toFixed(6)}`)
        .join("|"),
    [propRatios],
  );

  useEffect(() => {
    const prev = prevPropRatiosRef.current;
    prevPropRatiosRef.current = propRatios;

    setDragRatios((current) => {
      let changed = false;
      const next: Record<string, number> = {};
      for (const [key, val] of Object.entries(current)) {
        const isActivelyDragging = activeDragKeyRef.current === key;
        const propExists = key in propRatios;
        const propChanged = propExists && prev[key] !== propRatios[key];
        if (isActivelyDragging || (propExists && !propChanged)) {
          next[key] = val;
        } else {
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [propRatios, propRatiosSignature]);

  useEffect(() => {
    return () => {
      dragCleanupRef.current?.();
    };
  }, []);

  const { paneIds, leafRects, dividers } = useMemo(() => {
    const ids = getLeafPaneIds(layout);
    const rects = new Map<string, Rect>();
    const divs: DividerSpec[] = [];
    computeSplitGeometry(layout, { x: 0, y: 0, width: 1, height: 1 }, dragRatios, rects, divs);
    return { paneIds: ids, leafRects: rects, dividers: divs };
  }, [layout, dragRatios]);

  const handleDividerMouseDown = useCallback(
    (divider: DividerSpec, event: React.MouseEvent<HTMLDivElement>) => {
      if (event.button !== 0) return;
      event.preventDefault();

      const container = containerRef.current;
      if (!container) return;

      dragCleanupRef.current?.();

      const isVertical = divider.direction === "vertical";
      const { key, firstPaneId, secondPaneId, propRatio, splitRect } = divider;

      const computeRatio = (clientX: number, clientY: number): number => {
        const rect = container.getBoundingClientRect();
        const splitLeft = rect.left + splitRect.x * rect.width;
        const splitTop = rect.top + splitRect.y * rect.height;
        const splitWidth = splitRect.width * rect.width;
        const splitHeight = splitRect.height * rect.height;
        const raw = isVertical
          ? splitWidth > 0
            ? (clientX - splitLeft) / splitWidth
            : 0.5
          : splitHeight > 0
            ? (clientY - splitTop) / splitHeight
            : 0.5;
        return clampRatio(raw);
      };

      const onMouseMove = (moveEvent: MouseEvent) => {
        const next = computeRatio(moveEvent.clientX, moveEvent.clientY);
        latestRatioRef.current = next;
        setDragRatios((prev) => ({ ...prev, [key]: next }));
      };

      const cleanupDrag = () => {
        window.removeEventListener("mousemove", onMouseMove);
        window.removeEventListener("mouseup", onMouseUp);
        document.body.style.cursor = "";
        document.body.style.userSelect = "";
        dragCleanupRef.current = null;
        activeDragKeyRef.current = null;
        setDraggingKey(null);
      };

      const onMouseUp = () => {
        cleanupDrag();
        const finalRatio = latestRatioRef.current;
        latestRatioRef.current = null;
        if (finalRatio !== null) {
          onResizeSplit?.(firstPaneId, secondPaneId, finalRatio);
          if (!onResizeSplit || Math.abs(finalRatio - propRatio) < 1e-6) {
            setDragRatios((prev) => {
              if (!(key in prev)) return prev;
              const copy = { ...prev };
              delete copy[key];
              return copy;
            });
          }
        }
      };

      dragCleanupRef.current = cleanupDrag;
      activeDragKeyRef.current = key;
      setDraggingKey(key);
      document.body.style.cursor = isVertical ? "col-resize" : "row-resize";
      document.body.style.userSelect = "none";
      window.addEventListener("mousemove", onMouseMove);
      window.addEventListener("mouseup", onMouseUp);
    },
    [onResizeSplit],
  );

  const handleDividerDoubleClick = useCallback(
    (divider: DividerSpec) => {
      const { key, firstPaneId, secondPaneId, propRatio } = divider;
      if (onResizeSplit && Math.abs(propRatio - 0.5) >= 1e-6) {
        setDragRatios((prev) => ({ ...prev, [key]: 0.5 }));
      } else {
        setDragRatios((prev) => {
          if (!(key in prev)) return prev;
          const copy = { ...prev };
          delete copy[key];
          return copy;
        });
      }
      onResizeSplit?.(firstPaneId, secondPaneId, 0.5);
    },
    [onResizeSplit],
  );

  const hasZoom = effectiveZoomedPaneId !== null;
  const rootDivider = dividers[0] ?? null;

  return (
    <div
      ref={containerRef}
      className={`split-container${hasZoom ? " split-container--zoomed" : ""}${draggingKey ? " split-node--dragging" : ""}`}
      data-zoomed-pane={effectiveZoomedPaneId ?? undefined}
      data-split-direction={rootDivider?.direction}
      data-split-ratio={rootDivider ? rootDivider.ratio.toFixed(3) : undefined}
    >
      {effectiveZoomedPaneId && (
        <div className="split-zoom-badge">
          <span>Pane Zoomed</span>
          {onUnzoom && (
            <button type="button" className="split-zoom-badge__btn" onClick={onUnzoom}>
              Unzoom
            </button>
          )}
        </div>
      )}

      <div className="split-panes-layer">
        {paneIds.map((paneId) => {
          const rect = hasZoom
            ? paneId === effectiveZoomedPaneId
              ? { x: 0, y: 0, width: 1, height: 1 }
              : null
            : leafRects.get(paneId) ?? null;
          const isHidden = rect === null;
          const padLeft = rect && rect.x > 0 ? 2 : 0;
          const padRight = rect && rect.x + rect.width < 1 - 1e-6 ? 2 : 0;
          const padTop = rect && rect.y > 0 ? 2 : 0;
          const padBottom = rect && rect.y + rect.height < 1 - 1e-6 ? 2 : 0;

          return (
            <div
              key={paneId}
              className={`split-leaf split-leaf--positioned${isHidden ? " split-hidden" : ""}`}
              data-pane-id={paneId}
              hidden={isHidden}
              aria-hidden={isHidden || undefined}
              style={
                rect
                  ? {
                      left: `calc(${rect.x * 100}% + ${padLeft}px)`,
                      top: `calc(${rect.y * 100}% + ${padTop}px)`,
                      width: `calc(${rect.width * 100}% - ${padLeft + padRight}px)`,
                      height: `calc(${rect.height * 100}% - ${padTop + padBottom}px)`,
                    }
                  : undefined
              }
            >
              {renderPane(paneId)}
            </div>
          );
        })}
      </div>

      {dividers.map((divider) => {
        const isVertical = divider.direction === "vertical";
        const isDraggingThis = draggingKey === divider.key;
        const posStyle = isVertical
          ? {
              left: `calc(${(divider.splitRect.x + divider.splitRect.width * divider.ratio) * 100}% - 2px)`,
              top: `${divider.splitRect.y * 100}%`,
              width: "4px",
              height: `${divider.splitRect.height * 100}%`,
            }
          : {
              left: `${divider.splitRect.x * 100}%`,
              top: `calc(${(divider.splitRect.y + divider.splitRect.height * divider.ratio) * 100}% - 2px)`,
              width: `${divider.splitRect.width * 100}%`,
              height: "4px",
            };

        return (
          <div
            key={divider.key}
            className={`split-divider split-divider--positioned split-divider--${divider.direction}${isDraggingThis ? " split-divider--dragging" : ""}${hasZoom ? " split-hidden" : ""}`}
            role="separator"
            aria-orientation={isVertical ? "vertical" : "horizontal"}
            aria-valuenow={Math.round(divider.ratio * 100)}
            aria-valuemin={10}
            aria-valuemax={90}
            data-split-direction={divider.direction}
            data-split-ratio={divider.ratio.toFixed(3)}
            title="Drag to resize pane (double-click to reset)"
            hidden={hasZoom}
            aria-hidden={hasZoom || undefined}
            style={posStyle}
            onMouseDown={(event) => handleDividerMouseDown(divider, event)}
            onDoubleClick={() => handleDividerDoubleClick(divider)}
          />
        );
      })}
    </div>
  );
}
