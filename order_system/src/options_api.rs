//! Native options BFF surface (`/options/v1`) and shared market-data helpers.
//!
//! The routes are thin projections over the options ledger and pricer. Order
//! mutations always reserve premium/margin in the ledger first; the
//! `options-dispatcher` performs the engine write. Public market data is read
//! from the engine's replicated depth/last-trade/event window and, when
//! configured, from the market-data service for kline history.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use actix_web::HttpResponse;
use actix_web::get;
use actix_web::post;
use actix_web::web::Bytes;
use actix_web::web::Data;
use actix_web::web::Json;
use actix_web::web::Path;
use actix_web::web::Query;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;

use matchengine_options_ledger::client::ClientError as OptionLedgerClientError;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::risk::ChainPage;
use matchengine_options_ledger::risk::ChainRow;
use matchengine_options_ledger::types::OptionAccountRisk;
use matchengine_options_ledger::types::OptionCommand;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionOutcome;
use matchengine_options_ledger::types::OptionPositionView;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OrderIntent;
use matchengine_options_ledger::types::OrderState;
use matchengine_options_ledger::types::OrderView;
use matchengine_options_ledger::types::OutboxKind as OptionOutboxKind;
use matchengine_options_ledger::types::OutboxState;
use matchengine_options_ledger::types::WaitOrder as OptionWaitOrder;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::order_book::DepthLevel;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::TimeInForce;

use crate::api::api_error;
use crate::freeze::Product;
use crate::options_flow::OptionsBatchPlaceCommand;
use crate::options_flow::OptionsCancelOutcome;
use crate::options_flow::OptionsCancelReport;
use crate::options_flow::OptionsIntent;
use crate::options_flow::ledger_error;
use crate::options_flow::now_ms;
use crate::options_flow::option_api_symbol;
use crate::options_flow::option_error;
use crate::options_flow::option_group;
use crate::options_flow::parse_margin_mode;
use crate::options_flow::parse_side;
use crate::options_flow::parse_tif;
use crate::options_flow::submit_place_batch;
use crate::options_flow::underlying_base;
use crate::state::ApiError;
use crate::state::BatchOrderResult;
use crate::state::DemoApp;
use crate::state::EngineBackend;
use crate::state::MAX_PLACE_BATCH;
use crate::state::OrderResult;
use crate::state::PlaceBatchOutcome;
use crate::state::SCHEMA_VERSION;

const MAX_WAIT_MS: u64 = crate::state::MAX_ORDER_WAIT_MS;
const MAX_OPTIONS_READ_CACHE: usize = 64;
const MAX_OPTIONS_CHAIN_CACHE: usize = 64;
/// Poll-coalescing window for the lightweight ledger `stats` sequence probe.
/// Response caches still validate against the returned sequence, so an
/// external write becomes visible within this bounded window and local writes
/// clear this cache immediately.
const OPTIONS_SEQ_CACHE_TTL: Duration = Duration::from_millis(5);
/// The pricer publishes at most once per second; coalesce hot chain polls for
/// a short window so a burst does not fan out HTTP + ledger reads per client.
const OPTIONS_CHAIN_CACHE_TTL: Duration = Duration::from_millis(100);

type OptionsSeqSlot = Arc<tokio::sync::Mutex<Option<(Instant, u64)>>>;
type OptionsChainSlot = Arc<tokio::sync::Mutex<Option<CachedOptionsChain>>>;

struct CachedOptionsChain {
    fetched_at: Instant,
    etag: String,
    bytes: Bytes,
}

#[derive(Default)]
pub(crate) struct OptionsReadCache {
    entries: HashMap<String, CachedOptionsResponse>,
    seq_slots: HashMap<String, OptionsSeqSlot>,
    chain_slots: HashMap<String, OptionsChainSlot>,
}

impl OptionsReadCache {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.seq_slots.clear();
        self.chain_slots.clear();
    }
}

#[derive(Clone)]
struct CachedOptionsResponse {
    token: String,
    bytes: Bytes,
    next_before: Option<u64>,
}

fn options_cache_get(app: &DemoApp, key: &str, token: &str) -> Option<(Bytes, Option<u64>)> {
    let cache = app
        .options_read_cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = cache.entries.get(key)?;
    (entry.token == token).then(|| (entry.bytes.clone(), entry.next_before))
}

fn options_cache_put(
    app: &DemoApp,
    key: String,
    token: String,
    bytes: Bytes,
    next_before: Option<u64>,
) {
    let mut cache = app
        .options_read_cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.entries.len() >= MAX_OPTIONS_READ_CACHE && !cache.entries.contains_key(&key) {
        cache.entries.clear();
    }
    cache.entries.insert(
        key,
        CachedOptionsResponse {
            token,
            bytes,
            next_before,
        },
    );
}

/// Applied-sequence token for one options ledger client's small `stats` read.
pub(crate) async fn options_ledger_seq(client: &OptionLedgerClient) -> Option<u64> {
    let stats = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        client.read_json("stats"),
    )
    .await
    .ok()?
    .ok()?;
    stats.get("seq").and_then(serde_json::Value::as_u64)
}

/// Coalesced applied-sequence probe used by read-cache validation. Concurrent
/// callers share one ledger `stats` RPC and a burst reuses the result for
/// [`OPTIONS_SEQ_CACHE_TTL`]; local writes clear the slot.
pub(crate) async fn options_ledger_seq_cached(
    app: &DemoApp,
    addr: &str,
    client: &OptionLedgerClient,
) -> Option<u64> {
    let slot = {
        let mut cache = app
            .options_read_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.seq_slots.len() >= MAX_OPTIONS_READ_CACHE && !cache.seq_slots.contains_key(addr) {
            cache.seq_slots.clear();
        }
        cache
            .seq_slots
            .entry(addr.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
            .clone()
    };
    let mut guard = slot.lock().await;
    if let Some((fetched_at, seq)) = *guard
        && fetched_at.elapsed() < OPTIONS_SEQ_CACHE_TTL
    {
        return Some(seq);
    }
    let seq = options_ledger_seq(client).await?;
    *guard = Some((Instant::now(), seq));
    Some(seq)
}

fn options_chain_slot(app: &DemoApp, key: &str) -> OptionsChainSlot {
    let mut cache = app
        .options_read_cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.chain_slots.len() >= MAX_OPTIONS_CHAIN_CACHE && !cache.chain_slots.contains_key(key) {
        cache.chain_slots.clear();
    }
    cache
        .chain_slots
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
        .clone()
}

/// Combined applied-sequence token across every configured options ledger plus
/// the target catalog revision. `None` skips caching rather than failing the
/// read when the lightweight sequence probe is unavailable.
pub(crate) async fn options_read_token(app: &DemoApp) -> Option<String> {
    let handles = option_ledger_handles(app);
    if handles.is_empty() {
        return None;
    }
    let mut token = format!("rv{}", app.catalog_revision());
    for (addr, client) in handles {
        let seq = options_ledger_seq_cached(app, &addr, &client).await?;
        token.push_str(&format!("|{addr}={seq}"));
    }
    Some(token)
}

#[derive(Deserialize, Default)]
pub struct TargetQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    /// Optional bounded wait for a cancel/amend outcome (`#63b`).
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
pub struct UserQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    /// Underlying scope for underlying-wide position/account reads (#63d).
    #[serde(default)]
    pub underlying: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default, alias = "expiryTs")]
    pub expiry_ts: Option<u64>,
    #[serde(default)]
    pub side: Option<String>,
    pub user_id: u64,
}

#[derive(Deserialize, Default)]
pub struct ChainQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub expiry_ts: Option<u64>,
    pub right: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct OrdersQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub underlying: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default, alias = "expiryTs")]
    pub expiry_ts: Option<u64>,
    pub user_id: u64,
    #[serde(default)]
    pub open: bool,
    pub limit: Option<usize>,
    /// Exclusive ledger `created_seq` cursor from the previous page.
    #[serde(default)]
    pub before: Option<u64>,
    #[serde(default)]
    pub cursor: Option<u64>,
}

#[derive(Deserialize, Default)]
pub struct ContractsQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    /// Underlying scope for retained contract metadata.
    #[serde(default)]
    pub underlying: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct CancelAllQuery {
    pub user_id: u64,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub underlying: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default, alias = "expiryTs")]
    pub expiry_ts: Option<u64>,
}

/// Scope filters shared by the native and `/eapi` mass-cancel handlers.
#[derive(Deserialize, Default, Clone)]
pub(crate) struct CancelFilters {
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub underlying: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default, alias = "expiryTs")]
    pub expiry_ts: Option<u64>,
}

impl From<&CancelAllQuery> for CancelFilters {
    fn from(query: &CancelAllQuery) -> Self {
        Self {
            target: query.target.clone(),
            symbol: query.symbol.clone(),
            underlying: query.underlying.clone(),
            group: query.group.clone(),
            side: query.side.clone(),
            expiry_ts: query.expiry_ts,
        }
    }
}

impl CancelFilters {
    fn has_scope(&self) -> bool {
        [
            self.target.as_deref(),
            self.symbol.as_deref(),
            self.underlying.as_deref(),
            self.group.as_deref(),
            self.side.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|value| !value.trim().is_empty())
            || self.expiry_ts.is_some()
    }
}

/// Resolve the options targets matching a mass-cancel scope. At least one
/// scope filter is required so a typo or an empty query cannot cancel across
/// every contract. Multiple filters intersect.
pub(crate) async fn resolve_cancel_backends(
    app: &DemoApp,
    filters: &CancelFilters,
) -> Result<
    (
        Vec<std::sync::Arc<EngineBackend>>,
        Option<matchengine_options_ledger::types::OrderSide>,
    ),
    ApiError,
> {
    if !filters.has_scope() {
        return Err(ApiError::bad_request(
            "at least one of symbol, target, underlying, group, side or expiry_ts is required",
        ));
    }
    resolve_option_backends(app, filters).await
}

/// Resolve matching options targets for an optional scope. With no filters,
/// returns every configured options target. Side is parsed here and applied
/// by callers that query orders (positions/accounts ignore it).
pub(crate) async fn resolve_option_backends(
    app: &DemoApp,
    filters: &CancelFilters,
) -> Result<
    (
        Vec<std::sync::Arc<EngineBackend>>,
        Option<matchengine_options_ledger::types::OrderSide>,
    ),
    ApiError,
> {
    let side = match filters
        .side
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => Some(parse_side(value)?),
        None => None,
    };
    let mut candidates = if let Some(symbol) = filters
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        vec![options_backend_for(app, filters.target.as_deref(), Some(symbol)).await?]
    } else if let Some(target) = filters
        .target
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        vec![options_backend_for(app, Some(target), None).await?]
    } else {
        app.targets()
            .into_iter()
            .filter(|backend| backend.product == crate::freeze::Product::Options)
            .collect()
    };
    let underlying_filter = filters
        .underlying
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(underlying_base);
    let group_filter = filters
        .group
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_uppercase());
    let mut matched = Vec::new();
    for backend in candidates.drain(..) {
        let info = backend.info();
        if underlying_filter
            .as_deref()
            .is_some_and(|wanted| wanted != underlying_base(backend.options_underlying()))
        {
            continue;
        }
        if let Some(wanted_expiry) = filters.expiry_ts {
            let expiry = match info.options_expiry_ts {
                Some(expiry) => expiry,
                None => match backend.options_required() {
                    Ok(options) => options.contract().await?.expiry_ts,
                    Err(_) => continue,
                },
            };
            if expiry != wanted_expiry {
                continue;
            }
        }
        if let Some(wanted_group) = group_filter.as_deref() {
            let group = if info.group.trim().is_empty() {
                let expiry = match info.options_expiry_ts {
                    Some(expiry) => expiry,
                    None => match backend.options_required() {
                        Ok(options) => options.contract().await?.expiry_ts,
                        Err(_) => continue,
                    },
                };
                option_group(backend.options_underlying(), expiry)
            } else {
                info.group.clone()
            };
            if !group.eq_ignore_ascii_case(wanted_group) {
                continue;
            }
        }
        if backend.options().is_none() {
            continue;
        }
        matched.push(backend);
    }
    Ok((matched, side))
}

fn filters_from_query(
    target: &Option<String>,
    symbol: &Option<String>,
    underlying: &Option<String>,
    group: &Option<String>,
    side: &Option<String>,
    expiry_ts: Option<u64>,
) -> CancelFilters {
    CancelFilters {
        target: target.clone(),
        symbol: symbol.clone(),
        underlying: underlying.clone(),
        group: group.clone(),
        side: side.clone(),
        expiry_ts,
    }
}

/// Group resolved option backends by their ledger endpoint and collect the
/// matching contract ids so one ledger query answers a whole family/scope.
type LedgerContractGroup = (std::sync::Arc<EngineBackend>, Vec<u32>);

fn ledger_contract_groups(
    backends: Vec<std::sync::Arc<EngineBackend>>,
) -> Result<Vec<LedgerContractGroup>, ApiError> {
    let mut groups: Vec<(String, std::sync::Arc<EngineBackend>, BTreeSet<u32>)> = Vec::new();
    for backend in backends {
        let Some(options) = backend.options() else {
            continue;
        };
        let key = options.ledger_addr().to_string();
        if let Some(group) = groups.iter_mut().find(|(addr, _, _)| *addr == key) {
            group.2.insert(options.contract_id());
        } else {
            let contract = options.contract_id();
            groups.push((key, backend.clone(), BTreeSet::from([contract])));
        }
    }
    Ok(groups
        .into_iter()
        .map(|(_, backend, contracts)| (backend, contracts.into_iter().collect()))
        .collect())
}

/// Expand a matched target contract set to every contract retained by that
/// ledger for the same underlying (unless a single symbol/target scoped the
/// request). Retired contracts keep their historical order/position rows.
pub(crate) fn history_contract_scope(
    specs: &[OptionContractSpec],
    matched: &[u32],
    expiry_filter: Option<u64>,
    group_scoped: bool,
) -> Vec<u32> {
    if matched.is_empty() {
        return Vec::new();
    }
    let matched_set: BTreeSet<u32> = matched.iter().copied().collect();
    let matched_specs: Vec<&OptionContractSpec> = specs
        .iter()
        .filter(|spec| matched_set.contains(&spec.contract_id))
        .collect();
    if matched_specs.is_empty() {
        return matched.to_vec();
    }
    let underlying_ids: BTreeSet<u32> = matched_specs
        .iter()
        .map(|spec| spec.underlying_id)
        .collect();
    let group_expiries: BTreeSet<u64> = matched_specs.iter().map(|spec| spec.expiry_ts).collect();
    let scope: Vec<u32> = specs
        .iter()
        .filter(|spec| {
            if !underlying_ids.contains(&spec.underlying_id) {
                return false;
            }
            if let Some(expiry) = expiry_filter {
                if spec.expiry_ts != expiry {
                    return false;
                }
            } else if group_scoped && !group_expiries.contains(&spec.expiry_ts) {
                return false;
            }
            true
        })
        .map(|spec| spec.contract_id)
        .collect();
    if scope.is_empty() {
        matched.to_vec()
    } else {
        scope
    }
}

