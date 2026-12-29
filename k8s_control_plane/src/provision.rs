//! Provisioning: create reserved shards, place a new symbol, and prepare a migration.
//!
//! The manager is the writer of desired state. These functions allocate the shard slot/port,
//! build the `SymbolDeployment` and `SymbolRoute`, and validate the whole candidate catalog
//! before committing. The operator still owns workload materialization, bootstrap and status.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::model::{
    DeploymentState, LedgerTarget, MarketDataFeedGroup, MarketDataMarkSource, MarketDataService,
    MarketDataTransportMode, OrderSystemProduct, OrderSystemTarget, PackingMode, Phase, Placement,
    Release, RouteSpec, RouteState, ShardClass, ShardStatus, SymbolDeployment, SymbolRoute,
    SymbolShard, TradingSymbol, dns_label, perp_mark_nats_subject, perp_mark_service_url,
};
use crate::store::Catalog;
use crate::validate::{shard_validation_scope, validate_catalog};

/// Trading product a newly placed symbol should be bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolProduct {
    Spot,
    #[serde(alias = "perp")]
    Perpetual,
}

/// Add a newly placed symbol to one market-data service.
///
/// The service's declared symbol set is the source of truth for which feeds it
/// renders. A symbol created through the manager must therefore be attached to
/// every fast/global service in its cell, otherwise the engine publishes a feed
/// nobody consumes. The shape follows the transport:
///
/// - NATS uses one group per symbol because the subject has no symbol token;
///   the group name is the symbol, which is unique by construction.
/// - Multicast/bridge uses one group per `(shard, symbol)` on the shard's
///   channel, with a stream base that does not overlap an existing group on
///   that channel. Services with no explicit groups use the simple `symbols`
///   list.
fn attach_market_data_symbol(
    service: &mut MarketDataService,
    symbol: &str,
    shard: &str,
    channel_hint: Option<String>,
) {
    if service
        .spec
        .symbol_names()
        .iter()
        .any(|name| name == symbol)
    {
        return;
    }
    if service.spec.transport.mode == MarketDataTransportMode::Nats {
        // NATS subjects have no symbol token, so every group carries exactly
        // one symbol. A service that declared plain `symbols` has one implicit
        // group; expand it before adding the new symbol, otherwise
        // `effective_feed_groups()` would ignore the `symbols` list and drop
        // the existing symbols from the rendered feed.
        if service.spec.feed_groups.is_empty() {
            let existing = std::mem::take(&mut service.spec.symbols);
            for name in existing {
                service.spec.feed_groups.push(MarketDataFeedGroup {
                    name: name.clone(),
                    symbols: vec![name],
                    stream_base: 2001,
                    channel: None,
                });
            }
        }
        service.spec.feed_groups.push(MarketDataFeedGroup {
            name: symbol.to_string(),
            symbols: vec![symbol.to_string()],
            stream_base: 2001,
            channel: None,
        });
        return;
    }
    if service.spec.feed_groups.is_empty() {
        service.spec.symbols.push(symbol.to_string());
        return;
    }
    let channel = channel_hint
        .or_else(|| service.spec.transport.channel.clone())
        .or_else(|| {
            service
                .spec
                .feed_groups
                .first()
                .and_then(|group| group.channel.clone())
        });
    let base = service
        .spec
        .feed_groups
        .iter()
        .filter(|group| group.channel == channel)
        .map(|group| group.stream_base)
        .max()
        .map_or(2001, |base| base.saturating_add(10).max(2001));
    service.spec.feed_groups.push(MarketDataFeedGroup {
        name: dns_label(&format!("{shard}-{symbol}")),
        symbols: vec![symbol.to_string()],
        stream_base: base,
        channel,
    });
}

/// Create a symbol and bind it to a shard.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSymbolRequest {
    pub symbol: TradingSymbol,
    /// Explicit target shard. Omit to auto-place in `cell`.
    #[serde(default)]
    pub shard: Option<String>,
    /// Cell used for auto-placement. Optional when the catalog has exactly one cell.
    #[serde(default)]
    pub cell: Option<String>,
    /// Explicitly permit a containers-mode pod roll for a non-empty shard.
    ///
    /// The default is false: adding a container changes the StatefulSet pod template and
    /// recreates every pod in the shard, restarting the other symbols. Use a supervisor-mode
    /// shard, an empty shard, or opt in deliberately.
    #[serde(default)]
    pub allow_restart: bool,
    /// Bind the symbol to the complete runtime stack for this product. When
    /// omitted, only placement and market-data feed attachment are performed
    /// (backward-compatible placement-only behavior).
    #[serde(default)]
    pub product: Option<SymbolProduct>,
    /// Spot ledger service used for `product: spot`. Optional when the cell
    /// has exactly one non-paused `LedgerService`.
    #[serde(default)]
    pub ledger_service: Option<String>,
    /// Perp ledger service used for `product: perpetual`. Optional when the
    /// cell has exactly one non-paused `PerpLedgerService`.
    #[serde(default)]
    pub perp_ledger_service: Option<String>,
    /// Order systems that receive the new product target. Optional: defaults
    /// to every non-paused `OrderSystem` in the cell when omitted.
    #[serde(default)]
    pub order_systems: Option<Vec<String>>,
}

/// Result of placing a symbol.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementResult {
    pub shard: String,
    pub slot: u16,
    pub http_port: u16,
    pub symbol: TradingSymbol,
    pub deployment: SymbolDeployment,
    pub route: SymbolRoute,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<SymbolProduct>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger_service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger_target: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perp_ledger_service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perp_target: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perp_instrument: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order_systems: Vec<String>,
}

/// A migration's desired-state shadow and the operator sequence to execute.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationPlan {
    pub symbol: String,
    pub source_shard: String,
    pub source_deployment: String,
    pub target_shard: String,
    pub target_deployment: String,
    pub target_slot: u16,
    pub target_http_port: u16,
    pub target_voters: Vec<String>,
    pub steps: Vec<MigrationStep>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationStep {
    pub action: String,
    pub detail: String,
}

/// Result of a graceful symbol shutdown.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownResult {
    pub symbol: String,
    pub deployment: String,
    pub shard: String,
    /// `supervisor` or `containers`.
    pub mode: String,
    /// True when no other engine in the shard is restarted.
    pub zero_impact: bool,
    pub steps: Vec<LifecycleStep>,
    pub notes: Vec<String>,
}

/// Result of administratively closing one generated options chain date.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseOptionChainResult {
    pub service: String,
    pub date: String,
    pub expiries: Vec<String>,
    pub contracts: usize,
    pub removed_bindings: usize,
    pub disabled_deployments: usize,
    pub disabled_routes: usize,
    pub retired_dates: Vec<String>,
    pub changed: bool,
    pub notes: Vec<String>,
}

/// Normalize an options expiry name or date to the `YYMMDD` retired-date
/// suffix stored in `OptionLedgerService.spec.listing.retiredDates`.
pub fn normalize_option_chain_date(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(value.to_string());
    }
    if value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && value[..4].bytes().all(|byte| byte.is_ascii_digit())
        && value[5..7].bytes().all(|byte| byte.is_ascii_digit())
        && value[8..].bytes().all(|byte| byte.is_ascii_digit())
    {
        return Some(format!("{}{}{}", &value[2..4], &value[5..7], &value[8..]));
    }
    let (_, suffix) = value.rsplit_once('-')?;
    if suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        Some(suffix.to_string())
    } else {
        None
    }
}

fn option_date_suffix(name: &str) -> Option<&str> {
    let (_, suffix) = name.rsplit_once('-')?;
    (suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_digit())).then_some(suffix)
}

/// Administratively close one generated options chain date through the
/// manager. Removes the date's ledger bindings, disables its deployments and
/// routes, and adds the date to `spec.listing.retiredDates`; the operator then
/// drains workers/engine children and deletes the generated CRs and shard.
/// Ledger settlement history is never deleted.
pub fn close_option_chain_date(
    catalog: &mut Catalog,
    service_name: &str,
    raw_date: &str,
    confirm: &str,
    settlement_price: &str,
) -> Result<CloseOptionChainResult, ApiError> {
    let settlement_price = settlement_price.trim();
    if !settlement_price.is_empty()
        && (!crate::validate::is_positive_decimal(settlement_price)
            || settlement_price
                .chars()
                .any(|character| !character.is_ascii_digit() && character != '.'))
    {
        return Err(ApiError::bad_request(
            "invalid_settlement_price",
            format!("settlementPrice {settlement_price:?} must be a positive decimal"),
        ));
    }
    let Some(date) = normalize_option_chain_date(raw_date) else {
        return Err(ApiError::bad_request(
            "invalid_option_chain_date",
            format!("{raw_date:?} is not an options expiry date or YYMMDD suffix"),
        ));
    };
    let confirmed = confirm.trim();
    if confirmed != raw_date.trim()
        && confirmed != date
        && confirmed != raw_date.trim().trim_start_matches('-')
    {
        return Err(ApiError::bad_request(
            "confirmation_required",
            format!(
                "closing options chain date {date} requires confirm={raw_date:?} or confirm={date:?}"
            ),
        ));
    }
    let service = catalog
        .option_ledger_services
        .get(service_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::not_found(
                "option_ledger_service_not_found",
                format!("unknown option ledger service {service_name}"),
            )
        })?;
    let listing = service.spec.listing.as_ref().ok_or_else(|| {
        ApiError::conflict(
            "listing_required",
            format!("option ledger service {service_name} has no spec.listing policy"),
        )
    })?;
    let underlying = listing.underlying.clone();
    let retired_before = listing.retired_dates.clone();

    let mut expiry_names: Vec<String> = catalog
        .option_expiries
        .keys()
        .filter(|name| option_date_suffix(name) == Some(date.as_str()))
        .cloned()
        .collect();
    expiry_names.sort();

    let mut series_names: BTreeSet<String> = catalog
        .option_series
        .iter()
        .filter(|(_, series)| {
            option_date_suffix(&series.spec.expiry) == Some(date.as_str())
                && (underlying.is_empty() || series.spec.underlying == underlying)
        })
        .map(|(name, _)| name.clone())
        .collect();
    let mut symbol_names: BTreeSet<String> = BTreeSet::new();
    for series_name in series_names.clone() {
        if let Some(series) = catalog.option_series.get(&series_name) {
            symbol_names.insert(series.spec.symbol.clone());
        }
        if catalog.symbols.contains_key(&series_name) {
            symbol_names.insert(series_name.clone());
        }
    }
    for binding in &service.spec.contracts {
        if binding.series.split('-').any(|part| part == date) {
            series_names.insert(binding.series.clone());
            if catalog.symbols.contains_key(&binding.series) {
                symbol_names.insert(binding.series.clone());
            }
        }
    }
    let mut contract_ids: BTreeSet<u32> = BTreeSet::new();
    for symbol_name in &symbol_names {
        if let Some(symbol) = catalog.symbols.get(symbol_name) {
            contract_ids.insert(symbol.spec.symbol_id);
        }
    }
    for binding in &service.spec.contracts {
        if series_names.contains(&binding.series) {
            contract_ids.insert(binding.contract);
        }
    }
    let deployment_names: BTreeSet<String> = catalog
        .deployments
        .iter()
        .filter(|(name, deployment)| {
            symbol_names.contains(&deployment.spec.symbol_ref)
                || name.contains(&format!("-{date}-"))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let route_names: BTreeSet<String> = catalog
        .routes
        .iter()
        .filter(|(name, route)| {
            symbol_names.contains(&route.spec.symbol_ref)
                || symbol_names.contains(*name)
                || route.name.contains(&format!("-{date}-"))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let mut shard_names: BTreeSet<String> = deployment_names
        .iter()
        .filter_map(|name| catalog.deployments.get(name))
        .map(|deployment| deployment.spec.shard_ref.clone())
        .collect();
    for name in catalog.shards.keys() {
        if name.ends_with(&format!("-{date}")) || name.contains(&format!("-{date}-")) {
            shard_names.insert(name.clone());
        }
    }

    let binding_matches = |binding: &crate::model::OptionContractBinding| {
        series_names.contains(&binding.series)
            || contract_ids.contains(&binding.contract)
            || binding.series.split('-').any(|part| part == date)
    };
    let has_bindings = service.spec.contracts.iter().any(binding_matches);
    if expiry_names.is_empty()
        && series_names.is_empty()
        && symbol_names.is_empty()
        && deployment_names.is_empty()
        && route_names.is_empty()
        && shard_names.is_empty()
        && !has_bindings
    {
        if retired_before.iter().any(|value| value == &date) {
            return Ok(CloseOptionChainResult {
                service: service_name.to_string(),
                date,
                expiries: Vec::new(),
                contracts: 0,
                removed_bindings: 0,
                disabled_deployments: 0,
                disabled_routes: 0,
                retired_dates: retired_before,
                changed: false,
                notes: vec![
                    "date is already recorded in spec.listing.retiredDates; no generated resources remain"
                        .to_string(),
                ],
            });
        }
        return Err(ApiError::not_found(
            "option_chain_date_not_found",
            format!("option ledger service {service_name} has no chain resources for date {date}"),
        ));
    }

    let staged_admin_close = !expiry_names.is_empty();
    if staged_admin_close
        && retired_before.iter().any(|value| value == &date)
        && expiry_names.iter().all(|name| {
            catalog
                .option_expiries
                .get(name)
                .is_some_and(|expiry| expiry.spec.admin_close)
        })
    {
        return Ok(CloseOptionChainResult {
            service: service_name.to_string(),
            date,
            expiries: expiry_names,
            contracts: contract_ids.len(),
            removed_bindings: 0,
            disabled_deployments: 0,
            disabled_routes: 0,
            retired_dates: retired_before,
            changed: false,
            notes: vec![
                "administrative close already requested; awaiting ledger close and operator cleanup"
                    .to_string(),
            ],
        });
    }

    let mut candidate = catalog.clone();
    let mut removed_bindings = 0usize;
    let mut disabled_deployments = 0usize;
    let mut disabled_routes = 0usize;
    let mut changed = false;
    let mut retired_dates = Vec::new();
    if staged_admin_close {
        for name in &expiry_names {
            if let Some(expiry) = candidate.option_expiries.get_mut(name) {
                if !expiry.spec.admin_close {
                    expiry.spec.admin_close = true;
                    changed = true;
                }
                if !settlement_price.is_empty() && expiry.spec.admin_close_price != settlement_price
                {
                    expiry.spec.admin_close_price = settlement_price.to_string();
                    changed = true;
                }
            }
        }
    }
    if let Some(target) = candidate.option_ledger_services.get_mut(service_name) {
        if !staged_admin_close {
            let before = target.spec.contracts.len();
            target
                .spec
                .contracts
                .retain(|binding| !binding_matches(binding));
            removed_bindings = before.saturating_sub(target.spec.contracts.len());
            if removed_bindings > 0 {
                changed = true;
            }
        }
        let listing = target.spec.listing.as_mut().ok_or_else(|| {
            ApiError::conflict(
                "listing_required",
                format!("option ledger service {service_name} has no spec.listing policy"),
            )
        })?;
        if !listing
            .retired_dates
            .iter()
            .any(|date_value| date_value == &date)
        {
            listing.retired_dates.push(date.clone());
            listing.retired_dates.sort();
            changed = true;
        }
        retired_dates = listing.retired_dates.clone();
        if changed {
            target.status.phase = Phase::Pending;
            target.status.message = if staged_admin_close {
                format!(
                    "option chain date {date} administrative close requested; expiry worker closing ledger positions/orders before operator cleanup"
                )
            } else {
                format!(
                    "option chain date {date} administratively closed; operator draining and deleting generated resources"
                )
            };
            target.status.conditions.clear();
        }
    }
    if !staged_admin_close {
        for (name, deployment) in candidate.deployments.iter_mut() {
            if deployment_names.contains(name) {
                if deployment.spec.desired_state != DeploymentState::Disabled {
                    deployment.spec.desired_state = DeploymentState::Disabled;
                    disabled_deployments += 1;
                    changed = true;
                }
                if deployment.status.phase != Phase::Disabled {
                    deployment.status.phase = Phase::Disabled;
                    changed = true;
                }
            }
        }
    }
    for (name, route) in candidate.routes.iter_mut() {
        if route_names.contains(name) {
            if route.spec.state != RouteState::Disabled {
                route.spec.state = RouteState::Disabled;
                disabled_routes += 1;
                changed = true;
            }
            if route.status.phase != Phase::Disabled {
                route.status.phase = Phase::Disabled;
                changed = true;
            }
        }
    }
    if !staged_admin_close {
        for name in &symbol_names {
            if let Some(symbol) = candidate.symbols.get_mut(name)
                && symbol.status.phase != Phase::Disabled
            {
                symbol.status.phase = Phase::Disabled;
                changed = true;
            }
        }
    }
    let report = validate_catalog(&candidate);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }
    crate::render::render_option_ledger_service(&candidate, service_name, None)?;
    *catalog = candidate;
    let notes = if staged_admin_close {
        vec![
            "admin close requested; the expiry worker expires working orders, settles open positions and releases holds/margin before the operator drains and removes workloads".to_string(),
            "ledger settlement history is retained; listing.retiredDates suppresses rematerialization of this date".to_string(),
        ]
    } else {
        vec![
            "ledger settlement history is retained; the operator stages a drain before deleting generated CRs and the per-date shard".to_string(),
            "listing.retiredDates suppresses rematerialization of this date".to_string(),
        ]
    };
    catalog.audit(
        "api",
        "close-option-chain-date",
        service_name,
        format!(
            "closed option chain date {date}: staged={staged_admin_close}; removed {removed_bindings} binding(s), disabled {disabled_deployments} deployment(s) and {disabled_routes} route(s); retiredDates={retired_dates:?}"
        ),
    );
    Ok(CloseOptionChainResult {
        service: service_name.to_string(),
        date,
        expiries: expiry_names,
        contracts: contract_ids.len(),
        removed_bindings,
        disabled_deployments,
        disabled_routes,
        retired_dates,
        changed,
        notes,
    })
}

/// Result of administratively closing one delivery contract.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseDeliveryContractResult {
    pub service: String,
    pub contract: u32,
    pub symbol: String,
    pub admin_close: bool,
    pub admin_close_price: String,
    pub retired_contracts: Vec<u32>,
    pub changed: bool,
    pub notes: Vec<String>,
}

/// Administratively close one delivery contract through the manager. The
/// contract stays bound (and its expiry worker keeps running) with
/// `adminClose` staged so the ledger can expire working orders/conditionals,
/// settle open positions and release frozen funds atomically. The contract is
/// recorded in `spec.retiredContracts` so the planner never re-lists it and
/// the operator drains/cleans resources after the ledger reports `Delisted`.
/// Ledger settlement/history is retained.
pub fn close_delivery_contract(
    catalog: &mut Catalog,
    service_name: &str,
    contract_id: u32,
    confirm: &str,
    raw_price: &str,
    reason: &str,
) -> Result<CloseDeliveryContractResult, ApiError> {
    if contract_id == 0 {
        return Err(ApiError::bad_request(
            "invalid_delivery_contract",
            "delivery contract id must be positive",
        ));
    }
    let settlement_price = raw_price.trim();
    if !settlement_price.is_empty()
        && (!crate::validate::is_positive_decimal(settlement_price)
            || settlement_price
                .chars()
                .any(|character| !character.is_ascii_digit() && character != '.'))
    {
        return Err(ApiError::bad_request(
            "invalid_settlement_price",
            format!("settlementPrice {settlement_price:?} must be a positive decimal"),
        ));
    }
    let service = catalog
        .delivery_ledger_services
        .get(service_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::not_found(
                "delivery_ledger_service_not_found",
                format!("unknown delivery ledger service {service_name}"),
            )
        })?;
    let binding = service
        .spec
        .contracts
        .iter()
        .find(|contract| contract.contract == contract_id)
        .cloned();
    let Some(binding) = binding else {
        if let Some(retired) = service
            .spec
            .retired_contracts
            .iter()
            .find(|entry| entry.contract == contract_id)
        {
            let confirmed = confirm.trim();
            if confirmed != contract_id.to_string() && confirmed != retired.symbol {
                return Err(ApiError::bad_request(
                    "confirmation_required",
                    format!(
                        "closing delivery contract {contract_id} requires confirm={contract_id} or confirm={:?}",
                        retired.symbol
                    ),
                ));
            }
            return Ok(CloseDeliveryContractResult {
                service: service.name.clone(),
                contract: contract_id,
                symbol: retired.symbol.clone(),
                admin_close: false,
                admin_close_price: String::new(),
                retired_contracts: service
                    .spec
                    .retired_contracts
                    .iter()
                    .map(|entry| entry.contract)
                    .collect(),
                changed: false,
                notes: vec![
                    "contract is already retired and removed from the active bindings; history retained"
                        .to_string(),
                ],
            });
        }
        return Err(ApiError::not_found(
            "delivery_contract_not_found",
            format!("delivery ledger service {service_name} has no contract {contract_id}"),
        ));
    };
    let confirmed = confirm.trim();
    if confirmed != contract_id.to_string() && confirmed != binding.symbol {
        return Err(ApiError::bad_request(
            "confirmation_required",
            format!(
                "closing delivery contract {contract_id} requires confirm={contract_id} or confirm={:?}",
                binding.symbol
            ),
        ));
    }
    let mut candidate = catalog.clone();
    let mut changed = false;
    let mut retired_ids = Vec::new();
    let now_ms = crate::store::now_epoch().saturating_mul(1_000);
    if let Some(service) = candidate.delivery_ledger_services.get_mut(service_name) {
        if let Some(contract) = service
            .spec
            .contracts
            .iter_mut()
            .find(|contract| contract.contract == contract_id)
        {
            if !contract.admin_close {
                contract.admin_close = true;
                changed = true;
            }
            if !settlement_price.is_empty() && contract.admin_close_price != settlement_price {
                contract.admin_close_price = settlement_price.to_string();
                changed = true;
            }
        }
        if service
            .spec
            .retired_contracts
            .iter()
            .all(|entry| entry.contract != contract_id)
        {
            service
                .spec
                .retired_contracts
                .push(crate::model::DeliveryRetiredContract {
                    contract: contract_id,
                    symbol: binding.symbol.clone(),
                    retired_at_ms: now_ms,
                });
            service
                .spec
                .retired_contracts
                .sort_by_key(|entry| entry.contract);
            changed = true;
        }
        retired_ids = service
            .spec
            .retired_contracts
            .iter()
            .map(|entry| entry.contract)
            .collect();
        if changed {
            service.status.phase = Phase::Pending;
            service.status.message = format!(
                "delivery contract {contract_id} ({}) administrative close requested; expiry worker closing ledger orders/positions before operator cleanup",
                binding.symbol
            );
            service.status.conditions.clear();
        }
    }
    if changed {
        let report = validate_catalog(&candidate);
        if !report.is_ok() {
            return Err(ApiError::unprocessable(report));
        }
        crate::render::render_delivery_ledger_service(&candidate, service_name, None)?;
        *catalog = candidate;
    }
    let price_note = if !settlement_price.is_empty() {
        format!(" settlementPrice={settlement_price}")
    } else {
        String::new()
    };
    let reason_note = if reason.trim().is_empty() {
        String::new()
    } else {
        format!(" reason={:?}", reason.trim())
    };
    catalog.audit(
        "api",
        "close-delivery-contract",
        service_name,
        format!(
            "close delivery contract {contract_id} ({}){price_note}{reason_note}; retiredContracts={retired_ids:?}",
            binding.symbol
        ),
    );
    Ok(CloseDeliveryContractResult {
        service: service_name.to_string(),
        contract: contract_id,
        symbol: binding.symbol,
        admin_close: true,
        admin_close_price: settlement_price.to_string(),
        retired_contracts: retired_ids,
        changed,
        notes: vec![
            "admin close requested; the expiry worker expires working orders/conditionals, settles open positions and releases holds/margin before the operator drains and removes the contract".to_string(),
            "ledger settlement history is retained; retiredContracts suppresses re-listing of this id/symbol".to_string(),
        ],
    })
}

