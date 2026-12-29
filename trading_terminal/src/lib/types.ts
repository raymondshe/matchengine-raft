// Shared protocol types.
//
// The market-data shapes mirror `market_data_system/src/protocol.rs` (the
// Binance-style public payloads); the order-desk shapes mirror the JSON the
// order-system BFF returns (`order_system/src/api.rs` + `state.rs`).

// ---------- market data: exchangeInfo-derived catalog and WS status ----------

export interface MdOptionContract {
  expiry_ts?: number;
  strike?: string;
  right?: string;
  underlying?: string;
  chain_revision?: number;
  multiplier?: string;
  phase?: string;
  settlement_style?: string;
}

export interface MdRegistration {
  registration_id?: string;
  family?: string;
  product?: string;
  cell?: string;
  transport?: string;
  /** Canonical BFF/feed identity metadata (#63g). */
  target_id?: string | null;
  contract_id?: number | null;
  market_data_symbol?: string | null;
  api_symbol?: string | null;
  price_decimals?: number | null;
  price_tick?: string | null;
  quantity_decimals?: number | null;
  quantity_step?: string | null;
  quote_decimals?: number | null;
  contract?: MdOptionContract | null;
}

export interface MarketHours {
  timezone: string;
  weekdays?: string[];
  openTime?: string;
  closeTime?: string;
  holidays?: string[];
  earlyCloses?: { date: string; closeTime: string }[];
  /** Current regular-session state computed by the BFF. */
  status?: "open" | "closed" | string;
  sessionPhase?: "regular" | "before_open" | "after_close" | "weekend" | "holiday" | string;
  nextOpenTs?: number;
  nextCloseTs?: number;
}

export interface SymbolInfo {
  /** Feed/topic key (also `marketDataSymbol`); `symbol_id` stays opaque. */
  symbol: string;
  symbol_id: number;
  marketDataSymbol?: string;
  targetId?: string;
  /** Canonical API symbol from exchangeInfo (uppercase or option symbol). */
  apiSymbol?: string | null;
  contractId?: number | null;
  base_asset: string;
  quote_asset: string;
  /** Canonical camelCase precision metadata plus legacy snake_case aliases. */
  priceDecimals?: number | null;
  priceTick?: string | null;
  quantityDecimals?: number | null;
  quantityStep?: string | null;
  quoteDecimals?: number | null;
  price_decimals?: number | null;
  price_tick?: string | null;
  quantity_decimals?: number | null;
  quantity_step?: string | null;
  quote_decimals?: number | null;
  /** Public symbol config metadata carried by exchangeInfo/delivery contracts. */
  symbolId?: number | null;
  baseAssetClass?: string | null;
  baseAssetDecimals?: number | null;
  quoteAssetClass?: string | null;
  quoteAssetDecimals?: number | null;
  feeAssetPolicy?: string | null;
  /** Canonical option/feed terms from exchangeInfo (no `/md/info` needed). */
  underlying?: string;
  expiryDate?: number;
  strikePrice?: string;
  side?: string;
  multiplier?: string;
  phase?: string;
  chainRevision?: number;
  /** Exchange calendar and regular-session state for market-hours symbols. */
  marketHours?: MarketHours;
  /** Product kind when known from exchangeInfo/BFF discovery. */
  product?: "spot" | "perpetual" | "options" | "delivery";
  /** Delivery futures lifecycle/settlement metadata. */
  lastTradeTs?: number;
  settlementTs?: number;
  tradingStatus?: string;
  contractType?: string;
  displayAlias?: string;
  /** Runtime discovery metadata for a dynamically registered option. */
  registration?: MdRegistration | null;
}

export interface MdInfo {
  symbols: SymbolInfo[];
  fast_only: boolean;
  streams: string[];
}

export interface MdSymbolReady {
  ready: boolean;
  snapshot_seen: boolean;
  depth_stale: boolean;
  heartbeat_fresh: boolean;
  last_ts_ms: number;
  epoch: number;
  leader_id: number | null;
}