/// Scoped order page plus contract metadata resolved from the same ledger
/// `contracts()` read, so the native order list does not fetch the catalog a
/// second time.
pub(crate) struct OrdersPageWithMeta {
    pub rows: Vec<OrderView>,
    pub next_before: Option<u64>,
    pub meta: HashMap<u32, (OptionContractSpec, String)>,
}

async fn scoped_orders_page_inner(
    app: &DemoApp,
    user: u64,
    open_only: bool,
    filters: &CancelFilters,
    before: u64,
    limit: usize,
    include_meta: bool,
) -> Result<OrdersPageWithMeta, ApiError> {
    let scoped_single = filters
        .symbol
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || filters
            .target
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
    let group_scoped = filters
        .group
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    let (backends, side) = resolve_option_backends(app, filters).await?;
    let groups = ledger_contract_groups(backends)?;
    let mut rows = Vec::new();
    let mut meta = HashMap::new();
    for (backend, contracts) in groups {
        let options = backend.options_required()?;
        let specs = if !scoped_single || include_meta {
            Some(options.client().contracts().await.map_err(ledger_error)?)
        } else {
            None
        };
        let contract_ids = if scoped_single {
            contracts
        } else {
            history_contract_scope(
                specs.as_deref().unwrap_or(&[]),
                &contracts,
                filters.expiry_ts,
                group_scoped,
            )
        };
        if include_meta && let Some(specs) = &specs {
            let ledger_addr = options.ledger_addr();
            let mut underlying_by_id = HashMap::new();
            for target in app.targets() {
                let Some(other) = target.options() else {
                    continue;
                };
                if other.ledger_addr() != ledger_addr {
                    continue;
                }
                if let Some(spec) = specs
                    .iter()
                    .find(|spec| spec.contract_id == other.contract_id())
                {
                    underlying_by_id
                        .entry(spec.underlying_id)
                        .or_insert_with(|| target.options_underlying().to_string());
                }
            }
            for spec in specs {
                let underlying = underlying_by_id
                    .get(&spec.underlying_id)
                    .cloned()
                    .unwrap_or_default();
                meta.entry(spec.contract_id)
                    .or_insert_with(|| (spec.clone(), underlying));
            }
        }
        let mut page = options
            .orders_filtered(user, open_only, Some(&contract_ids), side, before, limit)
            .await?;
        rows.append(&mut page);
    }
    rows.sort_by(|left, right| {
        right
            .order
            .created_seq
            .cmp(&left.order.created_seq)
            .then_with(|| right.order.id.cmp(&left.order.id))
    });
    let has_more = rows.len() >= limit;
    rows.truncate(limit);
    let next_before = if has_more {
        rows.last().map(|view| view.order.created_seq)
    } else {
        None
    };
    Ok(OrdersPageWithMeta {
        rows,
        next_before,
        meta,
    })
}

/// Scoped newest-first order page across one or more option ledgers (#63d).
/// Returns the rows plus an optional `created_seq` cursor for the next page.
pub(crate) async fn scoped_orders_page(
    app: &DemoApp,
    user: u64,
    open_only: bool,
    filters: &CancelFilters,
    before: u64,
    limit: usize,
) -> Result<(Vec<OrderView>, Option<u64>), ApiError> {
    let page =
        scoped_orders_page_inner(app, user, open_only, filters, before, limit, false).await?;
    Ok((page.rows, page.next_before))
}

/// Resolve all positions for one user matching an optional underlying/scope
/// without requiring a specific contract target (#63d).
async fn scoped_positions(
    app: &DemoApp,
    user: u64,
    filters: &CancelFilters,
) -> Result<Vec<OptionPositionView>, ApiError> {
    let (backends, _) = resolve_option_backends(app, filters).await?;
    let groups = ledger_contract_groups(backends)?;
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for (backend, contracts) in groups {
        let options = backend.options_required()?;
        let contract_set: BTreeSet<u32> = contracts.into_iter().collect();
        for view in options.all_positions(user).await? {
            if contract_set.contains(&view.position.contract) && seen.insert(view.position.contract)
            {
                rows.push(view);
            }
        }
    }
    rows.sort_by_key(|view| view.position.contract);
    Ok(rows)
}

pub(crate) fn cancel_entries_json(entries: &[OptionsCancelOutcome]) -> Vec<serde_json::Value> {
    entries
        .iter()
        .map(|entry| {
            let status = if entry.state.is_terminal() {
                entry.state.as_str().to_ascii_uppercase()
            } else if entry.cancel_pending {
                "PENDING_CANCEL".to_string()
            } else {
                entry.state.as_str().to_ascii_uppercase()
            };
            serde_json::json!({
                "code": entry.code,
                "msg": entry.msg,
                "orderId": u64::try_from(entry.order_id).unwrap_or(u64::MAX),
                "intentId": entry.order_id.to_string(),
                "clientOrderId": entry.client_order_id.clone(),
                "status": status,
                "engineSequence": entry.engine_sequence,
            })
        })
        .collect()
}

pub(crate) fn cancel_report_json(report: &OptionsCancelReport) -> serde_json::Value {
    serde_json::json!({
        "cancelled": cancel_entries_json(&report.cancelled),
        "pending": cancel_entries_json(&report.pending),
        "errors": cancel_entries_json(&report.errors),
    })
}

#[derive(Deserialize, Default)]
pub struct QuoteQuery {
    #[serde(default)]
    pub target: Option<String>,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub user_id: u64,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    #[serde(default)]
    pub reduce_only: bool,
    pub margin_mode: Option<String>,
    pub leverage: Option<u32>,
}

#[derive(Deserialize)]
pub struct PlaceTicket {
    pub user_id: u64,
    #[serde(default)]
    pub target: String,
    /// Public option symbol; preferred over the internal target id.
    #[serde(default)]
    pub symbol: Option<String>,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    #[serde(default)]
    pub reduce_only: bool,
    #[serde(default)]
    pub margin_mode: Option<String>,
    #[serde(default)]
    pub leverage: Option<u32>,
    #[serde(default)]
    pub expected_risk_epoch: Option<u64>,
    #[serde(default)]
    pub max_initial_margin: Option<Fixed>,
    #[serde(default)]
    pub client_order_id: Option<String>,
    #[serde(default)]
    pub tif: Option<String>,
    #[serde(default)]
    pub post_only: bool,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

#[derive(Deserialize)]
pub struct AmendTicket {
    pub price: Fixed,
    pub volume: Fixed,
}

/// Resolve an options target by public symbol first, then by internal id.
/// The terminal sends the symbol; target files and scripts may still use the
/// internal id.
async fn options_backend_for(
    app: &DemoApp,
    target: Option<&str>,
    symbol: Option<&str>,
) -> Result<std::sync::Arc<crate::state::EngineBackend>, ApiError> {
    if let Some(symbol) = symbol.map(str::trim).filter(|symbol| !symbol.is_empty()) {
        // A catalog-backed target resolves the contract symbol locally. Older
        // target files expose the lowercase target id as their public id, so a
        // failed symbol probe falls back to the id lookup instead of a 404.
        if let Ok(backend) = app.options_backend_by_symbol(symbol).await {
            return Ok(backend);
        }
        return app.options_backend(symbol);
    }
    app.options_backend(target.unwrap_or(""))
}

#[derive(Serialize)]
pub struct OptionsPending {
    pub schema_version: u8,
    pub target: String,
    pub symbol: String,
    #[serde(rename = "targetId")]
    pub target_id: String,
    #[serde(rename = "contractId")]
    pub contract_id: u32,
    #[serde(rename = "marketDataSymbol")]
    pub market_data_symbol: String,
    pub order_id: String,
    pub intent_id: String,
    pub state: String,
    pub status: String,
    pub bound: bool,
    pub engine_sequence: Option<u64>,
    pub client_order_id: Option<String>,
    pub available: Fixed,
    pub held: Fixed,
    pub status_url: String,
    pub message: String,
}

#[get("/options/v1/contracts")]
pub async fn contracts_handler(app: Data<DemoApp>, query: Query<ContractsQuery>) -> HttpResponse {
    let filters = CancelFilters {
        target: query.target.clone(),
        symbol: query.symbol.clone(),
        underlying: query.underlying.clone(),
        ..Default::default()
    };
    match retained_option_contracts(&app, &filters).await {
        Ok(rows) => HttpResponse::Ok().json(rows),
        Err(error) => api_error(error),
    }
}

async fn retained_option_contracts(
    app: &DemoApp,
    filters: &CancelFilters,
) -> Result<Vec<serde_json::Value>, ApiError> {
    let scoped_single = filters
        .symbol
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || filters
            .target
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
    let (backends, _) = resolve_option_backends(app, filters).await?;
    let mut by_ledger: Vec<(String, Vec<std::sync::Arc<EngineBackend>>)> = Vec::new();
    for backend in backends {
        let Some(options) = backend.options() else {
            continue;
        };
        let addr = options.ledger_addr().to_string();
        if let Some((_, group)) = by_ledger.iter_mut().find(|(key, _)| *key == addr) {
            group.push(backend);
        } else {
            by_ledger.push((addr, vec![backend]));
        }
    }
    let mut rows = std::collections::BTreeMap::<u32, serde_json::Value>::new();
    for (_, group) in by_ledger {
        let Some(first) = group.first() else { continue };
        let options = first.options_required()?;
        let specs = options.client().contracts().await.map_err(ledger_error)?;
        let matched: Vec<u32> = group
            .iter()
            .filter_map(|backend| backend.options().map(|options| options.contract_id()))
            .collect();
        let scope: BTreeSet<u32> = if scoped_single {
            matched.into_iter().collect()
        } else {
            history_contract_scope(&specs, &matched, None, false)
                .into_iter()
                .collect()
        };
        let mut underlying_by_id: HashMap<u32, String> = HashMap::new();
        for backend in &group {
            if let Some(options) = backend.options() {
                let contract_id = options.contract_id();
                if let Some(spec) = specs.iter().find(|spec| spec.contract_id == contract_id) {
                    underlying_by_id
                        .entry(spec.underlying_id)
                        .or_insert_with(|| backend.options_underlying().to_string());
                }
            }
        }
        for spec in &specs {
            if !scope.contains(&spec.contract_id) {
                continue;
            }
            let underlying = underlying_by_id
                .get(&spec.underlying_id)
                .map(String::as_str)
                .or_else(|| {
                    group
                        .iter()
                        .find(|backend| {
                            backend
                                .options()
                                .is_some_and(|options| options.contract_id() == spec.contract_id)
                        })
                        .map(|backend| backend.options_underlying())
                })
                .or(filters.underlying.as_deref())
                .unwrap_or("");
            rows.entry(spec.contract_id)
                .or_insert_with(|| historical_contract_json(underlying, spec));
        }
    }
    Ok(rows.into_values().collect())
}

#[get("/options/v1/contract")]
pub async fn contract_handler(app: Data<DemoApp>, query: Query<TargetQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.contract_fresh().await {
        Ok(spec) => HttpResponse::Ok().json(contract_json(backend.as_ref(), &spec)),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/chain")]
pub async fn chain_handler(
    app: Data<DemoApp>,
    query: Query<ChainQuery>,
    request: actix_web::HttpRequest,
) -> HttpResponse {
    let right = match query.right.as_deref() {
        None | Some("") => None,
        Some("call") | Some("CALL") => Some(OptionRight::Call),
        Some("put") | Some("PUT") => Some(OptionRight::Put),
        Some(other) => {
            return api_error(ApiError::bad_request(format!(
                "invalid right {other:?}; expected call or put"
            )));
        }
    };
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let cache_key = format!(
        "{}:{}:{}:{}:{}",
        backend.target_id(),
        query.limit.unwrap_or(50),
        query.offset.unwrap_or(0),
        query.expiry_ts.unwrap_or(0),
        match right {
            Some(OptionRight::Call) => "call",
            Some(OptionRight::Put) => "put",
            None => "",
        }
    );
    let slot = options_chain_slot(&app, &cache_key);
    let mut guard = slot.lock().await;
    if let Some(cached) = guard.as_ref()
        && cached.fetched_at.elapsed() < OPTIONS_CHAIN_CACHE_TTL
    {
        return chain_http_response(&request, cached.etag.clone(), cached.bytes.clone());
    }
    match options
        .chain(
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
            query.expiry_ts,
            right,
        )
        .await
    {
        Ok(page) => {
            let specs = options.contracts().await.unwrap_or_default();
            let view = chain_view(&app, backend.as_ref(), page, &specs, now_ms());
            let body = serde_json::to_vec(&view).unwrap_or_default();
            let hash = blake3::hash(&body);
            let etag = format!("\"{}\"", &hash.to_hex().to_string()[..16]);
            let bytes = Bytes::from(body);
            *guard = Some(CachedOptionsChain {
                fetched_at: Instant::now(),
                etag: etag.clone(),
                bytes: bytes.clone(),
            });
            chain_http_response(&request, etag, bytes)
        }
        Err(error) => api_error(error),
    }
}

fn chain_http_response(
    request: &actix_web::HttpRequest,
    etag: String,
    bytes: Bytes,
) -> HttpResponse {
    let matched = request
        .headers()
        .get("If-None-Match")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|header| {
            header.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*" || candidate == etag || candidate == format!("W/{etag}")
            })
        });
    if matched {
        return HttpResponse::NotModified()
            .insert_header(("ETag", etag))
            .finish();
    }
    HttpResponse::Ok()
        .insert_header(("ETag", etag))
        .content_type("application/json")
        .body(bytes)
}

