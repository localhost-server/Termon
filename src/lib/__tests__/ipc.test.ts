import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(),
}));

import { focusPane, readClipboardText, writeClipboardText } from "../ipc";

describe("ipc.focusPane", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("expects layout_updated response from termond", async () => {
    const layoutResponse = {
      type: "layout_updated" as const,
      session_id: "sess-1",
      layout: { type: "leaf" as const, pane_id: "pane-2" },
      focused_pane_id: "pane-2",
    };
    invokeMock.mockResolvedValueOnce(layoutResponse);

    const res = await focusPane("sess-1", "pane-2");
    expect(invokeMock).toHaveBeenCalledWith("daemon_request", {
      request: {
        type: "focus_pane",
        session_id: "sess-1",
        pane_id: "pane-2",
      },
    });
    expect(res).toEqual(layoutResponse);
  });

  it("rejects mismatched ack response", async () => {
    invokeMock.mockResolvedValueOnce({ type: "ack" });
    await expect(focusPane("sess-1", "pane-2")).rejects.toThrow(
      'Unexpected daemon response: expected "layout_updated", got "ack"',
    );
  });

  it("uses native Tauri clipboard-manager plugin commands when running in Tauri", async () => {
    const win = window as unknown as Record<string, unknown>;
    win.__TAURI_INTERNALS__ = {};
    try {
      invokeMock.mockResolvedValueOnce("pasted from native clipboard");
      const text = await readClipboardText();
      expect(invokeMock).toHaveBeenCalledWith("plugin:clipboard-manager|read_text");
      expect(text).toBe("pasted from native clipboard");

      invokeMock.mockResolvedValueOnce(undefined);
      await writeClipboardText("copied text");
      expect(invokeMock).toHaveBeenCalledWith("plugin:clipboard-manager|write_text", {
        text: "copied text",
      });
    } finally {
      delete win.__TAURI_INTERNALS__;
    }
  });
});