/// Result of re-enabling a disabled symbol from its retained data.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartResult {
    pub symbol: String,
    pub deployment: String,
    pub shard: String,
    /// `supervisor` or `containers`.
    pub mode: String,
    /// True when no other engine in the shard is restarted.
    pub zero_impact: bool,
    pub steps: Vec<LifecycleStep>,
    pub notes: Vec<String>,
}

/// Result of dropping one shard from the catalog.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropShardResult {
    pub shard: String,
    pub namespace: String,
    /// `supervisor`, `containers` or `reserved`.
    pub mode: String,
    /// True when the retained storage keeps the shard data recoverable.
    pub retain_storage: bool,
    /// All dropped deployments must already be Disabled, so no engine restarts.
    pub zero_impact: bool,
    pub removed_deployments: Vec<String>,
    pub removed_routes: Vec<String>,
    pub removed_symbols: Vec<String>,
    /// PVC names predicted from the StatefulSet volume claim template; empty
    /// for a reserved shard that never materialized.
    pub pvcs: Vec<String>,
    pub steps: Vec<LifecycleStep>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleStep {
    pub action: String,
    pub detail: String,
}

/// Create an empty shard reservation. Workloads are materialized by the first deployment.
pub fn create_empty_shard(
    catalog: &mut Catalog,
    mut shard: SymbolShard,
) -> Result<SymbolShard, ApiError> {
    if catalog.shards.contains_key(&shard.name) {
        return Err(ApiError::conflict(
            "shard_exists",
            format!("shard {} already exists", shard.name),
        ));
    }
    let cell = catalog.cells.get(&shard.spec.cell).ok_or_else(|| {
        ApiError::not_found(
            "unknown_cell",
            format!("cell {} is not registered", shard.spec.cell),
        )
    })?;
    let cell_namespace = cell.namespace.clone();
    if shard.namespace.trim().is_empty() {
        shard.namespace = cell_namespace;
    }
    shard.status = ShardStatus {
        phase: Phase::Reserved,
        ..Default::default()
    };

    let baseline = validate_catalog(catalog);
    let mut candidate = catalog.clone();
    candidate.shards.insert(shard.name.clone(), shard.clone());
    let report = validate_catalog(&candidate).new_issues_since(&baseline);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    *catalog = candidate;
    catalog.audit(
        "api",
        "create-shard",
        &shard.name,
        format!(
            "reserved {} shard in {} with {} slots on ports {}-{}",
            class_name(&shard),
            shard.spec.cell,
            shard.spec.packing.max_processes_per_pod,
            shard.spec.network.http_base_port,
            shard.spec.network.http_base_port + shard.spec.packing.max_processes_per_pod - 1,
        ),
    );
    Ok(shard)
}

/// Result of changing a shard's image and release.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeShardResult {
    pub shard: String,
    pub image: String,
    pub release: Release,
    /// `containers` or `supervisor`.
    pub mode: String,
    pub changed: bool,
    pub steps: Vec<LifecycleStep>,
    pub notes: Vec<String>,
}

/// Write a new image/release to a shard. The operator owns the actual pod rollout.
pub fn upgrade_shard(
    catalog: &mut Catalog,
    shard_name: &str,
    image: String,
    release: Release,
) -> Result<UpgradeShardResult, ApiError> {
    let shard = catalog.shards.get(shard_name).cloned().ok_or_else(|| {
        ApiError::not_found("shard_not_found", format!("unknown shard {shard_name}"))
    })?;
    if shard.spec.paused {
        return Err(ApiError::conflict(
            "shard_paused",
            format!("shard {shard_name} is paused; resume it before changing the image"),
        ));
    }
    let image = image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image",
            "target image must not be empty",
        ));
    }
    if release.wire_version == 0 || release.snapshot_version == 0 {
        return Err(ApiError::bad_request(
            "release",
            "wireVersion and snapshotVersion must be greater than zero",
        ));
    }
    let overrides: Vec<String> = catalog
        .deployments
        .values()
        .filter(|deployment| {
            deployment.spec.shard_ref == shard_name && deployment.spec.image.is_some()
        })
        .map(|deployment| deployment.name.clone())
        .collect();
    if !overrides.is_empty() {
        return Err(ApiError::conflict(
            "deployment_image_override",
            format!(
                "shard {shard_name} has per-deployment image overrides ({}); update or clear them before a shard-wide upgrade",
                overrides.join(", ")
            ),
        ));
    }
    if !shard.spec.release.can_roll_to(&release) {
        return Err(ApiError::conflict(
            "release_incompatible",
            format!(
                "current wire v{}/snapshot v{} cannot roll to target wire v{}/snapshot v{}; use a stop-the-world upgrade or set mixedVersionSafe only when the target image supports mixed peers",
                shard.spec.release.wire_version,
                shard.spec.release.snapshot_version,
                release.wire_version,
                release.snapshot_version
            ),
        ));
    }

    let changed = shard.spec.image != image || shard.spec.release != release;
    let mode = if shard.spec.packing.mode == PackingMode::Supervisor {
        "supervisor"
    } else {
        "containers"
    };
    if !changed {
        catalog.audit(
            "api",
            "upgrade-shard",
            shard_name,
            format!(
                "unchanged; shard {shard_name} already has image {image} and release wire v{} snapshot v{}",
                release.wire_version, release.snapshot_version
            ),
        );
        return Ok(UpgradeShardResult {
            shard: shard.name,
            image,
            release,
            mode: mode.to_string(),
            changed: false,
            steps: Vec::new(),
            notes: vec!["the shard already has this image and release".to_string()],
        });
    }

    let mut candidate = catalog.clone();
    if let Some(target) = candidate.shards.get_mut(shard_name) {
        target.spec.image = image.clone();
        target.spec.release = release.clone();
        target.status.phase = Phase::Pending;
        target.status.rollout = None;
        target.status.release_block = None;
        target.status.capacity_block = None;
        target.status.conditions.clear();
    }
    let report = validate_catalog(&candidate);
    let scope = shard_validation_scope(&candidate, shard_name);
    let scoped = report.scoped(&scope);
    if !scoped.is_ok() {
        return Err(ApiError::unprocessable(scoped));
    }

    *catalog = candidate;
    catalog.audit(
        "api",
        "upgrade-shard",
        shard_name,
        format!(
            "{} on shard {}; release wire v{} snapshot v{} mixedSafe={}",
            image,
            shard_name,
            release.wire_version,
            release.snapshot_version,
            release.mixed_version_safe
        ),
    );

    Ok(UpgradeShardResult {
        shard: shard_name.to_string(),
        image,
        release,
        mode: mode.to_string(),
        changed: true,
        steps: vec![
            LifecycleStep {
                action: "update-statefulset".to_string(),
                detail: "operator applies the new image and release to the StatefulSet pod template".to_string(),
            },
            LifecycleStep {
                action: "rollout".to_string(),
                detail: format!(
                    "operator replaces {shard_name} pods one at a time with leader transfer and quorum/child-readiness checks; progress is in SymbolShard.status.rollout"
                ),
            },
        ],
        notes: vec![
            "the operator release gate still blocks the rollout if the live pods report an incompatible release"
                .to_string(),
        ],
    })
}

/// Result of a market-data image update.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeMarketDataResult {
    pub service: String,
    pub image: String,
    pub release: Release,
    /// Engine shards whose feeds this service consumes.
    pub source_shards: Vec<String>,
    pub changed: bool,
    pub steps: Vec<LifecycleStep>,
    pub notes: Vec<String>,
}

/// Write a new image/release to a `MarketDataService`.
///
/// Market-data pods are stateless, so the operator can roll the rendered Deployment with
/// `maxUnavailable: 0` and one surge pod. The only compatibility gate is the feed wire version:
/// every source shard must speak the same wire version as the market-data service.
pub fn upgrade_market_data_service(
    catalog: &mut Catalog,
    service_name: &str,
    image: String,
    release: Release,
) -> Result<UpgradeMarketDataResult, ApiError> {
    apply_market_data_image(catalog, service_name, image, release, "upgrade-market-data")
}

/// Restore the image/release saved by the last upgrade.
///
/// This uses the exact same validation, wire-version gate and rolling steps as an upgrade. The
/// helper that applies the image swaps `previous_image`/`previous_release` with the current
/// values, so a rollback is itself reversible.
pub fn rollback_market_data_service(
    catalog: &mut Catalog,
    service_name: &str,
) -> Result<UpgradeMarketDataResult, ApiError> {
    let service = catalog
        .market_data_services
        .get(service_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::not_found(
                "market_data_not_found",
                format!("unknown market-data service {service_name}"),
            )
        })?;
    let image = service
        .status
        .previous_image
        .clone()
        .filter(|image| !image.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "previous_image_missing",
                format!("market-data service {service_name} has no previous image to roll back to"),
            )
        })?;
    // Older objects may not carry a previous release; keeping the current release is the only
    // meaningful default because the image is what actually changes across a stateless roll.
    let release = service
        .status
        .previous_release
        .clone()
        .unwrap_or_else(|| service.spec.release.clone());
    apply_market_data_image(
        catalog,
        service_name,
        image,
        release,
        "rollback-market-data",
    )
}

fn apply_market_data_image(
    catalog: &mut Catalog,
    service_name: &str,
    image: String,
    release: Release,
    action: &str,
) -> Result<UpgradeMarketDataResult, ApiError> {
    let service = catalog
        .market_data_services
        .get(service_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::not_found(
                "market_data_not_found",
                format!("unknown market-data service {service_name}"),
            )
        })?;
    if service.spec.paused {
        return Err(ApiError::conflict(
            "market_data_paused",
            format!(
                "market-data service {service_name} is paused; resume it before changing the image"
            ),
        ));
    }
    let image = image.trim().to_string();
    if image.is_empty() {
        return Err(ApiError::bad_request(
            "image",
            "target image must not be empty",
        ));
    }
    if release.wire_version == 0 || release.snapshot_version == 0 {
        return Err(ApiError::bad_request(
            "release",
            "wireVersion and snapshotVersion must be greater than zero",
        ));
    }

    let mut source_shards = BTreeSet::new();
    for symbol in service.spec.symbol_names() {
        let Some(deployment) = catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == symbol)
        else {
            continue;
        };
        let Some(shard) = catalog.shards.get(&deployment.spec.shard_ref) else {
            continue;
        };
        source_shards.insert(shard.name.clone());
        if shard.spec.release.wire_version != release.wire_version {
            return Err(ApiError::conflict(
                "release_incompatible",
                format!(
                    "market-data wire v{} cannot read shard {} wire v{} for symbol {symbol}",
                    release.wire_version, shard.name, shard.spec.release.wire_version
                ),
            ));
        }
    }

    let changed = service.spec.image != image || service.spec.release != release;
    if !changed {
        catalog.audit(
            "api",
            action,
            service_name,
            format!(
                "unchanged; market-data service {service_name} already has image {image} and release wire v{} snapshot v{}",
                release.wire_version, release.snapshot_version
            ),
        );
        return Ok(UpgradeMarketDataResult {
            service: service_name.to_string(),
            image,
            release,
            source_shards: source_shards.into_iter().collect(),
            changed: false,
            steps: Vec::new(),
            notes: vec!["the service already has this image and release".to_string()],
        });
    }

    let current_image = service.spec.image.clone();
    let mut candidate = catalog.clone();
    if let Some(target) = candidate.market_data_services.get_mut(service_name) {
        // Swap semantics: the image/release we are leaving becomes the new rollback target.
        target.status.previous_image = Some(target.spec.image.clone());
        target.status.previous_release = Some(target.spec.release.clone());
        target.spec.image = image.clone();
        target.spec.release = release.clone();
        target.status.phase = Phase::Pending;
        target.status.message =
            "image update requested; operator rolling the Deployment".to_string();
        target.status.conditions.clear();
    }
    let report = validate_catalog(&candidate);
    let scope = BTreeSet::from([service_name.to_string()]);
    let scoped = report.scoped(&scope);
    if !scoped.is_ok() {
        return Err(ApiError::unprocessable(scoped));
    }

    *catalog = candidate;
    let detail = if action == "rollback-market-data" {
        format!(
            "rolled back market-data service {service_name} from {current_image} to {image}; release wire v{} snapshot v{}; rolling update",
            release.wire_version, release.snapshot_version
        )
    } else {
        format!(
            "{image} on market-data service {service_name}; release wire v{} snapshot v{}; rolling update",
            release.wire_version, release.snapshot_version
        )
    };
    catalog.audit("api", action, service_name, detail);

    Ok(UpgradeMarketDataResult {
        service: service_name.to_string(),
        image,
        release,
        source_shards: source_shards.into_iter().collect(),
        changed: true,
        steps: vec![
            LifecycleStep {
                action: "update-deployment".to_string(),
                detail: "operator writes the new image and release to the market-data Deployment pod template"
                    .to_string(),
            },
            LifecycleStep {
                action: "rolling-update".to_string(),
                detail: format!(
                    "operator rolls {service_name} with maxUnavailable: 0 and one surge pod; existing WebSocket connections drain through the preStop hook"
                ),
            },
            LifecycleStep {
                action: "verify-feed".to_string(),
                detail: "the new pod connects to every feed group and MarketDataService.status reports per-symbol readiness".to_string(),
            },
        ],
        notes: vec![
            "market-data services are stateless: no leader transfer, snapshot install or quorum gate is involved"
                .to_string(),
            "the renderer still requires the market-data wire version to match every source shard"
                .to_string(),
        ],
    })
}

