// Per-(target,userId) request/session guard used by the desk state loader.
// A response from an older target or user must never overwrite the current
// desk snapshot, even if it resolves after the new session started.

export type TerminalViewName = "spot" | "perp" | "delivery" | "options" | "wallet" | "grid";

const OPTIONS_ONLY_PARAMS = ["underlying", "expiry", "contract", "tab"] as const;

/**
 * Canonical view query used by the URL-addressable terminal. Leaving options
 * strips its deep-link/filter parameters (`underlying`, `expiry`, `contract`,
 * `tab`) so a spot/wallet URL does not carry a stale options selection. When
 * `userId` is supplied it replaces any stale `user_id` so the visible trading
 * user and the URL stay consistent.
 */
export function applyViewToSearch(
  search: string,
  view: TerminalViewName,
  userId?: number,
): string {
  const params = new URLSearchParams(search);
  params.set("view", view);
  if (userId !== undefined) {
    const normalized = Number.isFinite(userId) ? Math.max(0, Math.floor(userId)) : 0;
    params.set("user_id", String(normalized));
  }
  if (view !== "options") {
    for (const key of OPTIONS_ONLY_PARAMS) params.delete(key);
  }
  const next = params.toString();
  return next ? `?${next}` : "";
}

/**
 * Resolve the initial product view from an explicit `?view=`, the `/options`
 * path, an options deep link, and finally the persisted last view. An explicit
 * view query wins over the pathname so switching away from `/options` and
 * reloading does not snap back to options.
 */
export function resolveInitialView(
  search: string,
  pathname: string,
  stored: TerminalViewName | null,
): TerminalViewName {
  const params = new URLSearchParams(search);
  const view = params.get("view");
  if (view === "options") return "options";
  if (view === "wallet") return "wallet";
  if (view === "grid" || view === "grids" || view === "forex") return "grid";
  if (view === "delivery" || view === "deliveries") return "delivery";
  if (view === "perp" || view === "perpetuals") return "perp";
  if (view === "spot" || view === "spots" || view === "trade") return "spot";
  if (pathname === "/options") return "options";
  if (params.has("underlying") || params.has("expiry") || params.has("contract")) {
    return "options";
  }
  return stored ?? "spot";
}

export function deskSessionKey(target: string, userId: number): string {
  return `${target}:${userId}`;
}

export interface SessionRequest {
  key: string;
  generation: number;
}

export class SessionRequestGate {
  private key = "";
  private generation = 0;

  begin(target: string, userId: number): SessionRequest {
    const key = deskSessionKey(target, userId);
    if (key !== this.key) {
      this.key = key;
    }
    this.generation += 1;
    return { key, generation: this.generation };
  }

  isCurrent(request: SessionRequest): boolean {
    return request.key === this.key && request.generation === this.generation;
  }

  /** The active session key after the most recent `begin`. */
  currentKey(): string {
    return this.key;
  }
}

/** Keeps a cached value only when it belongs to the active session key. */
export function sessionValue<T>(
  snapshot: { key: string; value: T } | null | undefined,
  activeKey: string,
): T | null {
  return snapshot && snapshot.key === activeKey ? snapshot.value : null;
}
