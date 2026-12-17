import { useCallback, useEffect, useRef, useState } from "react";

const REPO_URL = "https://github.com/raymondshe/matchengine-raft";
const STORAGE_KEY = "matchengine-terminal-starred";

/** Read the local star acknowledgement. GitHub cannot verify a star from a
 *  public browser session without OAuth, so this gate records an explicit
 *  confirmation instead of pretending to check the GitHub account. */
export function hasStarred(): boolean {
  try {
    const value = window.localStorage.getItem(STORAGE_KEY);
    return value === "1" || value === "skip";
  } catch {
    return false;
  }
}

export function rememberStarred(): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, "1");
  } catch {
    // Private browsing or a locked-down storage policy: keep the gate closed
    // for this page load rather than failing the terminal.
  }
}

/** A persisted Skip acknowledgement keeps the optional star prompt
 *  non-blocking on later visits. */
export function rememberSkipped(): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, "skip");
  } catch {
    // Storage unavailable: continue for this page load only.
  }
}

export function StarGate({
  onConfirm,
  onSkip,
}: {
  onConfirm: () => void;
  onSkip?: () => void;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const [opened, setOpened] = useState(false);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    const blockCancel = (event: Event) => event.preventDefault();
    dialog.addEventListener("cancel", blockCancel);
    return () => dialog.removeEventListener("cancel", blockCancel);
  }, []);

  const confirm = useCallback(() => {
    if (!opened) return;
    onConfirm();
  }, [onConfirm, opened]);

  return (
    <dialog
      ref={dialogRef}
      className="star-gate"
      aria-labelledby="star-gate-title"
      aria-describedby="star-gate-copy"
    >
      <div className="star-gate-card">
        <div className="star-gate-icon" aria-hidden="true">
          ★
        </div>
        <div className="star-gate-kicker">Open source</div>
        <h1 id="star-gate-title">Star matchengine-raft</h1>
        <p id="star-gate-copy" className="star-gate-copy">
          This terminal is part of the open-source <strong>matchengine-raft</strong> project.
          Star the repository on GitHub to support the work and unlock the terminal.
        </p>
        <a
          className="star-gate-primary"
          href={REPO_URL}
          target="_blank"
          rel="noreferrer"
          onClick={() => setOpened(true)}
        >
          <span aria-hidden="true">★</span> Star on GitHub <span aria-hidden="true">↗</span>
        </a>
        <button
          type="button"
          className="star-gate-confirm"
          disabled={!opened}
          onClick={confirm}
        >
          I've starred it
        </button>
        {onSkip ? (
          <button type="button" className="star-gate-skip" onClick={onSkip}>
            Skip for now — continue to demo
          </button>
        ) : null}
        <p className="star-gate-footnote">
          Optional: starring supports the project, but you can continue to the demo without
          opening GitHub.
        </p>
      </div>
    </dialog>
  );
}