#[derive(Debug, Default)]
struct ProductBinding {
    product: Option<SymbolProduct>,
    ledger_service: Option<String>,
    ledger_target: Option<u64>,
    perp_ledger_service: Option<String>,
    perp_target: Option<u64>,
    perp_instrument: Option<u32>,
    order_systems: Vec<String>,
}

struct ProductOnboarding<'a> {
    product: Option<SymbolProduct>,
    slot: u16,
    ledger_service: Option<&'a str>,
    perp_ledger_service: Option<&'a str>,
    order_systems: Option<&'a [String]>,
}

fn service_namespace(catalog: &Catalog, shard: &SymbolShard, namespace: &str) -> String {
    if !namespace.trim().is_empty() {
        return namespace.to_string();
    }
    catalog
        .cells
        .get(&shard.spec.cell)
        .map(|cell| cell.namespace.clone())
        .filter(|namespace| !namespace.trim().is_empty())
        .unwrap_or_else(|| shard.namespace.clone())
}

fn ensure_product_shard(shard: &SymbolShard, product: SymbolProduct) -> Result<(), ApiError> {
    let dedicated =
        shard.spec.class == ShardClass::Dedicated && shard.spec.packing.max_processes_per_pod == 1;
    let supervisor = shard.spec.class == ShardClass::Packed
        && shard.spec.packing.mode == PackingMode::Supervisor;
    match product {
        SymbolProduct::Spot if dedicated || supervisor => Ok(()),
        SymbolProduct::Spot => Err(ApiError::conflict(
            "product_requires_supported_shard",
            format!(
                "product spot requires a dedicated single-symbol shard or a packed supervisor shard; shard {} is {:?}/{:?} with maxProcessesPerPod {}",
                shard.name,
                shard.spec.class,
                shard.spec.packing.mode,
                shard.spec.packing.max_processes_per_pod
            ),
        )),
        SymbolProduct::Perpetual if dedicated || supervisor => Ok(()),
        SymbolProduct::Perpetual => Err(ApiError::conflict(
            "product_requires_supported_shard",
            format!(
                "product perpetual requires a dedicated single-symbol shard or a packed supervisor shard; shard {} is {:?}/{:?} with maxProcessesPerPod {}",
                shard.name,
                shard.spec.class,
                shard.spec.packing.mode,
                shard.spec.packing.max_processes_per_pod
            ),
        )),
    }
}

fn next_target_id(ids: impl Iterator<Item = u64>) -> Result<u64, ApiError> {
    let max = ids.max().unwrap_or(0);
    max.checked_add(1).filter(|id| *id != 0).ok_or_else(|| {
        ApiError::conflict("target_id_exhausted", "ledger target id space is exhausted")
    })
}

fn select_ledger_service_name(
    catalog: &Catalog,
    shard: &SymbolShard,
    requested: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(name) = requested {
        let service = catalog.ledger_services.get(name).ok_or_else(|| {
            ApiError::not_found(
                "ledger_service_not_found",
                format!("unknown ledger service {name}"),
            )
        })?;
        if service.spec.cell != shard.spec.cell {
            return Err(ApiError::bad_request(
                "ledger_service_cell",
                format!(
                    "ledger service {name} belongs to cell {}, not {}",
                    service.spec.cell, shard.spec.cell
                ),
            ));
        }
        if service_namespace(catalog, shard, &service.namespace) != shard.namespace {
            return Err(ApiError::bad_request(
                "ledger_service_namespace",
                format!(
                    "ledger service {name} is not in shard namespace {}",
                    shard.namespace
                ),
            ));
        }
        if service.spec.paused {
            return Err(ApiError::conflict(
                "ledger_service_paused",
                format!("ledger service {name} is paused"),
            ));
        }
        return Ok(service.name.clone());
    }
    let candidates: Vec<_> = catalog
        .ledger_services
        .values()
        .filter(|service| service.spec.cell == shard.spec.cell && !service.spec.paused)
        .collect();
    match candidates.as_slice() {
        [] => Err(ApiError::bad_request(
            "ledger_service_required",
            "product spot requires a non-paused LedgerService in the cell; specify ledgerService",
        )),
        [service] => {
            if service_namespace(catalog, shard, &service.namespace) != shard.namespace {
                return Err(ApiError::bad_request(
                    "ledger_service_namespace",
                    format!(
                        "ledger service {} is not in shard namespace {}",
                        service.name, shard.namespace
                    ),
                ));
            }
            Ok(service.name.clone())
        }
        _ => Err(ApiError::bad_request(
            "ledger_service_required",
            "multiple LedgerServices exist in the cell; specify ledgerService",
        )),
    }
}

fn select_perp_ledger_service_name(
    catalog: &Catalog,
    shard: &SymbolShard,
    requested: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(name) = requested {
        let service = catalog.perp_ledger_services.get(name).ok_or_else(|| {
            ApiError::not_found(
                "perp_ledger_service_not_found",
                format!("unknown perp ledger service {name}"),
            )
        })?;
        if service.spec.cell != shard.spec.cell {
            return Err(ApiError::bad_request(
                "perp_ledger_service_cell",
                format!(
                    "perp ledger service {name} belongs to cell {}, not {}",
                    service.spec.cell, shard.spec.cell
                ),
            ));
        }
        if service_namespace(catalog, shard, &service.namespace) != shard.namespace {
            return Err(ApiError::bad_request(
                "perp_ledger_service_namespace",
                format!(
                    "perp ledger service {name} is not in shard namespace {}",
                    shard.namespace
                ),
            ));
        }
        if service.spec.paused {
            return Err(ApiError::conflict(
                "perp_ledger_service_paused",
                format!("perp ledger service {name} is paused"),
            ));
        }
        return Ok(service.name.clone());
    }
    let candidates: Vec<_> = catalog
        .perp_ledger_services
        .values()
        .filter(|service| service.spec.cell == shard.spec.cell && !service.spec.paused)
        .collect();
    match candidates.as_slice() {
        [] => Err(ApiError::bad_request(
            "perp_ledger_service_required",
            "product perpetual requires a non-paused PerpLedgerService in the cell; specify perpLedgerService",
        )),
        [service] => {
            if service_namespace(catalog, shard, &service.namespace) != shard.namespace {
                return Err(ApiError::bad_request(
                    "perp_ledger_service_namespace",
                    format!(
                        "perp ledger service {} is not in shard namespace {}",
                        service.name, shard.namespace
                    ),
                ));
            }
            Ok(service.name.clone())
        }
        _ => Err(ApiError::bad_request(
            "perp_ledger_service_required",
            "multiple PerpLedgerServices exist in the cell; specify perpLedgerService",
        )),
    }
}

fn select_order_systems(
    catalog: &Catalog,
    shard: &SymbolShard,
    requested: Option<&[String]>,
) -> Result<Vec<String>, ApiError> {
    let mut selected = Vec::new();
    if let Some(names) = requested {
        for name in names {
            let system = catalog.order_systems.get(name).ok_or_else(|| {
                ApiError::not_found(
                    "order_system_not_found",
                    format!("unknown order system {name}"),
                )
            })?;
            if system.spec.cell != shard.spec.cell {
                return Err(ApiError::bad_request(
                    "order_system_cell",
                    format!(
                        "order system {name} belongs to cell {}, not {}",
                        system.spec.cell, shard.spec.cell
                    ),
                ));
            }
            if service_namespace(catalog, shard, &system.namespace) != shard.namespace {
                return Err(ApiError::bad_request(
                    "order_system_namespace",
                    format!(
                        "order system {name} is not in shard namespace {}",
                        shard.namespace
                    ),
                ));
            }
            if !selected.contains(name) {
                selected.push(name.clone());
            }
        }
    } else {
        for system in catalog.order_systems.values() {
            if system.spec.cell == shard.spec.cell
                && !system.spec.paused
                && service_namespace(catalog, shard, &system.namespace) == shard.namespace
            {
                selected.push(system.name.clone());
            }
        }
    }
    Ok(selected)
}

fn bind_symbol_product(
    catalog: &mut Catalog,
    shard: &SymbolShard,
    symbol: &TradingSymbol,
    http_port: u16,
    onboarding: &ProductOnboarding<'_>,
) -> Result<ProductBinding, ApiError> {
    let Some(product) = onboarding.product else {
        return Ok(ProductBinding::default());
    };
    ensure_product_shard(shard, product)?;
    let ledger_service = onboarding.ledger_service;
    let perp_ledger_service = onboarding.perp_ledger_service;
    let order_systems = onboarding.order_systems;
    let label = format!("{}/{}", symbol.spec.base.code, symbol.spec.quote.code);
    match product {
        SymbolProduct::Spot => {
            let ledger_name = select_ledger_service_name(catalog, shard, ledger_service)?;
            let (namespace, api_port) = {
                let service = catalog
                    .ledger_services
                    .get(&ledger_name)
                    .expect("selected ledger service");
                (
                    service_namespace(catalog, shard, &service.namespace),
                    service.spec.api_port,
                )
            };
            let target = {
                let service = catalog
                    .ledger_services
                    .get_mut(&ledger_name)
                    .expect("selected ledger service");
                let target = next_target_id(service.spec.targets.iter().map(|t| t.target))?;
                let engine_addr = if shard.spec.class == ShardClass::Packed
                    && shard.spec.packing.mode == PackingMode::Supervisor
                {
                    format!(
                        "{}-slot-{}.{}.svc.cluster.local:{}",
                        dns_label(shard.workload_name()),
                        onboarding.slot,
                        shard.namespace,
                        http_port
                    )
                } else {
                    format!(
                        "{}-leader.{}.svc.cluster.local:{}",
                        dns_label(shard.workload_name()),
                        shard.namespace,
                        http_port
                    )
                };
                service.spec.targets.push(LedgerTarget {
                    target,
                    engine_addr,
                    engine_id: 0,
                    start_at_tail: true,
                });
                target
            };
            let ledger_addr = format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&ledger_name),
                namespace,
                api_port
            );
            let order_names = select_order_systems(catalog, shard, order_systems)?;
            for name in &order_names {
                let system = catalog
                    .order_systems
                    .get_mut(name)
                    .expect("selected order system");
                system.spec.targets.push(OrderSystemTarget {
                    symbol: symbol.name.clone(),
                    label: label.clone(),
                    product: OrderSystemProduct::Spot,
                    ledger_addr: Some(ledger_addr.clone()),
                    ledger_target: Some(target),
                    ..Default::default()
                });
            }
            Ok(ProductBinding {
                product: Some(product),
                ledger_service: Some(ledger_name),
                ledger_target: Some(target),
                order_systems: order_names,
                ..Default::default()
            })
        }
        SymbolProduct::Perpetual => {
            let perp_name = select_perp_ledger_service_name(catalog, shard, perp_ledger_service)?;
            let (namespace, api_port, target, instrument, mut market) = {
                let service = catalog
                    .perp_ledger_services
                    .get(&perp_name)
                    .expect("selected perp ledger service");
                let target = next_target_id(service.spec.markets.iter().map(|m| m.target))?;
                let max_instrument = service
                    .spec
                    .markets
                    .iter()
                    .map(|m| m.instrument)
                    .max()
                    .unwrap_or(0);
                let instrument = max_instrument
                    .checked_add(1)
                    .filter(|id| *id != 0)
                    .ok_or_else(|| {
                        ApiError::conflict(
                            "instrument_id_exhausted",
                            "perp instrument id space is exhausted",
                        )
                    })?;
                let market = service.spec.markets.first().cloned().unwrap_or_default();
                (
                    service_namespace(catalog, shard, &service.namespace),
                    service.spec.api_port,
                    target,
                    instrument,
                    market,
                )
            };
            market.symbol = symbol.name.clone();
            market.target = target;
            market.instrument = instrument;
            market.engine_id = None;
            let mark_url = perp_mark_service_url(&perp_name, &namespace, target);
            let nats_prefix = catalog
                .perp_ledger_services
                .get(&perp_name)
                .expect("selected perp ledger service")
                .spec
                .mark_nats_prefix(&shard.spec.cell, &perp_name);
            let nats_subject = perp_mark_nats_subject(&nats_prefix, instrument);
            catalog
                .perp_ledger_services
                .get_mut(&perp_name)
                .expect("selected perp ledger service")
                .spec
                .markets
                .push(market);
            for service in catalog.market_data_services.values_mut() {
                if service.spec.cell != shard.spec.cell || service.spec.paused {
                    continue;
                }
                if service
                    .spec
                    .mark_sources
                    .iter()
                    .any(|source| source.symbol == symbol.name)
                {
                    return Err(ApiError::conflict(
                        "mark_source_exists",
                        format!(
                            "market-data service {} already has a mark source for {}",
                            service.name, symbol.name
                        ),
                    ));
                }
                service.spec.mark_sources.push(MarketDataMarkSource {
                    symbol: symbol.name.clone(),
                    instrument,
                    url: mark_url.clone(),
                    nats_subject: (service.spec.transport.mode == MarketDataTransportMode::Nats)
                        .then(|| nats_subject.clone()),
                    poll_ms: 1000,
                });
            }
            let perp_ledger_addr = format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&perp_name),
                namespace,
                api_port
            );
            let order_names = select_order_systems(catalog, shard, order_systems)?;
            for name in &order_names {
                let system = catalog
                    .order_systems
                    .get_mut(name)
                    .expect("selected order system");
                system.spec.targets.push(OrderSystemTarget {
                    symbol: symbol.name.clone(),
                    label: format!("{label} Perp"),
                    product: OrderSystemProduct::Perpetual,
                    perp_ledger_addr: Some(perp_ledger_addr.clone()),
                    perp_instrument: Some(instrument),
                    perp_target: Some(target),
                    perp_mark_addr: Some(mark_url.clone()),
                    ..Default::default()
                });
            }
            Ok(ProductBinding {
                product: Some(product),
                perp_ledger_service: Some(perp_name),
                perp_target: Some(target),
                perp_instrument: Some(instrument),
                order_systems: order_names,
                ..Default::default()
            })
        }
    }
}

/// Place a new symbol in an explicit or automatically selected shard.
pub fn place_symbol(
    catalog: &mut Catalog,
    request: CreateSymbolRequest,
) -> Result<PlacementResult, ApiError> {
    let CreateSymbolRequest {
        mut symbol,
        shard: requested_shard,
        cell: requested_cell,
        allow_restart,
        product,
        ledger_service,
        perp_ledger_service,
        order_systems,
    } = request;
    if symbol.name.trim().is_empty() || dns_label(&symbol.name) != symbol.name {
        return Err(ApiError::bad_request(
            "symbol_name",
            "symbol name must be a non-empty DNS-1123 label",
        ));
    }
    if catalog.symbols.contains_key(&symbol.name) {
        return Err(ApiError::conflict(
            "symbol_exists",
            format!("symbol {} already exists", symbol.name),
        ));
    }
    if let Some(existing) = catalog
        .symbols
        .values()
        .find(|s| s.spec.symbol_id == symbol.spec.symbol_id)
    {
        return Err(ApiError::conflict(
            "symbol_id_exists",
            format!(
                "symbol id {} is already used by {}",
                symbol.spec.symbol_id, existing.name
            ),
        ));
    }
    let route_name = symbol.name.clone();
    if catalog.routes.contains_key(&route_name) {
        return Err(ApiError::conflict(
            "route_exists",
            format!("route {route_name} already exists"),
        ));
    }

    let shard = select_shard(
        catalog,
        requested_shard.as_deref(),
        requested_cell.as_deref(),
        allow_restart,
    )?
    .clone();
    let slot = allocate_slot(catalog, &shard)?;
    let http_port = shard
        .spec
        .network
        .http_base_port
        .checked_add(slot)
        .ok_or_else(|| ApiError::bad_request("port_range", "shard HTTP port range overflow"))?;

    symbol.namespace = shard.namespace.clone();
    symbol.status = Default::default();
    symbol.spec.generation = 1;
    if symbol.spec.owner.trim().is_empty() {
        symbol.spec.owner = "manager".to_string();
    }

    let deployment = SymbolDeployment {
        name: format!("{}-g1", symbol.name),
        namespace: shard.namespace.clone(),
        spec: crate::model::DeploymentSpec {
            symbol_ref: symbol.name.clone(),
            generation: 1,
            shard_ref: shard.name.clone(),
            placement: Placement { slot, http_port },
            raft_id_offset: 0,
            image: None,
            resources: None,
            config_hash: String::new(),
            desired_state: DeploymentState::Active,
        },
        status: Default::default(),
    };
    if catalog.deployments.contains_key(&deployment.name) {
        return Err(ApiError::conflict(
            "deployment_exists",
            format!("deployment {} already exists", deployment.name),
        ));
    }
    let route = SymbolRoute {
        name: route_name,
        namespace: shard.namespace.clone(),
        spec: RouteSpec {
            symbol_ref: symbol.name.clone(),
            cell_ref: shard.spec.cell.clone(),
            active_deployment_ref: deployment.name.clone(),
            previous_deployment_ref: None,
            state: Default::default(),
        },
        status: Default::default(),
    };

    let mut candidate = catalog.clone();
    candidate
        .symbols
        .insert(symbol.name.clone(), symbol.clone());
    candidate
        .deployments
        .insert(deployment.name.clone(), deployment.clone());
    candidate.routes.insert(route.name.clone(), route.clone());
    if let Some(target) = candidate.shards.get_mut(&shard.name) {
        target.status.phase = Phase::Pending;
    }

    // Couple the new symbol to the cell's market-data tier. Without this the
    // engine would publish a feed that no fast/global service subscribes to,
    // and clients would never see the symbol. Paused services are left alone:
    // they are deliberately not serving traffic.
    let shard_prefix = format!("{}-", shard.name);
    let channel_hint = candidate
        .market_data_services
        .values()
        .filter(|service| service.spec.cell == shard.spec.cell && !service.spec.paused)
        .flat_map(|service| service.spec.feed_groups.iter())
        .find(|group| group.name.starts_with(&shard_prefix))
        .and_then(|group| group.channel.clone());
    let mut attached = Vec::new();
    for service in candidate.market_data_services.values_mut() {
        if service.spec.cell == shard.spec.cell && !service.spec.paused {
            attach_market_data_symbol(service, &symbol.name, &shard.name, channel_hint.clone());
            attached.push(service.name.clone());
        }
    }

    let binding = bind_symbol_product(
        &mut candidate,
        &shard,
        &symbol,
        http_port,
        &ProductOnboarding {
            product,
            slot,
            ledger_service: ledger_service.as_deref(),
            perp_ledger_service: perp_ledger_service.as_deref(),
            order_systems: order_systems.as_deref(),
        },
    )?;

    let report = validate_catalog(&candidate);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    *catalog = candidate;
    let binding_summary = match binding.product {
        None => String::new(),
        Some(SymbolProduct::Spot) => format!(
            "; product=spot ledgerService={} ledgerTarget={} orderSystems={:?}",
            binding.ledger_service.as_deref().unwrap_or(""),
            binding.ledger_target.unwrap_or(0),
            binding.order_systems
        ),
        Some(SymbolProduct::Perpetual) => format!(
            "; product=perpetual perpLedgerService={} perpTarget={} perpInstrument={} orderSystems={:?}",
            binding.perp_ledger_service.as_deref().unwrap_or(""),
            binding.perp_target.unwrap_or(0),
            binding.perp_instrument.unwrap_or(0),
            binding.order_systems
        ),
    };
    catalog.audit(
        "api",
        "create-symbol",
        &symbol.name,
        format!(
            "placed on shard {} slot {} (http {} / raft {}); market-data services: {}{binding_summary}",
            shard.name,
            slot,
            http_port,
            http_port + crate::model::RAFT_PORT_OFFSET,
            if attached.is_empty() {
                "none in cell".to_string()
            } else {
                attached.join(", ")
            }
        ),
    );
    Ok(PlacementResult {
        shard: shard.name.clone(),
        slot,
        http_port,
        symbol,
        deployment,
        route,
        product: binding.product,
        ledger_service: binding.ledger_service,
        ledger_target: binding.ledger_target,
        perp_ledger_service: binding.perp_ledger_service,
        perp_target: binding.perp_target,
        perp_instrument: binding.perp_instrument,
        order_systems: binding.order_systems,
    })
}

