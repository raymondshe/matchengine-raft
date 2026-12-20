// Options BFF client for the chain-first terminal.
//
// The browser never talks to the options ledger or engine directly: every read
// and mutation goes through the order-system BFF (`/options/v1`). Values are
// 18-scale `Fixed` decimals serialized as strings. Ledger reads use snake_case
// field names; the pricer/chain views and `/options/v1/contract` use camelCase.

import { newClientId } from "./desk";

const TIMEOUT_MS = 8000;

export type OptionSide = "Buy" | "Sell";
export type OptionMarginMode = "standard" | "market_maker";

export interface OptionContract {
  contractId: number;
  target: number;
  symbolId: number;
  symbol: string;
  underlying: string;
  underlyingId: number;
  strike: string;
  right: "call" | "put";
  expiryTs: number;
  lastTradeTs: number;
  settlementTs: number;
  cutoffTime?: number;
  multiplier: string;
  priceTick: string;
  qtyStep: string;
  minOrder: string;
  maxOrder: string;
  maxPosition: string;
  status: string;
  /** Explicit lifecycle trading status (`TRADING`, `CLOSE_ONLY`, `HALTED`, ...). */
  tradingStatus?: string;
  autoExercise: boolean;
  priceBandBps: number;
  maxLeverage: number;
  makerFeeRate: string;
  takerFeeRate: string;
  settlementAsset: string;
  quoteAsset: string;
}

export interface OptionGreeks {
  delta: string;
  gamma: string;
  vega: string;
  theta: string;
  rho: string;
}

export interface OptionChainRow {
  symbol: string;
  option_side: "CALL" | "PUT";
  contract: number;
  expiryTs: number;
  right: "Call" | "Put";
  strike: string;
  /** Raw ledger contract status carried by chain rows/catalog targets. */
  status?: string;
  /** Explicit lifecycle trading status (`TRADING`, `HALTED`, ...). */
  tradingStatus?: string;
  lastTradeTs?: number | null;
  settlementTs?: number | null;
  cutoffTime?: number | null;
  bid: string;
  ask: string;
  last: string;
  mark: string;
  iv: string;
  bidIv?: string | null;
  askIv?: string | null;
  greeks: OptionGreeks;
  openInterest: string;
  openInterestUsd?: string | null;
  volume: string;
  stressImPerContract: string;
  stressMmPerContract: string;
  tsMs: number;
}

export interface OptionChainPage {
  total: number;
  offset: number;
  limit: number;
  contracts: OptionChainRow[];
}

export interface OptionMarkEntry {
  contract: number;
  mark: string;
  iv: string;
  stress_im_per_contract: string;
  stress_mm_per_contract: string;
}

export interface OptionPosition {
  user: number;
  contract: number;
  size: string;
  entry_price: string;
  margin: string;
  realized_pnl: string;
  im_per_contract: string;
  mm_per_contract: string;
  risk_epoch: number;
  margin_mode: string;
  requested_leverage: number;
  state: string;
  opened_seq: number;
  updated_seq: number;
}

export interface OptionPositionView {
  position: OptionPosition;
  mark: OptionMarkEntry | null;
  /** Contract spec in snake_case, carried by the ledger read. */
  contract?: Record<string, unknown>;
}

export interface OptionAccount {
  available: string;
  held: string;
  seq: number;
}

export interface OptionAccountRisk {
  user: number;
  underlying_id: number;
  cash: string;
  margin_equity: string;
  initial_margin: string;
  maintenance_margin: string;
  free_margin: string;
  health: string;
  close_only: boolean;
  liquidation_health: string;
  risk_ts_ms: number;
  risk_max_age_ms: number;
  risk_epoch: number;
  seq: number;
}

export interface OptionTransfer {
  transfer_id: string;
  user: number;
  asset: number;
  amount: string;
  direction: "deposit" | "withdraw";
  state: string;
  reason: string;
  created_ms: number;
  updated_ms: number;
  updated_seq: number;
}

export interface OptionSettlementRecord {
  contract: number;
  user: number;
  contracts: string;
  settlement_price: string;
  intrinsic: string;
  value: string;
  fee: string;
  shortfall: string;
  long: boolean;
  seq: number;
}

export interface OptionRiskView {
  contract: number;
  mark: OptionMarkEntry | null;
  open_interest: string;
  positions: number;
  risk_epoch: number;
  seq: number;
}

