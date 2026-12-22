// Per-underlying favorite option strikes persisted in localStorage.
//
// Favorites are stored as a map of underlying → canonical strike strings so
// switching underlying or expiry keeps the stars scoped to the right chain.

import {
  readStorage,
  writeStorage,
  type StorageLike,
} from "./persistence";

export const OPTIONS_FAVORITE_STRIKES_KEY = "matchengine-options-favorite-strikes";

export type OptionFavorites = Record<string, string[]>;

export function canonicalStrike(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const value = Number(trimmed);
  if (!Number.isFinite(value) || value <= 0) return null;
  return String(value);
}

export function parseOptionFavorites(raw: string | null): OptionFavorites {
  if (!raw) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {};
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
  const result: OptionFavorites = {};
  for (const [underlying, strikes] of Object.entries(parsed as Record<string, unknown>)) {
    const key = underlying.trim().toUpperCase();
    if (!key || !Array.isArray(strikes)) continue;
    const normalized = [...new Set(
      strikes
        .filter((entry): entry is string | number =>
          typeof entry === "string" || typeof entry === "number",
        )
        .map((entry) => canonicalStrike(String(entry)))
        .filter((entry): entry is string => entry !== null),
    )].sort((left, right) => Number(left) - Number(right));
    if (normalized.length > 0) result[key] = normalized;
  }
  return result;
}

export function isFavoriteStrike(
  favorites: OptionFavorites,
  underlying: string,
  strike: string,
): boolean {
  const key = underlying.trim().toUpperCase();
  const canonical = canonicalStrike(strike);
  return canonical !== null && (favorites[key] ?? []).includes(canonical);
}

export function toggleFavoriteStrike(
  favorites: OptionFavorites,
  underlying: string,
  strike: string,
): OptionFavorites {
  const key = underlying.trim().toUpperCase();
  const canonical = canonicalStrike(strike);
  if (!key || canonical === null) return favorites;
  const current = favorites[key] ?? [];
  const next = current.includes(canonical)
    ? current.filter((entry) => entry !== canonical)
    : [...current, canonical].sort((left, right) => Number(left) - Number(right));
  const updated: OptionFavorites = { ...favorites };
  if (next.length > 0) updated[key] = next;
  else delete updated[key];
  return updated;
}

export function readOptionFavorites(storage?: StorageLike | null): OptionFavorites {
  return parseOptionFavorites(
    storage === undefined
      ? readStorage(OPTIONS_FAVORITE_STRIKES_KEY)
      : readStorage(OPTIONS_FAVORITE_STRIKES_KEY, storage),
  );
}

export function writeOptionFavorites(
  favorites: OptionFavorites,
  storage?: StorageLike | null,
): void {
  const payload = JSON.stringify(favorites);
  if (storage === undefined) {
    writeStorage(OPTIONS_FAVORITE_STRIKES_KEY, payload);
  } else {
    writeStorage(OPTIONS_FAVORITE_STRIKES_KEY, payload, storage);
  }
}
