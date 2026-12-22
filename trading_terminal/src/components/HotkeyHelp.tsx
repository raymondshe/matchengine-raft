// Keyboard shortcut cheat sheet (`?`).

export const HOTKEYS: Array<{ keys: string; action: string }> = [
  { keys: "?", action: "Open or close this shortcut sheet" },
  { keys: "Alt + 1 / 2 / 3 / 4 / 5", action: "Switch to Spots / Perpetuals / Delivery / Options / Wallet" },
  { keys: "Alt + B", action: "Select Buy on the active ticket" },
  { keys: "Alt + S", action: "Select Sell on the active ticket" },
  { keys: "Enter", action: "Submit the ticket (opens the confirmation summary)" },
  { keys: "Esc", action: "Close the shortcut sheet or confirmation" },
];

export function HotkeyHelp({ open, onClose }: { open: boolean; onClose: () => void }) {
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
          <button type="button" className="ghost" onClick={onClose} aria-label="Close shortcuts">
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