export interface OptionStateView {
  user: number;
  asset: number;
  contract: number;
  account: OptionAccount;
  positions: OptionPositionView[];
  transfers: OptionTransfer[];
  mark: OptionMarkEntry | null;
  risk: OptionRiskView | null;
  margin: OptionAccountRisk | null;
  settlement: OptionSettlementRecord | null;
  seq: number;
}

export interface OptionMarkTick {
  contract: number;
  symbol: string;
  mark: string;
  iv: string;
  bidIv: string | null;
  askIv: string | null;
  greeks: OptionGreeks;
  stressIm: string;
  stressMm: string;
  bid: string | null;
  ask: string | null;
  last: string;
  volume: string;
  tsMs: number;
  /** Whether the mark frame carried BBO fields (zero BBO clears a REST quote). */
  hasBbo?: boolean;
}

export interface OptionOverview {
  user: number;
  asset: number;
  account: OptionAccount;
  positions: OptionPositionView[];
  orders: OptionOrderView[];
  transfers: OptionTransfer[];
  settlements: OptionSettlementRecord[];
  risk: OptionAccountRisk | null;
  seq: number;
}

export interface OptionOverviewResponse {
  schemaVersion: number;
  target: string;
  user: number;
  overview: OptionOverview;
}

/**
 * Incremental private-stream frame. The first frame after a (re)connect is a
 * full `SNAPSHOT`; later frames carry only the sections that changed. Removed
 * positions/orders are ids so a cancel or close does not resend the list.
 */
export interface OptionOverviewPatch {
  e: string;
  seq?: number;
  account?: OptionAccount;
  risk?: OptionAccountRisk | null;
  positions?: OptionPositionView[];
  removedPositions?: number[];
  orders?: OptionOrderView[];
  removedOrders?: string[];
  transfers?: OptionTransfer[];
  removedTransfers?: string[];
  settlements?: OptionSettlementRecord[];
  removedSettlements?: number[];
}

function mergeOverviewSection<T>(
  current: T[],
  upserts: T[] | undefined,
  removed: Array<string | number> | undefined,
  key: (item: T) => string | number,
): T[] {
  const merged = new Map<string | number, T>();
  for (const item of current) merged.set(key(item), item);
  for (const item of upserts ?? []) merged.set(key(item), item);
  for (const id of removed ?? []) merged.delete(id);
  return [...merged.values()];
}

function compareOrderIds(left: string, right: string): number {
  try {
    const a = BigInt(left);
    const b = BigInt(right);
    return a === b ? 0 : a > b ? -1 : 1;
  } catch {
    return right.localeCompare(left);
  }
}

/** Applies one `OVERVIEW_PATCH` without re-reading the full overview. */
export function applyOverviewPatch(
  current: OptionOverview,
  patch: OptionOverviewPatch,
): OptionOverview {
  const next: OptionOverview = { ...current };
  if (patch.account) next.account = patch.account;
  if (Object.prototype.hasOwnProperty.call(patch, "risk")) {
    next.risk = patch.risk ?? null;
  }
  if (patch.positions || patch.removedPositions) {
    next.positions = mergeOverviewSection(
      current.positions,
      patch.positions,
      patch.removedPositions,
      (position) => position.position.contract,
    ).sort((left, right) => left.position.contract - right.position.contract);
  }
  if (patch.orders || patch.removedOrders) {
    next.orders = mergeOverviewSection(
      current.orders,
      patch.orders,
      patch.removedOrders,
      (order) => String(order.order.id),
    ).sort((left, right) => compareOrderIds(String(left.order.id), String(right.order.id)));
  }
  if (patch.transfers || patch.removedTransfers) {
    next.transfers = mergeOverviewSection(
      current.transfers,
      patch.transfers,
      patch.removedTransfers,
      (transfer) => transfer.transfer_id,
    ).sort((left, right) => right.updated_seq - left.updated_seq);
  }
  if (patch.settlements || patch.removedSettlements) {
    next.settlements = mergeOverviewSection(
      current.settlements,
      patch.settlements,
      patch.removedSettlements,
      (settlement) => settlement.contract,
    ).sort((left, right) => left.contract - right.contract);
  }
  if (typeof patch.seq === "number") next.seq = patch.seq;
  return next;
}

export interface OptionStateResponse {
  schemaVersion: number;
  target: string;
  user: number;
  symbol: string;
  contract: Record<string, unknown>;
  state: OptionStateView;
}

