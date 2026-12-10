import type { LayoutNode } from "./ipc";

export type Direction = "left" | "right" | "up" | "down";

export interface PaneRect {
  paneId: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

const EPS = 1e-5;

function clampRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return 0.5;
  return Math.min(0.9, Math.max(0.1, ratio));
}

/**
 * Compute normalized [0, 1] x [0, 1] bounding rectangles for every leaf pane in `root`.
 */
export function computeLayoutRects(root: LayoutNode): PaneRect[] {
  const rects: PaneRect[] = [];

  function walk(node: LayoutNode, x: number, y: number, width: number, height: number): void {
    if (node.type === "leaf") {
      rects.push({ paneId: node.pane_id, x, y, width, height });
      return;
    }
    const r = clampRatio(node.ratio);
    if (node.direction === "vertical") {
      const firstWidth = width * r;
      walk(node.first, x, y, firstWidth, height);
      walk(node.second, x + firstWidth, y, width - firstWidth, height);
    } else {
      const firstHeight = height * r;
      walk(node.first, x, y, width, firstHeight);
      walk(node.second, x, y + firstHeight, width, height - firstHeight);
    }
  }

  walk(root, 0, 0, 1, 1);
  return rects;
}

function intervalOverlap(aStart: number, aEnd: number, bStart: number, bEnd: number): number {
  return Math.max(0, Math.min(aEnd, bEnd) - Math.max(aStart, bStart));
}

/**
 * Find the closest adjacent leaf pane in the requested direction (`left`, `right`, `up`, `down`)
 * across arbitrarily nested vertical and horizontal split trees.
 */
export function findAdjacentPane(
  root: LayoutNode,
  currentPaneId: string,
  dir: Direction,
): string | null {
  const rects = computeLayoutRects(root);
  const current = rects.find((r) => r.paneId === currentPaneId);
  if (!current) {
    return null;
  }

  const curRight = current.x + current.width;
  const curBottom = current.y + current.height;
  const curCenterX = current.x + current.width / 2;
  const curCenterY = current.y + current.height / 2;

  let bestId: string | null = null;
  let bestGap = Number.POSITIVE_INFINITY;
  let bestOverlap = -1;
  let bestCenterDist = Number.POSITIVE_INFINITY;

  for (const cand of rects) {
    if (cand.paneId === currentPaneId) continue;

    const candRight = cand.x + cand.width;
    const candBottom = cand.y + cand.height;
    const candCenterX = cand.x + cand.width / 2;
    const candCenterY = cand.y + cand.height / 2;

    let gap: number;
    let overlap: number;
    let centerDist: number;

    switch (dir) {
      case "right":
        if (cand.x < curRight - EPS) continue;
        gap = Math.max(0, cand.x - curRight);
        overlap = intervalOverlap(current.y, curBottom, cand.y, candBottom);
        centerDist = Math.abs(candCenterY - curCenterY);
        break;
      case "left":
        if (candRight > current.x + EPS) continue;
        gap = Math.max(0, current.x - candRight);
        overlap = intervalOverlap(current.y, curBottom, cand.y, candBottom);
        centerDist = Math.abs(candCenterY - curCenterY);
        break;
      case "down":
        if (cand.y < curBottom - EPS) continue;
        gap = Math.max(0, cand.y - curBottom);
        overlap = intervalOverlap(current.x, curRight, cand.x, candRight);
        centerDist = Math.abs(candCenterX - curCenterX);
        break;
      case "up":
        if (candBottom > current.y + EPS) continue;
        gap = Math.max(0, current.y - candBottom);
        overlap = intervalOverlap(current.x, curRight, cand.x, candRight);
        centerDist = Math.abs(candCenterX - curCenterX);
        break;
    }

    if (overlap <= EPS) continue;

    const gapBetter = gap < bestGap - EPS;
    const gapTied = Math.abs(gap - bestGap) <= EPS;
    const overlapBetter = overlap > bestOverlap + EPS;
    const overlapTied = Math.abs(overlap - bestOverlap) <= EPS;
    const centerBetter = centerDist < bestCenterDist - EPS;

    if (gapBetter || (gapTied && (overlapBetter || (overlapTied && centerBetter)))) {
      bestId = cand.paneId;
      bestGap = gap;
      bestOverlap = overlap;
      bestCenterDist = centerDist;
    }
  }

  return bestId;
}

/**
 * Return all leaf pane IDs in left-to-right / top-to-bottom depth-first order.
 */
export function getLeafPaneIds(root: LayoutNode): string[] {
  const ids: string[] = [];
  function collect(node: LayoutNode): void {
    if (node.type === "leaf") {
      ids.push(node.pane_id);
    } else {
      collect(node.first);
      collect(node.second);
    }
  }
  collect(root);
  return ids;
}

export function getFirstLeafPaneId(node: LayoutNode): string {
  let cur = node;
  while (cur.type === "split") {
    cur = cur.first;
  }
  return cur.pane_id;
}

export function getLastLeafPaneId(node: LayoutNode): string {
  let cur = node;
  while (cur.type === "split") {
    cur = cur.second;
  }
  return cur.pane_id;
}

export function countPanes(root: LayoutNode): number {
  return root.type === "leaf" ? 1 : countPanes(root.first) + countPanes(root.second);
}

export function containsPane(root: LayoutNode, paneId: string): boolean {
  if (root.type === "leaf") {
    return root.pane_id === paneId;
  }
  return containsPane(root.first, paneId) || containsPane(root.second, paneId);
}