export interface MdReady {
  ready: boolean;
  symbols: Record<string, MdSymbolReady>;
}

// ---------- market data: stream payloads ----------

export type Speed = "100ms" | "1000ms";

export interface BookTickerFrame {
  e?: "bookTicker";
  u: number;
  s: string;
  b: string;
  B: string;
  a: string;
  A: string;
}

export interface TradeFrame {
  e: "trade";
  E: number;
  s: string;
  t: number;
  p: string;
  q: string;
  T: number;
  m: boolean;
  M: boolean;
  /** Additive engine flag on trades replayed when the terminal subscribes. */
  snapshot?: boolean;
}

/** `[price, volume]` pairs as strings. */
export type DepthLevel = [string, string];

/** `[price, volume, orders]` snapshot rows. */
export type SnapshotLevel = [string, string, number];

export interface DepthSnapshotFrame {
  e: "depthSnapshot";
  E: number;
  s: string;
  lastUpdateId: number;
  bids: SnapshotLevel[];
  asks: SnapshotLevel[];
}

export interface DepthUpdateFrame {
  e: "depthUpdate";
  E: number;
  s: string;
  U: number;
  u: number;
  b: DepthLevel[];
  a: DepthLevel[];
}

export interface KlineFrame {
  e: "kline";
  E: number;
  s: string;
  k: {
    t: number;
    T: number;
    s: string;
    i: string;
    o: string;
    c: string;
    h: string;
    l: string;
    v: string;
    n: number;
    x: boolean;
    q: string;
  };
}

/** Binance-style perpetual mark/index/funding update. */
export interface MarkPriceFrame {
  e: "markPriceUpdate";
  E: number;
  s: string;
  /** Mark price. */
  p: string;
  /** Index price. */
  i: string;
  /** Estimated settlement price (currently the mark). */
  P?: string;
  /** Funding rate as a signed fraction. */
  r: string;
  /** Next funding time in ms. */
  T: number;
  epoch?: number;
  /** Additive public risk snapshot from the perp ledger. */
  openInterest?: string;
  insuranceBalance?: string;
  fundingEpoch?: number;
  healthy?: boolean;
  reason?: string;
  sources?: string[];
}

export interface StatusFrame {
  e: "status";
  E: number;
  s: string;
  lastUpdateId: number;
  lastLogIndex: number;
  lastOrdinal: number;
  bookSequence: number;
  pendingStops: number;
  epoch: number;
  leaderId: number;
  ready: boolean;
}

export interface ResyncFrame {
  e: "resync";
  s: string;
  reason: string;
  dropped: number;
}

export interface ControlResultFrame {
  result: string[] | null;
  id: number;
}

export interface ControlErrorFrame {
  code: number;
  msg: string;
  id?: number;
}

export type MarketFrame =
  | BookTickerFrame
  | TradeFrame
  | DepthSnapshotFrame
  | DepthUpdateFrame
  | KlineFrame
  | StatusFrame
  | ResyncFrame
  | ControlResultFrame
  | ControlErrorFrame;

/** A frame as delivered on the wire, with the combined-stream wrapper. */
export interface WireFrame {
  stream?: string;
  data?: MarketFrame;
}

// ---------- order desk REST ----------

export interface AssetInfo {
  code: string;
  class: string;
  decimals: number;
}

export interface SymbolConfig {
  symbol_id: number;
  base_asset: AssetInfo;
  quote_asset: AssetInfo;
  price_decimals: number;
  price_tick: string;
  base_lot: string;
  fee_asset_policy: string;
}

export interface DeskSymbol {
  config: SymbolConfig;
  locked: boolean;
}


export interface DepthEntry {
  price: string;
  volume: string;
  orders: number;
}