export interface OptionOrderIntent {
  id: string;
  client_key: string;
  user: number;
  contract: number;
  side: "Buy" | "Sell";
  price: string;
  volume: string;
  filled_volume: string;
  reduce_only: boolean;
  margin_mode: "Standard" | "MarketMaker";
  requested_leverage: number;
  risk_epoch: number;
  im_per_contract: string;
  mm_per_contract: string;
  max_initial_margin: string;
  hold_amount: string;
  state: string;
  cancel_pending: boolean;
  engine_id: number | null;
  engine_sequence: number | null;
  created_seq: number;
  updated_seq: number;
  pending_amend?: unknown;
}

export interface OptionOrderView {
  order: OptionOrderIntent;
  submit: string;
  cancel: string | null;
  amend: string | null;
}

export interface OptionMark {
  symbol: string;
  contract: number;
  markPrice: string;
  bidIV: string;
  askIV: string;
  markIV: string;
  delta: string;
  theta: string;
  gamma: string;
  vega: string;
  rho: string;
  stressInitialMargin: string;
  stressMaintenanceMargin: string;
  highPriceLimit: string;
  lowPriceLimit: string;
  underlyingPrice: string;
  underlyingTsMs: number;
  healthy: boolean;
  tsMs: number;
}

export interface OptionMarginQuote {
  user: number;
  contract: number;
  side: "Buy" | "Sell";
  contracts: string;
  premium: string;
  notional: string;
  initial_margin: string;
  maintenance_margin: string;
  fee: string;
  required_hold: string;
  effective_leverage: string;
  max_contracts: string;
  risk_epoch: number;
  available: string;
  seq: number;
}

export interface OptionPlaceBody {
  user_id: number;
  symbol: string;
  side: OptionSide;
  price: string;
  volume: string;
  reduce_only?: boolean;
  margin_mode?: OptionMarginMode;
  leverage?: number;
  expected_risk_epoch?: number;
  max_initial_margin?: string;
  client_order_id?: string;
  tif?: "GTC" | "IOC" | "FOK";
  post_only?: boolean;
  wait_ms?: number;
}

export interface OptionCollateralResult {
  schema_version: number;
  target: string;
  user_id: number;
  transfer_id: string;
  client_transfer_id: string;
  direction: string;
  asset: number;
  state: string;
}

export function transferOptionCollateral(args: {
  target: string;
  userId: number;
  direction: "deposit" | "withdraw";
  amount: string;
  clientTransferId?: string;
}): Promise<OptionCollateralResult> {
  return post<OptionCollateralResult>("/api/v1/wallet/transfer", {
    user_id: args.userId,
    target: args.target,
    direction: args.direction,
    amount: args.amount,
    client_transfer_id: args.clientTransferId,
  });
}

export interface OptionPlaceResult {
  schema_version: number;
  target: string;
  order_id: string;
  intent_id: string;
  state: string;
  bound: boolean;
  engine_sequence: number | null;
  available: string;
  held: string;
  status_url: string;
  message: string;
}

interface ApiErrorBody {
  error?: { message?: string; code?: string; kind?: string };
}

export class OptionsError extends Error {
  status: number;
  body: unknown;

  constructor(message: string, status: number, body: unknown) {
    super(message);
    this.status = status;
    this.body = body;
  }
}

async function optionsFetchWithHeaders<T>(
  url: string,
  options: RequestInit = {},
): Promise<{ body: T; headers: Headers }> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS);
  try {
    const response = await fetch(url, {
      ...options,
      signal: controller.signal,
      headers: { "Content-Type": "application/json", ...(options.headers ?? {}) },
    });
    const body = (await response.json().catch(() => null)) as
      | (T & ApiErrorBody)
      | null;
    if (!response.ok) {
      const message = body?.error?.message ?? `${response.status} ${response.statusText}`;
      throw new OptionsError(message, response.status, body);
    }
    return { body: body as T, headers: response.headers };
  } finally {
    clearTimeout(timer);
  }
}

async function optionsFetch<T>(url: string, options: RequestInit = {}): Promise<T> {
  return (await optionsFetchWithHeaders<T>(url, options)).body;
}

function post<T>(url: string, body: unknown): Promise<T> {
  return optionsFetch<T>(url, {
    method: "POST",
    headers: { "X-Demo-Action": "submit" },
    body: JSON.stringify(body),
  });
}