#[get("/options/v1/mark")]
pub async fn mark_handler(app: Data<DemoApp>, query: Query<TargetQuery>) -> HttpResponse {
    match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
        Ok(backend) => match mark_json(backend.as_ref()).await {
            Ok(value) => HttpResponse::Ok().json(value),
            Err(error) => api_error(error),
        },
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/orders")]
pub async fn orders_handler(app: Data<DemoApp>, query: Query<OrdersQuery>) -> HttpResponse {
    let limit = query.limit.unwrap_or(64);
    if !(1..=512).contains(&limit) {
        return api_error(ApiError::bad_request("limit must be 1..=512"));
    }
    let before = query.before.or(query.cursor).unwrap_or(u64::MAX);
    let filters = filters_from_query(
        &query.target,
        &query.symbol,
        &query.underlying,
        &query.group,
        &query.side,
        query.expiry_ts,
    );
    let cache_key = format!(
        "orders:{}:{}:{}:{}:{}:{}:{}:{:?}:{}:{}",
        query.user_id,
        query.open,
        query.target.as_deref().unwrap_or(""),
        query.symbol.as_deref().unwrap_or(""),
        query.underlying.as_deref().unwrap_or(""),
        query.group.as_deref().unwrap_or(""),
        query.side.as_deref().unwrap_or(""),
        query.expiry_ts,
        before,
        limit
    );
    let token = options_read_token(&app).await;
    if let Some(token) = token.as_deref()
        && let Some((bytes, next_before)) = options_cache_get(&app, &cache_key, token)
    {
        let mut response = HttpResponse::Ok();
        if let Some(next) = next_before {
            response.insert_header(("X-Options-Next-Before", next.to_string()));
            response.insert_header(("X-Options-Has-More", "true"));
        } else {
            response.insert_header(("X-Options-Has-More", "false"));
        }
        return response.content_type("application/json").body(bytes);
    }
    match scoped_orders_page_inner(
        &app,
        query.user_id,
        query.open,
        &filters,
        before,
        limit,
        true,
    )
    .await
    {
        Ok(page) => {
            let next_before = page.next_before;
            let metas: Vec<OrderContractMeta> = page
                .rows
                .iter()
                .map(|view| {
                    page.meta
                        .get(&view.order.contract)
                        .map(|(spec, underlying)| order_contract_meta(Some(spec), underlying))
                        .unwrap_or_default()
                })
                .collect();
            let rows: Vec<OptionOrderRow> = page
                .rows
                .iter()
                .zip(metas.iter())
                .map(|(view, meta)| option_order_row(view, meta))
                .collect();
            let bytes = match serde_json::to_vec(&rows) {
                Ok(bytes) => Bytes::from(bytes),
                Err(error) => {
                    return api_error(ApiError::decode(format!("options orders json: {error}")));
                }
            };
            if let Some(token) = token {
                options_cache_put(&app, cache_key, token, bytes.clone(), next_before);
            }
            let mut response = HttpResponse::Ok();
            if let Some(next) = next_before {
                response.insert_header(("X-Options-Next-Before", next.to_string()));
                response.insert_header(("X-Options-Has-More", "true"));
            } else {
                response.insert_header(("X-Options-Has-More", "false"));
            }
            response.content_type("application/json").body(bytes)
        }
        Err(error) => api_error(error),
    }
}

#[post("/options/v1/orders")]
pub async fn place_handler(app: Data<DemoApp>, ticket: Json<PlaceTicket>) -> HttpResponse {
    let ticket = ticket.into_inner();
    let backend =
        match options_backend_for(&app, Some(&ticket.target), ticket.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let side = match parse_side(&ticket.side) {
        Ok(side) => side,
        Err(error) => return api_error(error),
    };
    let leverage = ticket.leverage.unwrap_or(0);
    let margin_mode = match parse_margin_mode(ticket.margin_mode.as_deref(), leverage) {
        Ok(mode) => mode,
        Err(error) => return api_error(error),
    };
    let tif = match parse_tif(ticket.tif.as_deref(), ticket.post_only) {
        Ok(tif) => tif,
        Err(error) => return api_error(error),
    };
    app.invalidate_read_caches();
    let intent = match options
        .place_intent(
            ticket.user_id,
            ticket.client_order_id.as_deref(),
            side,
            ticket.price,
            ticket.volume,
            margin_mode,
            leverage,
            ticket.reduce_only,
            ticket.expected_risk_epoch.unwrap_or(0),
            ticket.max_initial_margin.unwrap_or(Fixed::ZERO),
            tif,
            ticket.post_only,
        )
        .await
    {
        Ok(intent) => intent,
        Err(error) => return api_error(error),
    };
    app.invalidate_read_caches();
    let wait = ticket.wait_ms.unwrap_or(0).min(MAX_WAIT_MS);
    // A fresh durable intent cannot be bound yet; skip the zero-wait probe so
    // the HTTP 202 acceptance path stays one ledger write. A retry against an
    // existing non-pending intent still reads its bound/terminal view.
    let view = if wait == 0 && intent.state == OrderState::PendingSubmit {
        None
    } else {
        match wait_for_bound(options, intent.order_id, wait).await {
            Ok(view) => view,
            Err(error) => return api_error(error),
        }
    };
    let bound = view
        .as_ref()
        .is_some_and(|view| view.order.engine_sequence.is_some());
    let resolved = view
        .as_ref()
        .is_some_and(|view| view.order.engine_sequence.is_some() || view.order.state.is_terminal());
    let state = view.as_ref().map_or(intent.state, |view| view.order.state);
    let status = view.as_ref().map_or_else(
        || crate::options_flow::binance_order_status(state).to_string(),
        |view| {
            crate::options_flow::binance_lifecycle_status(
                view.order.state,
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            )
            .to_string()
        },
    );
    let body = OptionsPending {
        schema_version: 1,
        target: backend.public_id(),
        symbol: backend.public_symbol(),
        target_id: backend.target_id().to_string(),
        contract_id: options.contract_id(),
        market_data_symbol: backend.market_data_symbol().to_string(),
        order_id: intent.order_id.to_string(),
        intent_id: intent.order_id.to_string(),
        state: state.as_str().to_string(),
        status,
        bound,
        engine_sequence: view.as_ref().and_then(|view| view.order.engine_sequence),
        client_order_id: view
            .as_ref()
            .and_then(|view| view.client_order_id.clone())
            .or_else(|| ticket.client_order_id.clone()),
        available: intent.available,
        held: intent.held,
        status_url: format!(
            "/options/v1/orders/{}?symbol={}",
            intent.order_id,
            backend.public_id()
        ),
        message: if resolved {
            "intent bound to the engine".to_string()
        } else {
            "durable intent accepted; options-dispatcher will write the engine".to_string()
        },
    };
    let status = if resolved {
        actix_web::http::StatusCode::OK
    } else {
        actix_web::http::StatusCode::ACCEPTED
    };
    HttpResponse::build(status)
        .insert_header(("Location", body.status_url.clone()))
        .insert_header(("Retry-After", "1"))
        .json(body)
}

#[derive(Deserialize)]
pub struct OptionsPlaceBatchTicket {
    #[serde(default)]
    pub orders: Vec<PlaceTicket>,
}

struct PendingOptionsBatch {
    row_index: usize,
    backend: Arc<EngineBackend>,
    client_order_id: Option<String>,
    wait_ms: u64,
    price: Fixed,
    volume: Fixed,
}

fn options_batch_failure(
    row_index: usize,
    target: String,
    error: ApiError,
    client_order_id: Option<String>,
) -> BatchOrderResult {
    BatchOrderResult {
        intent_id: String::new(),
        result: OrderResult {
            schema_version: SCHEMA_VERSION,
            target,
            product: Product::Options,
            sequence: None,
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error: Some(format!("batch item {row_index}: {}", error.message)),
            intent_id: None,
            state: None,
            status: "REJECTED".to_string(),
            client_order_id,
            price: None,
            orig_qty: None,
            executed_qty: None,
        },
    }
}

fn options_batch_result(
    pending: &PendingOptionsBatch,
    intent: OptionsIntent,
    view: Option<&OrderView>,
    error: Option<String>,
) -> BatchOrderResult {
    let state = view.map_or(intent.state, |view| view.order.state);
    let status = view.map_or_else(
        || crate::options_flow::binance_order_status(state).to_string(),
        |view| {
            crate::options_flow::binance_lifecycle_status(
                view.order.state,
                view.order.cancel_pending,
                view.order.pending_amend.is_some(),
            )
            .to_string()
        },
    );
    let intent_id = intent.order_id.to_string();
    BatchOrderResult {
        intent_id: intent_id.clone(),
        result: OrderResult {
            schema_version: SCHEMA_VERSION,
            target: pending.backend.public_id(),
            product: Product::Options,
            sequence: view.and_then(|view| view.order.engine_sequence),
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error,
            intent_id: Some(intent_id),
            state: Some(state.as_str().to_string()),
            status,
            client_order_id: view
                .and_then(|view| view.client_order_id.clone())
                .or_else(|| pending.client_order_id.clone()),
            price: Some(view.map_or(pending.price, |view| view.order.price)),
            orig_qty: Some(view.map_or(pending.volume, |view| view.order.volume)),
            executed_qty: view.map(|view| view.order.filled_volume),
        },
    }
}

/// Batch durable options placement. Each ticket may address a different
/// contract symbol; valid placements are grouped by their options ledger and
/// each ledger reserves its share in one `SubmitBatch` entry. Per-item
/// outcomes preserve request order, and errors stay item-local.
#[post("/options/v1/orders/batch")]
pub async fn place_batch_handler(
    app: Data<DemoApp>,
    body: Json<OptionsPlaceBatchTicket>,
) -> HttpResponse {
    let body = body.into_inner();
    if body.orders.is_empty() {
        return api_error(ApiError::bad_request(
            "batch must contain at least one order",
        ));
    }
    if body.orders.len() > MAX_PLACE_BATCH {
        return api_error(ApiError::bad_request(format!(
            "batch must contain at most {MAX_PLACE_BATCH} orders"
        )));
    }
    let mut client_ids = HashSet::new();
    let total = body.orders.len();
    let mut results: Vec<Option<BatchOrderResult>> = (0..total).map(|_| None).collect();
    let mut commands = Vec::new();
    let mut pending = Vec::new();
    let mut common_target: Option<String> = None;
    let mut mixed_targets = false;
    for (row_index, ticket) in body.orders.into_iter().enumerate() {
        let target_label = ticket
            .symbol
            .clone()
            .or_else(|| (!ticket.target.is_empty()).then(|| ticket.target.clone()))
            .unwrap_or_default();
        let backend =
            match options_backend_for(&app, Some(&ticket.target), ticket.symbol.as_deref()).await {
                Ok(backend) => backend,
                Err(error) => {
                    results[row_index] = Some(options_batch_failure(
                        row_index,
                        target_label,
                        error,
                        ticket.client_order_id,
                    ));
                    continue;
                }
            };
        if let Some(client_order_id) = ticket.client_order_id.as_deref()
            && !client_ids.insert((backend.public_id(), client_order_id.to_string()))
        {
            return api_error(ApiError::bad_request("duplicate client_order_id in batch"));
        }
        let prepared = async {
            let options = backend.options_required()?;
            let side = parse_side(&ticket.side)?;
            let leverage = ticket.leverage.unwrap_or(0);
            let margin_mode = parse_margin_mode(ticket.margin_mode.as_deref(), leverage)?;
            let tif = parse_tif(ticket.tif.as_deref(), ticket.post_only)?;
            let ledger_addr = options.ledger_addr().to_string();
            let client = options.client().clone();
            let (_, command) = options
                .build_place_intent_command(
                    ticket.user_id,
                    ticket.client_order_id.as_deref(),
                    side,
                    ticket.price,
                    ticket.volume,
                    margin_mode,
                    leverage,
                    ticket.reduce_only,
                    ticket.expected_risk_epoch.unwrap_or(0),
                    ticket.max_initial_margin.unwrap_or(Fixed::ZERO),
                    tif,
                    ticket.post_only,
                )
                .await?;
            Ok::<_, ApiError>((ledger_addr, client, command))
        }
        .await;
        match prepared {
            Ok((ledger_addr, client, command)) => {
                let public = backend.public_id();
                match &common_target {
                    None => common_target = Some(public),
                    Some(existing) if existing != &public => mixed_targets = true,
                    _ => {}
                }
                commands.push(OptionsBatchPlaceCommand {
                    ledger_addr,
                    client,
                    command,
                });
                pending.push(PendingOptionsBatch {
                    row_index,
                    backend,
                    client_order_id: ticket.client_order_id,
                    wait_ms: ticket.wait_ms.unwrap_or(0).min(MAX_WAIT_MS),
                    price: ticket.price,
                    volume: ticket.volume,
                });
            }
            Err(error) => {
                results[row_index] = Some(options_batch_failure(
                    row_index,
                    target_label,
                    error,
                    ticket.client_order_id,
                ));
            }
        }
    }

    app.invalidate_read_caches();
    let outcomes = submit_place_batch(commands).await;
    app.invalidate_read_caches();
    if outcomes.len() != pending.len() {
        return api_error(ApiError::decode(format!(
            "options batch returned {} outcomes for {} tickets",
            outcomes.len(),
            pending.len()
        )));
    }
    let mut entries = Vec::new();
    for (item, outcome) in pending.into_iter().zip(outcomes) {
        match outcome {
            Ok(intent) => entries.push((item, intent)),
            Err(error) => {
                results[item.row_index] = Some(options_batch_failure(
                    item.row_index,
                    item.backend.public_id(),
                    error,
                    item.client_order_id,
                ));
            }
        }
    }
    let mut groups: OptionsBatchWaitGroups = std::collections::BTreeMap::new();
    let mut route_errors = HashMap::new();
    for (position, (item, intent)) in entries.iter().enumerate() {
        match item.backend.options_required() {
            Ok(options) => {
                let group = groups
                    .entry(options.ledger_addr().to_string())
                    .or_insert_with(|| (options.client().clone(), Vec::new()));
                group
                    .1
                    .push((position, Some(intent.order_id), item.wait_ms));
            }
            Err(error) => {
                route_errors.insert(position, error);
            }
        }
    }
    let mut settled: Vec<Option<Result<Option<OrderView>, ApiError>>> =
        (0..entries.len()).map(|_| None).collect();
    for (_, (client, waits)) in groups {
        let requests: Vec<(u128, u64)> = waits
            .iter()
            .filter_map(|(_, order_id, wait_ms)| order_id.map(|order_id| (order_id, *wait_ms)))
            .collect();
        let outcomes = wait_for_bound_many(&client, &requests).await;
        for ((position, _, _), outcome) in waits.into_iter().zip(outcomes) {
            settled[position] = Some(outcome);
        }
    }
    let mut pending_count = 0usize;
    for (position, (item, intent)) in entries.into_iter().enumerate() {
        let waited = match settled[position].take() {
            Some(outcome) => outcome,
            None => match route_errors.remove(&position) {
                Some(error) => Err(error),
                None => Err(ApiError::decode("missing options batch wait result")),
            },
        };
        match waited {
            Ok(view) => {
                let resolved = view.as_ref().is_some_and(|view| {
                    view.order.engine_sequence.is_some() || view.order.state.is_terminal()
                });
                if !resolved {
                    pending_count += 1;
                }
                results[item.row_index] =
                    Some(options_batch_result(&item, intent, view.as_ref(), None));
            }
            Err(error) => {
                pending_count += 1;
                results[item.row_index] = Some(options_batch_result(
                    &item,
                    intent,
                    None,
                    Some(error.message),
                ));
            }
        }
    }
    let results = results
        .into_iter()
        .map(|item| {
            item.unwrap_or_else(|| {
                options_batch_failure(
                    0,
                    String::new(),
                    ApiError::decode("missing batch response"),
                    None,
                )
            })
        })
        .collect();
    let target = if mixed_targets {
        String::new()
    } else {
        common_target.unwrap_or_default()
    };
    let bind_error = (pending_count > 0).then(|| {
        format!(
            "{pending_count} intent(s) are still pending; poll /options/v1/orders/{{intent_id}}"
        )
    });
    HttpResponse::Ok().json(PlaceBatchOutcome {
        schema_version: SCHEMA_VERSION,
        target,
        product: Product::Options,
        results,
        bind_error,
    })
}

type OptionsBatchWaitGroups =
    std::collections::BTreeMap<String, (OptionLedgerClient, Vec<(usize, Option<u128>, u64)>)>;

struct LocatedOptionOrder {
    client: OptionLedgerClient,
    view: OrderView,
    spec: Option<OptionContractSpec>,
    underlying: String,
}

pub(crate) fn option_ledger_handles(app: &DemoApp) -> Vec<(String, OptionLedgerClient)> {
    let mut handles: Vec<(String, OptionLedgerClient)> = Vec::new();
    for backend in app.targets() {
        let Some(options) = backend.options() else {
            continue;
        };
        let addr = options.ledger_addr().to_string();
        if handles.iter().any(|(existing, _)| *existing == addr) {
            continue;
        }
        handles.push((addr, options.client().clone()));
    }
    handles
}

async fn preferred_option_ledger(
    app: &DemoApp,
    target: Option<&str>,
    symbol: Option<&str>,
) -> Option<String> {
    if target.is_none() && symbol.is_none() {
        return None;
    }
    options_backend_for(app, target, symbol)
        .await
        .ok()
        .and_then(|backend| {
            backend
                .options()
                .map(|options| options.ledger_addr().to_string())
        })
}

async fn resolve_option_underlying(
    app: &DemoApp,
    ledger_addr: &str,
    spec: &OptionContractSpec,
) -> String {
    let mut fallback = None;
    for backend in app.targets() {
        let Some(options) = backend.options() else {
            continue;
        };
        if options.ledger_addr() != ledger_addr {
            continue;
        }
        let underlying = backend.options_underlying().to_string();
        if options.contract_id() == spec.contract_id {
            return underlying;
        }
        if fallback.is_none() {
            fallback = Some(underlying.clone());
        }
        if let Ok(other) = options.contract().await
            && other.underlying_id == spec.underlying_id
        {
            return underlying;
        }
    }
    fallback.unwrap_or_default()
}

async fn find_option_order(
    app: &DemoApp,
    order_id: u128,
    preferred_ledger: Option<&str>,
) -> Result<Option<LocatedOptionOrder>, ApiError> {
    let mut handles = option_ledger_handles(app);
    if handles.is_empty() {
        return Err(ApiError::not_configured("no options target is configured"));
    }
    if let Some(preferred) = preferred_ledger
        && let Some(index) = handles.iter().position(|(addr, _)| addr == preferred)
    {
        let handle = handles.remove(index);
        handles.insert(0, handle);
    }
    for (ledger_addr, client) in handles {
        let Some(view) = client.order(order_id).await.map_err(ledger_error)? else {
            continue;
        };
        let spec = client
            .contract(view.order.contract)
            .await
            .map_err(ledger_error)?;
        let underlying = match &spec {
            Some(spec) => resolve_option_underlying(app, &ledger_addr, spec).await,
            None => String::new(),
        };
        return Ok(Some(LocatedOptionOrder {
            client,
            view,
            spec,
            underlying,
        }));
    }
    Ok(None)
}

/// Contract metadata fields merged onto option order rows. Borrowed by the
/// row serializer so a large order page does not build a `serde_json::Value`
/// tree or clone contract strings for every row.
#[derive(Serialize, Default)]
struct OrderContractMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<String>,
    #[serde(rename = "contractId", skip_serializing_if = "Option::is_none")]
    contract_id: Option<u32>,
    #[serde(rename = "expiryTs", skip_serializing_if = "Option::is_none")]
    expiry_ts: Option<u64>,
    #[serde(rename = "expiryDate", skip_serializing_if = "Option::is_none")]
    expiry_date: Option<u64>,
    #[serde(rename = "lastTradeTs", skip_serializing_if = "Option::is_none")]
    last_trade_ts: Option<u64>,
    #[serde(rename = "settlementTs", skip_serializing_if = "Option::is_none")]
    settlement_ts: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    strike: Option<Fixed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    right: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    underlying: Option<String>,
    #[serde(rename = "underlyingCode", skip_serializing_if = "Option::is_none")]
    underlying_code: Option<String>,
    #[serde(rename = "contractStatus", skip_serializing_if = "Option::is_none")]
    contract_status: Option<&'static str>,
}

fn order_contract_meta(spec: Option<&OptionContractSpec>, underlying: &str) -> OrderContractMeta {
    let Some(spec) = spec else {
        return OrderContractMeta::default();
    };
    OrderContractMeta {
        symbol: Some(option_api_symbol(underlying, spec)),
        contract_id: Some(spec.contract_id),
        expiry_ts: Some(spec.expiry_ts),
        expiry_date: Some(spec.expiry_ts),
        last_trade_ts: Some(spec.last_trade_ts),
        settlement_ts: Some(spec.settlement_ts),
        strike: Some(spec.strike),
        right: Some(spec.right.as_str()),
        underlying: Some(crate::options_flow::api_underlying(underlying)),
        underlying_code: Some(underlying_base(underlying).to_string()),
        contract_status: Some(spec.status.as_str()),
    }
}

#[derive(Serialize)]
struct OrderIntentRow<'a> {
    #[serde(flatten)]
    order: &'a OrderIntent,
    #[serde(flatten)]
    meta: &'a OrderContractMeta,
}

