// Options history pagination and status labels. The BFF serves one bounded
// cursor page (newest-first created_seq) per call; the terminal exhausts the
// underlying-wide history when the user opens the history tab.

import type { OptionOrderView } from "./options";

export const OPTION_HISTORY_PAGE_LIMIT = 512;
export const OPTION_HISTORY_MAX_PAGES = 128;

export interface OptionOrderHistoryPageLike {
  orders: OptionOrderView[];
  nextBefore: string | null;
  hasMore: boolean;
}

export interface OptionHistoryLoadResult {
  rows: OptionOrderView[];
  pages: number;
  truncated: boolean;
}

export async function collectOptionOrderHistory(
  fetchPage: (before: string | null) => Promise<OptionOrderHistoryPageLike>,
  options: {
    maxPages?: number;
    onPage?: (rows: OptionOrderView[]) => void;
  } = {},
): Promise<OptionHistoryLoadResult> {
  const maxPages = Math.max(1, options.maxPages ?? OPTION_HISTORY_MAX_PAGES);
  const byId = new Map<string, OptionOrderView>();
  const seenCursors = new Set<string>();
  let before: string | null = null;
  let pages = 0;
  let truncated = false;
  while (true) {
    if (pages >= maxPages) {
      truncated = true;
      break;
    }
    const page = await fetchPage(before);
    pages += 1;
    for (const row of page.orders) {
      byId.set(String(row.order.id), row);
    }
    options.onPage?.([...byId.values()]);
    if (!page.hasMore) break;
    const next = page.nextBefore?.trim() ?? "";
    if (!next) {
      throw new Error("options history cursor missing");
    }
    if (next === before || seenCursors.has(next)) {
      throw new Error("options history cursor did not advance");
    }
    seenCursors.add(next);
    before = next;
  }
  return { rows: [...byId.values()], pages, truncated };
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
  if (history) {
    rows.sort((left, right) => {
      const seq =
        Number(right.order.created_seq ?? 0) - Number(left.order.created_seq ?? 0);
      if (seq !== 0) return seq;
      return String(right.order.id).localeCompare(String(left.order.id));
    });
  }
  return rows;
}

export type OptionHistoryStatus = "idle" | "loading" | "loaded" | "error";

export interface OptionHistoryViewState {
  status: OptionHistoryStatus;
  loaded: number;
  recent: number;
  total: number | null;
  truncated: boolean;
  error: string | null;
}

export function optionHistoryTabCount(
  state: Pick<OptionHistoryViewState, "status" | "loaded" | "recent">,
): string {
  if (state.status === "loading") {
    return state.loaded > state.recent
      ? `${state.loaded} loaded`
      : `${state.recent} recent`;
  }
  if (state.status === "loaded") return String(state.loaded);
  return `${state.recent} recent`;
}

export function optionHistoryStatusText(state: OptionHistoryViewState): string {
  if (state.status === "idle") {
    return `Recent ${state.recent} orders in the live snapshot — open History to load all orders.`;
  }
  if (state.status === "loading") {
    return `Loading order history… loaded ${state.loaded} so far · recent snapshot ${state.recent}`;
  }
  if (state.status === "error") {
    const detail = state.error ? `: ${state.error}` : "";
    return `Could not load full history${detail}. Loaded ${state.loaded} · recent snapshot ${state.recent}`;
  }
  const total = state.total ?? state.loaded;
  if (state.truncated) {
    return `Loaded ${state.loaded} orders (more history available; pagination limit reached) · recent snapshot ${state.recent}`;
  }
  return `Loaded ${state.loaded} of ${total} orders · recent snapshot ${state.recent}`;
}