function query(symbol: string, extra: Record<string, string | number | boolean | undefined> = {}): string {
  const params = new URLSearchParams({ symbol });
  for (const [key, value] of Object.entries(extra)) {
    if (value !== undefined && value !== "") params.set(key, String(value));
  }
  return params.toString();
}

export function getOptionContract(target: string): Promise<OptionContract> {
  return optionsFetch<OptionContract>(`/options/v1/contract?${query(target)}`);
}

export function getOptionChain(
  target: string,
  expiryTs?: number,
  limit = 500,
): Promise<OptionChainPage> {
  return optionsFetch<OptionChainPage>(
    `/options/v1/chain?${query(target, { limit, expiry_ts: expiryTs })}`,
  );
}

export function getOptionMark(target: string): Promise<OptionMark> {
  return optionsFetch<OptionMark>(`/options/v1/mark?${query(target)}`);
}

export function getOptionOverview(
  target: string,
  userId: number,
): Promise<OptionOverviewResponse> {
  return optionsFetch<OptionOverviewResponse>(
    `/options/v1/overview?${query(target, { user_id: userId })}`,
  );
}

export function getOptionState(target: string, userId: number): Promise<OptionStateResponse> {
  return optionsFetch<OptionStateResponse>(
    `/options/v1/state?${query(target, { user_id: userId })}`,
  );
}

export interface OptionOrderHistoryPage {
  orders: OptionOrderView[];
  nextBefore: string | null;
  hasMore: boolean;
}

export function getOptionOrders(
  target: string,
  userId: number,
  open = false,
  limit = 64,
): Promise<OptionOrderView[]> {
  return optionsFetch<OptionOrderView[]>(
    `/options/v1/orders?${query(target, { user_id: userId, open, limit })}`,
  );
}

/** One underlying-wide history page (no single target `symbol` filter). */
export async function fetchOptionOrderHistoryPage(args: {
  underlying: string;
  userId: number;
  before?: string | null;
  open?: boolean;
  limit?: number;
}): Promise<OptionOrderHistoryPage> {
  const params = new URLSearchParams({
    underlying: args.underlying,
    user_id: String(args.userId),
    open: String(args.open ?? false),
    limit: String(args.limit ?? 100),
  });
  if (args.before) params.set("before", args.before);
  const { body, headers } = await optionsFetchWithHeaders<OptionOrderView[]>(
    `/options/v1/orders?${params.toString()}`,
  );
  const hasMore = headers.get("X-Options-Has-More") === "true";
  const nextBefore = hasMore ? headers.get("X-Options-Next-Before") : null;
  return { orders: body, nextBefore, hasMore };
}

/** Retained ledger contract metadata for historical order/exercise labels. */
export function getOptionContracts(
  underlying: string,
): Promise<Array<Record<string, unknown>>> {
  return optionsFetch<Array<Record<string, unknown>>>(
    `/options/v1/contracts?${new URLSearchParams({ underlying }).toString()}`,
  );
}

export function getOptionMarginQuote(args: {
  target: string;
  userId: number;
  side: OptionSide;
  price: string;
  volume: string;
  reduceOnly: boolean;
  marginMode: OptionMarginMode;
  leverage: number;
}): Promise<OptionMarginQuote> {
  return optionsFetch<OptionMarginQuote>(
    `/options/v1/margin/quote?${query(args.target, {
      user_id: args.userId,
      side: args.side.toLowerCase(),
      price: args.price,
      volume: args.volume,
      reduce_only: args.reduceOnly,
      margin_mode: args.marginMode,
      leverage: args.leverage,
    })}`,
  );
}

export function placeOptionOrder(body: OptionPlaceBody): Promise<OptionPlaceResult> {
  return post<OptionPlaceResult>("/options/v1/orders", body);
}

export function getOptionOrder(target: string, orderId: string): Promise<OptionOrderView> {
  return optionsFetch<OptionOrderView>(
    `/options/v1/orders/${encodeURIComponent(orderId)}?${query(target)}`,
  );
}

export function cancelOptionOrder(
  target: string,
  orderId: string,
): Promise<OptionOrderView> {
  return optionsFetch<OptionOrderView>(
    `/options/v1/orders/${encodeURIComponent(orderId)}?${query(target)}`,
    { method: "DELETE", headers: { "X-Demo-Action": "submit" } },
  );
}

export function newOptionClientId(): string {
  return `opt-${newClientId()}`;
}