#[derive(Serialize)]
struct OptionOrderRow<'a> {
    order: OrderIntentRow<'a>,
    submit: &'a OutboxState,
    cancel: &'a Option<OutboxState>,
    amend: &'a Option<OutboxState>,
    client_order_id: &'a Option<String>,
    status: &'static str,
    #[serde(rename = "isWorking")]
    is_working: bool,
    #[serde(flatten)]
    meta: &'a OrderContractMeta,
}

fn option_order_row<'a>(view: &'a OrderView, meta: &'a OrderContractMeta) -> OptionOrderRow<'a> {
    let status = crate::options_flow::binance_lifecycle_status(
        view.order.state,
        view.order.cancel_pending,
        view.order.pending_amend.is_some(),
    );
    let is_working =
        !view.order.state.is_terminal() && !matches!(view.order.state, OrderState::PendingSubmit);
    OptionOrderRow {
        order: OrderIntentRow {
            order: &view.order,
            meta,
        },
        submit: &view.submit,
        cancel: &view.cancel,
        amend: &view.amend,
        client_order_id: &view.client_order_id,
        status,
        is_working,
        meta,
    }
}

#[get("/options/v1/orders/{order_id}")]
pub async fn order_handler(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<TargetQuery>,
) -> HttpResponse {
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid options order id"));
    };
    let preferred =
        preferred_option_ledger(&app, query.target.as_deref(), query.symbol.as_deref()).await;
    match find_option_order(&app, order_id, preferred.as_deref()).await {
        Ok(Some(found)) => {
            let meta = order_contract_meta(found.spec.as_ref(), &found.underlying);
            HttpResponse::Ok().json(option_order_row(&found.view, &meta))
        }
        Ok(None) => api_error(ApiError::new(
            actix_web::http::StatusCode::NOT_FOUND,
            "options_unknown_order",
            "unknown options order",
        )),
        Err(error) => api_error(error),
    }
}

pub(crate) async fn wait_for_cancel_settled(
    client: &OptionLedgerClient,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let wait = OptionWaitOrder {
        order_id,
        kind: OptionOutboxKind::Cancel,
        wait_ms: wait_ms.min(MAX_WAIT_MS),
    };
    match client.wait_orders(std::slice::from_ref(&wait)).await {
        Ok(views) => Ok(views.into_iter().next().flatten()),
        Err(OptionLedgerClientError::Status(status))
            if status.code() == tonic::Code::Unimplemented =>
        {
            wait_for_cancel_settled_polling(client, order_id, wait_ms).await
        }
        Err(error) => Err(ledger_error(error)),
    }
}

async fn wait_for_cancel_settled_polling(
    client: &OptionLedgerClient,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
    let mut last = None;
    let mut attempt = 0usize;
    loop {
        if let Some(view) = client.order(order_id).await.map_err(ledger_error)? {
            let settled = view.order.state.is_terminal()
                || matches!(
                    view.cancel,
                    Some(matchengine_options_ledger::types::OutboxState::Dead)
                );
            last = Some(view);
            if settled || Instant::now() >= deadline {
                return Ok(last);
            }
        }
        if Instant::now() >= deadline {
            return Ok(last);
        }
        tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
        attempt += 1;
    }
}

pub(crate) async fn wait_for_amend_settled(
    client: &OptionLedgerClient,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let wait = OptionWaitOrder {
        order_id,
        kind: OptionOutboxKind::Amend,
        wait_ms: wait_ms.min(MAX_WAIT_MS),
    };
    match client.wait_orders(std::slice::from_ref(&wait)).await {
        Ok(views) => Ok(views.into_iter().next().flatten()),
        Err(OptionLedgerClientError::Status(status))
            if status.code() == tonic::Code::Unimplemented =>
        {
            wait_for_amend_settled_polling(client, order_id, wait_ms).await
        }
        Err(error) => Err(ledger_error(error)),
    }
}

async fn wait_for_amend_settled_polling(
    client: &OptionLedgerClient,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
    let mut last = None;
    let mut attempt = 0usize;
    loop {
        if let Some(view) = client.order(order_id).await.map_err(ledger_error)? {
            let settled = view.order.state.is_terminal()
                || view.order.pending_amend.is_none()
                || matches!(
                    view.amend,
                    Some(matchengine_options_ledger::types::OutboxState::Dead)
                );
            last = Some(view);
            if settled || Instant::now() >= deadline {
                return Ok(last);
            }
        }
        if Instant::now() >= deadline {
            return Ok(last);
        }
        tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
        attempt += 1;
    }
}

#[actix_web::delete("/options/v1/orders/{order_id}")]
pub async fn cancel_handler(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<TargetQuery>,
) -> HttpResponse {
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid options order id"));
    };
    let preferred =
        preferred_option_ledger(&app, query.target.as_deref(), query.symbol.as_deref()).await;
    let found = match find_option_order(&app, order_id, preferred.as_deref()).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            return api_error(ApiError::new(
                actix_web::http::StatusCode::NOT_FOUND,
                "options_unknown_order",
                "unknown options order",
            ));
        }
        Err(error) => return api_error(error),
    };
    app.invalidate_read_caches();
    match found
        .client
        .cancel_intent(order_id)
        .await
        .map_err(ledger_error)
    {
        Ok(response) => {
            if let OptionOutcome::Rejected { code } = response.outcome {
                return api_error(option_error(code));
            }
        }
        Err(error) => return api_error(error),
    }
    app.invalidate_read_caches();
    let wait = query.wait_ms.unwrap_or(0).min(MAX_WAIT_MS);
    let view = match wait_for_cancel_settled(&found.client, order_id, wait).await {
        Ok(Some(view)) => view,
        Ok(None) => {
            return api_error(ApiError::new(
                actix_web::http::StatusCode::NOT_FOUND,
                "options_unknown_order",
                "unknown options order",
            ));
        }
        Err(error) => return api_error(error),
    };
    if !view.order.state.is_terminal()
        && matches!(
            view.cancel,
            Some(matchengine_options_ledger::types::OutboxState::Dead)
        )
    {
        return api_error(ApiError::conflict(
            "options_cancel_rejected",
            "the engine rejected the cancel; the order remains open",
        ));
    }
    let meta = order_contract_meta(found.spec.as_ref(), &found.underlying);
    let payload = option_order_row(&view, &meta);
    if view.order.state.is_terminal() {
        HttpResponse::Ok().json(payload)
    } else if !view.order.cancel_pending
        && view.cancel != Some(matchengine_options_ledger::types::OutboxState::Pending)
    {
        api_error(ApiError::conflict(
            "options_cancel_rejected",
            "the cancel was not accepted; the order remains open",
        ))
    } else {
        HttpResponse::Accepted()
            .insert_header(("Retry-After", "1"))
            .json(payload)
    }
}

#[post("/options/v1/orders/{order_id}/amend")]
pub async fn amend_handler(
    app: Data<DemoApp>,
    order_id: Path<String>,
    query: Query<TargetQuery>,
    ticket: Json<AmendTicket>,
) -> HttpResponse {
    let Ok(order_id) = order_id.into_inner().parse::<u128>() else {
        return api_error(ApiError::bad_request("invalid options order id"));
    };
    let preferred =
        preferred_option_ledger(&app, query.target.as_deref(), query.symbol.as_deref()).await;
    let found = match find_option_order(&app, order_id, preferred.as_deref()).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            return api_error(ApiError::new(
                actix_web::http::StatusCode::NOT_FOUND,
                "options_unknown_order",
                "unknown options order",
            ));
        }
        Err(error) => return api_error(error),
    };
    app.invalidate_read_caches();
    match found
        .client
        .amend_intent(order_id, ticket.price, ticket.volume, now_ms())
        .await
        .map_err(ledger_error)
    {
        Ok(response) => {
            if let OptionOutcome::Rejected { code } = response.outcome {
                return api_error(option_error(code));
            }
        }
        Err(error) => return api_error(error),
    }
    app.invalidate_read_caches();
    let wait = query.wait_ms.unwrap_or(0).min(MAX_WAIT_MS);
    let view = match wait_for_amend_settled(&found.client, order_id, wait).await {
        Ok(Some(view)) => view,
        Ok(None) => {
            return api_error(ApiError::new(
                actix_web::http::StatusCode::NOT_FOUND,
                "options_unknown_order",
                "unknown options order",
            ));
        }
        Err(error) => return api_error(error),
    };
    let requested_terms =
        view.order.price == ticket.price && view.order.open_volume() == ticket.volume;
    if !view.order.state.is_terminal() && view.order.pending_amend.is_none() && !requested_terms {
        return api_error(ApiError::conflict(
            "options_amend_rejected",
            "the engine rejected the amend; the previous terms remain",
        ));
    }
    let meta = order_contract_meta(found.spec.as_ref(), &found.underlying);
    let payload = option_order_row(&view, &meta);
    if view.order.pending_amend.is_none() || view.order.state.is_terminal() {
        HttpResponse::Ok().json(payload)
    } else {
        HttpResponse::Accepted()
            .insert_header(("Retry-After", "1"))
            .json(payload)
    }
}

#[get("/options/v1/state")]
pub async fn state_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_state(query.user_id).await {
        Ok(state) => match options.contract().await {
            Ok(spec) => {
                let mut body = serde_json::json!({
                    "schemaVersion": 1,
                    "target": backend.public_id(),
                    "user": query.user_id,
                    "symbol": option_api_symbol(backend.options_underlying(), &spec),
                    "contract": spec,
                    "state": state,
                });
                merge_identity(&mut body, &option_identity_fields(backend.as_ref(), &spec));
                HttpResponse::Ok().json(body)
            }
            Err(error) => api_error(error),
        },
        Err(error) => api_error(error),
    }
}

#[derive(Serialize)]
struct OptionsOverviewResponse<'a> {
    #[serde(rename = "schemaVersion")]
    schema_version: u8,
    target: String,
    user: u64,
    overview: &'a matchengine_options_ledger::types::UserOverviewView,
}

