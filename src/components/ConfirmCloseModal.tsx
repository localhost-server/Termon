import { useEffect } from "react";
import { detectIsMac } from "../lib/shortcuts";

export interface ConfirmCloseModalProps {
  open: boolean;
  activeSessionCount: number;
  activeCommands: string[];
  undoGraceSecs?: number;
  onConfirm: () => void;
  onCancel: () => void;
}

export function ConfirmCloseModal({
  open,
  activeSessionCount,
  activeCommands,
  undoGraceSecs = 0,
  onConfirm,
  onCancel,
}: ConfirmCloseModalProps) {
  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onCancel();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, onCancel]);

  if (!open) {
    return null;
  }

  const sessionLabel = activeSessionCount === 1 ? "active session" : "active sessions";

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          onCancel();
        }
      }}
    >
      <div
        className="modal-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="confirm-close-title"
      >
        <h2 id="confirm-close-title" className="modal-card__title">
          Close {activeSessionCount} {sessionLabel}?
        </h2>

        <p className="modal-card__body">
          {undoGraceSecs > 0 ? (
            <>
              The following commands are currently running. Closing keeps them alive for{" "}
              <strong>{undoGraceSecs}s</strong> in Undo Grace — reopen Termon or press{" "}
              <code>{detectIsMac() ? "⌘⇧T" : "Ctrl+Shift+T"}</code> within {undoGraceSecs}s to
              reattach live without interrupting running tasks.
            </>
          ) : (
            <>
              The following commands are currently running. Closing will snapshot your scrollback,
              folders, and command log so you can reopen everything with{" "}
              <code>{detectIsMac() ? "⌘⇧T" : "Ctrl+Shift+T"}</code>.
            </>
          )}
        </p>

        {activeCommands.length > 0 && (
          <div className="modal-card__chips" aria-label="Running commands">
            {activeCommands.map((cmd, idx) => (
              <span key={`${cmd}-${idx}`} className="modal-card__chip">
                {cmd}
              </span>
            ))}
          </div>
        )}

        <div className="modal-card__actions">
          <button type="button" className="btn btn--secondary" onClick={onCancel}>
            Cancel
          </button>
          <button type="button" className="btn btn--danger" onClick={onConfirm} autoFocus>
            Close &amp; Save
          </button>
        </div>
      </div>
    </div>
  );
}