export interface DeskBook {
  sequence: number;
  spread: string | null;
  last_trade_price: string | null;
  depth: { bids: DepthEntry[]; asks: DepthEntry[] };
}

export interface DeliveryEstimate {
  leverage: number;
  position: string;
  /** USD per contract (contract multiplier). */
  multiplier: string;
  /** `abs(contracts) * multiplier / price`, denominated in base coin. */
  notional_base: string;
  initial_margin: string;
  fee: Money;
  buffer: string;
}

export interface PerpetualEstimate {
  leverage: number;
  position: string;
  notional: string;
  initial_margin: string;
  fee: Money;
  buffer: string;
}

export interface Economics {
  /** Product discriminator mirrored from `order_system/src/freeze.rs`. */
  product?: "spot" | "perpetual" | "options" | "delivery" | string;
  freeze: Freeze;
  /** Present for spot estimates; derivatives use `perpetual`/`delivery`. */
  maker?: SettlementLeg | null;
  taker?: SettlementLeg | null;
  perpetual?: PerpetualEstimate | null;
  delivery?: DeliveryEstimate | null;
  fee_funding?: string;
}

export interface Money {
  amount: string;
  asset: string;
}

export interface Freeze {
  amount: string;
  asset: string;
  role: string;
  basis: string;
  fee_rate: string;
  reference_price: string;
}

export interface SettlementLeg {
  role: string;
  delivers: Money;
  receives: Money;
  fee: Money;
  fee_rate: string;
}

export interface DeskOrderEntry {
  order: {
    sequence: number;
    side: string;
    price: string;
    volume: string;
    live: string;
    tif: unknown;
    post_only: boolean;
    display_volume: string;
    hidden_volume: string;
    stop_price: string;
    /** Preserved from the `/state` snapshot for client-side spot estimates. */
    volume_unit?: string;
    maker_fee_rate?: string;
    taker_fee_rate?: string;
  };
  economics: Economics | null;
}

export interface DeskFundingState {
  epoch: number;
  index: string;
  interval_ms: number;
  rate_cap: string;
}

export interface DeskInsuranceFund {
  pool: number;
  balance: string;
}

export interface DeskPerpRisk {
  instrument: number;
  open_interest: string;
  positions: number;
  seq: number;
  mark?: DeskPerpMark | null;
  funding?: DeskFundingState | null;
  insurance?: DeskInsuranceFund | null;
}

export interface DeskPerpPositionRisk {
  user: number;
  instrument: number;
  size: string;
  entry_price: string;
  margin: string;
  mark: string;
  equity: string;
  unrealized_pnl: string;
  maintenance_margin: string;
  health: string;
  liquidation_price: string;
  adl_rank: string;
}

export interface DeskPerpState {
  instrument: number;
  account?: {
    available: string;
    held: string;
  };
  positions?: DeskPerpPosition[];
  mark?: DeskPerpMark | null;
  risk?: DeskPerpRisk | null;
  /** The user's position risk at the replicated mark checkpoint. */
  account_risk?: DeskPerpPositionRisk | null;
  /** Newest-first TP/SL records carried by the same per-user read. */
  conditionals?: DeskConditionalOrder[];
  /** Newest-first collateral bridge transfers carried by the same read. */
  transfers?: DeskWalletTransfer[];
  /** Ledger applied sequence for this per-user view. */
  seq?: number;
}

export interface DeskEventId {
  log_index: number;
  ordinal: number;
}

export interface DeskEventsState {
  last_event_id?: DeskEventId | null;
}

export interface DeskState {
  /** Target product (`spot`, `perpetual`, `delivery`, `options`). */
  product?: string;
  symbol: DeskSymbol;
  /** Only the last trade is kept for client-side market-order estimates. */
  book: { last_trade_price: string | null };
  orders: { items: DeskOrderEntry[]; total: number };
  stops: { items: DeskOrderEntry[] };
  /** Engine event cursor this snapshot was built from (stale-response guard). */
  stateVersion?: DeskEventId | null;
  /** Ledger applied sequence for the perp/options view, when present. */
  ledgerSeq?: number | null;
  /** Present on a perpetual or delivery target; user-scoped account state. */
  perp?: DeskPerpState | null;
}

