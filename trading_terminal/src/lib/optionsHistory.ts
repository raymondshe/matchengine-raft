// Options history pagination and status labels. The BFF serves one bounded
// cursor page (newest-first created_seq) per call; the terminal loads one page
// when the history tab opens and appends only on explicit "Load more" clicks,
// capped by a row/page ceiling so the table stays bounded.

import type { OptionOrderView } from "./options";

export const OPTION_HISTORY_PAGE_LIMIT = 100;
export const OPTION_HISTORY_MAX_ROWS = 500;
export const OPTION_HISTORY_MAX_PAGES = 5;
export const OPTION_HISTORY_RECENT_LIMIT = 50;

export interface OptionOrderHistoryPageLike {
  orders: OptionOrderView[];
  nextBefore: string | null;
  hasMore: boolean;
}

export function nextOptionHistoryLimit(loaded: number): number {
  const remaining = Math.max(1, OPTION_HISTORY_MAX_ROWS - Math.max(0, loaded));
  return Math.min(OPTION_HISTORY_PAGE_LIMIT, remaining);
}

function orderSeq(row: OptionOrderView): number {
  return Number(row.order.created_seq ?? 0);
}

function sortOptionOrdersNewestFirst(rows: OptionOrderView[]): OptionOrderView[] {
  return rows.sort((left, right) => {
    const seq = orderSeq(right) - orderSeq(left);
    if (seq !== 0) return seq;
    return String(right.order.id).localeCompare(String(left.order.id));
  });
}

export function mergeOptionOrderHistory(
  recent: readonly OptionOrderView[],
  history: readonly OptionOrderView[] | null,
): OptionOrderView[] {
  const byId = new Map<string, OptionOrderView>();
  for (const row of history ?? []) {
    byId.set(String(row.order.id), row);
  }
  for (const row of recent) {
    byId.set(String(row.order.id), row);
  }
  const rows = [...byId.values()];
  if (history) sortOptionOrdersNewestFirst(rows);
  return rows;
}

/** Clamp the live snapshot used by the history preview/overlay to its newest rows. */
export function boundOptionHistoryRecent(
  recent: readonly OptionOrderView[],
  limit = OPTION_HISTORY_RECENT_LIMIT,
): OptionOrderView[] {
  return sortOptionOrdersNewestFirst([...recent]).slice(0, Math.max(0, limit));
}

/**
 * Overlay live recent rows over loaded cursor pages without leaking older
 * snapshot rows that sit beyond the loaded page boundary. The result stays
 * capped at the UI row ceiling.
 */
export function mergeBoundedOptionHistory(args: {
  recent: readonly OptionOrderView[];
  history: readonly OptionOrderView[];
}): OptionOrderView[] {
  if (args.history.length === 0) return [];
  let oldestSeq = Number.POSITIVE_INFINITY;
  for (const row of args.history) {
    oldestSeq = Math.min(oldestSeq, orderSeq(row));
  }
  const recentInRange = args.recent.filter((row) => orderSeq(row) >= oldestSeq);
  const merged = mergeOptionOrderHistory(recentInRange, args.history);
  return merged.length > OPTION_HISTORY_MAX_ROWS
    ? merged.slice(0, OPTION_HISTORY_MAX_ROWS)
    : merged;
}

export interface MergedOptionHistoryPage {
  rows: OptionOrderView[];
  loaded: number;
  hasMore: boolean;
  nextBefore: string | null;
  truncated: boolean;
}

/**
 * Merge one cursor page into the previously loaded history and enforce the
 * UI row/page cap. Cursors must be present and advancing while more pages are
 * allowed; once the cap is reached the cursor is dropped and `truncated` tells
 * the UI that older rows remain on the server but are not loaded.
 */
export function mergeOptionHistoryPage(args: {
  existing: readonly OptionOrderView[];
  page: OptionOrderHistoryPageLike;
  pages: number;
  before: string | null;
}): MergedOptionHistoryPage {
  const merged = mergeOptionOrderHistory([], [...args.existing, ...args.page.orders]);
  const overflow = merged.length > OPTION_HISTORY_MAX_ROWS;
  const rows = overflow ? merged.slice(0, OPTION_HISTORY_MAX_ROWS) : merged;
  const capReached =
    overflow ||
    rows.length >= OPTION_HISTORY_MAX_ROWS ||
    args.pages >= OPTION_HISTORY_MAX_PAGES;
  const truncated = overflow || (args.page.hasMore && capReached);
  const hasMore = args.page.hasMore && !truncated;
  let nextBefore: string | null = null;
  if (hasMore) {
    const next = args.page.nextBefore?.trim() ?? "";
    if (!next) {
      throw new Error("options history cursor missing");
    }
    if (next === args.before) {
      throw new Error("options history cursor did not advance");
    }
    nextBefore = next;
  }
  return { rows, loaded: rows.length, hasMore, nextBefore, truncated };
}

export type OptionHistoryStatus = "idle" | "loading" | "loaded" | "error";

export interface OptionHistoryViewState {
  status: OptionHistoryStatus;
  loaded: number;
  recent: number;
  hasMore: boolean;
  loadingMore: boolean;
  nextBefore: string | null;
  truncated: boolean;
  error: string | null;
}

export function initialOptionHistoryViewState(recent = 0): OptionHistoryViewState {
  return {
    status: "idle",
    loaded: 0,
    recent,
    hasMore: false,
    loadingMore: false,
    nextBefore: null,
    truncated: false,
    error: null,
  };
}

export function optionHistoryTabCount(
  state: Pick<
    OptionHistoryViewState,
    "status" | "loaded" | "recent" | "hasMore" | "truncated"
  >,
): string {
  if (state.status === "loading") {
    return state.loaded > state.recent
      ? `${state.loaded} loaded`
      : `${state.recent} recent`;
  }
  if (state.status === "loaded") {
    if (state.loaded === 0) return `${state.recent} recent`;
    return `${state.loaded}${state.hasMore || state.truncated ? "+" : ""}`;
  }
  return `${state.recent} recent`;
}

export function optionHistoryStatusText(state: OptionHistoryViewState): string {
  if (state.status === "idle") {
    return `Recent ${state.recent} orders in the live snapshot — open History to load more orders.`;
  }
  if (state.status === "loading") {
    return `Loading order history… loaded ${state.loaded} so far · recent snapshot ${state.recent}`;
  }
  if (state.status === "error") {
    const detail = state.error ? `: ${state.error}` : "";
    return `Could not load order history${detail}. Loaded ${state.loaded} · recent snapshot ${state.recent}`;
  }
  if (state.loadingMore) {
    return `Loading more order history… loaded ${state.loaded} so far · recent snapshot ${state.recent}`;
  }
  if (state.error) {
    const detail = state.error ? `: ${state.error}` : "";
    return `Could not load more order history${detail}. Loaded ${state.loaded}${
      state.hasMore ? " · more available" : ""
    } · recent snapshot ${state.recent}`;
  }
  if (state.truncated) {
    return `Loaded ${state.loaded} orders (UI limit ${OPTION_HISTORY_MAX_ROWS}; more history remains on the server) · recent snapshot ${state.recent}`;
  }
  if (state.hasMore) {
    return `Loaded ${state.loaded} orders · more available · recent snapshot ${state.recent}`;
  }
  return `Loaded ${state.loaded} orders · recent snapshot ${state.recent}`;
}
