// Redeploy detection for long-lived terminal tabs.
//
// A tab that was opened before an image roll keeps executing the old bundle
// until it is reloaded. That is how a fixed client can keep showing an error
// banner for hours. Vite emits a hashed entry script, so a no-cache read of
// the SPA shell is enough to notice that the bundle changed.
//
// The watcher only reports the new entry; it never reloads silently. The app
// shows an explicit Reload notice so a trader is not interrupted mid-order and
// the persisted session (user, market, view, filters) carries across reloads.

const ENTRY_ASSET = /\/assets\/index-[A-Za-z0-9_-]+\.js/;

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
 * Watch for a redeploy replacing the hashed entry bundle and call `onUpdate`
 * with the new entry path once per observed bundle.
 *
 * Polling is paused in hidden tabs and checked once when the tab becomes
 * visible again. Returns a stop function; dev servers (no hashed entry) are
 * left alone.
 */
export function watchForNewBuild(
  intervalMs = 60_000,
  onUpdate?: (entry: string) => void,
): () => void {
  if (typeof window === "undefined") return () => {};
  const current = entryFromScripts(
    [...document.scripts].map((script) => script.src).filter(Boolean),
  );
  if (!current) return () => {};

  let stopped = false;
  let checking = false;
  let lastReported: string | null = null;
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
      if (next && next !== current && next !== lastReported && !stopped) {
        lastReported = next;
        onUpdate?.(next);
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
