import { describe, expect, it } from "vitest";
import type { LayoutNode } from "../ipc";
import { findAdjacentPane, getLeafPaneIds } from "../layoutUtils";

describe("layoutUtils.findAdjacentPane", () => {
  // Nested vertical + horizontal split tree:
  // +----------+------------------+
  // |          |        p2        |
  // |    p1    +--------+---------+
  // |          |   p3   |   p4    |
  // +----------+--------+---------+
  const nestedTree: LayoutNode = {
    type: "split",
    direction: "vertical",
    ratio: 0.4,
    first: { type: "leaf", pane_id: "p1" },
    second: {
      type: "split",
      direction: "horizontal",
      ratio: 0.5,
      first: { type: "leaf", pane_id: "p2" },
      second: {
        type: "split",
        direction: "vertical",
        ratio: 0.5,
        first: { type: "leaf", pane_id: "p3" },
        second: { type: "leaf", pane_id: "p4" },
      },
    },
  };

  it("collects leaf pane IDs in depth-first order", () => {
    expect(getLeafPaneIds(nestedTree)).toEqual(["p1", "p2", "p3", "p4"]);
  });

  it("navigates left/right/up/down across nested vertical and horizontal splits", () => {
    // From p1 (left column)
    expect(findAdjacentPane(nestedTree, "p1", "left")).toBeNull();
    expect(findAdjacentPane(nestedTree, "p1", "up")).toBeNull();
    expect(findAdjacentPane(nestedTree, "p1", "down")).toBeNull();
    // Moving right from p1 hits an adjacent right-side pane (p2 or p3)
    const rightOfP1 = findAdjacentPane(nestedTree, "p1", "right");
    expect(["p2", "p3"]).toContain(rightOfP1);

    // From p2 (top-right)
    expect(findAdjacentPane(nestedTree, "p2", "left")).toBe("p1");
    expect(findAdjacentPane(nestedTree, "p2", "right")).toBeNull();
    expect(findAdjacentPane(nestedTree, "p2", "up")).toBeNull();
    expect(["p3", "p4"]).toContain(findAdjacentPane(nestedTree, "p2", "down"));

    // From p3 (bottom-middle)
    expect(findAdjacentPane(nestedTree, "p3", "left")).toBe("p1");
    expect(findAdjacentPane(nestedTree, "p3", "right")).toBe("p4");
    expect(findAdjacentPane(nestedTree, "p3", "up")).toBe("p2");
    expect(findAdjacentPane(nestedTree, "p3", "down")).toBeNull();

    // From p4 (bottom-right)
    expect(findAdjacentPane(nestedTree, "p4", "left")).toBe("p3");
    expect(findAdjacentPane(nestedTree, "p4", "right")).toBeNull();
    expect(findAdjacentPane(nestedTree, "p4", "up")).toBe("p2");
    expect(findAdjacentPane(nestedTree, "p4", "down")).toBeNull();
  });

  it("returns null for a single leaf pane or unknown paneId", () => {
    const leaf: LayoutNode = { type: "leaf", pane_id: "only" };
    expect(findAdjacentPane(leaf, "only", "left")).toBeNull();
    expect(findAdjacentPane(leaf, "only", "right")).toBeNull();
    expect(findAdjacentPane(leaf, "only", "up")).toBeNull();
    expect(findAdjacentPane(leaf, "only", "down")).toBeNull();
    expect(findAdjacentPane(nestedTree, "missing", "right")).toBeNull();
  });

  it("prefers the pane with greatest perpendicular overlap in asymmetric splits", () => {
    // +-------+-------+
    // |  top  |       |
    // | (0.2) | right |
    // +-------+       |
    // |  bot  |       |
    // | (0.8) |       |
    // +-------+-------+
    const asymmetric: LayoutNode = {
      type: "split",
      direction: "vertical",
      ratio: 0.5,
      first: {
        type: "split",
        direction: "horizontal",
        ratio: 0.2,
        first: { type: "leaf", pane_id: "top" },
        second: { type: "leaf", pane_id: "bot" },
      },
      second: { type: "leaf", pane_id: "right" },
    };

    expect(findAdjacentPane(asymmetric, "right", "left")).toBe("bot");
    expect(findAdjacentPane(asymmetric, "top", "right")).toBe("right");
    expect(findAdjacentPane(asymmetric, "bot", "up")).toBe("top");
  });
});
