// Shared keyboard/accessibility helpers for the terminal. Keeping the
// navigation rules pure makes them testable without a browser DOM.

export type TabOrientation = "horizontal" | "vertical";

export type ChainCellPosition = {
  row: number;
  col: number;
};

export const CHAIN_GRID_COLS = 4;

export type ChainShortcut = "call" | "put" | "buy" | "sell";

/**
 * Resolve a roving-tabindex tab move. Returns the target tab index or null
 * when the key is not a navigation key for the tablist orientation.
 */
export function nextTabIndex(
  key: string,
  current: number,
  count: number,
  orientation: TabOrientation = "horizontal",
): number | null {
  if (count <= 0) return null;
  const normalized = ((Math.trunc(current) % count) + count) % count;
  const forward =
    orientation === "horizontal" ? key === "ArrowRight" : key === "ArrowDown";
  const backward =
    orientation === "horizontal" ? key === "ArrowLeft" : key === "ArrowUp";
  if (forward) return (normalized + 1) % count;
  if (backward) return (normalized - 1 + count) % count;
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  return null;
}

type TabKeyEvent = {
  key: string;
  preventDefault: () => void;
  currentTarget: EventTarget | null;
};

/**
 * Handle a tablist keydown: activate the next tab, prevent scrolling and
 * move DOM focus to the newly selected tab button.
 */
export function moveTabFocus(
  event: TabKeyEvent,
  currentIndex: number,
  count: number,
  onActivate: (index: number) => void,
  orientation: TabOrientation = "horizontal",
): boolean {
  const next = nextTabIndex(event.key, currentIndex, count, orientation);
  if (next === null) return false;
  event.preventDefault();
  onActivate(next);
  const source = event.currentTarget as HTMLElement | null;
  const container = source?.closest<HTMLElement>('[role="tablist"]') ?? source;
  const tabs = container?.querySelectorAll<HTMLElement>('[role="tab"]');
  tabs?.[next]?.focus();
  return true;
}

/**
 * Navigate the two-sided option chain grid. Columns are ordered left-to-right:
 * 0 = call ask, 1 = call bid, 2 = put bid, 3 = put ask. Cells that are absent,
 * non-trading or priced at zero are skipped by vertical and edge navigation.
 */
export function chainNextCell(
  available: ReadonlyArray<ReadonlyArray<boolean>>,
  current: ChainCellPosition,
  key: string,
): ChainCellPosition | null {
  const rows = available.length;
  if (rows === 0) return null;
  const { row, col } = current;
  if (row < 0 || row >= rows || col < 0 || col >= CHAIN_GRID_COLS) return null;

  if (key === "ArrowLeft" || key === "ArrowRight") {
    const step = key === "ArrowLeft" ? -1 : 1;
    for (let next = col + step; next >= 0 && next < CHAIN_GRID_COLS; next += step) {
      if (available[row]?.[next]) return { row, col: next };
    }
    return null;
  }
  if (key === "ArrowUp" || key === "ArrowDown") {
    const step = key === "ArrowUp" ? -1 : 1;
    for (let next = row + step; next >= 0 && next < rows; next += step) {
      if (available[next]?.[col]) return { row: next, col };
    }
    return null;
  }
  if (key === "Home" || key === "End") {
    const start = key === "Home" ? 0 : CHAIN_GRID_COLS - 1;
    const end = key === "Home" ? CHAIN_GRID_COLS : -1;
    const step = key === "Home" ? 1 : -1;
    for (let next = start; next !== end; next += step) {
      if (available[row]?.[next]) return { row, col: next };
    }
  }
  return null;
}

/** Single-key row shortcuts shared by chain rows and focused price cells. */
export function chainShortcutAction(key: string): ChainShortcut | null {
  if (key.length !== 1) return null;
  switch (key.toLowerCase()) {
    case "c":
      return "call";
    case "p":
      return "put";
    case "b":
      return "buy";
    case "s":
      return "sell";
    default:
      return null;
  }
}

export function directionWord(open: number, close: number): "Up" | "Down" | "Flat" {
  if (close > open) return "Up";
  if (close < open) return "Down";
  return "Flat";
}

export function clampIndex(value: number, count: number): number {
  if (count <= 0) return 0;
  return Math.max(0, Math.min(count - 1, Math.trunc(value)));
}