/** Additive metadata on the Binance-shaped openOrders row. */
export interface DeskOrderProjection {
  order: DeskOrderEntry["order"];
  economics: Economics | null;
  leverage?: number;
  parked?: boolean;
}

export interface DeskOpenOrderRow {
  desk?: DeskOrderProjection | null;
}

/** User-scoped private-stream SNAPSHOT payload for spot/perp/delivery. */
export interface DeskStreamSnapshot {
  type?: string;
  e?: "SNAPSHOT";
  E?: number;
  target?: string;
  user_id?: number;
  assets?: {
    balances?: DeskAssets["balances"];
    schema_version?: number;
    target?: string;
    user_id?: number;
    enforced?: boolean;
    ledger?: boolean;
    source_target?: string;
    spot_balances?: DeskAssets["spot_balances"] | null;
  } | null;
  stateVersion?: DeskEventId | null;
  orders?: DeskOrderProjection[] | null;
  perp?: DeskPerpState | null;
}

export interface DeskTarget {
  id: string;
  label?: string;
  product?: string;
  /** Present on options targets; contract id served by the engine. */
  options_ledger?: boolean;
  options_contract?: number | null;
  options_pricer?: boolean;
  options_underlying?: string;
  /** Public option symbol (the options target's public id). */
  options_symbol?: string;
  /** Catalog terms for building the chain without a chain REST read. */
  options_expiry_ts?: number | null;
  options_strike?: string | null;
  options_right?: string | null;
  /** Market-data symbol for the target (defaults to the target id). */
  market_data?: boolean;
  market_data_symbol?: string;
  /** LiveContract lifecycle phase (`trading`, `close_only`, `settling`, ...). */
  phase?: string;
  /** Exchange calendar and regular-session state for market-hours symbols. */
  marketHours?: MarketHours;
  /** Explicit lifecycle trading status (`TRADING`, `CLOSE_ONLY`, `SETTLING`, `EXPIRED`, `HALTED`, `CLOSED`). */
  tradingStatus?: string;
  /** Raw replicated option contract status (`trading`, `listed`, `expiry_halt`, ...). */
  status?: string;
  /** Option contract expiry/cutoff timestamps (Unix ms). */
  lastTradeTs?: number | null;
  settlementTs?: number | null;
  cutoffTime?: number | null;
  /** Per-family LiveContract chain revision (0/absent when unprojected). */
  chain_revision?: number;
  /** LiveContract family group (`QQQ-261225`). */
  group?: string;
  /** Inverse COIN-M delivery futures terms (one ledger cell per collateral coin). */
  delivery_ledger?: boolean;
  delivery_contract?: number | null;
  delivery_expiry_ts?: number | null;
  delivery_last_trade_ts?: number | null;
  delivery_settlement_ts?: number | null;
  delivery_contract_type?: string | null;
  delivery_display_alias?: string | null;
  delivery_multiplier?: string | null;
  /** Symbol-level accuracy projected from the LiveContract billboard.
   * Also used for delivery contract discovery from the BFF catalog. */
  price_decimals?: number | null;
  price_tick?: string | null;
  quantity_decimals?: number | null;
  quantity_step?: string | null;
  quote_decimals?: number | null;
  /** Public symbol metadata from exchangeInfo/delivery contracts. */
  symbolId?: number | null;
  baseAssetClass?: string | null;
  baseAssetDecimals?: number | null;
  quoteAssetClass?: string | null;
  quoteAssetDecimals?: number | null;
  feeAssetPolicy?: string | null;
}

export interface DeskBackends {
  targets: DeskTarget[];
  user_id_min?: number;
  user_id_max?: number;
}