#[get("/options/v1/overview")]
pub async fn overview_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let cache_key = format!("overview:{}:{}", backend.public_id(), query.user_id);
    let token = options_ledger_seq_cached(&app, options.ledger_addr(), options.client())
        .await
        .map(|seq| format!("rv{}|seq={seq}", app.catalog_revision()));
    if let Some(token) = token.as_deref()
        && let Some((bytes, _)) = options_cache_get(&app, &cache_key, token)
    {
        return HttpResponse::Ok()
            .content_type("application/json")
            .body(bytes);
    }
    match options.user_overview(query.user_id, 200, 64).await {
        Ok(overview) => {
            let bytes = match serde_json::to_vec(&OptionsOverviewResponse {
                schema_version: 1,
                target: backend.public_id(),
                user: query.user_id,
                overview: &overview,
            }) {
                Ok(bytes) => Bytes::from(bytes),
                Err(error) => {
                    return api_error(ApiError::decode(format!("options overview json: {error}")));
                }
            };
            if let Some(token) = token {
                options_cache_put(&app, cache_key, token, bytes.clone(), None);
            }
            HttpResponse::Ok()
                .content_type("application/json")
                .body(bytes)
        }
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/account")]
pub async fn account_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let has_scope = query
        .underlying
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
        || query
            .group
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
        || query.expiry_ts.is_some()
        || query
            .target
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
        || query
            .symbol
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty());
    if has_scope
        && query
            .target
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none()
        && query
            .symbol
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_none()
    {
        // Underlying-wide account/margin snapshot without a target (#63d).
        let filters = filters_from_query(
            &query.target,
            &query.symbol,
            &query.underlying,
            &query.group,
            &None,
            query.expiry_ts,
        );
        let (backends, _) = match resolve_option_backends(&app, &filters).await {
            Ok(result) => result,
            Err(error) => return api_error(error),
        };
        let Some(backend) = backends.first() else {
            return api_error(ApiError::new(
                actix_web::http::StatusCode::NOT_FOUND,
                "options_unknown_underlying",
                "no options contract matches the requested underlying",
            ));
        };
        let options = match backend.options_required() {
            Ok(options) => options,
            Err(error) => return api_error(error),
        };
        return match options.underlying_account(query.user_id).await {
            Ok(Some(view)) => HttpResponse::Ok().json(serde_json::json!({
                "schemaVersion": 1,
                "target": backend.public_id(),
                "underlying": crate::options_flow::api_underlying(backend.options_underlying()),
                "user": query.user_id,
                "asset": view.asset,
                "account": view.account,
                "positions": view.positions,
                "margin": view.margin,
                "seq": view.seq,
            })),
            Ok(None) => api_error(ApiError::new(
                actix_web::http::StatusCode::NOT_FOUND,
                "options_unknown_underlying",
                "no options contract matches the requested underlying",
            )),
            Err(error) => api_error(error),
        };
    }
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_state(query.user_id).await {
        Ok(state) => match options.contract().await {
            Ok(spec) => {
                let mut body = serde_json::json!({
                    "target": backend.public_id(),
                    "user": query.user_id,
                    "asset": spec.settlement_asset,
                    "account": state.account,
                    "margin": state.margin,
                    "mark": state.mark,
                    "seq": state.seq,
                });
                merge_identity(&mut body, &option_identity_fields(backend.as_ref(), &spec));
                HttpResponse::Ok().json(body)
            }
            Err(error) => api_error(error),
        },
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/positions")]
pub async fn positions_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let filters = filters_from_query(
        &query.target,
        &query.symbol,
        &query.underlying,
        &query.group,
        &query.side,
        query.expiry_ts,
    );
    match scoped_positions(&app, query.user_id, &filters).await {
        Ok(rows) => HttpResponse::Ok().json(rows),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/margin")]
pub async fn margin_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.margin(query.user_id).await {
        Ok(margin) => HttpResponse::Ok().json(margin),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/margin/quote")]
pub async fn margin_quote_handler(app: Data<DemoApp>, query: Query<QuoteQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    let side = match parse_side(&query.side) {
        Ok(side) => side,
        Err(error) => return api_error(error),
    };
    let leverage = query.leverage.unwrap_or(0);
    let margin_mode = match parse_margin_mode(query.margin_mode.as_deref(), leverage) {
        Ok(mode) => mode,
        Err(error) => return api_error(error),
    };
    match options
        .margin_quote(
            query.user_id,
            side,
            query.price,
            query.volume,
            query.reduce_only,
            margin_mode,
            leverage,
        )
        .await
    {
        Ok(quote) => HttpResponse::Ok().json(quote),
        Err(error) => api_error(error),
    }
}

#[get("/options/v1/settlement")]
pub async fn settlement_handler(app: Data<DemoApp>, query: Query<UserQuery>) -> HttpResponse {
    let backend =
        match options_backend_for(&app, query.target.as_deref(), query.symbol.as_deref()).await {
            Ok(backend) => backend,
            Err(error) => return api_error(error),
        };
    let options = match backend.options_required() {
        Ok(options) => options,
        Err(error) => return api_error(error),
    };
    match options.user_state(query.user_id).await {
        Ok(state) => HttpResponse::Ok().json(serde_json::json!({
            "target": backend.public_id(),
            "user": query.user_id,
            "settlement": state.settlement,
        })),
        Err(error) => api_error(error),
    }
}

const MAX_OPTIONS_CANCEL_BATCH: usize = crate::state::MAX_CANCEL_BATCH;

fn deserialize_u128_id<'de, D>(deserializer: D) -> Result<u128, D::Error>
where
    D: Deserializer<'de>,
{
    struct IdVisitor;
    impl serde::de::Visitor<'_> for IdVisitor {
        type Value = u128;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a decimal order id string or integer")
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<u128, E> {
            value.parse().map_err(E::custom)
        }

        fn visit_string<E: serde::de::Error>(self, value: String) -> Result<u128, E> {
            value.parse().map_err(E::custom)
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<u128, E> {
            Ok(u128::from(value))
        }

        fn visit_u128<E: serde::de::Error>(self, value: u128) -> Result<u128, E> {
            Ok(value)
        }
    }
    deserializer.deserialize_any(IdVisitor)
}

#[derive(Deserialize)]
pub struct CancelBatchTicket {
    #[serde(
        alias = "orderId",
        alias = "intent_id",
        deserialize_with = "deserialize_u128_id"
    )]
    pub order_id: u128,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Deserialize)]
pub struct CancelBatchRequest {
    pub user_id: u64,
    #[serde(default, alias = "waitMs")]
    pub wait_ms: Option<u64>,
    /// Default symbol/target for tickets that omit one.
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    pub orders: Vec<CancelBatchTicket>,
}

#[derive(Serialize)]
pub struct CancelBatchOutcome {
    pub schema_version: u8,
    pub target: String,
    pub product: Product,
    pub results: Vec<BatchOrderResult>,
}

struct CancelGroupItem {
    row: usize,
    order_id: u128,
    expected_contract: Option<u32>,
    target: String,
}

#[allow(clippy::too_many_arguments)]
fn cancel_batch_result(
    order_id: u128,
    target: String,
    view: Option<&OrderView>,
    status: &str,
    error: Option<String>,
) -> BatchOrderResult {
    let order = view.map(|view| &view.order);
    BatchOrderResult {
        intent_id: order_id.to_string(),
        result: OrderResult {
            schema_version: SCHEMA_VERSION,
            target,
            product: Product::Options,
            sequence: order.and_then(|order| order.engine_sequence),
            log_index: 0,
            events: Vec::new(),
            events_truncated: false,
            error,
            intent_id: None,
            state: order.map(|order| order.state.as_str().to_string()),
            status: status.to_string(),
            client_order_id: view.and_then(|view| view.client_order_id.clone()),
            price: order.map(|order| order.price),
            orig_qty: order.map(|order| order.volume),
            executed_qty: order.map(|order| order.filled_volume),
        },
    }
}

fn cancel_view_pending(view: &OrderView) -> bool {
    view.order.cancel_pending || matches!(view.cancel, Some(OutboxState::Pending))
}

fn cancel_view_rejected(view: &OrderView) -> bool {
    !view.order.state.is_terminal() && matches!(view.cancel, Some(OutboxState::Dead))
}

fn cancel_view_status(view: &OrderView) -> &'static str {
    crate::options_flow::binance_lifecycle_status(
        view.order.state,
        view.order.cancel_pending,
        view.order.pending_amend.is_some(),
    )
}

fn cancel_view_with_terminal_state(mut view: OrderView, state: OrderState) -> OrderView {
    if state.is_terminal() {
        view.order.state = state;
        view.order.cancel_pending = false;
        view.order.pending_amend = None;
    }
    view
}

fn cancel_batch_unknown(
    order_id: u128,
    target: String,
    view: Option<&OrderView>,
    message: String,
) -> BatchOrderResult {
    cancel_batch_result(order_id, target, view, "REJECTED", Some(message))
}

async fn wait_cancel_batch(
    client: &OptionLedgerClient,
    waits: &[OptionWaitOrder],
    wait_ms: u64,
) -> Result<Vec<Option<OrderView>>, ApiError> {
    match client.wait_orders(waits).await {
        Ok(views) if views.len() == waits.len() => Ok(views),
        Ok(views) => Err(ApiError::decode(format!(
            "options ledger WaitOrders returned {} views for {} waits",
            views.len(),
            waits.len()
        ))),
        Err(OptionLedgerClientError::Status(status))
            if status.code() == tonic::Code::Unimplemented =>
        {
            wait_cancel_batch_polling(client, waits, wait_ms).await
        }
        Err(error) => Err(ledger_error(error)),
    }
}

async fn wait_cancel_batch_polling(
    client: &OptionLedgerClient,
    waits: &[OptionWaitOrder],
    wait_ms: u64,
) -> Result<Vec<Option<OrderView>>, ApiError> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
    let mut last: Vec<Option<OrderView>> = vec![None; waits.len()];
    let mut pending: Vec<usize> = (0..waits.len()).collect();
    let mut attempt = 0usize;
    loop {
        let ids: Vec<u128> = pending.iter().map(|index| waits[*index].order_id).collect();
        let views = client.orders(&ids).await.map_err(ledger_error)?;
        if views.len() != ids.len() {
            return Err(ApiError::decode(format!(
                "options ledger GetOrders returned {} views for {} ids",
                views.len(),
                ids.len()
            )));
        }
        let mut remaining = Vec::new();
        for (index, view) in pending.into_iter().zip(views) {
            if let Some(view) = &view {
                last[index] = Some(view.clone());
            }
            let settled = last[index]
                .as_ref()
                .is_some_and(|view| view.order.state.is_terminal() || cancel_view_rejected(view));
            if !settled {
                remaining.push(index);
            }
        }
        if remaining.is_empty() || Instant::now() >= deadline {
            break;
        }
        pending = remaining;
        tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
        attempt += 1;
    }
    Ok(last)
}

async fn process_cancel_group(
    client: OptionLedgerClient,
    items: Vec<CancelGroupItem>,
    user: u64,
    wait_ms: u64,
    contract_targets: Arc<HashMap<u32, String>>,
) -> Vec<(usize, BatchOrderResult)> {
    let ids: Vec<u128> = items.iter().map(|item| item.order_id).collect();
    let views = match client.orders(&ids).await {
        Ok(views) if views.len() == ids.len() => views,
        Ok(views) => {
            let message = format!(
                "options ledger GetOrders returned {} views for {} ids",
                views.len(),
                ids.len()
            );
            return items
                .iter()
                .map(|item| {
                    (
                        item.row,
                        cancel_batch_unknown(
                            item.order_id,
                            item.target.clone(),
                            None,
                            message.clone(),
                        ),
                    )
                })
                .collect();
        }
        Err(error) => {
            let message = ledger_error(error).message;
            return items
                .iter()
                .map(|item| {
                    (
                        item.row,
                        cancel_batch_unknown(
                            item.order_id,
                            item.target.clone(),
                            None,
                            message.clone(),
                        ),
                    )
                })
                .collect();
        }
    };
    let mut results: Vec<Option<BatchOrderResult>> = (0..items.len()).map(|_| None).collect();
    let target_for = |item: &CancelGroupItem, view: Option<&OrderView>| -> String {
        if !item.target.is_empty() {
            return item.target.clone();
        }
        view.and_then(|view| contract_targets.get(&view.order.contract).cloned())
            .unwrap_or_default()
    };
    let mut commands = Vec::new();
    let mut command_rows = Vec::new();
    let mut accepted_rows = Vec::new();
    for (pos, item) in items.iter().enumerate() {
        let view = views[pos].as_ref();
        let target = target_for(item, view);
        let Some(view) = view else {
            results[pos] = Some(cancel_batch_unknown(
                item.order_id,
                target,
                None,
                format!("unknown options order {}", item.order_id),
            ));
            continue;
        };
        if view.order.user != user {
            results[pos] = Some(cancel_batch_unknown(
                item.order_id,
                target,
                Some(view),
                format!("unknown options order {}", item.order_id),
            ));
            continue;
        }
        if let Some(expected) = item.expected_contract
            && view.order.contract != expected
        {
            results[pos] = Some(cancel_batch_unknown(
                item.order_id,
                target,
                Some(view),
                format!("order {} does not belong to {}", item.order_id, item.target),
            ));
            continue;
        }
        if view.order.state.is_terminal() {
            results[pos] = Some(cancel_batch_result(
                item.order_id,
                target,
                Some(view),
                cancel_view_status(view),
                None,
            ));
            continue;
        }
        if cancel_view_pending(view) {
            if wait_ms == 0 {
                results[pos] = Some(cancel_batch_result(
                    item.order_id,
                    target,
                    Some(view),
                    "PENDING_CANCEL",
                    None,
                ));
            } else {
                accepted_rows.push(pos);
            }
            continue;
        }
        commands.push(OptionCommand::CancelOptionIntent {
            order_id: item.order_id,
        });
        command_rows.push(pos);
    }
    if !commands.is_empty() {
        match client.submit_batch(&commands).await {
            Ok(responses) if responses.len() == commands.len() => {
                for (pos, response) in command_rows.into_iter().zip(responses) {
                    let item = &items[pos];
                    let view = views[pos].as_ref();
                    let target = target_for(item, view);
                    match response.outcome {
                        OptionOutcome::Rejected { code } => {
                            let error = option_error(code);
                            results[pos] = Some(cancel_batch_unknown(
                                item.order_id,
                                target,
                                view,
                                error.message,
                            ));
                        }
                        OptionOutcome::Intent { state, .. } => {
                            if wait_ms == 0 {
                                if state.is_terminal() {
                                    let updated = view.map(|view| {
                                        cancel_view_with_terminal_state(view.clone(), state)
                                    });
                                    let status =
                                        updated.as_ref().map(cancel_view_status).unwrap_or_else(
                                            || crate::options_flow::binance_order_status(state),
                                        );
                                    results[pos] = Some(cancel_batch_result(
                                        item.order_id,
                                        target,
                                        updated.as_ref(),
                                        status,
                                        None,
                                    ));
                                } else {
                                    results[pos] = Some(cancel_batch_result(
                                        item.order_id,
                                        target,
                                        view,
                                        "PENDING_CANCEL",
                                        None,
                                    ));
                                }
                            } else {
                                accepted_rows.push(pos);
                            }
                        }
                        _ => {
                            if wait_ms == 0 {
                                results[pos] = Some(cancel_batch_result(
                                    item.order_id,
                                    target,
                                    view,
                                    "PENDING_CANCEL",
                                    None,
                                ));
                            } else {
                                accepted_rows.push(pos);
                            }
                        }
                    }
                }
            }
            Ok(responses) => {
                let message = format!(
                    "options ledger SubmitBatch returned {} responses for {} cancels",
                    responses.len(),
                    commands.len()
                );
                for pos in command_rows {
                    let item = &items[pos];
                    let view = views[pos].as_ref();
                    let target = target_for(item, view);
                    results[pos] = Some(cancel_batch_unknown(
                        item.order_id,
                        target,
                        view,
                        message.clone(),
                    ));
                }
            }
            Err(error) => {
                let message = ledger_error(error).message;
                for pos in command_rows {
                    let item = &items[pos];
                    let view = views[pos].as_ref();
                    let target = target_for(item, view);
                    results[pos] = Some(cancel_batch_unknown(
                        item.order_id,
                        target,
                        view,
                        message.clone(),
                    ));
                }
            }
        }
    }
    if wait_ms > 0 && !accepted_rows.is_empty() {
        let specs: Vec<OptionWaitOrder> = accepted_rows
            .iter()
            .map(|&pos| OptionWaitOrder {
                order_id: items[pos].order_id,
                kind: OptionOutboxKind::Cancel,
                wait_ms: wait_ms.min(MAX_WAIT_MS),
            })
            .collect();
        match wait_cancel_batch(&client, &specs, wait_ms).await {
            Ok(waited) if waited.len() == accepted_rows.len() => {
                for (pos, waited_view) in accepted_rows.iter().copied().zip(waited) {
                    let item = &items[pos];
                    let target = target_for(item, waited_view.as_ref().or(views[pos].as_ref()));
                    let Some(view) = waited_view else {
                        results[pos] = Some(cancel_batch_unknown(
                            item.order_id,
                            target,
                            views[pos].as_ref(),
                            format!("unknown options order {}", item.order_id),
                        ));
                        continue;
                    };
                    let result = if view.order.state.is_terminal() {
                        cancel_batch_result(
                            item.order_id,
                            target,
                            Some(&view),
                            cancel_view_status(&view),
                            None,
                        )
                    } else if cancel_view_rejected(&view) {
                        cancel_batch_unknown(
                            item.order_id,
                            target,
                            Some(&view),
                            "the engine rejected the cancel; the order remains open".to_string(),
                        )
                    } else if cancel_view_pending(&view) {
                        cancel_batch_result(
                            item.order_id,
                            target,
                            Some(&view),
                            "PENDING_CANCEL",
                            None,
                        )
                    } else {
                        cancel_batch_unknown(
                            item.order_id,
                            target,
                            Some(&view),
                            "the cancel was not accepted; the order remains open".to_string(),
                        )
                    };
                    results[pos] = Some(result);
                }
            }
            Ok(waited) => {
                let message = format!(
                    "options ledger WaitOrders returned {} views for {} cancels",
                    waited.len(),
                    accepted_rows.len()
                );
                for pos in accepted_rows {
                    let item = &items[pos];
                    let view = views[pos].as_ref();
                    let target = target_for(item, view);
                    results[pos] = Some(cancel_batch_unknown(
                        item.order_id,
                        target,
                        view,
                        message.clone(),
                    ));
                }
            }
            Err(error) => {
                let message = format!("cancel wait failed: {}", error.message);
                for pos in accepted_rows {
                    let item = &items[pos];
                    let mut view = views[pos].clone();
                    if let Some(view) = view.as_mut() {
                        view.order.cancel_pending = true;
                    }
                    let target = target_for(item, view.as_ref());
                    results[pos] = Some(cancel_batch_result(
                        item.order_id,
                        target,
                        view.as_ref(),
                        "PENDING_CANCEL",
                        Some(message.clone()),
                    ));
                }
            }
        }
    }
    items
        .into_iter()
        .enumerate()
        .map(|(pos, item)| {
            let result = results[pos].take().unwrap_or_else(|| {
                cancel_batch_unknown(
                    item.order_id,
                    item.target.clone(),
                    views[pos].as_ref(),
                    "missing batch cancel result".to_string(),
                )
            });
            (item.row, result)
        })
        .collect()
}

