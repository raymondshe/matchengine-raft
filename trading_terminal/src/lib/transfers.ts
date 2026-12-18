// Exact transfer validation, Max flooring, leg-state mapping and history
// filtering shared by Wallet, the perp bridge strip and options margin.

import {
  compareDecimalStrings,
  decimalPlaces,
  floorDecimal,
  signedDecimalParts,
} from "./decimal";
import { errorDetails, humanizeDeskError } from "./deskErrors";
import type { DeskTransferAccount, DeskWalletTransfer } from "./types";

export interface AmountValidation {
  valid: boolean;
  error?: string;
  normalized?: string;
}

export function floorMaxAmount(balance: string, decimals: number): string {
  const floored = floorDecimal(balance || "0", decimals);
  return floored && floored !== "0" ? floored : "0";
}

export function validateTransferAmount(
  raw: string,
  available: string,
  asset: string,
  decimals = 18,
): AmountValidation {
  const amount = raw.trim();
  if (!amount) return { valid: false, error: "Enter an amount." };
  if (!/^\d+(?:\.\d+)?$/.test(amount)) {
    return { valid: false, error: "Enter a valid positive amount." };
  }
  const parsed = signedDecimalParts(amount);
  if (!parsed || parsed.digits <= 0n) {
    return { valid: false, error: "Enter an amount greater than zero." };
  }
  const precision = decimalPlaces(amount) ?? 0;
  if (precision > Math.max(0, Math.trunc(decimals))) {
    return {
      valid: false,
      error: `Amount supports at most ${Math.max(0, Math.trunc(decimals))} decimals for ${asset}.`,
    };
  }
  if (compareDecimalStrings(amount, available || "0") > 0) {
    return {
      valid: false,
      error: `Amount exceeds the available ${asset} balance.`,
    };
  }
  return { valid: true, normalized: amount };
}

/**
 * Map technical ledger bridge states to three trader-facing phases. Only the
 * ledger's terminal `complete`/`failed` states are final; intermediate legs
 * (`spot_source_applied`, `spot_destination_applied`, `perp_applied`,
 * `options_applied`) are still Pending because one side's balance has not
 * moved yet.
 */
export function legStateLabel(state: string): string {
  const value = (state ?? "").trim().toLowerCase();
  if (value === "failed" || value.includes("fail") || value.includes("reject")) return "Failed";
  if (value === "complete" || value === "completed") return "Completed";
  return "Pending";
}

export function isPendingTransferState(state: string): boolean {
  return legStateLabel(state) === "Pending";
}

/** True while any transfer still needs bridge progress polling. */
export function hasPendingTransfers(entries: readonly { state: string }[]): boolean {
  return entries.some((entry) => isPendingTransferState(entry.state));
}

/** True when a bridge leg moved out of pending into a terminal state. */
export function transferNeedsAssetRefresh(
  previousState: string | undefined,
  nextState: string,
): boolean {
  if (previousState === undefined) return false;
  return isPendingTransferState(previousState) && !isPendingTransferState(nextState);
}

export function transferStateTone(state: string): "good" | "bad" | "warn" {
  const label = legStateLabel(state);
  return label === "Completed" ? "good" : label === "Failed" ? "bad" : "warn";
}

export function friendlyTransferError(error: unknown): string {
  const details = errorDetails(error);
  if (/failed to deserialize|invalid digit|invalid type|bad request/i.test(details.message)) {
    return "Enter a valid amount and check the selected accounts.";
  }
  return humanizeDeskError(error);
}

export interface TransferHistoryFilters {
  direction?: "all" | "deposit" | "withdraw";
  route?: "all" | DeskTransferAccount;
  fromMs?: number | null;
  toMs?: number | null;
  page?: number;
  pageSize?: number;
}

export function transferRouteAccounts(entry: Pick<DeskWalletTransfer, "direction" | "account" | "from" | "to">): {
  from: DeskTransferAccount;
  to: DeskTransferAccount;
} {
  const derivative = (entry.account ?? "perp") as DeskTransferAccount;
  return {
    from: entry.from ?? (entry.direction === "withdraw" ? derivative : "spot"),
    to: entry.to ?? (entry.direction === "withdraw" ? "spot" : derivative),
  };
}

export function filterTransferHistory(
  entries: DeskWalletTransfer[],
  filters: TransferHistoryFilters,
): { rows: DeskWalletTransfer[]; total: number; pages: number; page: number } {
  const pageSize = Math.max(1, Math.trunc(filters.pageSize ?? 10));
  const filtered = entries.filter((entry) => {
    if (filters.direction && filters.direction !== "all" && entry.direction !== filters.direction) {
      return false;
    }
    const route = transferRouteAccounts(entry);
    if (filters.route && filters.route !== "all" && route.from !== filters.route && route.to !== filters.route) {
      return false;
    }
    if (filters.fromMs && entry.created_ms < filters.fromMs) return false;
    if (filters.toMs && entry.created_ms > filters.toMs) return false;
    return true;
  })
    .sort((left, right) => right.created_ms - left.created_ms || right.updated_seq - left.updated_seq);
  const pages = Math.max(1, Math.ceil(filtered.length / pageSize));
  const page = Math.min(Math.max(1, Math.trunc(filters.page ?? 1)), pages);
  const start = (page - 1) * pageSize;
  return { rows: filtered.slice(start, start + pageSize), total: filtered.length, pages, page };
}

export function clearRouteNoticeOnChange(
  previous: string,
  next: string,
  clear: () => void,
): void {
  if (previous !== next) clear();
}


/** Merge shared spot-ledger balances across spot targets, deduped by asset. */
export function mergeSpotBalances(
  assetsByTarget: Record<string, { balances?: Array<{ asset: string; free: string; locked: string }> } | null>,
  spotTargetIds: string[],
): Array<{ asset: string; free: string; locked: string }> {
  const merged = new Map<string, { asset: string; free: string; locked: string }>();
  for (const id of spotTargetIds) {
    for (const balance of assetsByTarget[id]?.balances ?? []) {
      if (!merged.has(balance.asset)) merged.set(balance.asset, balance);
    }
  }
  return [...merged.values()].sort((left, right) => left.asset.localeCompare(right.asset));
}