export interface DeskTargetPhase {
  id: string;
  product?: string;
  phase?: string;
  chain_revision?: number;
  group?: string;
}

export interface DeskTargetPhases {
  schema_version?: number;
  catalog_revision?: number;
  targets: DeskTargetPhase[];
}

/** Binance-shaped balance row: `free` is ledger available, `locked` is held. */
export interface DeskBalance {
  asset: string;
  free: string;
  locked: string;
}

export interface DeskAssets {
  target: string;
  user_id: number;
  enforced: boolean;
  ledger: boolean;
  source_target: string;
  balances: DeskBalance[];
  /** Shared spot-ledger balances attached to a perp target for the bridge. */
  spot_balances?: DeskBalance[] | null;
}

export interface DeskPerpMark {
  index: string;
  mark: string;
  timestamp_ms: number;
}

export interface DeskPerpPosition {
  position: {
    user: number;
    instrument: number;
    size: string;
    entry_price: string;
    margin: string;
    realized_pnl: string;
    funding_index: string;
    liquidation_price: string;
    state: string;
    opened_seq: number;
    updated_seq: number;
  };
  mark: DeskPerpMark | null;
}

export interface DeskConditionalOrder {
  id: string;
  client_key: string;
  user: number;
  instrument: number;
  side: "buy" | "sell";
  price: string;
  volume: string;
  leverage: number;
  reduce_only: boolean;
  trigger_kind: "take_profit" | "stop_loss";
  trigger_price: string;
  trigger_source: string;
  /** Engine order shape when the trigger crosses (`limit` non-market rows). */
  order_type?: "limit" | "market";
  state: "pending" | "triggered" | "cancelled" | "cancel_pending";
  decision_id: string | null;
  created_seq: number;
  updated_seq: number;
}

export interface DeskConditionalResult {
  schema_version: number;
  target: string;
  product: string;
  order_id: string;
  state: string;
  status_url: string;
  message: string;
}

export interface ConditionalBody {
  user_id: number;
  target: string;
  side: Side;
  leverage: number;
  type: "Limit" | "Market";
  tif?: Tif;
  /** Limit price, or the positive reference price for market-at-trigger. */
  price: string;
  volume: string;
  trigger_price: string;
  trigger_kind: "take_profit" | "stop_loss";
  reduce_only: boolean;
  maker_fee_rate?: string;
  taker_fee_rate?: string;
  client_order_id?: string;
}

export interface DeskWalletTransfer {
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
  /** Derivative ledger that owns the transfer (`perp`, `delivery` or `options`). */
  account?: "perp" | "delivery" | "options";
  target?: string;
  /** Spot-hub route labels. */
  from?: DeskTransferAccount;
  to?: DeskTransferAccount;
}

export type DeskTransferAccount = "spot" | "perp" | "delivery" | "options";

export interface DeskWalletTransferLeg {
  account: "perp" | "delivery" | "options";
  target: string;
  direction: "deposit" | "withdraw";
  transfer_id: string;
  state: string;
  amount: string;
  asset: number;
}

export interface DeskWalletTransferResult {
  schema_version: number;
  target: string;
  user_id: number;
  transfer_id: string;
  client_transfer_id: string;
  direction: string;
  asset: number;
  state: string;
  from?: DeskTransferAccount;
  to?: DeskTransferAccount;
  route?: DeskTransferAccount[];
  legs?: DeskWalletTransferLeg[];
  message?: string;
  /** Source leg has not reached spot yet; repeat with the same client id. */
  resume?: boolean;
}

export interface DeskOrderStatus {
  schema_version: number;
  target: string;
  product?: string;
  intent_id: string;
  state: string;
  engine_sequence: number | null;
  cancel_pending: boolean;
  amend_pending: boolean;
  submit: string;
  cancel: string | null;
  amend: string | null;
}