async fn execute_cancel_batch(
    app: &DemoApp,
    user: u64,
    default_symbol: Option<&str>,
    default_target: Option<&str>,
    tickets: &[CancelBatchTicket],
    wait_ms: u64,
) -> Result<CancelBatchOutcome, ApiError> {
    let handles = option_ledger_handles(app);
    if handles.is_empty() {
        return Err(ApiError::not_configured("no options target is configured"));
    }
    let mut clients: BTreeMap<String, OptionLedgerClient> = BTreeMap::new();
    for (addr, client) in &handles {
        clients
            .entry(addr.clone())
            .or_insert_with(|| client.clone());
    }
    let mut contract_targets: HashMap<u32, String> = HashMap::new();
    for backend in app.targets() {
        let Some(options) = backend.options() else {
            continue;
        };
        contract_targets
            .entry(options.contract_id())
            .or_insert_with(|| backend.public_id());
    }
    let contract_targets = Arc::new(contract_targets);
    let mut groups: BTreeMap<String, Vec<CancelGroupItem>> = BTreeMap::new();
    let mut results: Vec<Option<BatchOrderResult>> = (0..tickets.len()).map(|_| None).collect();
    let mut unresolved: Vec<(usize, u128)> = Vec::new();
    for (row, ticket) in tickets.iter().enumerate() {
        let symbol = ticket
            .symbol
            .as_deref()
            .or(default_symbol)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let target = ticket
            .target
            .as_deref()
            .or(default_target)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if symbol.is_none() && target.is_none() {
            unresolved.push((row, ticket.order_id));
            continue;
        }
        let label = symbol.or(target).unwrap_or_default();
        match options_backend_for(app, target, symbol).await {
            Ok(backend) => {
                let options = match backend.options_required() {
                    Ok(options) => options,
                    Err(error) => {
                        results[row] = Some(cancel_batch_unknown(
                            ticket.order_id,
                            label.to_string(),
                            None,
                            error.message,
                        ));
                        continue;
                    }
                };
                let addr = options.ledger_addr().to_string();
                clients
                    .entry(addr.clone())
                    .or_insert_with(|| options.client().clone());
                groups.entry(addr).or_default().push(CancelGroupItem {
                    row,
                    order_id: ticket.order_id,
                    expected_contract: Some(options.contract_id()),
                    target: backend.public_id(),
                });
            }
            Err(error) => {
                results[row] = Some(cancel_batch_unknown(
                    ticket.order_id,
                    label.to_string(),
                    None,
                    error.message,
                ));
            }
        }
    }
    if !unresolved.is_empty() {
        if handles.len() == 1 {
            let (addr, _) = &handles[0];
            for (row, order_id) in unresolved {
                groups
                    .entry(addr.clone())
                    .or_default()
                    .push(CancelGroupItem {
                        row,
                        order_id,
                        expected_contract: None,
                        target: String::new(),
                    });
            }
        } else {
            let mut assigned = vec![false; unresolved.len()];
            let mut last_error: Option<String> = None;
            for (addr, client) in &handles {
                let unassigned: Vec<usize> = unresolved
                    .iter()
                    .enumerate()
                    .filter_map(|(index, _)| (!assigned[index]).then_some(index))
                    .collect();
                if unassigned.is_empty() {
                    break;
                }
                let ids: Vec<u128> = unassigned
                    .iter()
                    .map(|index| unresolved[*index].1)
                    .collect();
                match client.orders(&ids).await {
                    Ok(views) if views.len() == ids.len() => {
                        for (index, view) in unassigned.into_iter().zip(views) {
                            let Some(view) = view else {
                                continue;
                            };
                            if view.order.user != user {
                                continue;
                            }
                            let (row, order_id) = unresolved[index];
                            assigned[index] = true;
                            groups
                                .entry(addr.clone())
                                .or_default()
                                .push(CancelGroupItem {
                                    row,
                                    order_id,
                                    expected_contract: None,
                                    target: contract_targets
                                        .get(&view.order.contract)
                                        .cloned()
                                        .unwrap_or_default(),
                                });
                        }
                    }
                    Ok(views) => {
                        last_error = Some(format!(
                            "options ledger GetOrders returned {} views for {} ids",
                            views.len(),
                            ids.len()
                        ));
                    }
                    Err(error) => {
                        last_error = Some(ledger_error(error).message);
                    }
                }
            }
            for (index, (row, order_id)) in unresolved.into_iter().enumerate() {
                if assigned[index] {
                    continue;
                }
                results[row] = Some(cancel_batch_unknown(
                    order_id,
                    String::new(),
                    None,
                    last_error
                        .clone()
                        .unwrap_or_else(|| format!("unknown options order {order_id}")),
                ));
            }
        }
    }
    let group_futures = groups.into_iter().map(|(addr, items)| {
        let client = clients
            .get(&addr)
            .cloned()
            .expect("options ledger client for grouped cancel");
        let contract_targets = Arc::clone(&contract_targets);
        async move { process_cancel_group(client, items, user, wait_ms, contract_targets).await }
    });
    for rows in futures::future::join_all(group_futures).await {
        for (row, result) in rows {
            results[row] = Some(result);
        }
    }
    let results: Vec<BatchOrderResult> = results
        .into_iter()
        .enumerate()
        .map(|(row, result)| {
            result.unwrap_or_else(|| {
                cancel_batch_unknown(
                    tickets[row].order_id,
                    String::new(),
                    None,
                    "missing batch cancel result".to_string(),
                )
            })
        })
        .collect();
    let target = results
        .first()
        .map(|result| result.result.target.clone())
        .filter(|first| {
            !first.is_empty() && results.iter().all(|result| result.result.target == *first)
        })
        .unwrap_or_default();
    Ok(CancelBatchOutcome {
        schema_version: SCHEMA_VERSION,
        target,
        product: Product::Options,
        results,
    })
}

#[post("/options/v1/orders/cancel/batch")]
pub async fn cancel_batch_handler(
    app: Data<DemoApp>,
    body: Json<CancelBatchRequest>,
) -> HttpResponse {
    let body = body.into_inner();
    if body.orders.is_empty() {
        return api_error(ApiError::bad_request(
            "batch must contain at least one cancel",
        ));
    }
    if body.orders.len() > MAX_OPTIONS_CANCEL_BATCH {
        return api_error(ApiError::bad_request(format!(
            "batch must contain at most {MAX_OPTIONS_CANCEL_BATCH} cancels"
        )));
    }
    let mut order_ids = HashSet::new();
    for ticket in &body.orders {
        if !order_ids.insert(ticket.order_id) {
            return api_error(ApiError::bad_request("duplicate order_id in batch"));
        }
    }
    let wait_ms = body.wait_ms.unwrap_or(0).min(MAX_WAIT_MS);
    app.invalidate_read_caches();
    let result = execute_cancel_batch(
        &app,
        body.user_id,
        body.symbol.as_deref(),
        body.target.as_deref(),
        &body.orders,
        wait_ms,
    )
    .await;
    app.invalidate_read_caches();
    match result {
        Ok(outcome) => HttpResponse::Ok().json(outcome),
        Err(error) => api_error(error),
    }
}

async fn run_cancel_all(
    app: &DemoApp,
    filters: &CancelFilters,
    user: u64,
) -> Result<OptionsCancelReport, ApiError> {
    let (backends, side) = resolve_cancel_backends(app, filters).await?;
    let mut report = OptionsCancelReport::default();
    for backend in backends {
        let options = backend.options_required()?;
        report.merge(options.cancel_open_orders(user, side).await?);
    }
    app.invalidate_read_caches();
    Ok(report)
}

#[post("/options/v1/orders/cancel-all")]
pub async fn cancel_all_handler(app: Data<DemoApp>, query: Query<CancelAllQuery>) -> HttpResponse {
    let query = query.into_inner();
    let filters = CancelFilters::from(&query);
    match run_cancel_all(&app, &filters, query.user_id).await {
        Ok(report) => HttpResponse::Accepted().json(cancel_report_json(&report)),
        Err(error) => api_error(error),
    }
}

#[actix_web::delete("/options/v1/orders")]
pub async fn delete_orders_handler(
    app: Data<DemoApp>,
    query: Query<CancelAllQuery>,
) -> HttpResponse {
    let query = query.into_inner();
    let filters = CancelFilters::from(&query);
    let report = match run_cancel_all(&app, &filters, query.user_id).await {
        Ok(report) => report,
        Err(error) => return api_error(error),
    };
    HttpResponse::Ok().json(cancel_report_json(&report))
}

/// Human-readable quote/premium asset for the native contract read. The
/// ledger stores numeric asset ids; the terminal and `/eapi` display the
/// backend's underlying/quote convention (USD or the USDT/USDC suffix).
fn option_quote_asset(backend: &EngineBackend) -> String {
    let underlying = backend.options_underlying().to_ascii_uppercase();
    for suffix in ["USDT", "USDC"] {
        if underlying.ends_with(suffix) {
            return suffix.to_string();
        }
    }
    "USD".to_string()
}

/// Canonical identity/precision/terms block shared by `/options/v1` contract
/// and state projections (#63g). Existing field names stay as aliases.
pub(crate) fn option_identity_fields(
    backend: &EngineBackend,
    spec: &OptionContractSpec,
) -> serde_json::Value {
    let info = backend.info();
    let trading_status = crate::state::option_trading_status(
        Some(spec.status),
        &info.phase,
        spec.expiry_ts,
        Some(spec.last_trade_ts),
        now_ms(),
    );
    let cutoff_time = info.cutoff_time.unwrap_or(spec.last_trade_ts);
    serde_json::json!({
        "symbol": option_api_symbol(backend.options_underlying(), spec),
        "targetId": backend.target_id(),
        "contractId": spec.contract_id,
        "marketDataSymbol": backend.market_data_symbol(),
        "priceDecimals": price_scale(spec.price_tick) as u8,
        "priceTick": spec.price_tick,
        "quantityDecimals": quantity_scale(spec.qty_step) as u8,
        "quantityStep": spec.qty_step,
        "stepSize": spec.qty_step,
        "quoteDecimals": info.quote_decimals.unwrap_or(2),
        "underlying": crate::options_flow::api_underlying(backend.options_underlying()),
        "underlyingCode": crate::options_flow::underlying_base(backend.options_underlying()),
        "expiryDate": spec.expiry_ts,
        "lastTradeTs": spec.last_trade_ts,
        "settlementTs": spec.settlement_ts,
        "cutoffTime": cutoff_time,
        "tradingStatus": trading_status,
        "strikePrice": spec.strike,
        "side": match spec.right {
            OptionRight::Call => "CALL",
            OptionRight::Put => "PUT",
        },
        "multiplier": spec.contract_multiplier,
    })
}