/// Create a shadow deployment in `target_shard` and return the operator's migration sequence.
///
/// The source route is deliberately unchanged. Traffic stays on the source until the target
/// has caught up and the operator performs the cutover step.
pub fn migrate_symbol(
    catalog: &mut Catalog,
    symbol_name: &str,
    target_shard: &str,
    allow_restart: bool,
) -> Result<MigrationPlan, ApiError> {
    let symbol = catalog.symbols.get(symbol_name).cloned().ok_or_else(|| {
        ApiError::not_found("symbol_not_found", format!("unknown symbol {symbol_name}"))
    })?;
    let route = catalog
        .route_for_symbol(symbol_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "route_missing",
                format!("symbol {symbol_name} has no SymbolRoute"),
            )
        })?;
    let source = catalog
        .deployments
        .get(&route.spec.active_deployment_ref)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "deployment_missing",
                format!(
                    "route {} points at missing deployment {}",
                    route.name, route.spec.active_deployment_ref
                ),
            )
        })?;
    if source.spec.shard_ref == target_shard {
        return Err(ApiError::bad_request(
            "migration_same_shard",
            "target shard must differ from the source shard",
        ));
    }
    let target = select_shard(catalog, Some(target_shard), None, allow_restart)?.clone();
    let slot = allocate_slot(catalog, &target)?;
    let http_port = target
        .spec
        .network
        .http_base_port
        .checked_add(slot)
        .ok_or_else(|| ApiError::bad_request("port_range", "target shard HTTP port overflow"))?;
    let source_shard = catalog
        .shards
        .get(&source.spec.shard_ref)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "source_shard_missing",
                format!(
                    "source deployment {} points at missing shard {}",
                    source.name, source.spec.shard_ref
                ),
            )
        })?;
    let raft_id_offset = source
        .spec
        .raft_id_offset
        .saturating_add(u64::from(source_shard.spec.replicas));
    if source_shard.spec.cell != target.spec.cell {
        return Err(ApiError::bad_request(
            "migration_cell",
            "source and target shards must be in the same cell; cross-cell migration uses a gateway cutover",
        ));
    }
    let shadow_name = format!("{symbol_name}-shadow");
    if catalog.deployments.contains_key(&shadow_name) {
        return Err(ApiError::conflict(
            "migration_exists",
            format!("shadow deployment {shadow_name} already exists"),
        ));
    }

    let shadow = SymbolDeployment {
        name: shadow_name.clone(),
        namespace: target.namespace.clone(),
        spec: crate::model::DeploymentSpec {
            symbol_ref: symbol_name.to_string(),
            generation: symbol.spec.generation,
            shard_ref: target.name.clone(),
            placement: Placement { slot, http_port },
            raft_id_offset,
            image: None,
            resources: None,
            config_hash: String::new(),
            desired_state: DeploymentState::Shadow,
        },
        status: Default::default(),
    };
    let mut candidate = catalog.clone();
    candidate
        .deployments
        .insert(shadow.name.clone(), shadow.clone());
    if let Some(target) = candidate.shards.get_mut(&target.name) {
        target.status.phase = Phase::Pending;
    }
    let report = validate_catalog(&candidate);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    *catalog = candidate;
    let voters = target_voters(&target, http_port);
    catalog.audit(
        "api",
        "migrate-symbol",
        symbol_name,
        format!(
            "shadow {} on shard {} slot {} (http {}), source {}",
            shadow_name, target.name, slot, http_port, source.spec.shard_ref
        ),
    );

    let source_workload = catalog
        .shards
        .get(&source.spec.shard_ref)
        .map(|shard| shard.workload_name().to_string())
        .unwrap_or_else(|| source.spec.shard_ref.clone());
    let source_addr = format!(
        "{}-0.{}-headless.{}:{}",
        source_workload, source_workload, source.namespace, source.spec.placement.http_port
    );
    let target_ids: Vec<u64> = (0..target.spec.replicas)
        .map(|pod| raft_id_offset + u64::from(pod))
        .collect();
    Ok(MigrationPlan {
        symbol: symbol_name.to_string(),
        source_shard: source.spec.shard_ref.clone(),
        source_deployment: source.name.clone(),
        target_shard: target.name.clone(),
        target_deployment: shadow_name.clone(),
        target_slot: slot,
        target_http_port: http_port,
        target_voters: voters.clone(),
        steps: vec![
            MigrationStep {
                action: "apply-target-shard".to_string(),
                detail: format!(
                    "render and apply shard {}; start the shadow with Raft IDs {:?} and leave it uninitialised",
                    target.name, target_ids
                ),
            },
            MigrationStep {
                action: "add-learners".to_string(),
                detail: format!(
                    "operator POSTs {:?} as learners to the source leader (for example {source_addr}); wait for the target applied indexes to catch up",
                    target_ids
                ),
            },
            MigrationStep {
                action: "change-membership".to_string(),
                detail: format!(
                    "operator POSTs the source leader's /change-membership with {:?} after catch-up",
                    target_ids
                ),
            },
            MigrationStep {
                action: "wait-for-market-data-feed".to_string(),
                detail: format!(
                    "operator keeps route {symbol_name} on the source until every MarketDataService covering the symbol reports per-symbol ready on the new feed; service pods drain existing WebSocket sessions through their preStop hook while the deployment rolls"
                ),
            },
            MigrationStep {
                action: "cutover-route".to_string(),
                detail: format!(
                    "operator patches SymbolRoute {} activeDeploymentRef={}, previousDeploymentRef={}, state=Active, then disables the source deployment; source PVCs stay for rollback",
                    symbol_name, shadow_name, source.name
                ),
            },
            MigrationStep {
                action: "rollback".to_string(),
                detail: format!(
                    "patch SymbolRoute {symbol_name} state=Rollback to add the source voters back as learners, restore the source route and disable the shadow"
                ),
            },
        ],
        notes: vec![
            "the source route is unchanged until the operator performs cutover".to_string(),
            "the target deployment is desiredState=Shadow with a non-overlapping raftIdOffset and consumes a target shard slot"
                .to_string(),
            "slots are not reused while the source data is retained".to_string(),
            "the cutover waits for market-data feed readiness; the WebSocket tier drains sessions on rollout instead of dropping them".to_string(),
        ],
    })
}

/// Gracefully shut down one symbol's engine.
///
/// Supervisor mode removes the child from `processes.json`; the supervisor stops it on every pod
/// while the other children keep running. Containers mode can only remove a container by
/// recreating pods, so a non-empty shard is rejected unless `allow_restart` is set. The deployment
/// record, route and slot remain, and the data directory is retained.
pub fn shutdown_symbol(
    catalog: &mut Catalog,
    symbol_name: &str,
    allow_restart: bool,
) -> Result<ShutdownResult, ApiError> {
    let symbol = catalog.symbols.get(symbol_name).cloned().ok_or_else(|| {
        ApiError::not_found("symbol_not_found", format!("unknown symbol {symbol_name}"))
    })?;
    let route = catalog
        .route_for_symbol(symbol_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "route_missing",
                format!("symbol {symbol_name} has no SymbolRoute"),
            )
        })?;
    let deployment = catalog
        .deployments
        .get(&route.spec.active_deployment_ref)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "deployment_missing",
                format!(
                    "route {} points at missing deployment {}",
                    route.name, route.spec.active_deployment_ref
                ),
            )
        })?;
    if deployment.spec.desired_state == DeploymentState::Disabled
        || route.spec.state == RouteState::Disabled
    {
        return Err(ApiError::conflict(
            "already_disabled",
            format!("symbol {symbol_name} is already shut down"),
        ));
    }
    let shard = catalog
        .shards
        .get(&deployment.spec.shard_ref)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "shard_missing",
                format!("shard {} is not registered", deployment.spec.shard_ref),
            )
        })?;
    let active_others = catalog
        .shard_deployments(&shard.name)
        .into_iter()
        .filter(|other| {
            other.name != deployment.name && other.spec.desired_state != DeploymentState::Disabled
        })
        .count();
    let supervisor = shard.spec.packing.mode == PackingMode::Supervisor;
    let zero_impact = supervisor || active_others == 0;
    if !supervisor && active_others > 0 && !allow_restart {
        return Err(ApiError::conflict(
            "restart_required",
            format!(
                "shard {} uses containers packing and hosts {} other active engine(s); removing this container recreates every pod and restarts them. Use a supervisor-mode shard, an empty shard, or set allowRestart=true.",
                shard.name, active_others
            ),
        ));
    }

    let mut candidate = catalog.clone();
    if let Some(target) = candidate.deployments.get_mut(&deployment.name) {
        target.spec.desired_state = DeploymentState::Disabled;
        target.status.phase = Phase::Disabled;
    }
    if let Some(target) = candidate.routes.get_mut(&route.name) {
        target.spec.state = RouteState::Disabled;
        target.status.phase = Phase::Disabled;
    }
    if let Some(target) = candidate.symbols.get_mut(&symbol.name) {
        target.status.phase = Phase::Disabled;
    }
    if let Some(target) = candidate.shards.get_mut(&shard.name) {
        target.status.phase = Phase::Pending;
    }
    let report = validate_catalog(&candidate);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    *catalog = candidate;
    catalog.audit(
        "api",
        "shutdown-symbol",
        &symbol.name,
        format!(
            "{} on shard {}; zeroImpact={}, allowRestart={}",
            deployment.name, shard.name, zero_impact, allow_restart
        ),
    );

    let mode = if supervisor {
        "supervisor"
    } else {
        "containers"
    };
    let mut steps = vec![
        LifecycleStep {
            action: "pause-traffic".to_string(),
            detail: format!(
                "patch SymbolRoute {} state=Disabled; the gateway stops new writes",
                route.name
            ),
        },
        LifecycleStep {
            action: "drain".to_string(),
            detail:
                "wait for in-flight writes; the engine flushes its WAL when it receives SIGTERM"
                    .to_string(),
        },
    ];
    if supervisor {
        steps.push(LifecycleStep {
            action: "stop-process".to_string(),
            detail: format!(
                "apply the updated {}-shard ConfigMap; the supervisor sends SIGTERM to {} on all four pods; the other children keep running",
                shard.name, symbol.name
            ),
        });
        if active_others == 0 {
            steps.push(LifecycleStep {
                action: "remove-workload".to_string(),
                detail: format!(
                    "no other active engine remains in {}; prune the StatefulSet and pods after {} stops; PVC data is retained",
                    shard.name, symbol.name
                ),
            });
        }
    } else if active_others == 0 {
        steps.push(LifecycleStep {
            action: "remove-workload".to_string(),
            detail: format!(
                "the shard has no other active engine; prune the {} StatefulSet and pods; PVC data is retained",
                shard.name
            ),
        });
    } else {
        steps.push(LifecycleStep {
            action: "rolling-remove".to_string(),
            detail: format!(
                "update the {} StatefulSet and recreate pods one at a time; the other engines restart one voter at a time",
                shard.name
            ),
        });
    }
    steps.push(LifecycleStep {
        action: "retain-data".to_string(),
        detail: format!(
            "keep /data/{}-<pod> and the deployment record/slot; do not reuse the slot until the retention window ends",
            symbol.name
        ),
    });

    let mut notes = vec![
        "the manager writes desired state; the operator applies the ConfigMap or workload change"
            .to_string(),
    ];
    if supervisor {
        notes.push(format!(
            "supervisor mode: stopping {} does not restart any other engine in {}",
            symbol.name, shard.name
        ));
    } else if active_others == 0 {
        notes.push(format!(
            "containers mode: {} was the only active engine in {}; no other engine is affected",
            symbol.name, shard.name
        ));
    } else {
        notes.push(format!(
            "containers mode: the opt-in roll restarts {} other engine(s) one voter at a time; data stays on the PVCs",
            active_others
        ));
    }
    notes.push(format!(
        "the deployment and route stay Disabled; starting {} again needs a new generation or an explicit re-enable operation",
        symbol.name
    ));

    Ok(ShutdownResult {
        symbol: symbol.name,
        deployment: deployment.name,
        shard: shard.name,
        mode: mode.to_string(),
        zero_impact,
        steps,
        notes,
    })
}

/// Re-enable a disabled symbol from its retained data directory and slot.
///
/// Supervisor mode adds the child back to `processes.json`; the supervisor starts it on every pod
/// while the other children keep running. Containers mode can only add a container back by
/// recreating pods, so a non-empty shard is rejected unless `allow_restart` is set. No new
/// generation, slot or port is allocated, and no `/init` or `ConfigureSymbol` is required when the
/// retained data directory is intact.
pub fn start_symbol(
    catalog: &mut Catalog,
    symbol_name: &str,
    allow_restart: bool,
) -> Result<StartResult, ApiError> {
    let symbol = catalog.symbols.get(symbol_name).cloned().ok_or_else(|| {
        ApiError::not_found("symbol_not_found", format!("unknown symbol {symbol_name}"))
    })?;
    let route = catalog
        .route_for_symbol(symbol_name)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "route_missing",
                format!("symbol {symbol_name} has no SymbolRoute"),
            )
        })?;
    let deployment = catalog
        .deployments
        .get(&route.spec.active_deployment_ref)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "deployment_missing",
                format!(
                    "route {} points at missing deployment {}",
                    route.name, route.spec.active_deployment_ref
                ),
            )
        })?;
    let deployment_disabled = deployment.spec.desired_state == DeploymentState::Disabled;
    let route_disabled = route.spec.state == RouteState::Disabled;
    if !deployment_disabled && !route_disabled {
        return Err(ApiError::conflict(
            "already_active",
            format!("symbol {symbol_name} is already active"),
        ));
    }
    let shard = catalog
        .shards
        .get(&deployment.spec.shard_ref)
        .cloned()
        .ok_or_else(|| {
            ApiError::conflict(
                "shard_missing",
                format!("shard {} is not registered", deployment.spec.shard_ref),
            )
        })?;
    let active_others = catalog
        .shard_deployments(&shard.name)
        .into_iter()
        .filter(|other| {
            other.name != deployment.name && other.spec.desired_state != DeploymentState::Disabled
        })
        .count();
    let supervisor = shard.spec.packing.mode == PackingMode::Supervisor;
    let zero_impact = supervisor || active_others == 0;
    if !supervisor && active_others > 0 && !allow_restart {
        return Err(ApiError::conflict(
            "restart_required",
            format!(
                "shard {} uses containers packing and hosts {} other active engine(s); adding this container back recreates every pod and restarts them. Use a supervisor-mode shard, an empty shard, or set allowRestart=true.",
                shard.name, active_others
            ),
        ));
    }

    let mut candidate = catalog.clone();
    if let Some(target) = candidate.deployments.get_mut(&deployment.name) {
        target.spec.desired_state = DeploymentState::Active;
        target.status.phase = Phase::Pending;
        target.status.ready = false;
        target.status.leader_pod = None;
        target.status.leader_addr = None;
        target.status.lag = None;
        target.status.conditions.clear();
    }
    if let Some(target) = candidate.routes.get_mut(&route.name) {
        target.spec.state = RouteState::Active;
        target.status.phase = Phase::Pending;
        target.status.leader_addr = None;
        target.status.active_deployment_ref = deployment.name.clone();
    }
    if let Some(target) = candidate.symbols.get_mut(&symbol.name) {
        target.status.phase = Phase::Pending;
    }
    if let Some(target) = candidate.shards.get_mut(&shard.name) {
        target.status.phase = Phase::Pending;
    }
    let report = validate_catalog(&candidate);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    *catalog = candidate;
    catalog.audit(
        "api",
        "start-symbol",
        &symbol.name,
        format!(
            "{} on shard {} slot {} http {}; zeroImpact={}, allowRestart={}",
            deployment.name,
            shard.name,
            deployment.spec.placement.slot,
            deployment.spec.placement.http_port,
            zero_impact,
            allow_restart
        ),
    );

    let mode = if supervisor {
        "supervisor"
    } else {
        "containers"
    };
    let mut steps = vec![LifecycleStep {
        action: "resume-route".to_string(),
        detail: format!(
            "set SymbolRoute {} state=Active but hold gateway traffic until the engine is ready",
            route.name
        ),
    }];
    if supervisor {
        if active_others == 0 {
            steps.push(LifecycleStep {
                action: "materialize-workload".to_string(),
                detail: format!(
                    "apply the {} manifests; the StatefulSet and pods recreate and mount the retained PVCs",
                    shard.name
                ),
            });
        }
        steps.push(LifecycleStep {
            action: "start-process".to_string(),
            detail: if active_others == 0 {
                format!(
                    "apply the updated {}-shard ConfigMap; the supervisor starts {} on all four pods from its retained data directory",
                    shard.name, symbol.name
                )
            } else {
                format!(
                    "apply the updated {}-shard ConfigMap; the supervisor starts {} on all four pods from its retained data directory; the other children keep running",
                    shard.name, symbol.name
                )
            },
        });
    } else if active_others == 0 {
        steps.push(LifecycleStep {
            action: "materialize-workload".to_string(),
            detail: format!(
                "apply the {} manifests; the StatefulSet and pods recreate and mount the retained PVC",
                shard.name
            ),
        });
    } else {
        steps.push(LifecycleStep {
            action: "rolling-add".to_string(),
            detail: format!(
                "update the {} StatefulSet and recreate pods one at a time; the other engines restart one voter at a time",
                shard.name
            ),
        });
    }
    steps.push(LifecycleStep {
        action: "recover".to_string(),
        detail: format!(
            "open the existing /data/{}-<pod> WAL and snapshot; retain the existing slot {} and ports {}/{}; do not call /init or ConfigureSymbol unless the data directory was deleted",
            symbol.name,
            deployment.spec.placement.slot,
            deployment.spec.placement.http_port,
            deployment.spec.placement.raft_port()
        ),
    });
    steps.push(LifecycleStep {
        action: "verify-ready".to_string(),
        detail:
            "wait for GET /ready and the applied symbol config, then publish the leader and route"
                .to_string(),
    });

    let mut notes = vec![
        "the manager writes desired state; the operator applies the ConfigMap or workload change"
            .to_string(),
        format!(
            "the retained slot {} and data directory are reused; no new generation or port is allocated",
            deployment.spec.placement.slot
        ),
    ];
    if supervisor {
        notes.push(format!(
            "supervisor mode: starting {} does not restart any other engine in {}",
            symbol.name, shard.name
        ));
    } else if active_others == 0 {
        notes.push(format!(
            "containers mode: {} is the only active engine in {}; no other engine is affected",
            symbol.name, shard.name
        ));
    } else {
        notes.push(format!(
            "containers mode: the opt-in roll restarts {} other engine(s) one voter at a time; data stays on the PVCs",
            active_others
        ));
    }
    notes.push(
        "the engine must recover its own WAL/snapshot and rejoin the same four-voter group; the manager does not copy data"
            .to_string(),
    );

    Ok(StartResult {
        symbol: symbol.name,
        deployment: deployment.name,
        shard: shard.name,
        mode: mode.to_string(),
        zero_impact,
        steps,
        notes,
    })
}