export interface DeskEvent {
  event_id: { log_index: number; ordinal: number };
  kind: string;
  side: string;
  order_sequence: number;
  counterparty_sequence: number | null;
  previous_sequence?: number | null;
  price: string;
  volume: string;
  quote_volume: string;
  taker_fee: string;
  taker_fee_asset: string | null;
  maker_fee: string;
  maker_fee_asset: string | null;
  error: string[];
  reason?: string;
}

/** Binance-shaped private order frame (`executionReport` / `ORDER_TRADE_UPDATE`). */
export interface DeskOrderReport {
  e: "executionReport" | "ORDER_TRADE_UPDATE";
  E: number;
  T?: number;
  s: string;
  c: string;
  S: "BUY" | "SELL";
  o: string;
  f: string;
  q: string;
  p: string;
  ap?: string;
  sp?: string;
  x: string;
  X: string;
  /** Normalized engine event kind (`triggered` is distinct from rested NEW). */
  k?: string;
  r?: string;
  i: number;
  l: string;
  z: string;
  L: string;
  n: string;
  N: string;
  t: number;
  O: number;
  Z: string;
  Q: string;
  m: boolean;
  R: boolean;
  prev?: number | null;
  remaining?: string;
  seq?: number;
  /** Engine event cursor carried by the private order frame. */
  eventId?: string;
  logIndex?: number;
  ordinal?: number;
}

export interface DeskAccountPositionUpdate {
  s: string;
  pa: string;
  ep: string;
  up?: string;
  mt?: string;
  iw: string;
  ps?: string;
  i?: number;
  pnl?: string;
  liq?: string;
  fi?: string;
}

export interface DeskAccountUpdate {
  e: "ACCOUNT_UPDATE";
  E: number;
  T?: number;
  a?: {
    m?: string;
    B?: { a: string; wb: string; cw: string; bc?: string }[];
    P?: DeskAccountPositionUpdate[];
  };
  acct?: { available: string; held: string };
  /** Additive push fields on the perp BFF account frame. */
  mark?: DeskPerpMark | null;
  instrument_risk?: DeskPerpRisk | null;
  account_risk?: DeskPerpPositionRisk | null;
}

export interface DeskEventPage {
  events: DeskEvent[];
  oldest_event_id: { log_index: number; ordinal: number } | null;
  next_after: { log_index: number; ordinal: number } | null;
  has_more: boolean;
}

export interface DeskWriteResult {
  schema_version?: number;
  product?: string;
  sequence?: number;
  log_index?: number;
  events?: DeskEvent[];
  events_truncated?: boolean;
  error?: string;
  intent_id?: string;
  state?: string;
  status?: string;
  status_url?: string;
  message?: string;
}

// ---------- order ticket ----------

export type Side = "Buy" | "Sell";
export type OrderType = "Limit" | "Market";
export type Tif = "GTC" | "IOC" | "FOK" | "GTD";
export type VolumeUnit = "base" | "quote";

export interface TicketForm {
  side: Side;
  type: OrderType;
  tif: Tif;
  price: string;
  volume: string;
  volumeUnit: VolumeUnit;
  postOnly: boolean;
  reduceOnly: boolean;
  iceberg: boolean;
  displayVolume: string;
  stopPrice: string;
  expiry: string;
  conditional: boolean;
  triggerPrice: string;
  triggerKind: "take_profit" | "stop_loss";
  makerFeeRate: string;
  takerFeeRate: string;
  leverage: number;
}

export interface PlaceBody {
  side: Side;
  user_id: number;
  target: string;
  type: OrderType;
  tif?: Tif;
  volume: string;
  volume_unit: VolumeUnit;
  post_only?: boolean;
  reduce_only?: boolean;
  maker_fee_rate?: string;
  taker_fee_rate?: string;
  price?: string;
  stop_price?: string;
  display_volume?: string;
  expiry_ms?: number;
  client_order_id?: string;
  leverage?: number;
}