fn merge_identity(value: &mut serde_json::Value, identity: &serde_json::Value) {
    if let (Some(object), Some(extra)) = (value.as_object_mut(), identity.as_object()) {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
}

fn historical_contract_json(underlying: &str, spec: &OptionContractSpec) -> serde_json::Value {
    serde_json::json!({
        "contractId": spec.contract_id,
        "target": spec.target,
        "symbolId": spec.symbol_id,
        "symbol": option_api_symbol(underlying, spec),
        "underlying": crate::options_flow::api_underlying(underlying),
        "underlyingCode": underlying_base(underlying),
        "underlyingId": spec.underlying_id,
        "strike": spec.strike,
        "strikePrice": spec.strike,
        "right": spec.right.as_str(),
        "side": match spec.right {
            OptionRight::Call => "CALL",
            OptionRight::Put => "PUT",
        },
        "expiryTs": spec.expiry_ts,
        "expiryDate": spec.expiry_ts,
        "lastTradeTs": spec.last_trade_ts,
        "settlementTs": spec.settlement_ts,
        "multiplier": spec.contract_multiplier,
        "priceDecimals": price_scale(spec.price_tick) as u8,
        "priceTick": spec.price_tick,
        "quantityDecimals": quantity_scale(spec.qty_step) as u8,
        "quantityStep": spec.qty_step,
        "qtyStep": spec.qty_step,
        "status": spec.status.as_str(),
        "autoExercise": spec.auto_exercise,
        "priceBandBps": spec.price_band_bps,
        "maxLeverage": spec.max_leverage,
        "makerFeeRate": spec.maker_fee_rate,
        "takerFeeRate": spec.taker_fee_rate,
        "settlementAsset": spec.settlement_asset,
        "quoteAsset": spec.quote_asset,
    })
}

fn contract_json(backend: &EngineBackend, spec: &OptionContractSpec) -> serde_json::Value {
    let mut value = serde_json::json!({
        "contractId": spec.contract_id,
        "target": spec.target,
        "targetId": backend.target_id(),
        "marketDataSymbol": backend.market_data_symbol(),
        "symbolId": spec.symbol_id,
        "symbol": option_api_symbol(backend.options_underlying(), spec),
        "underlying": crate::options_flow::api_underlying(backend.options_underlying()),
        "underlyingCode": crate::options_flow::underlying_base(backend.options_underlying()),
        "underlyingId": spec.underlying_id,
        "strike": spec.strike,
        "strikePrice": spec.strike,
        "right": spec.right.as_str(),
        "side": match spec.right {
            OptionRight::Call => "CALL",
            OptionRight::Put => "PUT",
        },
        "expiryTs": spec.expiry_ts,
        "expiryDate": spec.expiry_ts,
        "lastTradeTs": spec.last_trade_ts,
        "settlementTs": spec.settlement_ts,
        "multiplier": spec.contract_multiplier,
        "priceDecimals": price_scale(spec.price_tick) as u8,
        "priceTick": spec.price_tick,
        "quantityDecimals": quantity_scale(spec.qty_step) as u8,
        "quantityStep": spec.qty_step,
        "stepSize": spec.qty_step,
        "qtyStep": spec.qty_step,
        "quoteDecimals": backend.info().quote_decimals.unwrap_or(2),
        "minOrder": spec.min_order,
        "maxOrder": spec.max_order,
        "maxPosition": spec.max_position,
        "status": spec.status.as_str(),
        "autoExercise": spec.auto_exercise,
        "priceBandBps": spec.price_band_bps,
        "maxLeverage": spec.max_leverage,
        "makerFeeRate": spec.maker_fee_rate,
        "takerFeeRate": spec.taker_fee_rate,
        "settlementAsset": option_quote_asset(backend),
        "quoteAsset": option_quote_asset(backend),
    });
    merge_identity(&mut value, &option_identity_fields(backend, spec));
    value
}

#[derive(Serialize)]
struct ChainRowView {
    symbol: String,
    option_side: &'static str,
    #[serde(rename = "contractId")]
    contract_id: u32,
    #[serde(rename = "targetId", skip_serializing_if = "String::is_empty")]
    target_id: String,
    #[serde(rename = "marketDataSymbol", skip_serializing_if = "String::is_empty")]
    market_data_symbol: String,
    #[serde(rename = "expiryDate")]
    expiry_date: u64,
    #[serde(rename = "status")]
    status: String,
    #[serde(rename = "tradingStatus")]
    trading_status: String,
    #[serde(rename = "lastTradeTs")]
    last_trade_ts: Option<u64>,
    #[serde(rename = "settlementTs")]
    settlement_ts: Option<u64>,
    #[serde(rename = "cutoffTime")]
    cutoff_time: Option<u64>,
    #[serde(rename = "priceDecimals")]
    price_decimals: Option<u8>,
    #[serde(rename = "priceTick")]
    price_tick: Option<Fixed>,
    #[serde(rename = "quantityDecimals")]
    quantity_decimals: Option<u8>,
    #[serde(rename = "quantityStep")]
    quantity_step: Option<Fixed>,
    #[serde(rename = "stepSize")]
    step_size: Option<Fixed>,
    #[serde(rename = "quoteDecimals")]
    quote_decimals: Option<u8>,
    #[serde(rename = "multiplier")]
    multiplier: Option<Fixed>,
    #[serde(flatten)]
    row: ChainRow,
}

#[derive(Serialize)]
struct ChainPageView {
    total: usize,
    offset: usize,
    limit: usize,
    underlying: String,
    /// LiveContract family chain revision (`chainRevision` from the target).
    revision: u64,
    /// Newest row timestamp in this page (Unix ms).
    #[serde(rename = "updatedSince")]
    updated_since: u64,
    contracts: Vec<ChainRowView>,
}

#[allow(clippy::too_many_arguments)]
fn chain_view(
    app: &DemoApp,
    backend: &EngineBackend,
    page: ChainPage,
    specs: &[OptionContractSpec],
    now_ms: u64,
) -> ChainPageView {
    let mut catalog = std::collections::HashMap::new();
    for target in app.targets() {
        if target.product != crate::freeze::Product::Options {
            continue;
        }
        if let Some(contract) = target.options().map(|options| options.contract_id()) {
            catalog
                .entry(contract)
                .or_insert_with(|| (target.target_id().to_string(), target.info()));
        }
    }
    let specs: std::collections::HashMap<u32, &OptionContractSpec> =
        specs.iter().map(|spec| (spec.contract_id, spec)).collect();
    let updated_since = page
        .contracts
        .iter()
        .map(|row| row.ts_ms)
        .max()
        .unwrap_or(0);
    let revision = backend.info().chain_revision;
    let underlying = backend.options_underlying();
    ChainPageView {
        total: page.total,
        offset: page.offset,
        limit: page.limit,
        underlying: crate::options_flow::api_underlying(underlying),
        revision,
        updated_since,
        contracts: page
            .contracts
            .into_iter()
            .map(|row| {
                let catalog_entry = catalog.get(&row.contract);
                let target_id = catalog_entry
                    .map(|(target_id, _)| target_id.clone())
                    .unwrap_or_default();
                let info = catalog_entry.map(|(_, info)| info);
                let market_data_symbol = info
                    .map(|info| info.canonical_market_data_symbol.clone())
                    .unwrap_or_default();
                let spec = specs.get(&row.contract).copied();
                let phase = info.map(|info| info.phase.as_str()).unwrap_or("");
                let target_cutoff = info.and_then(|info| info.cutoff_time);
                let last_trade_ts = spec
                    .map(|spec| spec.last_trade_ts)
                    .or_else(|| info.and_then(|info| info.last_trade_ts));
                let settlement_ts = spec
                    .map(|spec| spec.settlement_ts)
                    .or_else(|| info.and_then(|info| info.settlement_ts));
                let trading_status = match spec {
                    Some(spec) => crate::state::option_trading_status(
                        Some(spec.status),
                        phase,
                        spec.expiry_ts,
                        Some(spec.last_trade_ts),
                        now_ms,
                    ),
                    None => crate::state::option_trading_status(
                        None,
                        phase,
                        row.expiry_ts,
                        last_trade_ts,
                        now_ms,
                    ),
                };
                let target_price_tick = info
                    .and_then(|info| info.canonical_price_tick.as_deref())
                    .and_then(|tick| tick.parse::<Fixed>().ok());
                let target_step = info
                    .and_then(|info| info.canonical_quantity_step.as_deref())
                    .and_then(|step| step.parse::<Fixed>().ok());
                let target_multiplier = info
                    .and_then(|info| info.multiplier.as_deref())
                    .and_then(|value| value.parse::<Fixed>().ok());
                let price_tick = spec.map(|spec| spec.price_tick).or(target_price_tick);
                let quantity_step = spec.map(|spec| spec.qty_step).or(target_step);
                let multiplier = spec
                    .map(|spec| spec.contract_multiplier)
                    .or(target_multiplier);
                let status = spec
                    .map(|spec| spec.status.as_str().to_string())
                    .unwrap_or_else(|| {
                        match trading_status {
                            "TRADING" => "trading",
                            "CLOSE_ONLY" => "close_only",
                            "SETTLING" => "settling",
                            "EXPIRED" => "settled",
                            _ => "listed",
                        }
                        .to_string()
                    });
                ChainRowView {
                    symbol: crate::options_flow::option_symbol_parts(
                        underlying,
                        row.expiry_ts,
                        row.strike,
                        row.right,
                    ),
                    option_side: match row.right {
                        OptionRight::Call => "CALL",
                        OptionRight::Put => "PUT",
                    },
                    contract_id: row.contract,
                    target_id,
                    market_data_symbol,
                    expiry_date: row.expiry_ts,
                    status,
                    trading_status: trading_status.to_string(),
                    last_trade_ts,
                    settlement_ts,
                    cutoff_time: target_cutoff.or(last_trade_ts),
                    price_decimals: price_tick.map(|tick| price_scale(tick) as u8),
                    price_tick,
                    quantity_decimals: quantity_step.map(|step| quantity_scale(step) as u8),
                    quantity_step,
                    step_size: quantity_step,
                    quote_decimals: info.and_then(|info| info.canonical_quote_decimals),
                    multiplier,
                    row,
                }
            })
            .collect(),
    }
}

pub(crate) async fn mark_json(backend: &EngineBackend) -> Result<serde_json::Value, ApiError> {
    let options = backend.options_required()?;
    let spec = options.contract().await?;
    // One pricer read supplies both the selected contract mark and the
    // underlying index. The ledger mark remains the fallback when the pricer
    // is unavailable, so the chain/ticket still render a degraded view.
    let pricer_mark = if let Some(pricer) = options.pricer() {
        pricer.mark(spec.underlying_id).await.ok()
    } else {
        None
    };
    let entry = pricer_mark.as_ref().and_then(|snapshot| {
        snapshot
            .marks
            .iter()
            .find(|entry| entry.contract == spec.contract_id)
            .copied()
    });
    // The pricer entry is the primary mark; read the replicated ledger mark
    // only when the pricer has no entry for this contract. A pricer-backed
    // response therefore makes no ledger `mark` read, and the checkpoint is
    // only needed for a ledger-only cell.
    let ledger_mark = if entry.is_none() {
        options.mark().await?
    } else {
        None
    };
    let checkpoint = if entry.is_none() && pricer_mark.is_none() {
        options
            .risk_checkpoint(spec.underlying_id)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let mark = entry.map_or_else(
        || ledger_mark.map_or(Fixed::ZERO, |mark| mark.mark),
        |entry| entry.mark,
    );
    let band = if mark > Fixed::ZERO {
        mark * Fixed::from_units(i128::from(spec.price_band_bps)) / Fixed::from_units(10_000)
    } else {
        Fixed::ZERO
    };
    let mut value = serde_json::json!({
        "symbol": option_api_symbol(backend.options_underlying(), &spec),
        "contract": spec.contract_id,
        "markPrice": mark,
        "bidIV": entry.map_or(Fixed::ZERO, |entry| entry.bid_iv.unwrap_or(Fixed::ZERO)),
        "askIV": entry.map_or(Fixed::ZERO, |entry| entry.ask_iv.unwrap_or(Fixed::ZERO)),
        "markIV": entry.map_or_else(|| ledger_mark.map_or(Fixed::ZERO, |mark| mark.iv), |entry| entry.iv),
        "delta": entry.map_or(Fixed::ZERO, |entry| entry.delta),
        "theta": entry.map_or(Fixed::ZERO, |entry| entry.theta),
        "gamma": entry.map_or(Fixed::ZERO, |entry| entry.gamma),
        "vega": entry.map_or(Fixed::ZERO, |entry| entry.vega),
        "rho": entry.map_or(Fixed::ZERO, |entry| entry.rho),
        "stressInitialMargin": entry.map_or_else(|| ledger_mark.map_or(Fixed::ZERO, |mark| mark.stress_im_per_contract), |entry| entry.stress_im_per_contract),
        "stressMaintenanceMargin": entry.map_or_else(|| ledger_mark.map_or(Fixed::ZERO, |mark| mark.stress_mm_per_contract), |entry| entry.stress_mm_per_contract),
        "highPriceLimit": mark + band,
        "lowPriceLimit": (mark - band).max(Fixed::ZERO),
        "riskFreeInterest": Fixed::ZERO,
        // Additive fields for the chain-first terminal: the underlying strip
        // and its freshness. Zero/false keeps an older ledger-only target
        // compatible with the existing response.
        "underlyingPrice": pricer_mark
            .as_ref()
            .map_or_else(|| checkpoint.as_ref().map_or(Fixed::ZERO, |checkpoint| checkpoint.underlying_price), |snapshot| snapshot.underlying_price),
        "underlyingTsMs": pricer_mark
            .as_ref()
            .map_or_else(|| checkpoint.as_ref().map_or(0, |checkpoint| checkpoint.ts_ms), |snapshot| snapshot.ts_ms),
        "healthy": pricer_mark
            .as_ref()
            .map_or_else(|| checkpoint.as_ref().is_some_and(|checkpoint| checkpoint.underlying_price > Fixed::ZERO), |snapshot| snapshot.healthy),
        "degraded": pricer_mark
            .as_ref()
            .is_some_and(|snapshot| snapshot.degraded || !snapshot.healthy),
        "sourceError": pricer_mark
            .as_ref()
            .and_then(|snapshot| snapshot.source_error.clone()),
        "tsMs": now_ms(),
    });
    merge_identity(&mut value, &option_identity_fields(backend, &spec));
    Ok(value)
}

pub(crate) async fn wait_for_bound(
    options: &crate::options_flow::OptionsEnforcement,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let wait_ms = wait_ms.min(MAX_WAIT_MS);
    let wait = OptionWaitOrder {
        order_id,
        kind: OptionOutboxKind::Submit,
        wait_ms,
    };
    match options
        .client()
        .wait_orders(std::slice::from_ref(&wait))
        .await
    {
        Ok(views) => Ok(views.into_iter().next().flatten()),
        Err(OptionLedgerClientError::Status(status))
            if status.code() == tonic::Code::Unimplemented =>
        {
            wait_for_bound_polling(options, order_id, wait_ms).await
        }
        Err(error) => Err(ledger_error(error)),
    }
}

async fn wait_for_bound_polling(
    options: &crate::options_flow::OptionsEnforcement,
    order_id: u128,
    wait_ms: u64,
) -> Result<Option<OrderView>, ApiError> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
    let mut last = None;
    let mut attempt = 0usize;
    loop {
        if let Some(view) = options.order(order_id).await? {
            let done = view.order.engine_sequence.is_some() || view.order.state.is_terminal();
            last = Some(view);
            if done || Instant::now() >= deadline {
                return Ok(last);
            }
        }
        if Instant::now() >= deadline {
            return Ok(last);
        }
        tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
        attempt += 1;
    }
}

/// Batched form of [`wait_for_bound`]: one ledger `WaitOrders` RPC on the
/// options ledger, falling back to coalesced `GetOrders` polling against an
/// older voter.
pub(crate) async fn wait_for_bound_many(
    client: &OptionLedgerClient,
    waits: &[(u128, u64)],
) -> Vec<Result<Option<OrderView>, ApiError>> {
    let mut results: Vec<Option<Result<Option<OrderView>, ApiError>>> =
        (0..waits.len()).map(|_| None).collect();
    let started = Instant::now();
    let mut items: Vec<(usize, u128, Instant, Option<OrderView>)> = waits
        .iter()
        .enumerate()
        .map(|(position, (order_id, wait_ms))| {
            (
                position,
                *order_id,
                started + Duration::from_millis((*wait_ms).min(MAX_WAIT_MS)),
                None,
            )
        })
        .collect();
    let now = Instant::now();
    let specs: Vec<OptionWaitOrder> = items
        .iter()
        .map(|(_, order_id, deadline, _)| OptionWaitOrder {
            order_id: *order_id,
            kind: OptionOutboxKind::Submit,
            wait_ms: crate::poll::wait_millis(deadline.saturating_duration_since(now)),
        })
        .collect();
    match client.wait_orders(&specs).await {
        Ok(views) if views.len() == items.len() => {
            for ((position, _, _, _), view) in items.into_iter().zip(views) {
                results[position] = Some(Ok(view));
            }
        }
        Ok(views) => {
            let error = ApiError::decode(format!(
                "options ledger WaitOrders returned {} views for {} ids",
                views.len(),
                items.len()
            ));
            for (position, _, _, last) in items.drain(..) {
                results[position] = Some(match last {
                    Some(view) => Ok(Some(view)),
                    None => Err(error.clone()),
                });
            }
        }
        Err(OptionLedgerClientError::Status(status))
            if status.code() == tonic::Code::Unimplemented =>
        {
            wait_for_bound_many_polling(client, items, &mut results).await;
        }
        Err(error) => {
            let error = ledger_error(error);
            for (position, _, _, last) in items.drain(..) {
                results[position] = Some(match last {
                    Some(view) => Ok(Some(view)),
                    None => Err(error.clone()),
                });
            }
        }
    }
    results
        .into_iter()
        .map(|result| result.unwrap_or_else(|| Err(ApiError::decode("missing batch wait result"))))
        .collect()
}

async fn wait_for_bound_many_polling(
    client: &OptionLedgerClient,
    mut items: Vec<(usize, u128, Instant, Option<OrderView>)>,
    results: &mut [Option<Result<Option<OrderView>, ApiError>>],
) {
    let mut attempt = 0usize;
    loop {
        let ids: Vec<u128> = items.iter().map(|(_, order_id, _, _)| *order_id).collect();
        let views = match client.orders(&ids).await {
            Ok(views) if views.len() == ids.len() => views,
            Ok(views) => {
                let error = ApiError::decode(format!(
                    "options ledger GetOrders returned {} views for {} ids",
                    views.len(),
                    ids.len()
                ));
                for (position, _, _, last) in items.drain(..) {
                    results[position] = Some(match last {
                        Some(view) => Ok(Some(view)),
                        None => Err(error.clone()),
                    });
                }
                break;
            }
            Err(error) => {
                let error = ledger_error(error);
                for (position, _, _, last) in items.drain(..) {
                    results[position] = Some(match last {
                        Some(view) => Ok(Some(view)),
                        None => Err(error.clone()),
                    });
                }
                break;
            }
        };
        let now = Instant::now();
        let mut remaining = Vec::with_capacity(items.len());
        for ((position, order_id, deadline, mut last), view) in items.into_iter().zip(views) {
            if view.is_some() {
                last = view;
            }
            let done = last.as_ref().is_some_and(|view| {
                view.order.engine_sequence.is_some() || view.order.state.is_terminal()
            });
            if done || now >= deadline {
                results[position] = Some(Ok(last));
            } else {
                remaining.push((position, order_id, deadline, last));
            }
        }
        if remaining.is_empty() {
            break;
        }
        items = remaining;
        tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
        attempt += 1;
    }
}

/// One aggregated engine depth snapshot for the options contract.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct EngineDepth {
    pub bids: Vec<DepthLevel>,
    pub asks: Vec<DepthLevel>,
}