/// Drop a shard after every engine in it has been shut down.
///
/// `retain_storage` decides whether the operator keeps the PVCs. The catalog always loses the
/// shard, its deployments and the routes that point at them; symbols still used by a deployment in
/// another shard are kept. This function is deliberately blocked while any deployment is active:
/// dropping an idle shard never restarts another engine.
pub fn drop_shard(
    catalog: &mut Catalog,
    shard_name: &str,
    retain_storage: bool,
) -> Result<DropShardResult, ApiError> {
    let shard = catalog.shards.get(shard_name).cloned().ok_or_else(|| {
        ApiError::not_found("shard_not_found", format!("unknown shard {shard_name}"))
    })?;
    let deployments: Vec<SymbolDeployment> = catalog
        .shard_deployments(shard_name)
        .into_iter()
        .cloned()
        .collect();
    let active: Vec<&SymbolDeployment> = deployments
        .iter()
        .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
        .collect();
    if !active.is_empty() {
        let symbols = active
            .iter()
            .map(|deployment| deployment.spec.symbol_ref.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ApiError::conflict(
            "shard_not_idle",
            format!(
                "shard {shard_name} still hosts active process(es): {symbols}; shut them down before dropping the shard"
            ),
        ));
    }

    let reserved = deployments.is_empty();
    let mode = if reserved {
        "reserved"
    } else if shard.spec.packing.mode == PackingMode::Supervisor {
        "supervisor"
    } else {
        "containers"
    };
    // A reserved shard never materialized a StatefulSet, pods or PVCs. Only a
    // shard with at least one (disabled) deployment record has retained data.
    let pvcs: Vec<String> = if reserved {
        Vec::new()
    } else {
        (0..shard.spec.replicas)
            .map(|pod| format!("data-{}-{pod}", shard.workload_name()))
            .collect()
    };
    let removed_deployments: Vec<String> = deployments
        .iter()
        .map(|deployment| deployment.name.clone())
        .collect();
    let removed_names: BTreeSet<String> = removed_deployments.iter().cloned().collect();
    let dropped_symbols: BTreeSet<String> = deployments
        .iter()
        .map(|deployment| deployment.spec.symbol_ref.clone())
        .collect();

    let mut candidate = catalog.clone();
    candidate.shards.remove(shard_name);
    for deployment in &deployments {
        candidate.deployments.remove(&deployment.name);
    }
    let mut removed_routes = Vec::new();
    candidate.routes.retain(|route_name, route| {
        let touches_dropped = removed_names.contains(&route.spec.active_deployment_ref)
            || route
                .spec
                .previous_deployment_ref
                .as_ref()
                .is_some_and(|previous| removed_names.contains(previous));
        if touches_dropped {
            removed_routes.push(route_name.clone());
            false
        } else {
            true
        }
    });
    let mut removed_symbols = Vec::new();
    // A shard's symbols may still be declared by cell/global market-data
    // services. Detach them first; otherwise validation sees a service that
    // references a symbol this drop just removed and rejects the whole drop.
    let mut detached_market_data = Vec::new();
    for service in candidate.market_data_services.values_mut() {
        let before = service.spec.symbols.len()
            + service
                .spec
                .feed_groups
                .iter()
                .map(|group| group.symbols.len())
                .sum::<usize>();
        service
            .spec
            .symbols
            .retain(|symbol| !dropped_symbols.contains(symbol));
        for group in &mut service.spec.feed_groups {
            group
                .symbols
                .retain(|symbol| !dropped_symbols.contains(symbol));
        }
        service
            .spec
            .feed_groups
            .retain(|group| !group.symbols.is_empty());
        let after = service.spec.symbols.len()
            + service
                .spec
                .feed_groups
                .iter()
                .map(|group| group.symbols.len())
                .sum::<usize>();
        if before != after {
            detached_market_data.push(service.name.clone());
        }
    }
    for symbol in &dropped_symbols {
        let still_used = candidate
            .deployments
            .values()
            .any(|deployment| deployment.spec.symbol_ref == *symbol);
        if !still_used && candidate.symbols.remove(symbol).is_some() {
            removed_symbols.push(symbol.clone());
        }
    }
    // Order-entry BFFs carry a target list of their own; a stale target would
    // point at an engine this drop removes.
    let mut detached_order_systems = Vec::new();
    for system in candidate.order_systems.values_mut() {
        let before = system.spec.targets.len();
        system
            .spec
            .targets
            .retain(|target| !dropped_symbols.contains(&target.symbol));
        if system.spec.targets.len() != before {
            detached_order_systems.push(system.name.clone());
        }
    }
    let report = validate_catalog(&candidate);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    *catalog = candidate;
    catalog.audit(
        "api",
        "drop-shard",
        shard_name,
        format!(
            "removed {} deployment(s), {} route(s), {} symbol(s); retainStorage={}",
            removed_deployments.len(),
            removed_routes.len(),
            removed_symbols.len(),
            retain_storage
        ),
    );

    let mut steps = Vec::new();
    if reserved {
        steps.push(LifecycleStep {
            action: "remove-catalog".to_string(),
            detail:
                "no deployment was ever bound; the manager removed the reserved shard record; no StatefulSet, pods or PVCs were materialized"
                    .to_string(),
        });
    } else {
        steps.push(LifecycleStep {
            action: "prune-workload".to_string(),
            detail: format!(
                "delete the {} StatefulSet, Services, PodDisruptionBudget, NetworkPolicy and ConfigMap; all engines are already Disabled",
                shard.name
            ),
        });
    }
    if !detached_market_data.is_empty() {
        steps.push(LifecycleStep {
            action: "detach-market-data".to_string(),
            detail: format!(
                "removed the dropped symbol(s) from market-data service(s): {}",
                detached_market_data.join(", ")
            ),
        });
    }
    if !detached_order_systems.is_empty() {
        steps.push(LifecycleStep {
            action: "detach-order-systems".to_string(),
            detail: format!(
                "removed the dropped symbol(s) from order-system target(s): {}",
                detached_order_systems.join(", ")
            ),
        });
    }
    if !reserved {
        if retain_storage {
            steps.push(LifecycleStep {
                action: "keep-storage".to_string(),
                detail: format!(
                    "keep the PVCs: {}; re-create a shard with the same name, replicas and storage class to rebind them",
                    pvcs.join(", ")
                ),
            });
        } else {
            steps.push(LifecycleStep {
                action: "delete-storage".to_string(),
                detail: format!(
                    "delete the PVCs: {}; this permanently deletes the retained WAL/snapshot data",
                    pvcs.join(", ")
                ),
            });
        }
    }
    steps.push(LifecycleStep {
        action: "verify".to_string(),
        detail: if reserved {
            format!(
                "verify the {} catalog record is gone and no shard workload or PVC exists",
                shard.name
            )
        } else {
            format!(
                "verify the {} pods and workloads are gone; the manager already removed the catalog records",
                shard.name
            )
        },
    });

    let mut notes = vec![format!(
        "the manager removed shard {} from the catalog with {} deployment(s), {} route(s) and {} symbol(s)",
        shard.name,
        removed_deployments.len(),
        removed_routes.len(),
        removed_symbols.len()
    )];
    if reserved {
        notes.push(
            "reserved shard: no deployment was ever bound, so no StatefulSet, pods or PVCs were materialized and no storage-retention step applies"
                .to_string(),
        );
    } else {
        notes.push(
            "all engines were already Disabled, so dropping the shard does not restart another engine"
                .to_string(),
        );
        if retain_storage {
            notes.push(format!(
                "PVCs remain ({}) and are the only copy of the data; do not reuse the shard name for unrelated data, and delete the PVCs only after an explicit retention decision",
                pvcs.join(", ")
            ));
            notes.push(
                "to bring the shard back, re-create it with the same name, replicas and storage class, re-add the same symbols/slots, then apply the manifests; new pods bind the retained PVCs and recover their WAL/snapshot"
                    .to_string(),
            );
        } else {
            notes.push(
                "PVC deletion is irreversible; only an external backup can restore this shard's data"
                    .to_string(),
            );
        }
    }
    notes.push(
        "the manager writes desired state; the operator performs the prune and PVC operations"
            .to_string(),
    );

    Ok(DropShardResult {
        shard: shard.name,
        namespace: shard.namespace,
        mode: mode.to_string(),
        retain_storage,
        zero_impact: true,
        removed_deployments,
        removed_routes,
        removed_symbols,
        pvcs,
        steps,
        notes,
    })
}

fn class_name(shard: &SymbolShard) -> &'static str {
    match shard.spec.class {
        crate::model::ShardClass::Dedicated => "dedicated",
        crate::model::ShardClass::Packed => "packed",
    }
}

fn target_voters(shard: &SymbolShard, http_port: u16) -> Vec<String> {
    let workload = shard.workload_name();
    (0..shard.spec.replicas)
        .map(|pod| {
            format!(
                "{workload}-{pod}.{workload}-headless.{}:{http_port}",
                shard.namespace
            )
        })
        .collect()
}

fn capacity(catalog: &Catalog, shard: &SymbolShard) -> usize {
    (shard.spec.packing.max_processes_per_pod as usize)
        .saturating_sub(catalog.shard_processes(&shard.name))
}

fn is_placeable(catalog: &Catalog, shard: &SymbolShard) -> bool {
    !shard.spec.paused && capacity(catalog, shard) > 0
}

fn select_shard<'a>(
    catalog: &'a Catalog,
    requested: Option<&str>,
    cell: Option<&str>,
    allow_restart: bool,
) -> Result<&'a SymbolShard, ApiError> {
    if let Some(name) = requested {
        let shard = catalog.shards.get(name).ok_or_else(|| {
            ApiError::not_found("shard_not_found", format!("unknown shard {name}"))
        })?;
        if shard.spec.paused {
            return Err(ApiError::conflict(
                "shard_paused",
                format!("shard {name} is paused"),
            ));
        }
        if capacity(catalog, shard) == 0 {
            return Err(ApiError::conflict(
                "shard_full",
                format!(
                    "shard {name} has no free slot ({} processes per pod)",
                    shard.spec.packing.max_processes_per_pod
                ),
            ));
        }
        ensure_zero_impact(catalog, shard, allow_restart)?;
        return Ok(shard);
    }

    let cell = match cell {
        Some(cell) => {
            if !catalog.cells.contains_key(cell) {
                return Err(ApiError::not_found(
                    "unknown_cell",
                    format!("cell {cell} is not registered"),
                ));
            }
            cell.to_string()
        }
        None if catalog.cells.len() == 1 => {
            catalog.cells.keys().next().cloned().unwrap_or_default()
        }
        None => {
            return Err(ApiError::bad_request(
                "cell_required",
                "select a shard or provide a cell for auto-placement",
            ));
        }
    };

    let mut candidates: Vec<&SymbolShard> = catalog
        .shards
        .values()
        .filter(|shard| {
            shard.spec.cell == cell
                && is_placeable(catalog, shard)
                && (allow_restart || zero_impact(catalog, shard))
        })
        .collect();
    // Best-fit: fill the most populated shard first, then break ties by name. A caller that
    // wants a reserved shard targets it explicitly.
    candidates.sort_by(|a, b| {
        catalog
            .shard_processes(&b.name)
            .cmp(&catalog.shard_processes(&a.name))
            .then_with(|| a.name.cmp(&b.name))
    });
    if candidates.is_empty() {
        let any_placeable = catalog
            .shards
            .values()
            .any(|shard| shard.spec.cell == cell && is_placeable(catalog, shard));
        if any_placeable && !allow_restart {
            return Err(ApiError::conflict(
                "restart_required",
                "only non-empty containers-mode shards have free capacity; use a supervisor-mode shard, an empty shard, or set allowRestart=true",
            ));
        }
        return Err(ApiError::conflict(
            "no_shard_capacity",
            format!("no shard in cell {cell} has a free process slot"),
        ));
    }
    Ok(candidates[0])
}

/// True when adding a process will not recreate any pod in the shard.
fn zero_impact(catalog: &Catalog, shard: &SymbolShard) -> bool {
    shard.spec.packing.mode == PackingMode::Supervisor || catalog.shard_processes(&shard.name) == 0
}

fn ensure_zero_impact(
    catalog: &Catalog,
    shard: &SymbolShard,
    allow_restart: bool,
) -> Result<(), ApiError> {
    if allow_restart || zero_impact(catalog, shard) {
        return Ok(());
    }
    Err(ApiError::conflict(
        "restart_required",
        format!(
            "shard {} uses containers packing and already runs {} process(es); adding a container changes the StatefulSet pod template and recreates every pod, restarting every engine one voter at a time. Use a supervisor-mode shard, an empty shard, or set allowRestart=true.",
            shard.name,
            catalog.shard_processes(&shard.name)
        ),
    ))
}

