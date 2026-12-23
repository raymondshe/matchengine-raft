// Keyboard shortcut cheat sheet (`?`).

import { useEffect, useRef } from "react";

export const HOTKEYS: Array<{ keys: string; action: string }> = [
  { keys: "?", action: "Open or close this shortcut sheet" },
  { keys: "Alt + 1 / 2 / 3 / 4 / 5", action: "Switch to Spots / Perpetuals / Delivery / Options / Wallet" },
  { keys: "Alt + B", action: "Select Buy on the active ticket" },
  { keys: "Alt + S", action: "Select Sell on the active ticket" },
  { keys: "Arrows", action: "Move between option chain prices, or switch tabs" },
  { keys: "B / S in chain", action: "Buy or sell the focused call/put contract" },
  { keys: "C / P in chain", action: "Select the call or put mark for the focused strike" },
  { keys: "Enter", action: "Activate the focused control or submit the ticket" },
  { keys: "Esc", action: "Close the shortcut sheet, drawer or notification popover" },
];

export function HotkeyHelp({ open, onClose }: { open: boolean; onClose: () => void }) {
  const closeRef = useRef<HTMLButtonElement | null>(null);
  const previousFocus = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (!open) return;
    previousFocus.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const frame = requestAnimationFrame(() => closeRef.current?.focus({ preventScroll: true }));
    return () => {
      cancelAnimationFrame(frame);
      previousFocus.current?.focus({ preventScroll: true });
    };
  }, [open]);

  if (!open) return null;
  return (
    <div className="modal-backdrop" role="presentation" onClick={onClose}>
      <section
        className="hotkey-sheet panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="hotkey-title"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="panel-head">
          <h2 id="hotkey-title">Keyboard shortcuts</h2>
          <button
            ref={closeRef}
            type="button"
            className="ghost"
            onClick={onClose}
            aria-label="Close shortcuts"
          >
            ✕
          </button>
        </div>
        <table className="data-table compact">
          <tbody>
            {HOTKEYS.map((entry) => (
              <tr key={entry.keys}>
                <td>
                  <kbd>{entry.keys}</kbd>
                </td>
                <td>{entry.action}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
    </div>
  );
}