pub(crate) async fn engine_depth(backend: &EngineBackend) -> Result<EngineDepth, ApiError> {
    engine_depth_levels(backend, 200).await
}

/// Reads a bounded visible depth snapshot. The engine caps `orderbook_depth`
/// at 200 levels per side.
pub(crate) async fn engine_depth_levels(
    backend: &EngineBackend,
    levels: usize,
) -> Result<EngineDepth, ApiError> {
    let levels = levels.clamp(1, 200);
    let raw = backend
        .engine_client()
        .read(&format!("orderbook_depth:{levels}"))
        .await?;
    serde_json::from_str(&raw)
        .map_err(|error| ApiError::decode(format!("decode engine depth: {error}")))
}

pub(crate) async fn last_trade(backend: &EngineBackend) -> Result<Option<Fixed>, ApiError> {
    let raw = backend
        .engine_client()
        .read("orderbook_last_trade_price")
        .await?;
    serde_json::from_str(&raw)
        .map_err(|error| ApiError::decode(format!("decode last trade price: {error}")))
}

pub(crate) async fn book_sequence(backend: &EngineBackend) -> Result<u64, ApiError> {
    let raw = backend.engine_client().read("orderbook_sequence").await?;
    raw.trim()
        .parse()
        .map_err(|error| ApiError::decode(format!("decode book sequence: {error}")))
}

/// Recent replicated match events, newest-last. The fetch is bounded to the
/// last ~5,000 log indices and five 1,000-event pages, which is enough for the
/// public trades/ticker views without scanning the full retained window.
pub(crate) async fn recent_events(backend: &EngineBackend) -> Result<Vec<MatchEvent>, ApiError> {
    let client = backend.engine_client();
    let status = client.events_status().await?;
    let Some(last) = status.last_event_id else {
        return Ok(Vec::new());
    };
    let mut after = Some(EventId {
        log_index: last.log_index.saturating_sub(5_000),
        ordinal: 0,
    });
    let mut events = Vec::new();
    for _ in 0..5 {
        let page = client.events(after, 1_000, 0).await?;
        events.extend(page.events);
        if !page.has_more {
            break;
        }
        match page.next_after {
            Some(next) if Some(next) != after => after = Some(next),
            _ => break,
        }
    }
    Ok(events)
}

pub(crate) fn fills(events: &[MatchEvent]) -> Vec<&MatchEvent> {
    events
        .iter()
        .filter(|event| event.kind == MatchEventKind::Fill)
        .collect()
}

/// Public trade time. `MatchEvent` carries the deterministic event id but no
/// wall clock; the BFF stamps the read time, which is close because the engine
/// event window is consumed immediately after apply.
pub(crate) fn fill_time(event: &MatchEvent) -> u64 {
    let _ = event;
    now_ms()
}

pub(crate) fn trade_id(event: &MatchEvent) -> u64 {
    event
        .event_id
        .log_index
        .saturating_mul(1_000)
        .saturating_add(u64::from(event.event_id.ordinal))
}

/// Exact 24h-ish ticker from the recent event window plus the live book.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ticker {
    pub last: Fixed,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub volume: Fixed,
    pub amount: Fixed,
    pub trades: u64,
    pub first_trade_id: u64,
    pub last_trade_id: u64,
    pub bid: Fixed,
    pub ask: Fixed,
}

pub(crate) fn ticker_from(
    events: &[MatchEvent],
    depth: &EngineDepth,
    last: Option<Fixed>,
) -> Ticker {
    let fills = fills(events);
    let mut ticker = Ticker {
        last: last.unwrap_or(Fixed::ZERO),
        bid: depth.bids.first().map_or(Fixed::ZERO, |level| level.price),
        ask: depth.asks.first().map_or(Fixed::ZERO, |level| level.price),
        ..Ticker::default()
    };
    if let Some(first) = fills.first() {
        ticker.open = first.price;
        ticker.first_trade_id = trade_id(first);
    }
    if let Some(last) = fills.last() {
        ticker.last_trade_id = trade_id(last);
    }
    for fill in &fills {
        ticker.high = if ticker.high == Fixed::ZERO {
            fill.price
        } else {
            ticker.high.max(fill.price)
        };
        ticker.low = if ticker.low == Fixed::ZERO {
            fill.price
        } else {
            ticker.low.min(fill.price)
        };
        ticker.volume += fill.volume;
        ticker.amount += fill.quote_volume;
        ticker.trades += 1;
    }
    if ticker.last == Fixed::ZERO {
        ticker.last = ticker.open;
    }
    ticker
}

pub(crate) fn price_scale(tick: Fixed) -> u32 {
    let text = tick.to_string();
    text.split_once('.')
        .map_or(0, |(_, fraction)| fraction.len() as u32)
}

pub(crate) fn quantity_scale(step: Fixed) -> u32 {
    price_scale(step)
}

/// A single position's projected values for the Binance API.
pub(crate) struct PositionProjection {
    pub mark: Fixed,
    pub unrealized: Fixed,
    pub mark_value: Fixed,
    pub margin_value: Fixed,
}

pub(crate) fn project_position(view: &OptionPositionView, multiplier: Fixed) -> PositionProjection {
    let size = view.position.size;
    let mark = view
        .mark
        .map_or(view.position.entry_price, |mark| mark.mark);
    let unrealized = (mark - view.position.entry_price) * size * multiplier;
    PositionProjection {
        mark,
        unrealized,
        mark_value: mark * size * multiplier,
        margin_value: view.position.margin,
    }
}

pub(crate) fn account_risk_or_zero(risk: Option<OptionAccountRisk>) -> OptionAccountRisk {
    risk.unwrap_or(OptionAccountRisk {
        user: 0,
        underlying_id: 0,
        cash: Fixed::ZERO,
        margin_equity: Fixed::ZERO,
        initial_margin: Fixed::ZERO,
        maintenance_margin: Fixed::ZERO,
        free_margin: Fixed::ZERO,
        health: Fixed::ZERO,
        close_only: false,
        liquidation_health: Fixed::ZERO,
        risk_ts_ms: 0,
        risk_max_age_ms: 0,
        risk_epoch: 0,
        seq: 0,
    })
}

pub(crate) fn map_time_in_force(tif: TimeInForce) -> &'static str {
    match tif {
        TimeInForce::Gtc => "GTC",
        TimeInForce::Ioc => "IOC",
        TimeInForce::Fok => "FOK",
        TimeInForce::Gtd(_) => "GTD",
        TimeInForce::Day => "GTC",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchengine_options_ledger::types::ContractStatus;

    fn level(price: i128, volume: i128) -> DepthLevel {
        DepthLevel {
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            orders: 1,
        }
    }

    fn fill(log_index: u64, price: i128, volume: i128) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: MatchEventKind::Fill,
            order_sequence: log_index,
            side: matchengine_raft::order_book::OrderSide::Buy,
            counterparty_sequence: Some(1),
            previous_sequence: None,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            quote_volume: Fixed::from_units(price * volume),
            volume_unit: matchengine_raft::order_book::VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: Default::default(),
            reason: None,
        }
    }

    #[test]
    fn ticker_aggregates_the_recent_tape_and_live_book() {
        let events = vec![fill(1, 10, 2), fill(2, 12, 1), fill(3, 9, 3)];
        let depth = EngineDepth {
            bids: vec![level(8, 5)],
            asks: vec![level(11, 4)],
        };
        let ticker = ticker_from(&events, &depth, Some(Fixed::from_units(10)));
        assert_eq!(Fixed::from_units(10), ticker.last);
        assert_eq!(Fixed::from_units(10), ticker.open);
        assert_eq!(Fixed::from_units(12), ticker.high);
        assert_eq!(Fixed::from_units(9), ticker.low);
        assert_eq!(Fixed::from_units(6), ticker.volume);
        assert_eq!(Fixed::from_units(59), ticker.amount);
        assert_eq!(3, ticker.trades);
        assert_eq!(Fixed::from_units(8), ticker.bid);
        assert_eq!(Fixed::from_units(11), ticker.ask);
    }

    #[test]
    fn position_projection_uses_the_contract_multiplier() {
        let view = OptionPositionView {
            position: matchengine_options_ledger::types::OptionPosition {
                user: 7,
                contract: 1,
                size: Fixed::from_units(-2),
                entry_price: Fixed::from_units(10),
                margin: Fixed::from_units(500),
                realized_pnl: Fixed::ZERO,
                im_per_contract: Fixed::from_units(500),
                mm_per_contract: Fixed::from_units(300),
                risk_epoch: 1,
                margin_mode: matchengine_options_ledger::types::MarginMode::Standard,
                requested_leverage: 5,
                state: matchengine_options_ledger::types::OptionPositionState::Open,
                opened_seq: 1,
                updated_seq: 1,
            },
            mark: Some(matchengine_options_ledger::types::OptionMark {
                contract: 1,
                mark: Fixed::from_units(12),
                iv: Fixed::from_units(1) / Fixed::from_units(4),
                stress_im_per_contract: Fixed::from_units(500),
                stress_mm_per_contract: Fixed::from_units(300),
            }),
            contract: spec(),
        };
        let projected = project_position(&view, Fixed::from_units(100));
        assert_eq!(Fixed::from_units(12), projected.mark);
        assert_eq!(Fixed::from_units(-400), projected.unrealized);
        assert_eq!(Fixed::from_units(-2_400), projected.mark_value);
        assert_eq!(Fixed::from_units(500), projected.margin_value);
    }

    fn spec() -> OptionContractSpec {
        OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: 1,
            contract_multiplier: Fixed::from_units(100),
            quote_asset: 2,
            settlement_asset: 2,
            premium_asset: 2,
            expiry_ts: 1_798_156_800_000,
            last_trade_ts: 1_798_070_400_000,
            settlement_ts: 1_798_243_200_000,
            strike: Fixed::from_units(500),
            right: OptionRight::Call,
            exercise_style: Default::default(),
            settlement_style: Default::default(),
            price_tick: Fixed::from_units(1) / Fixed::from_units(100),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    #[test]
    fn history_contract_scope_includes_retired_same_underlying_contracts() {
        let mut first = spec();
        first.contract_id = 1;
        first.underlying_id = 11;
        first.expiry_ts = 100;
        let mut second = spec();
        second.contract_id = 2;
        second.underlying_id = 11;
        second.expiry_ts = 200;
        let mut other = spec();
        other.contract_id = 3;
        other.underlying_id = 22;
        other.expiry_ts = 100;
        let specs = vec![first, second, other];
        // No target for contract 1 remains: matching contract 2 on the same
        // underlying still reaches the retired contract's retained orders.
        assert_eq!(
            history_contract_scope(&specs, &[2], None, false),
            vec![1, 2]
        );
        assert_eq!(
            history_contract_scope(&specs, &[2], Some(100), false),
            vec![1]
        );
        assert_eq!(history_contract_scope(&specs, &[2], None, true), vec![2]);
        assert_eq!(history_contract_scope(&specs, &[3], None, false), vec![3]);
        assert!(history_contract_scope(&specs, &[], None, false).is_empty());
    }
}