fn allocate_slot(catalog: &Catalog, shard: &SymbolShard) -> Result<u16, ApiError> {
    let used: BTreeSet<u16> = catalog
        .shard_deployments(&shard.name)
        .iter()
        .map(|deployment| deployment.spec.placement.slot)
        .collect();
    (0..shard.spec.packing.max_processes_per_pod)
        .find(|slot| !used.contains(slot))
        .ok_or_else(|| {
            ApiError::conflict(
                "shard_full",
                format!("shard {} has no free slot", shard.name),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AssetClass, AssetId, FeeAssetPolicy, MarketDataService, MarketDataServiceSpec,
        MarketDataTransport, MarketDataTransportMode, StpMode, TradingSymbolSpec,
    };
    use crate::store::demo_catalog;

    fn symbol(name: &str, id: u32) -> TradingSymbol {
        TradingSymbol {
            name: name.to_string(),
            namespace: String::new(),
            spec: TradingSymbolSpec {
                symbol_id: id,
                base: AssetId {
                    code: "USD".to_string(),
                    class: AssetClass::Fiat,
                    decimals: 2,
                },
                quote: AssetId {
                    code: "JPY".to_string(),
                    class: AssetClass::Fiat,
                    decimals: 0,
                },
                price_decimals: 3,
                price_tick: "0.001".to_string(),
                base_lot: "0.01".to_string(),
                fee_asset_policy: FeeAssetPolicy::Received,
                stp: StpMode::Off,
                owner: "test".to_string(),
                generation: 1,

                market_hours: None,
            },
            status: Default::default(),
        }
    }

    fn request(
        name: &str,
        id: u32,
        shard: Option<&str>,
        cell: Option<&str>,
    ) -> CreateSymbolRequest {
        CreateSymbolRequest {
            symbol: symbol(name, id),
            shard: shard.map(str::to_string),
            cell: cell.map(str::to_string),
            allow_restart: false,
            product: None,
            ledger_service: None,
            perp_ledger_service: None,
            order_systems: None,
        }
    }

    #[test]
    fn create_empty_shard_sets_reserved_phase() {
        let mut catalog = demo_catalog();
        let mut shard = catalog.shards["fx-eu-01"].clone();
        shard.name = "fx-eu-03".to_string();
        shard.spec.network.http_base_port = 21061;
        shard.status = Default::default();
        let created = create_empty_shard(&mut catalog, shard).unwrap();
        assert_eq!(created.status.phase, Phase::Reserved);
        assert_eq!(catalog.shard_processes("fx-eu-03"), 0);
        assert!(
            catalog
                .audit
                .iter()
                .any(|entry| entry.action == "create-shard" && entry.target == "fx-eu-03")
        );
    }

    #[test]
    fn create_empty_shard_ignores_preexisting_unrelated_validation_errors() {
        let mut catalog = demo_catalog();
        // An unrelated shard is already invalid; reserving a new shard must
        // still be allowed because the candidate introduces no new issues.
        catalog.shards.get_mut("fx-eu-02").unwrap().spec.replicas = 1;
        assert!(
            validate_catalog(&catalog)
                .errors
                .iter()
                .any(|issue| issue.object == "fx-eu-02")
        );
        let mut shard = catalog.shards["fx-eu-01"].clone();
        shard.name = "fx-eu-03".to_string();
        shard.spec.network.http_base_port = 21061;
        shard.status = Default::default();
        let created = create_empty_shard(&mut catalog, shard).unwrap();
        assert_eq!(created.name, "fx-eu-03");

        // A new candidate error (port collision with fx-eu-02) is still rejected.
        let mut colliding = catalog.shards["fx-eu-01"].clone();
        colliding.name = "fx-eu-04".to_string();
        colliding.spec.replicas = 1;
        colliding.spec.network.http_base_port = 21161;
        colliding.status = Default::default();
        let error = create_empty_shard(&mut catalog, colliding).unwrap_err();
        assert_eq!(error.code, "validation_failed");
        assert!(!error.issues.is_empty());
    }

    fn product_catalog() -> Catalog {
        let mut catalog = demo_catalog();
        for (name, port) in [("me-solusdt", 21501_u16), ("me-ethperp", 21601)] {
            let mut shard = catalog.shards["me-btcusdt"].clone();
            shard.name = name.to_string();
            shard.spec.network.http_base_port = port;
            shard.status = Default::default();
            catalog.shards.insert(name.to_string(), shard);
        }
        let ledger: crate::model::LedgerService = serde_json::from_value(serde_json::json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:test",
                "replicas": 3,
                "apiPort": 7100,
                "storage": { "className": "local-path", "size": "1Gi" },
                "targets": [{
                    "target": 1,
                    "engineAddr": "me-btcusdt-leader.match-eu-1.svc.cluster.local:21001",
                    "engineId": 0
                }]
            }
        }))
        .unwrap();
        catalog.ledger_services.insert(ledger.name.clone(), ledger);
        let perp: crate::model::PerpLedgerService = serde_json::from_value(serde_json::json!({
            "name": "perp-multi",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-perp-ledger:test",
                "replicas": 3,
                "apiPort": 7200,
                "storage": { "className": "local-path", "size": "1Gi" },
                "spotLedger": "ledger-ha",
                "markNatsSubjectPrefix": "md.eu-1.perp",
                "markets": [{
                    "symbol": "btcusdt",
                    "target": 1,
                    "instrument": 1,
                    "mark": { "venues": ["binance", "bybit", "gate"] }
                }],
                "workers": {
                    "mark": true,
                    "funding": true,
                    "liquidator": true,
                    "resources": {
                        "requests": { "cpu": "10m", "memory": "16Mi" },
                        "limits": { "cpu": "250m", "memory": "128Mi" }
                    }
                },
                "resources": {
                    "requests": { "cpu": "100m", "memory": "128Mi" },
                    "limits": { "cpu": "500m", "memory": "512Mi" }
                }
            }
        }))
        .unwrap();
        catalog.perp_ledger_services.insert(perp.name.clone(), perp);
        let market_data = MarketDataService {
            name: "fx-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "btcusdt".to_string(),
                    symbols: vec!["btcusdt".to_string()],
                    stream_base: 2001,
                    channel: None,
                }],
                image: "matchengine-marketdata:test".to_string(),
                release: Default::default(),
                replicas: 1,
                transport: MarketDataTransport {
                    mode: MarketDataTransportMode::Nats,
                    nats_url: Some("nats://nats.match-eu-1.svc.cluster.local:4222".to_string()),
                    ..MarketDataTransport::default()
                },
                websocket: crate::model::MarketDataWebSocket {
                    port: 8081,
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog
            .market_data_services
            .insert(market_data.name.clone(), market_data);
        let desk: crate::model::OrderSystem = serde_json::from_value(serde_json::json!({
            "name": "desk",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-order-system:test",
                "port": 24300,
                "replicas": 1,
                "shards": [{ "name": "users-0", "userIdMin": 0, "userIdMax": 999 }],
                "targets": [{
                    "product": "spot",
                    "label": "BTC/USDT",
                    "symbol": "btcusdt",
                    "ledgerAddr": "ledger-ha.match-eu-1.svc.cluster.local:7100",
                    "ledgerTarget": 1
                }]
            }
        }))
        .unwrap();
        catalog.order_systems.insert(desk.name.clone(), desk);
        assert!(
            validate_catalog(&catalog).is_ok(),
            "{:?}",
            validate_catalog(&catalog)
        );
        catalog
    }

    #[test]
    fn place_symbol_product_spot_binds_feed_ledger_and_order_target() {
        let mut catalog = product_catalog();
        let mut request = request("solusdt", 90, Some("me-solusdt"), None);
        request.product = Some(SymbolProduct::Spot);
        let placement = place_symbol(&mut catalog, request).unwrap();
        assert_eq!(placement.product, Some(SymbolProduct::Spot));
        assert_eq!(placement.ledger_service.as_deref(), Some("ledger-ha"));
        assert_eq!(placement.ledger_target, Some(2));
        assert_eq!(placement.order_systems, vec!["desk".to_string()]);

        let ledger = &catalog.ledger_services["ledger-ha"];
        let target = ledger.spec.targets.last().unwrap();
        assert_eq!(target.target, 2);
        assert_eq!(
            target.engine_addr,
            "me-solusdt-leader.match-eu-1.svc.cluster.local:21501"
        );
        let desk = &catalog.order_systems["desk"];
        let target = desk
            .spec
            .targets
            .iter()
            .find(|target| target.symbol == "solusdt")
            .expect("spot order target");
        assert_eq!(target.product, OrderSystemProduct::Spot);
        assert_eq!(
            target.ledger_addr.as_deref(),
            Some("ledger-ha.match-eu-1.svc.cluster.local:7100")
        );
        assert_eq!(target.ledger_target, Some(2));
        let market_data = &catalog.market_data_services["fx-marketdata"];
        assert!(
            market_data
                .spec
                .symbol_names()
                .iter()
                .any(|name| name == "solusdt")
        );
        let rendered = crate::render::render_ledger_service(&catalog, "ledger-ha", None).unwrap();
        assert!(rendered.iter().any(|object| {
            object["kind"] == "Deployment"
                && object["metadata"]["name"] == "ledger-ha-ingestor-2"
                && object["spec"]["template"]["spec"]["containers"][0]["args"]
                    .to_string()
                    .contains("me-solusdt-leader")
        }));
    }

    #[test]
    fn place_symbol_product_perpetual_renders_mark_funding_and_liquidator() {
        let mut catalog = product_catalog();
        let mut eth = symbol("ethusdt-perp", 91);
        eth.spec.base = AssetId {
            code: "ETH".to_string(),
            class: AssetClass::Crypto,
            decimals: 8,
        };
        eth.spec.quote = AssetId {
            code: "USDT".to_string(),
            class: AssetClass::Stablecoin,
            decimals: 6,
        };
        let mut request = request("ethusdt-perp", 91, Some("me-ethperp"), None);
        request.symbol = eth;
        request.product = Some(SymbolProduct::Perpetual);
        let placement = place_symbol(&mut catalog, request).unwrap();
        assert_eq!(placement.product, Some(SymbolProduct::Perpetual));
        assert_eq!(placement.perp_ledger_service.as_deref(), Some("perp-multi"));
        assert_eq!(placement.perp_target, Some(2));
        assert_eq!(placement.perp_instrument, Some(2));

        let perp = &catalog.perp_ledger_services["perp-multi"];
        assert_eq!(perp.spec.markets.len(), 2);
        let market = &perp.spec.markets[1];
        assert_eq!(market.symbol, "ethusdt-perp");
        assert_eq!((market.target, market.instrument), (2, 2));
        let mark_url = "http://perp-multi-mark-2.match-eu-1.svc.cluster.local:7300";
        let market_data = &catalog.market_data_services["fx-marketdata"];
        let mark = market_data
            .spec
            .mark_sources
            .iter()
            .find(|source| source.symbol == "ethusdt-perp")
            .expect("mark source");
        assert_eq!(mark.instrument, 2);
        assert_eq!(mark.url, mark_url);
        assert_eq!(mark.nats_subject.as_deref(), Some("md.eu-1.perp.mark.2"));
        let desk = &catalog.order_systems["desk"];
        let target = desk
            .spec
            .targets
            .iter()
            .find(|target| target.symbol == "ethusdt-perp")
            .expect("perp order target");
        assert_eq!(target.product, OrderSystemProduct::Perpetual);
        assert_eq!(target.perp_target, Some(2));
        assert_eq!(target.perp_instrument, Some(2));
        assert_eq!(target.perp_mark_addr.as_deref(), Some(mark_url));

        let objects =
            crate::render::render_perp_ledger_service(&catalog, "perp-multi", None).unwrap();
        let mark_deployment = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment" && object["metadata"]["name"] == "perp-multi-mark-2"
            })
            .expect("operator-rendered mark Deployment");
        let args: Vec<&str> = mark_deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        for expected in ["ETHUSDT", "ETH_USDT", "binance,bybit,gate", "md.eu-1.perp"] {
            assert!(args.contains(&expected), "{args:?}");
        }
        for role in ["funding", "liquidator"] {
            let name = crate::model::perp_worker_name("perp-multi", role, 2);
            assert!(
                objects.iter().any(|object| {
                    object["kind"] == "Deployment" && object["metadata"]["name"] == name
                }),
                "missing {name}"
            );
        }
        assert!(objects.iter().any(|object| {
            object["kind"] == "Service" && object["metadata"]["name"] == "perp-multi-mark-2"
        }));
    }

    #[test]
    fn product_placement_requires_a_supported_shard() {
        let mut catalog = product_catalog();
        let mut request = request("usdjpy", 92, Some("fx-eu-02"), None);
        request.product = Some(SymbolProduct::Spot);
        let error = place_symbol(&mut catalog, request).unwrap_err();
        assert_eq!(error.code, "product_requires_supported_shard");
    }

    #[test]
    fn product_placement_supports_packed_supervisor_spot_shards() {
        let mut catalog = product_catalog();
        let shard = catalog.shards.get_mut("fx-eu-02").expect("reserved shard");
        shard.spec.packing.mode = PackingMode::Supervisor;
        shard.spec.packing.max_processes_per_pod = 4;
        shard.spec.packing.resources_sized_for_aggregate = true;
        let mut request = request("supervisorfx", 93, Some("fx-eu-02"), None);
        request.product = Some(SymbolProduct::Spot);
        let placement = place_symbol(&mut catalog, request).unwrap();
        assert_eq!(placement.slot, 0);
        assert_eq!(placement.http_port, 21041);
        let target = catalog.ledger_services["ledger-ha"]
            .spec
            .targets
            .iter()
            .find(|target| target.target == placement.ledger_target.unwrap())
            .expect("spot ledger target");
        assert_eq!(
            target.engine_addr,
            "fx-eu-02-slot-0.match-eu-1.svc.cluster.local:21041"
        );
        let objects = crate::render::render_order_system(&catalog, "desk", None).unwrap();
        let config = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["metadata"]["name"] == "desk-config"
            })
            .and_then(|object| object["data"]["targets.json"].as_str())
            .expect("order targets config");
        let config: serde_json::Value = serde_json::from_str(config).unwrap();
        let target = config["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["id"] == "supervisorfx")
            .expect("supervisorfx target");
        assert_eq!(
            target["engine"],
            "http://fx-eu-02-slot-0.match-eu-1.svc.cluster.local:21041"
        );
        let rendered =
            crate::render::render_shard(&catalog, "fx-eu-02", &Default::default()).unwrap();
        let processes: serde_json::Value = serde_json::from_str(
            rendered
                .iter()
                .find(|object| object["kind"] == "ConfigMap")
                .expect("shard config")["data"]["processes.json"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(processes["processes"][0]["name"], "supervisorfx");
    }

    #[test]
    fn product_placement_supports_packed_supervisor_perpetual_shards() {
        let mut catalog = product_catalog();
        let shard = catalog.shards.get_mut("fx-eu-02").expect("reserved shard");
        shard.spec.packing.mode = PackingMode::Supervisor;
        shard.spec.packing.max_processes_per_pod = 4;
        shard.spec.packing.resources_sized_for_aggregate = true;
        let mut eth = symbol("supervisoreth", 94);
        eth.spec.base = AssetId {
            code: "ETH".to_string(),
            class: AssetClass::Crypto,
            decimals: 8,
        };
        eth.spec.quote = AssetId {
            code: "USDT".to_string(),
            class: AssetClass::Stablecoin,
            decimals: 6,
        };
        let mut request = request("supervisoreth", 94, Some("fx-eu-02"), None);
        request.symbol = eth;
        request.product = Some(SymbolProduct::Perpetual);
        let placement = place_symbol(&mut catalog, request).unwrap();
        assert_eq!(placement.slot, 0);
        assert_eq!(placement.http_port, 21041);
        assert_eq!(placement.perp_target, Some(2));
        assert_eq!(placement.perp_instrument, Some(2));
        let objects =
            crate::render::render_perp_ledger_service(&catalog, "perp-multi", None).unwrap();
        let ingestor = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment"
                    && object["metadata"]["name"] == "perp-multi-ingestor"
            })
            .expect("perp ingestor");
        let args = ingestor["spec"]["template"]["spec"]["containers"][0]["args"].to_string();
        assert!(
            args.contains("2=fx-eu-02-slot-0.match-eu-1.svc.cluster.local:21041=2=2"),
            "{args}"
        );
    }

    #[test]
    fn place_symbol_attaches_it_to_cell_market_data_services() {
        let mut catalog = demo_catalog();
        let nats = MarketDataService {
            name: "fx-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "eurusd".to_string(),
                    symbols: vec!["eurusd".to_string()],
                    stream_base: 2001,
                    channel: None,
                }],
                image: "matchengine-marketdata:test".to_string(),
                release: Default::default(),
                replicas: 1,
                transport: MarketDataTransport {
                    mode: MarketDataTransportMode::Nats,
                    nats_url: Some("nats://nats.match-eu-1.svc.cluster.local:4222".to_string()),
                    ..MarketDataTransport::default()
                },
                websocket: crate::model::MarketDataWebSocket {
                    port: 8081,
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        let multicast = MarketDataService {
            name: "global-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "fx-eu-01-eurusd".to_string(),
                    symbols: vec!["eurusd".to_string()],
                    stream_base: 2001,
                    channel: Some("aeron:udp?endpoint=239.1.2.63:24021|ttl=1".to_string()),
                }],
                image: "matchengine-marketdata:test".to_string(),
                release: Default::default(),
                replicas: 1,
                transport: MarketDataTransport::default(),
                websocket: crate::model::MarketDataWebSocket {
                    port: 8082,
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        let paused = MarketDataService {
            name: "paused-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                paused: true,
                websocket: crate::model::MarketDataWebSocket {
                    port: 8090,
                    ..Default::default()
                },
                ..multicast.spec.clone()
            },
            status: Default::default(),
        };
        let simple = MarketDataService {
            name: "simple-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                symbols: vec!["gbpusd".to_string()],
                feed_groups: Vec::new(),
                websocket: crate::model::MarketDataWebSocket {
                    port: 8091,
                    ..Default::default()
                },
                ..nats.spec.clone()
            },
            status: Default::default(),
        };
        catalog.market_data_services.insert(nats.name.clone(), nats);
        catalog
            .market_data_services
            .insert(multicast.name.clone(), multicast);
        catalog
            .market_data_services
            .insert(paused.name.clone(), paused);
        catalog
            .market_data_services
            .insert(simple.name.clone(), simple);

        place_symbol(&mut catalog, request("nzdchf", 90, Some("fx-eu-02"), None)).unwrap();

        // NATS: one group per symbol, group name is the symbol.
        let nats = &catalog.market_data_services["fx-marketdata"];
        let group = nats
            .spec
            .feed_groups
            .iter()
            .find(|group| group.name == "nzdchf")
            .expect("NATS service gained a group for the new symbol");
        assert_eq!(group.symbols, vec!["nzdchf".to_string()]);
        assert!(group.stream_base >= 2001);

        // A simple `symbols` service is expanded into one NATS group per
        // symbol, so its existing symbols survive the new attachment.
        let simple = &catalog.market_data_services["simple-marketdata"];
        assert!(simple.spec.symbols.is_empty());
        let names = simple.spec.symbol_names();
        assert!(names.contains(&"gbpusd".to_string()), "{names:?}");
        assert!(names.contains(&"nzdchf".to_string()), "{names:?}");
        let groups = simple.spec.effective_feed_groups();
        assert_eq!(groups.len(), 2, "{groups:?}");
        for group in &groups {
            assert_eq!(group.symbols.len(), 1, "{group:?}");
        }
        let grouped: Vec<&str> = groups
            .iter()
            .flat_map(|group| group.symbols.iter().map(String::as_str))
            .collect();
        assert!(grouped.contains(&"gbpusd"));
        assert!(grouped.contains(&"nzdchf"));

        // Multicast: one group per (shard, symbol) on the shard's channel.
        let global = &catalog.market_data_services["global-marketdata"];
        let group = global
            .spec
            .feed_groups
            .iter()
            .find(|group| group.name == "fx-eu-02-nzdchf")
            .expect("global service gained a shard-scoped group");
        assert_eq!(group.symbols, vec!["nzdchf".to_string()]);
        assert_eq!(
            group.channel.as_deref(),
            Some("aeron:udp?endpoint=239.1.2.63:24021|ttl=1")
        );

        // A paused service is deliberately left alone.
        let paused = &catalog.market_data_services["paused-marketdata"];
        assert!(
            !paused
                .spec
                .symbol_names()
                .iter()
                .any(|name| name == "nzdchf")
        );
    }

    #[test]
    fn place_symbol_uses_the_first_free_slot() {
        let mut catalog = demo_catalog();
        let placement =
            place_symbol(&mut catalog, request("usdjpy", 10, Some("fx-eu-02"), None)).unwrap();
        assert_eq!(placement.shard, "fx-eu-02");
        assert_eq!(placement.slot, 0);
        assert_eq!(placement.http_port, 21041);
        assert_eq!(placement.deployment.name, "usdjpy-g1");
        assert_eq!(placement.route.spec.active_deployment_ref, "usdjpy-g1");
        assert_eq!(catalog.shards["fx-eu-02"].status.phase, Phase::Pending);
        assert_eq!(catalog.shard_processes("fx-eu-02"), 1);
    }

    #[test]
    fn second_symbol_uses_the_next_slot() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-02")
            .unwrap()
            .spec
            .packing
            .mode = PackingMode::Supervisor;
        place_symbol(&mut catalog, request("usdjpy", 10, Some("fx-eu-02"), None)).unwrap();
        let placement =
            place_symbol(&mut catalog, request("audusd", 11, Some("fx-eu-02"), None)).unwrap();
        assert_eq!(placement.slot, 1);
        assert_eq!(placement.http_port, 21042);
    }

    #[test]
    fn containers_shard_requires_opt_in_to_restart_existing_engines() {
        let mut catalog = demo_catalog();
        let error =
            place_symbol(&mut catalog, request("usdjpy", 10, Some("fx-eu-01"), None)).unwrap_err();
        assert_eq!(error.code, "restart_required");
        assert!(error.message.contains("recreates every pod"));

        let mut allowed = request("usdjpy", 10, Some("fx-eu-01"), None);
        allowed.allow_restart = true;
        let placement = place_symbol(&mut catalog, allowed).unwrap();
        assert_eq!(placement.slot, 2);
        assert_eq!(placement.http_port, 21003);
    }

    #[test]
    fn supervisor_shard_adds_without_a_restart() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-02")
            .unwrap()
            .spec
            .packing
            .mode = PackingMode::Supervisor;
        let first =
            place_symbol(&mut catalog, request("usdjpy", 10, Some("fx-eu-02"), None)).unwrap();
        assert_eq!(first.slot, 0);
        let second =
            place_symbol(&mut catalog, request("audusd", 11, Some("fx-eu-02"), None)).unwrap();
        assert_eq!(second.slot, 1);
    }

    #[test]
    fn full_shard_is_rejected() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-02")
            .unwrap()
            .spec
            .packing
            .mode = PackingMode::Supervisor;
        for index in 0..4 {
            place_symbol(
                &mut catalog,
                request(&format!("sym{index}"), 10 + index, Some("fx-eu-02"), None),
            )
            .unwrap();
        }
        let error =
            place_symbol(&mut catalog, request("sym9", 20, Some("fx-eu-02"), None)).unwrap_err();
        assert_eq!(error.code, "shard_full");
    }

    #[test]
    fn auto_placement_uses_a_zero_impact_shard() {
        let mut catalog = demo_catalog();
        let placement =
            place_symbol(&mut catalog, request("usdjpy", 10, None, Some("eu-1"))).unwrap();
        // fx-eu-01 is a non-empty containers shard (would restart engines), me-btcusdt is full;
        // the empty fx-eu-02 shard is the safe choice.
        assert_eq!(placement.shard, "fx-eu-02");
        assert_eq!(placement.slot, 0);
        assert_eq!(placement.http_port, 21041);
    }

    #[test]
    fn auto_placement_can_opt_in_to_restarting_an_old_shard() {
        let mut catalog = demo_catalog();
        let mut request = request("usdjpy", 10, None, Some("eu-1"));
        request.allow_restart = true;
        let placement = place_symbol(&mut catalog, request).unwrap();
        assert_eq!(placement.shard, "fx-eu-01");
        assert_eq!(placement.slot, 2);
        assert_eq!(placement.http_port, 21003);
    }

    #[test]
    fn duplicate_symbol_and_id_are_rejected() {
        let mut catalog = demo_catalog();
        let error =
            place_symbol(&mut catalog, request("eurusd", 10, Some("fx-eu-02"), None)).unwrap_err();
        assert_eq!(error.code, "symbol_exists");
        let error =
            place_symbol(&mut catalog, request("usdjpy", 1, Some("fx-eu-02"), None)).unwrap_err();
        assert_eq!(error.code, "symbol_id_exists");
    }

    #[test]
    fn migrate_creates_a_shadow_without_moving_the_route() {
        let mut catalog = demo_catalog();
        let plan = migrate_symbol(&mut catalog, "eurusd", "fx-eu-02", false).unwrap();
        assert_eq!(plan.source_shard, "fx-eu-01");
        assert_eq!(plan.target_shard, "fx-eu-02");
        assert_eq!(plan.target_slot, 0);
        assert_eq!(plan.target_http_port, 21041);
        assert_eq!(plan.target_voters.len(), 4);
        let shadow = &catalog.deployments["eurusd-shadow"];
        assert_eq!(shadow.spec.shard_ref, "fx-eu-02");
        assert_eq!(shadow.spec.placement.slot, 0);
        assert_eq!(shadow.spec.desired_state, DeploymentState::Shadow);
        assert_eq!(shadow.spec.raft_id_offset, 4);
        assert_eq!(
            catalog.routes["eurusd"].spec.active_deployment_ref,
            "eurusd-g1"
        );
        assert_eq!(catalog.shard_processes("fx-eu-02"), 1);
        assert!(plan.steps.iter().any(|step| step.action == "cutover-route"));
        assert!(plan.steps.iter().any(|step| step.action == "rollback"));
    }

    #[test]
    fn migration_into_the_same_shard_is_rejected() {
        let mut catalog = demo_catalog();
        let error = migrate_symbol(&mut catalog, "eurusd", "fx-eu-01", false).unwrap_err();
        assert_eq!(error.code, "migration_same_shard");
    }

    fn supervisor_catalog() -> Catalog {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-01")
            .unwrap()
            .spec
            .packing
            .mode = PackingMode::Supervisor;
        catalog
    }

    #[test]
    fn upgrade_shard_writes_image_and_release() {
        let mut catalog = demo_catalog();
        let release = Release {
            wire_version: 7,
            snapshot_version: 11,
            mixed_version_safe: false,
        };
        let result = upgrade_shard(
            &mut catalog,
            "fx-eu-01",
            "matchengine-raft@sha256:abc".to_string(),
            release.clone(),
        )
        .unwrap();
        assert!(result.changed);
        assert_eq!(
            catalog.shards["fx-eu-01"].spec.image,
            "matchengine-raft@sha256:abc"
        );
        assert_eq!(catalog.shards["fx-eu-01"].spec.release, release);
        assert_eq!(catalog.shards["fx-eu-01"].status.phase, Phase::Pending);
    }

    #[test]
    fn upgrade_shard_is_a_noop_for_the_current_image_and_release() {
        let mut catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let result = upgrade_shard(
            &mut catalog,
            "fx-eu-01",
            shard.spec.image,
            shard.spec.release,
        )
        .unwrap();
        assert!(!result.changed);
        assert!(result.steps.is_empty());
        assert_eq!(
            result.notes[0],
            "the shard already has this image and release"
        );
        assert_eq!(catalog.shards["fx-eu-01"].status.phase, shard.status.phase);
        let audit = catalog
            .audit
            .iter()
            .find(|entry| entry.action == "upgrade-shard" && entry.target == "fx-eu-01")
            .expect("no-op upgrade audit row");
        assert!(audit.detail.contains("unchanged"), "{}", audit.detail);
        assert!(audit.diff.is_null(), "no-op must not report a catalog diff");
    }

    #[test]
    fn upgrade_shard_rejects_incompatible_release() {
        let mut catalog = demo_catalog();
        let err = upgrade_shard(
            &mut catalog,
            "fx-eu-01",
            "matchengine-raft@sha256:abc".to_string(),
            Release {
                wire_version: 8,
                snapshot_version: 12,
                mixed_version_safe: false,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "release_incompatible");
    }

    #[test]
    fn upgrade_shard_rejects_per_deployment_image_override() {
        let mut catalog = demo_catalog();
        catalog.deployments.get_mut("eurusd-g1").unwrap().spec.image =
            Some("matchengine-raft@sha256:override".to_string());
        let err = upgrade_shard(
            &mut catalog,
            "fx-eu-01",
            "matchengine-raft@sha256:abc".to_string(),
            Release::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, "deployment_image_override");
    }

    #[test]
    fn upgrade_shard_scopes_validation_to_the_target_shard() {
        let mut catalog = demo_catalog();
        // An unrelated paused/invalid option shard must not block an upgrade
        // of the healthy shard.
        catalog.shards.get_mut("fx-eu-02").unwrap().spec.replicas = 1;
        assert!(
            validate_catalog(&catalog)
                .errors
                .iter()
                .any(|issue| issue.object == "fx-eu-02")
        );
        let result = upgrade_shard(
            &mut catalog,
            "fx-eu-01",
            "matchengine-raft@sha256:abc".to_string(),
            Release::default(),
        )
        .unwrap();
        assert!(result.changed);

        // A validation error on the upgraded shard itself is still rejected.
        let mut broken = demo_catalog();
        broken.shards.get_mut("fx-eu-01").unwrap().spec.replicas = 1;
        let error = upgrade_shard(
            &mut broken,
            "fx-eu-01",
            "matchengine-raft@sha256:abc".to_string(),
            Release::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, "validation_failed");
        assert!(
            error
                .issues
                .iter()
                .any(|issue| issue.object == "fx-eu-01" && issue.code == "replicas")
        );
    }

    #[test]
    fn market_data_upgrade_scopes_validation_to_the_service() {
        let mut catalog = demo_catalog();
        let service: MarketDataService = serde_json::from_value(serde_json::json!({
            "name": "btc-marketdata",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-marketdata@sha256:abc",
                "replicas": 1,
                "feedGroups": [{
                    "name": "btc",
                    "symbols": ["btcusdt"],
                    "streamBase": 2001
                }],
                "transport": {
                    "mode": "multicast",
                    "channel": "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1"
                }
            }
        }))
        .unwrap();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        catalog.shards.get_mut("fx-eu-02").unwrap().spec.replicas = 1;
        assert!(
            validate_catalog(&catalog)
                .errors
                .iter()
                .any(|issue| issue.object == "fx-eu-02")
        );
        let result = upgrade_market_data_service(
            &mut catalog,
            "btc-marketdata",
            "matchengine-marketdata@sha256:def".to_string(),
            Release::default(),
        )
        .unwrap();
        assert!(result.changed);
        assert_eq!(
            catalog.market_data_services["btc-marketdata"].spec.image,
            "matchengine-marketdata@sha256:def"
        );
    }

    #[test]
    fn supervisor_shutdown_stops_one_child_and_retains_its_slot() {
        let mut catalog = supervisor_catalog();
        let result = shutdown_symbol(&mut catalog, "eurusd", false).unwrap();
        assert_eq!(result.mode, "supervisor");
        assert!(result.zero_impact);
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "stop-process")
        );
        assert!(
            result
                .notes
                .iter()
                .any(|note| note.contains("does not restart any other engine"))
        );
        assert_eq!(
            catalog.deployments["eurusd-g1"].spec.desired_state,
            DeploymentState::Disabled
        );
        assert_eq!(
            catalog.deployments["eurusd-g1"].status.phase,
            Phase::Disabled
        );
        assert_eq!(catalog.routes["eurusd"].spec.state, RouteState::Disabled);
        assert_eq!(catalog.routes["eurusd"].status.phase, Phase::Disabled);
        assert_eq!(catalog.symbols["eurusd"].status.phase, Phase::Disabled);
        assert_eq!(
            catalog.deployments["gbpusd-g1"].spec.desired_state,
            DeploymentState::Active
        );
        // The data directory and slot are retained: the disabled record still owns slot 0.
        assert_eq!(catalog.shard_processes("fx-eu-01"), 2);
        assert_eq!(
            catalog
                .shard_deployments("fx-eu-01")
                .iter()
                .filter(|deployment| deployment.spec.desired_state == DeploymentState::Disabled)
                .count(),
            1
        );
        let error = shutdown_symbol(&mut catalog, "eurusd", false).unwrap_err();
        assert_eq!(error.code, "already_disabled");
    }

    #[test]
    fn containers_shutdown_requires_opt_in_when_other_engines_run() {
        let mut catalog = demo_catalog();
        let error = shutdown_symbol(&mut catalog, "eurusd", false).unwrap_err();
        assert_eq!(error.code, "restart_required");
        assert_eq!(
            catalog.deployments["eurusd-g1"].spec.desired_state,
            DeploymentState::Active
        );

        let result = shutdown_symbol(&mut catalog, "eurusd", true).unwrap();
        assert_eq!(result.mode, "containers");
        assert!(!result.zero_impact);
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "rolling-remove")
        );
        assert_eq!(
            catalog.deployments["gbpusd-g1"].spec.desired_state,
            DeploymentState::Active
        );
    }

    #[test]
    fn containers_shutdown_of_the_last_active_engine_is_zero_impact() {
        let mut catalog = demo_catalog();
        shutdown_symbol(&mut catalog, "eurusd", true).unwrap();
        let result = shutdown_symbol(&mut catalog, "gbpusd", false).unwrap();
        assert_eq!(result.mode, "containers");
        assert!(result.zero_impact);
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "remove-workload")
        );
        assert!(result.steps.iter().any(|step| step.action == "retain-data"));
    }

    #[test]
    fn dedicated_shutdown_is_zero_impact() {
        let mut catalog = demo_catalog();
        let result = shutdown_symbol(&mut catalog, "btcusdt", false).unwrap();
        assert_eq!(result.mode, "containers");
        assert!(result.zero_impact);
        assert_eq!(
            catalog.deployments["btcusdt-g1"].spec.desired_state,
            DeploymentState::Disabled
        );
    }

    #[test]
    fn shutdown_unknown_symbol_is_not_found() {
        let mut catalog = demo_catalog();
        let error = shutdown_symbol(&mut catalog, "nope", false).unwrap_err();
        assert_eq!(error.code, "symbol_not_found");
        assert_eq!(error.status, axum::http::StatusCode::NOT_FOUND);
    }

    #[test]
    fn supervisor_start_reuses_the_retained_slot() {
        let mut catalog = supervisor_catalog();
        shutdown_symbol(&mut catalog, "eurusd", false).unwrap();
        let result = start_symbol(&mut catalog, "eurusd", false).unwrap();
        assert_eq!(result.mode, "supervisor");
        assert!(result.zero_impact);
        for action in ["resume-route", "start-process", "recover", "verify-ready"] {
            assert!(
                result.steps.iter().any(|step| step.action == action),
                "missing {action}: {:?}",
                result
                    .steps
                    .iter()
                    .map(|step| step.action.as_str())
                    .collect::<Vec<_>>()
            );
        }
        assert!(
            result
                .notes
                .iter()
                .any(|note| note.contains("does not restart any other engine"))
        );
        let deployment = &catalog.deployments["eurusd-g1"];
        assert_eq!(deployment.spec.desired_state, DeploymentState::Active);
        assert_eq!(deployment.spec.placement.slot, 0);
        assert_eq!(deployment.spec.placement.http_port, 21001);
        assert_eq!(deployment.status.phase, Phase::Pending);
        assert!(!deployment.status.ready);
        assert_eq!(catalog.routes["eurusd"].spec.state, RouteState::Active);
        assert_eq!(catalog.routes["eurusd"].status.phase, Phase::Pending);
        assert_eq!(catalog.symbols["eurusd"].status.phase, Phase::Pending);
        assert_eq!(catalog.shard_processes("fx-eu-01"), 2);
        let error = start_symbol(&mut catalog, "eurusd", false).unwrap_err();
        assert_eq!(error.code, "already_active");
    }

    #[test]
    fn containers_start_requires_opt_in_when_other_engines_run() {
        let mut catalog = demo_catalog();
        shutdown_symbol(&mut catalog, "eurusd", true).unwrap();
        let error = start_symbol(&mut catalog, "eurusd", false).unwrap_err();
        assert_eq!(error.code, "restart_required");
        assert_eq!(
            catalog.deployments["eurusd-g1"].spec.desired_state,
            DeploymentState::Disabled
        );

        let result = start_symbol(&mut catalog, "eurusd", true).unwrap();
        assert_eq!(result.mode, "containers");
        assert!(!result.zero_impact);
        assert!(result.steps.iter().any(|step| step.action == "rolling-add"));
        assert_eq!(
            catalog.deployments["eurusd-g1"].spec.desired_state,
            DeploymentState::Active
        );
        assert_eq!(
            catalog.deployments["gbpusd-g1"].spec.desired_state,
            DeploymentState::Active
        );
    }

    #[test]
    fn containers_start_of_the_only_engine_is_zero_impact() {
        let mut catalog = demo_catalog();
        shutdown_symbol(&mut catalog, "eurusd", true).unwrap();
        shutdown_symbol(&mut catalog, "gbpusd", false).unwrap();
        let result = start_symbol(&mut catalog, "eurusd", false).unwrap();
        assert_eq!(result.mode, "containers");
        assert!(result.zero_impact);
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "materialize-workload")
        );
        assert_eq!(catalog.deployments["eurusd-g1"].spec.placement.slot, 0);
        assert_eq!(
            catalog.deployments["gbpusd-g1"].spec.desired_state,
            DeploymentState::Disabled
        );
    }

    #[test]
    fn start_unknown_symbol_is_not_found() {
        let mut catalog = demo_catalog();
        let error = start_symbol(&mut catalog, "nope", false).unwrap_err();
        assert_eq!(error.code, "symbol_not_found");
    }

    #[test]
    fn drop_reserved_supervisor_shard_removes_only_its_catalog_record() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-02")
            .unwrap()
            .spec
            .packing
            .mode = PackingMode::Supervisor;
        for retain in [true, false] {
            let mut candidate = catalog.clone();
            let result = drop_shard(&mut candidate, "fx-eu-02", retain).unwrap();
            assert_eq!(result.mode, "reserved");
            assert!(result.zero_impact);
            assert!(result.removed_deployments.is_empty());
            assert!(
                result.pvcs.is_empty(),
                "never-materialized shard must not report PVCs"
            );
            assert!(
                result
                    .steps
                    .iter()
                    .any(|step| step.action == "remove-catalog")
            );
            assert!(
                !result.steps.iter().any(|step| matches!(
                    step.action.as_str(),
                    "keep-storage" | "delete-storage" | "prune-workload"
                )),
                "reserved drop must not emit workload/storage retention steps: {:?}",
                result.steps
            );
            assert!(
                result
                    .notes
                    .iter()
                    .any(|note| note.contains("no StatefulSet, pods or PVCs"))
            );
            assert!(!candidate.shards.contains_key("fx-eu-02"));
            assert!(candidate.shards.contains_key("fx-eu-01"));
            assert!(candidate.deployments.contains_key("eurusd-g1"));
            assert!(
                candidate
                    .audit
                    .iter()
                    .any(|entry| entry.action == "drop-shard" && entry.target == "fx-eu-02")
            );
        }
    }

    #[test]
    fn supervisor_last_child_stop_and_start_rematerializes_the_workload() {
        let mut catalog = supervisor_catalog();
        let stopped = shutdown_symbol(&mut catalog, "eurusd", false).unwrap();
        assert!(
            stopped
                .steps
                .iter()
                .any(|step| step.action == "stop-process")
        );
        assert!(
            !stopped
                .steps
                .iter()
                .any(|step| step.action == "remove-workload"),
            "other supervisor children still need the workload"
        );
        let last = shutdown_symbol(&mut catalog, "gbpusd", false).unwrap();
        assert!(
            last.steps
                .iter()
                .any(|step| step.action == "remove-workload"),
            "stopping the last supervisor child prunes the workload: {:?}",
            last.steps
        );

        let started = start_symbol(&mut catalog, "eurusd", false).unwrap();
        assert!(started.zero_impact);
        assert!(
            started
                .steps
                .iter()
                .any(|step| step.action == "materialize-workload"),
            "starting the first supervisor child must materialize the StatefulSet: {:?}",
            started.steps
        );
        assert!(
            started
                .steps
                .iter()
                .any(|step| step.action == "start-process")
        );
    }

    #[test]
    fn drop_shard_detaches_dropped_symbols_from_dependents() {
        let mut catalog = supervisor_catalog();
        shutdown_symbol(&mut catalog, "eurusd", false).unwrap();
        shutdown_symbol(&mut catalog, "gbpusd", false).unwrap();
        let market_data = MarketDataService {
            name: "global-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "fx-feed".to_string(),
                    symbols: vec![
                        "eurusd".to_string(),
                        "gbpusd".to_string(),
                        "btcusdt".to_string(),
                    ],
                    stream_base: 2001,
                    channel: None,
                }],
                image: "matchengine-marketdata:test".to_string(),
                release: Default::default(),
                replicas: 1,
                transport: MarketDataTransport {
                    mode: MarketDataTransportMode::Nats,
                    nats_url: Some("nats://nats.match-eu-1.svc.cluster.local:4222".to_string()),
                    ..MarketDataTransport::default()
                },
                websocket: crate::model::MarketDataWebSocket {
                    port: 8081,
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog
            .market_data_services
            .insert(market_data.name.clone(), market_data);
        let orders: crate::model::OrderSystem = serde_json::from_value(serde_json::json!({
            "name": "orders",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-order-system:test",
                "targets": [
                    { "symbol": "eurusd" },
                    { "symbol": "btcusdt" }
                ]
            }
        }))
        .unwrap();
        catalog.order_systems.insert(orders.name.clone(), orders);
        let result = drop_shard(&mut catalog, "fx-eu-01", true).unwrap();
        let service = &catalog.market_data_services["global-marketdata"];
        assert!(service.spec.symbols.is_empty());
        assert_eq!(service.spec.feed_groups.len(), 1);
        assert_eq!(
            service.spec.feed_groups[0].symbols,
            vec!["btcusdt".to_string()]
        );
        let orders = &catalog.order_systems["orders"];
        assert_eq!(orders.spec.targets.len(), 1);
        assert_eq!(orders.spec.targets[0].symbol, "btcusdt");
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "detach-market-data")
        );
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "detach-order-systems")
        );
    }

    #[test]
    fn drop_shard_requires_every_engine_to_be_disabled() {
        let mut catalog = demo_catalog();
        let error = drop_shard(&mut catalog, "fx-eu-01", true).unwrap_err();
        assert_eq!(error.code, "shard_not_idle");
        assert!(error.message.contains("eurusd"));
        assert!(catalog.shards.contains_key("fx-eu-01"));
    }

    #[test]
    fn drop_supervisor_shard_retains_pvcs_and_removes_dependents() {
        let mut catalog = supervisor_catalog();
        shutdown_symbol(&mut catalog, "eurusd", false).unwrap();
        shutdown_symbol(&mut catalog, "gbpusd", false).unwrap();
        let result = drop_shard(&mut catalog, "fx-eu-01", true).unwrap();
        assert_eq!(result.mode, "supervisor");
        assert!(result.retain_storage);
        assert_eq!(
            result.removed_deployments,
            vec!["eurusd-g1".to_string(), "gbpusd-g1".to_string()]
        );
        assert_eq!(
            result.pvcs,
            vec![
                "data-fx-eu-01-0".to_string(),
                "data-fx-eu-01-1".to_string(),
                "data-fx-eu-01-2".to_string(),
                "data-fx-eu-01-3".to_string()
            ]
        );
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "prune-workload")
        );
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "keep-storage")
        );
        assert!(
            result
                .notes
                .iter()
                .any(|note| note.contains("re-create it with the same name"))
        );
        assert!(!catalog.shards.contains_key("fx-eu-01"));
        assert!(!catalog.deployments.contains_key("eurusd-g1"));
        assert!(!catalog.deployments.contains_key("gbpusd-g1"));
        assert!(!catalog.routes.contains_key("eurusd"));
        assert!(!catalog.routes.contains_key("gbpusd"));
        assert!(!catalog.symbols.contains_key("eurusd"));
        assert!(!catalog.symbols.contains_key("gbpusd"));
        assert!(catalog.symbols.contains_key("btcusdt"));
    }

    #[test]
    fn drop_shard_can_delete_storage() {
        let mut catalog = demo_catalog();
        shutdown_symbol(&mut catalog, "btcusdt", false).unwrap();
        let result = drop_shard(&mut catalog, "me-btcusdt", false).unwrap();
        assert_eq!(result.mode, "containers");
        assert!(!result.retain_storage);
        assert_eq!(result.pvcs.len(), 4);
        assert!(
            result
                .steps
                .iter()
                .any(|step| step.action == "delete-storage")
        );
        assert!(
            result
                .notes
                .iter()
                .any(|note| note.contains("PVC deletion is irreversible"))
        );
        assert!(!catalog.shards.contains_key("me-btcusdt"));
        assert!(!catalog.symbols.contains_key("btcusdt"));
    }

    fn option_close_fixture() -> Catalog {
        let mut catalog = demo_catalog();
        let spot: crate::model::LedgerService = serde_json::from_value(serde_json::json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:v1",
                "replicas": 3,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7100,
                "instancePrefix": "ledger",
                "targets": [],
                "workers": { "ingestor": false, "dispatcher": false }
            }
        }))
        .unwrap();
        catalog.ledger_services.insert(spot.name.clone(), spot);
        let shard: crate::model::SymbolShard = serde_json::from_value(serde_json::json!({
            "name": "qqq-options",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "class": "Packed",
                "image": "matchengine-raft:test",
                "replicas": 3,
                "network": { "httpBasePort": 21201 },
                "defaultProcessResources": {
                    "requests": { "cpu": "25m", "memory": "64Mi" },
                    "limits": { "cpu": "500m", "memory": "512Mi" }
                },
                "packing": {
                    "mode": "supervisor",
                    "maxProcessesPerPod": 64,
                    "resourcesSizedForAggregate": true
                }
            }
        }))
        .unwrap();
        catalog.shards.insert(shard.name.clone(), shard);
        let underlying: crate::model::OptionUnderlying =
            serde_json::from_value(serde_json::json!({
                "name": "qqq",
                "namespace": "match-eu-1",
                "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
            }))
            .unwrap();
        catalog
            .option_underlyings
            .insert(underlying.name.clone(), underlying);
        for date in ["261225", "261231"] {
            let expiry: crate::model::OptionExpiry = serde_json::from_value(serde_json::json!({
                "name": format!("qqq-{date}"),
                "namespace": "match-eu-1",
                "spec": {
                    "expiryTs": 1_798_156_800_000u64,
                    "lastTradeTs": 1_798_070_400_000u64,
                    "settlementTs": 1_798_243_200_000u64,
                    "settlementPrice": "650",
                    "minSources": 1
                }
            }))
            .unwrap();
            catalog.option_expiries.insert(expiry.name.clone(), expiry);
        }
        let static_series: crate::model::OptionSeries = serde_json::from_value(serde_json::json!({
            "name": "qqq-261225-600-c",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq", "expiry": "qqq-261225", "symbol": "qqq-600c",
                "strike": "600", "right": "call", "priceTick": "0.01", "qtyStep": "1"
            }
        }))
        .unwrap();
        let generated_series: crate::model::OptionSeries =
            serde_json::from_value(serde_json::json!({
                "name": "qqq-261231-650-c",
                "namespace": "match-eu-1",
                "spec": {
                    "underlying": "qqq", "expiry": "qqq-261231", "symbol": "qqq-261231-650-c",
                    "strike": "650", "right": "call", "priceTick": "0.01", "qtyStep": "1"
                }
            }))
            .unwrap();
        catalog
            .option_series
            .insert(static_series.name.clone(), static_series);
        catalog
            .option_series
            .insert(generated_series.name.clone(), generated_series);
        for (symbol_name, symbol_id) in [("qqq-600c", 701u32), ("qqq-261231-650-c", 600_000_000)] {
            let symbol: crate::model::TradingSymbol = serde_json::from_value(serde_json::json!({
                "name": symbol_name,
                "namespace": "match-eu-1",
                "spec": {
                    "symbolId": symbol_id,
                    "base": { "code": "QQQ", "class": "etf", "decimals": 2 },
                    "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                    "priceDecimals": 2,
                    "priceTick": "0.01",
                    "baseLot": "1",
                    "feeAssetPolicy": "quote",
                    "owner": "options-test"
                }
            }))
            .unwrap();
            catalog.symbols.insert(symbol.name.clone(), symbol);
        }
        for (symbol, deployment, slot) in [
            ("qqq-600c", "qqq-600c-q1", 0u16),
            ("qqq-261231-650-c", "qqq-261231-650-c-q1", 1u16),
        ] {
            let deployment_object: crate::model::SymbolDeployment =
                serde_json::from_value(serde_json::json!({
                    "name": deployment,
                    "namespace": "match-eu-1",
                    "spec": {
                        "symbolRef": symbol,
                        "generation": 1,
                        "shardRef": "qqq-options",
                        "placement": { "slot": slot, "httpPort": 21201 + slot },
                        "desiredState": "Active"
                    }
                }))
                .unwrap();
            catalog
                .deployments
                .insert(deployment_object.name.clone(), deployment_object);
            let route: crate::model::SymbolRoute = serde_json::from_value(serde_json::json!({
                "name": symbol,
                "namespace": "match-eu-1",
                "spec": {
                    "symbolRef": symbol,
                    "cellRef": "eu-1",
                    "activeDeploymentRef": deployment,
                    "state": "Active"
                }
            }))
            .unwrap();
            catalog.routes.insert(route.name.clone(), route);
        }
        let service: crate::model::OptionLedgerService = serde_json::from_value(serde_json::json!({
            "name": "options-test",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7400,
                "instancePrefix": "options",
                "spotLedger": "ledger-ha",
                "asset": "USD",
                "listing": {
                    "enabled": false,
                    "underlying": "qqq",
                    "placement": {
                        "shard": "qqq-options",
                        "firstContractId": 600000000,
                        "contractIdBlock": 4096
                    }
                },
                "contracts": [
                    { "contract": 1, "target": 701, "series": "qqq-261225-600-c", "engineId": 701 },
                    { "contract": 600000000, "target": 600000000, "series": "qqq-261231-650-c", "engineId": 0 }
                ]
            }
        }))
        .unwrap();
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service);
        catalog
    }

    #[test]
    fn close_option_chain_date_stages_ledger_close_and_records_retirement() {
        let mut catalog = option_close_fixture();
        let result = close_option_chain_date(
            &mut catalog,
            "options-test",
            "qqq-261231",
            "261231",
            "612.5",
        )
        .unwrap();
        assert_eq!(result.date, "261231");
        assert_eq!(result.expiries, vec!["qqq-261231".to_string()]);
        assert_eq!(result.contracts, 1);
        // The binding and engine deployment stay until the expiry worker has
        // settled the ledger contract; the route is disabled immediately so
        // no new order reaches the engine.
        assert_eq!(result.removed_bindings, 0);
        assert_eq!(result.disabled_deployments, 0);
        assert_eq!(result.disabled_routes, 1);
        assert_eq!(result.retired_dates, vec!["261231".to_string()]);
        assert!(result.changed);
        let service = &catalog.option_ledger_services["options-test"];
        assert_eq!(service.spec.contracts.len(), 2);
        assert_eq!(
            service.spec.listing.as_ref().unwrap().retired_dates,
            vec!["261231".to_string()]
        );
        assert_eq!(
            catalog.deployments["qqq-261231-650-c-q1"]
                .spec
                .desired_state,
            DeploymentState::Active
        );
        assert_eq!(
            catalog.routes["qqq-261231-650-c"].spec.state,
            RouteState::Disabled
        );
        let expiry = &catalog.option_expiries["qqq-261231"].spec;
        assert!(expiry.admin_close);
        assert_eq!(expiry.admin_close_price, "612.5");
        // Generated CRs and ledger history stay until the worker/operator finish.
        assert!(catalog.option_series.contains_key("qqq-261231-650-c"));
        assert!(catalog.symbols.contains_key("qqq-261231-650-c"));

        let replay =
            close_option_chain_date(&mut catalog, "options-test", "261231", "261231", "").unwrap();
        assert!(!replay.changed);
        assert_eq!(replay.removed_bindings, 0);
        assert_eq!(replay.disabled_deployments, 0);
        assert_eq!(replay.disabled_routes, 0);
        assert_eq!(replay.retired_dates, vec!["261231".to_string()]);

        // After the operator deletes the generated CRs the same close request
        // is still an idempotent no-op rather than a 404.
        catalog.option_expiries.remove("qqq-261231");
        catalog.option_series.remove("qqq-261231-650-c");
        catalog.symbols.remove("qqq-261231-650-c");
        catalog.deployments.remove("qqq-261231-650-c-q1");
        catalog.routes.remove("qqq-261231-650-c");
        catalog
            .option_ledger_services
            .get_mut("options-test")
            .unwrap()
            .spec
            .contracts
            .retain(|binding| binding.series != "qqq-261231-650-c");
        let unknown = close_option_chain_date(&mut catalog, "options-test", "261299", "261299", "")
            .unwrap_err();
        assert_eq!(unknown.code, "option_chain_date_not_found");
        let cleaned_replay =
            close_option_chain_date(&mut catalog, "options-test", "261231", "261231", "").unwrap();
        assert!(!cleaned_replay.changed);
        assert_eq!(cleaned_replay.contracts, 0);
        assert_eq!(cleaned_replay.retired_dates, vec!["261231".to_string()]);

        let missing_confirm =
            close_option_chain_date(&mut catalog, "options-test", "261231", "", "").unwrap_err();
        assert_eq!(missing_confirm.code, "confirmation_required");
        let invalid =
            close_option_chain_date(&mut catalog, "options-test", "next-week", "next-week", "")
                .unwrap_err();
        assert_eq!(invalid.code, "invalid_option_chain_date");
        let bad_price =
            close_option_chain_date(&mut catalog, "options-test", "261231", "261231", "-1")
                .unwrap_err();
        assert_eq!(bad_price.code, "invalid_settlement_price");
    }

    #[test]
    fn drop_keeps_a_symbol_that_still_has_a_shadow_elsewhere() {
        let mut catalog = demo_catalog();
        migrate_symbol(&mut catalog, "eurusd", "fx-eu-02", false).unwrap();
        shutdown_symbol(&mut catalog, "eurusd", false).unwrap_err();
        // The source shard is containers mode while gbpusd is still active; shut both down.
        shutdown_symbol(&mut catalog, "eurusd", true).unwrap();
        shutdown_symbol(&mut catalog, "gbpusd", false).unwrap();
        let result = drop_shard(&mut catalog, "fx-eu-01", true).unwrap();
        assert_eq!(result.removed_symbols, vec!["gbpusd".to_string()]);
        assert!(catalog.symbols.contains_key("eurusd"));
        assert!(catalog.deployments.contains_key("eurusd-shadow"));
        assert!(!catalog.routes.contains_key("eurusd"));
    }

    fn delivery_close_fixture() -> Catalog {
        let mut catalog = demo_catalog();
        let ledger: crate::model::LedgerService = serde_json::from_value(serde_json::json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:test",
                "replicas": 3
            }
        }))
        .unwrap();
        catalog.ledger_services.insert(ledger.name.clone(), ledger);
        let service: crate::model::DeliveryLedgerService =
            serde_json::from_value(serde_json::json!({
                "name": "delivery-test",
                "namespace": "match-eu-1",
                "spec": {
                    "cell": "eu-1",
                    "image": "matchengine-delivery-ledger:test",
                    "replicas": 1,
                    "storage": { "className": "local-path", "size": "1Gi" },
                    "apiPort": 7500,
                    "instancePrefix": "delivery",
                    "spotLedger": "ledger-ha",
                    "asset": "BTC",
                    "contracts": [{
                        "symbol": "btcusdt",
                        "target": 1,
                        "contract": 1,
                        "expiryTs": 1798185600000u64,
                        "displayAlias": "BTCUSD_QUARTER",
                        "mark": { "live": false, "mockIndex": "60000" }
                    }]
                }
            }))
            .unwrap();
        catalog
            .delivery_ledger_services
            .insert(service.name.clone(), service);
        catalog
    }

    #[test]
    fn close_delivery_contract_stages_admin_close_and_idempotent_history() {
        let mut catalog = delivery_close_fixture();
        let missing_confirm =
            close_delivery_contract(&mut catalog, "delivery-test", 1, "", "60500", "drill")
                .unwrap_err();
        assert_eq!(missing_confirm.code, "confirmation_required");
        let bad_price =
            close_delivery_contract(&mut catalog, "delivery-test", 1, "1", "-1", "drill")
                .unwrap_err();
        assert_eq!(bad_price.code, "invalid_settlement_price");
        let unknown =
            close_delivery_contract(&mut catalog, "delivery-test", 99, "99", "", "").unwrap_err();
        assert_eq!(unknown.code, "delivery_contract_not_found");

        let result = close_delivery_contract(
            &mut catalog,
            "delivery-test",
            1,
            "btcusdt",
            "60500",
            "drill close",
        )
        .unwrap();
        assert!(result.changed);
        assert!(result.admin_close);
        assert_eq!(result.admin_close_price, "60500");
        assert_eq!(result.symbol, "btcusdt");
        assert_eq!(result.retired_contracts, vec![1]);
        let service = &catalog.delivery_ledger_services["delivery-test"];
        assert_eq!(service.spec.contracts.len(), 1);
        assert!(service.spec.contracts[0].admin_close);
        assert_eq!(service.spec.contracts[0].admin_close_price, "60500");
        assert_eq!(service.spec.retired_contracts.len(), 1);
        assert_eq!(service.spec.retired_contracts[0].contract, 1);
        assert_eq!(service.spec.retired_contracts[0].symbol, "btcusdt");
        assert!(
            service
                .status
                .message
                .contains("administrative close requested")
        );

        let replay =
            close_delivery_contract(&mut catalog, "delivery-test", 1, "1", "60500", "replay")
                .unwrap();
        assert!(!replay.changed);
        assert_eq!(replay.retired_contracts, vec![1]);
        assert_eq!(
            catalog
                .delivery_ledger_services
                .get("delivery-test")
                .unwrap()
                .spec
                .retired_contracts
                .len(),
            1
        );

        // Once the operator removes the binding, history stays and close
        // remains idempotent.
        catalog
            .delivery_ledger_services
            .get_mut("delivery-test")
            .unwrap()
            .spec
            .contracts
            .clear();
        let retired =
            close_delivery_contract(&mut catalog, "delivery-test", 1, "1", "", "replay").unwrap();
        assert!(!retired.changed);
        assert_eq!(retired.symbol, "btcusdt");
        assert_eq!(retired.retired_contracts, vec![1]);
        assert!(
            retired
                .notes
                .iter()
                .any(|note| note.contains("already retired"))
        );
    }
}
