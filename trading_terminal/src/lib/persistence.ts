// Browser storage helpers for terminal session preferences.
//
// User id, view, selected market, chart interval and view-specific filters are
// saved in localStorage so a reload (including the build-update Reload button)
// keeps the trader's session instead of dropping back to user 1 and defaults.
// Every helper tolerates missing/blocked storage and malformed values.

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

import {
  parseChartIndicators,
  type ChartIndicatorKey,
} from "./indicators";

export const TERMINAL_USER_KEY = "matchengine-terminal-user-id";
export const TERMINAL_VIEW_KEY = "matchengine-terminal-view";
export const TERMINAL_SYMBOL_KEY = "matchengine-terminal-symbol";
export const TERMINAL_INTERVAL_KEY = "matchengine-terminal-interval";
export const TERMINAL_BOOK_BUCKET_KEY = "matchengine-terminal-book-bucket";
export const TERMINAL_BOOK_TOTAL_KEY = "matchengine-terminal-book-total";
export const TERMINAL_TRADES_SIDE_KEY = "matchengine-terminal-trades-side";
export const TERMINAL_TRADES_MIN_QTY_KEY = "matchengine-terminal-trades-min-qty";
export const OPTIONS_WINDOW_KEY = "matchengine-options-window";
export const OPTIONS_MIN_STRIKE_KEY = "matchengine-options-min-strike";
export const OPTIONS_MAX_STRIKE_KEY = "matchengine-options-max-strike";
export const OPTIONS_GREEKS_PER_CONTRACT_KEY = "matchengine-options-greeks-per-contract";
export const WALLET_DIRECTION_KEY = "matchengine-wallet-direction";
export const WALLET_ROUTE_KEY = "matchengine-wallet-route";
export const WALLET_FROM_KEY = "matchengine-wallet-from";
export const WALLET_TO_KEY = "matchengine-wallet-to";
export const WALLET_HIDE_ZERO_KEY = "matchengine-wallet-hide-zero";

function defaultStorage(): StorageLike | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

export function readStorage(
  key: string,
  storage: StorageLike | null = defaultStorage(),
): string | null {
  if (!storage) return null;
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

export function writeStorage(
  key: string,
  value: string,
  storage: StorageLike | null = defaultStorage(),
): void {
  if (!storage) return;
  try {
    storage.setItem(key, value);
  } catch {
    // Storage is a convenience: a blocked area keeps this page session only.
  }
}

export const TERMINAL_CHART_INDICATORS_KEY = "matchengine-terminal-chart-indicators";

export function readStoredChartIndicators(
  storage: StorageLike | null = defaultStorage(),
): ChartIndicatorKey[] {
  return parseChartIndicators(readStorage(TERMINAL_CHART_INDICATORS_KEY, storage));
}

export function writeStoredChartIndicators(
  indicators: readonly ChartIndicatorKey[],
  storage: StorageLike | null = defaultStorage(),
): void {
  writeStorage(
    TERMINAL_CHART_INDICATORS_KEY,
    parseChartIndicators(indicators.join(",")).join(","),
    storage,
  );
}

export function parseStoredUserId(raw: string | null, fallback = 1): number {
  if (raw === null) return fallback;
  const trimmed = raw.trim();
  if (!trimmed) return fallback;
  const value = Number(trimmed);
  if (!Number.isFinite(value)) return fallback;
  const integer = Math.floor(value);
  return integer >= 0 ? integer : fallback;
}

export function readStoredUserId(
  storage: StorageLike | null = defaultStorage(),
): number {
  return parseStoredUserId(readStorage(TERMINAL_USER_KEY, storage));
}

export function writeStoredUserId(
  userId: number,
  storage: StorageLike | null = defaultStorage(),
): void {
  const normalized = Number.isFinite(userId) ? Math.max(0, Math.floor(userId)) : 0;
  writeStorage(TERMINAL_USER_KEY, String(normalized), storage);
}

export function parseStoredString(raw: string | null): string | null {
  if (raw === null) return null;
  const trimmed = raw.trim();
  return trimmed ? trimmed : null;
}

export function readStoredString(
  key: string,
  storage: StorageLike | null = defaultStorage(),
): string | null {
  return parseStoredString(readStorage(key, storage));
}

export function writeStoredString(
  key: string,
  value: string,
  storage: StorageLike | null = defaultStorage(),
): void {
  writeStorage(key, value, storage);
}

export function readStoredSymbol(
  storage: StorageLike | null = defaultStorage(),
): string | null {
  return readStoredString(TERMINAL_SYMBOL_KEY, storage);
}

export function writeStoredSymbol(
  symbol: string,
  storage: StorageLike | null = defaultStorage(),
): void {
  writeStoredString(TERMINAL_SYMBOL_KEY, symbol, storage);
}

export type StoredTerminalView = "spot" | "perp" | "delivery" | "options" | "wallet" | "grid";
const STORED_VIEWS: readonly StoredTerminalView[] = [
  "spot",
  "perp",
  "delivery",
  "options",
  "wallet",
  "grid",
];

export function parseStoredView(raw: string | null): StoredTerminalView | null {
  const value = parseStoredString(raw);
  if (!value) return null;
  if (value === "spots" || value === "trade") return "spot";
  if (value === "perpetuals") return "perp";
  if (value === "deliveries" || value === "delivery_futures") return "delivery";
  if (value === "grids" || value === "forex") return "grid";
  return STORED_VIEWS.includes(value as StoredTerminalView)
    ? (value as StoredTerminalView)
    : null;
}

export function readStoredView(
  storage: StorageLike | null = defaultStorage(),
): StoredTerminalView | null {
  return parseStoredView(readStorage(TERMINAL_VIEW_KEY, storage));
}

export function writeStoredView(
  view: StoredTerminalView,
  storage: StorageLike | null = defaultStorage(),
): void {
  writeStoredString(TERMINAL_VIEW_KEY, view, storage);
}

export function parseStoredChoice<T extends string>(
  raw: string | null,
  choices: readonly T[],
  fallback: T,
): T {
  const value = parseStoredString(raw);
  return value && choices.includes(value as T) ? (value as T) : fallback;
}
