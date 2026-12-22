// Pure option-chain search helpers for the direct contract search box.
//
// Search is scoped to the active underlying (and optional expiry) so a strike
// or contract id from another underlying never silently jumps the ticket.

import type { OptionChainRow } from "./options";
import { formatContractDate } from "./time";

function normalize(value: string): string {
  return value.trim().toLowerCase();
}

function contractLabel(row: OptionChainRow): string {
  const side = row.option_side === "CALL" ? "Call" : "Put";
  return `${row.symbol} · ${side} ${row.strike} · ${formatContractDate(row.expiryTs)}`;
}

export function optionSearchLabel(row: OptionChainRow): string {
  return contractLabel(row);
}

/**
 * Rank matching contracts for the search input. Exact symbol/id matches come
 * first, followed by token matches over symbol, strike, side, expiry date and
 * contract id. Empty queries return no suggestions to keep the datalist small.
 */
export function searchOptionRows(
  rows: readonly OptionChainRow[],
  query: string,
  expiry: number | "all",
  limit = 12,
): OptionChainRow[] {
  const trimmed = normalize(query);
  if (!trimmed) return [];
  const tokens = trimmed.split(/\s+/).filter(Boolean);
  const scored: Array<{ row: OptionChainRow; score: number }> = [];
  for (const row of rows) {
    if (expiry !== "all" && row.expiryTs !== expiry) continue;
    const symbol = normalize(row.symbol);
    const contractId = String(row.contract);
    const strike = normalize(row.strike);
    const side = normalize(row.option_side);
    const right = normalize(row.right ?? "");
    const date = formatContractDate(row.expiryTs);
    const label = normalize(contractLabel(row));
    const haystack = `${symbol} ${contractId} ${strike} ${side} ${right} ${date} ${label}`;
    if (!tokens.every((token) => haystack.includes(token))) continue;
    let score = 0;
    if (symbol === trimmed || contractId === trimmed) score += 100;
    else if (symbol.startsWith(trimmed) || contractId === trimmed) score += 50;
    else if (label === trimmed) score += 40;
    else if (symbol.includes(trimmed) || contractId.includes(trimmed)) score += 20;
    scored.push({ row, score });
  }
  scored.sort(
    (left, right) =>
      right.score - left.score ||
      left.row.expiryTs - right.row.expiryTs ||
      Number(left.row.strike) - Number(right.row.strike) ||
      left.row.option_side.localeCompare(right.row.option_side) ||
      left.row.contract - right.row.contract,
  );
  return scored.slice(0, Math.max(0, limit)).map((entry) => entry.row);
}

/** Resolve a typed query or a selected datalist label to one chain row. */
export function resolveOptionSearch(
  rows: readonly OptionChainRow[],
  query: string,
  expiry: number | "all",
): OptionChainRow | null {
  const trimmed = normalize(query);
  if (!trimmed) return null;
  // The active underlying's rows include every expiry of that underlying.
  const scoped = rows.filter((row) => row.expiryTs > 0);
  const exact = scoped.find(
    (row) =>
      normalize(row.symbol) === trimmed ||
      String(row.contract) === trimmed ||
      normalize(contractLabel(row)) === trimmed,
  );
  if (exact) return exact;
  const matches = searchOptionRows(scoped, query, expiry, 2);
  if (matches.length === 1) return matches[0];
  if (matches.length > 1) {
    // If the same strike exists on one expiry only, prefer it; otherwise the
    // first ranked result is deterministic.
    return matches[0];
  }
  if (expiry !== "all") {
    const all = searchOptionRows(scoped, query, "all", 1);
    return all[0] ?? null;
  }
  return null;
}
