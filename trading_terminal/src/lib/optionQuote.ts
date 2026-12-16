// Options margin-quote staleness helpers.
//
// The pricer advances the underlying's risk-checkpoint epoch about once per
// second. The ledger accepts a short placement whose quote epoch trails the
// current epoch by a small bounded window, so a human-paced click succeeds;
// when the window is still exceeded the ticket refreshes the quote and retries
// the order exactly once. These helpers keep that policy pure and testable.

/** Quote age at which the ticket flags the quote as likely to need a refresh. */
export const QUOTE_STALE_AGE_MS = 5_000;

/** Background quote refresh cadence while a ticket is open. */
export const QUOTE_REFRESH_MS = 4_000;

export function quoteAgeMs(fetchedAtMs: number, nowMs: number): number {
  if (!Number.isFinite(fetchedAtMs) || !Number.isFinite(nowMs)) return 0;
  return Math.max(0, nowMs - fetchedAtMs);
}

export function formatQuoteAge(ageMs: number): string {
  const seconds = Math.max(0, Math.floor(ageMs / 1000));
  if (seconds === 0) return "just now";
  if (seconds < 60) return `${seconds}s ago`;
  const minutes = Math.floor(seconds / 60);
  const remainder = seconds % 60;
  return remainder > 0 ? `${minutes}m ${remainder}s ago` : `${minutes}m ago`;
}

/**
 * Whether an error is the BFF's typed stale-risk rejection. Matches the
 * envelope kind (`options_stale_risk`) first and falls back to the message so
 * an older BFF that only sends `options rejected: stale_risk` still retries.
 */
export function isStaleRiskError(error: unknown): boolean {
  if (error && typeof error === "object" && "body" in error) {
    const body = (error as { body?: unknown }).body;
    if (body && typeof body === "object") {
      const envelope = body as {
        error?: { kind?: unknown; message?: unknown };
      };
      if (envelope.error?.kind === "options_stale_risk") return true;
      if (
        typeof envelope.error?.message === "string" &&
        /stale_risk/i.test(envelope.error.message)
      ) {
        return true;
      }
    }
  }
  const message = error instanceof Error ? error.message : String(error);
  return /options_stale_risk|stale_risk/i.test(message);
}

export const STALE_RISK_RETRY_COPY =
  "Margin quote expired — refreshing and retrying your order once…";

export const STALE_RISK_RETRIED_COPY =
  "Margin quote refreshed and the order retried once.";

export const STALE_RISK_FAILED_COPY =
  "The margin quote changed again while submitting. The ticket now shows the latest quote — review it and submit once more.";

export interface QuoteRetryResult<T, Q> {
  result: T;
  quote: Q;
  retried: boolean;
}

/**
 * Place once with the current quote. If the ledger rejects the quote epoch as
 * stale, fetch a fresh quote, publish it through `onQuote`, and place exactly
 * once more. Any other error, and a second stale rejection, propagates.
 */
export async function placeWithStaleRiskRetry<T, Q>(args: {
  quote: Q;
  place: (quote: Q) => Promise<T>;
  requote: () => Promise<Q>;
  onQuote: (quote: Q) => void;
}): Promise<QuoteRetryResult<T, Q>> {
  try {
    const result = await args.place(args.quote);
    return { result, quote: args.quote, retried: false };
  } catch (error) {
    if (!isStaleRiskError(error)) throw error;
    const fresh = await args.requote();
    args.onQuote(fresh);
    try {
      const result = await args.place(fresh);
      return { result, quote: fresh, retried: true };
    } catch (retryError) {
      if (isStaleRiskError(retryError)) {
        throw new Error(STALE_RISK_FAILED_COPY);
      }
      throw retryError;
    }
  }
}
