// Classification for background feed failures.
//
// Polling loops retry every second, so a dropped connection, a request
// timeout or a proxy 502/503/504 during a pod roll must stay silent. Real API
// rejections (400/404/422) still belong in the warning banner because the user
// has to act on them.

export function isTransientFeedError(error: unknown): boolean {
  const status =
    typeof error === "object" && error !== null && "status" in error
      ? Number((error as { status?: unknown }).status)
      : NaN;
  if (status === 502 || status === 503 || status === 504) return true;
  if (error instanceof DOMException && error.name === "AbortError") return true;
  const message = error instanceof Error ? error.message : String(error);
  return /failed to fetch|networkerror|load failed|aborted|timed out|bad gateway|service unavailable|gateway timeout/i.test(
    message,
  );
}
