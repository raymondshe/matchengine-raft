// Redeploy detection for long-lived terminal tabs.
//
// A tab that was opened before an image roll keeps executing the old bundle
// until it is reloaded. That is how a fixed client can keep showing an error
// banner for hours. Vite emits a hashed entry script, so a no-cache read of
// the SPA shell is enough to notice that the bundle changed and reload once.

const ENTRY_ASSET = /\/assets\/index-[A-Za-z0-9_-]+\.js/;
const RELOAD_GUARD = "terminal-build-reload";
const RELOAD_GUARD_MS = 30_000;

/** The hashed Vite entry script among a set of script URLs, if any. */
export function entryFromScripts(scripts: Iterable<string>): string | null {
  for (const src of scripts) {
    const match = ENTRY_ASSET.exec(src);
    if (match) return match[0];
  }
  return null;
}

/** The hashed Vite entry script in an SPA shell document, if any. */
export function entryFromHtml(html: string): string | null {
  for (const match of html.matchAll(/<script[^>]*\ssrc="([^"]+)"/g)) {
    const entry = ENTRY_ASSET.exec(match[1]);
    if (entry) return entry[0];
  }
  return null;
}

/**
 * Reload the page when a redeploy replaces the hashed entry bundle.
 *
 * Polling is paused in hidden tabs and checked once when the tab becomes
 * visible again. Returns a stop function; dev servers (no hashed entry) are
 * left alone.
 */
export function watchForNewBuild(intervalMs = 60_000): () => void {
  if (typeof window === "undefined") return () => {};
  const current = entryFromScripts(
    [...document.scripts].map((script) => script.src).filter(Boolean),
  );
  if (!current) return () => {};

  let stopped = false;
  let checking = false;
  const check = async () => {
    if (stopped || checking || document.visibilityState === "hidden") return;
    checking = true;
    try {
      const response = await fetch(
        `${window.location.pathname}?build-check=${Date.now()}`,
        { cache: "no-store" },
      );
      if (!response.ok) return;
      const next = entryFromHtml(await response.text());
      if (next && next !== current && !stopped) {
        // Two pods can briefly serve different shells during a surge roll.
        // Do not let that bounce the page in a tight loop. Storage can be
        // blocked in hardened browsers; a storage failure must never suppress
        // the reload that ships a fixed client.
        let last = 0;
        try {
          last = Number(window.sessionStorage.getItem(RELOAD_GUARD) ?? 0);
        } catch {
          last = 0;
        }
        if (Date.now() - last > RELOAD_GUARD_MS) {
          try {
            window.sessionStorage.setItem(RELOAD_GUARD, String(Date.now()));
          } catch {
            // In-memory tab only; the next load should already match.
          }
          window.location.reload();
        }
      }
    } catch {
      // A transient network failure is retried on the next interval.
    } finally {
      checking = false;
    }
  };

  const timer = window.setInterval(() => void check(), intervalMs);
  const onVisible = () => {
    if (!document.hidden) void check();
  };
  document.addEventListener("visibilitychange", onVisible);
  return () => {
    stopped = true;
    window.clearInterval(timer);
    document.removeEventListener("visibilitychange", onVisible);
  };
}
