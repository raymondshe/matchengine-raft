//! Pure materialization of a quarterly delivery listing plan.
//!
//! `materialize` turns a planner result into the catalog objects a delivery
//! cell needs for its current and next quarter: `TradingSymbol`,
//! `SymbolDeployment`, `SymbolRoute`, the `DeliveryLedgerService.spec.contracts`
//! union and the list of retired generated symbols. It never talks to
//! Kubernetes; the operator applies the result.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use crate::delivery_plan;
use crate::delivery_plan::DeliveryPlan;
use crate::delivery_plan::PlanContext;
use crate::model::DeliveryContractSpec;
use crate::model::DeliveryLedgerService;
use crate::model::DeliveryRetiredContract;
use crate::model::DeploymentSpec;
use crate::model::DeploymentState;
use crate::model::Placement;
use crate::model::RouteSpec;
use crate::model::RouteState;
use crate::model::SymbolDeployment;
use crate::model::SymbolRoute;
use crate::model::TradingSymbol;
use crate::model::TradingSymbolSpec;
use crate::store::Catalog;

#[derive(Debug, Clone)]
pub struct DeliveryChainMaterialization {
    pub plan: DeliveryPlan,
    /// Full sorted contract union (static contracts preserved + generated
    /// contracts still pending ledger close; delisted contracts are dropped).
    pub contracts: Vec<DeliveryContractSpec>,
    /// Full sorted retirement history to persist in the service spec.
    pub retired_contracts: Vec<DeliveryRetiredContract>,
    /// Contracts currently in a retiring state (kept or just dropped).
    pub retiring_contracts: Vec<DeliveryContractSpec>,
    pub symbols: Vec<TradingSymbol>,
    pub deployments: Vec<SymbolDeployment>,
    pub routes: Vec<SymbolRoute>,
    /// Generated symbols no longer current/next; the operator drains and
    /// removes their deployment/route/symbol resources after ledger close.
    pub retired_symbols: Vec<String>,
    pub changed: bool,
}

fn service_namespace(catalog: &Catalog, service: &DeliveryLedgerService) -> String {
    if !service.namespace.is_empty() {
        return service.namespace.clone();
    }
    catalog
        .cells
        .get(&service.spec.cell)
        .map(|cell| cell.namespace.clone())
        .unwrap_or_default()
}

/// Build the desired quarterly delivery objects for one service listing.
/// Without ledger observations a retiring contract is conservatively kept in
/// the service binding so the expiry worker can still finish closing it.
pub fn materialize(
    catalog: &Catalog,
    service: &DeliveryLedgerService,
    now_ms: u64,
) -> Result<DeliveryChainMaterialization, String> {
    materialize_with_status(catalog, service, now_ms, None)
}

fn contract_delisted(statuses: Option<&BTreeMap<u32, String>>, contract: u32) -> bool {
    statuses.is_some_and(|statuses| {
        statuses
            .get(&contract)
            .is_some_and(|status| status.eq_ignore_ascii_case("Delisted"))
    })
}

/// Build the desired quarterly objects and reconcile retiring contracts.
/// A contract that is no longer current/next (or appears in
/// `spec.retiredContracts`) stays bound until the operator observes the
/// ledger as `Delisted`; only then is it removed from the union and left for
/// the drain/cleanup phase. Retired ids/slugs are recorded in history and
/// suppressed from future planning.
pub fn materialize_with_status(
    catalog: &Catalog,
    service: &DeliveryLedgerService,
    now_ms: u64,
    ledger_statuses: Option<&BTreeMap<u32, String>>,
) -> Result<DeliveryChainMaterialization, String> {
    let listing = service
        .spec
        .listing
        .as_ref()
        .ok_or_else(|| "spec.listing is not configured".to_string())?;
    if !listing.enabled {
        return Err("spec.listing.enabled is false".to_string());
    }
    let namespace = service_namespace(catalog, service);
    let shard_name = listing.placement.shard.trim();
    let shard = catalog
        .shards
        .get(shard_name)
        .ok_or_else(|| format!("unknown placement shard {shard_name}"))?;
    let shard_namespace = if shard.namespace.is_empty() {
        catalog
            .cells
            .get(&service.spec.cell)
            .map(|cell| cell.namespace.clone())
            .unwrap_or_default()
    } else {
        shard.namespace.clone()
    };
    if shard_namespace != namespace {
        return Err(format!(
            "placement shard {shard_name} is in namespace {shard_namespace}; the delivery ledger must share that namespace"
        ));
    }
    if shard.spec.packing.mode != crate::model::PackingMode::Supervisor {
        return Err(format!(
            "placement shard {shard_name} is not a packed supervisor shard; quarterly listing requires supervisor packing"
        ));
    }
    if shard.spec.packing.max_processes_per_pod < 2 {
        return Err(format!(
            "placement shard {shard_name} hosts {} children per pod; current + next quarter need at least 2",
            shard.spec.packing.max_processes_per_pod
        ));
    }

    let mut retired_history: Vec<DeliveryRetiredContract> = service.spec.retired_contracts.clone();
    retired_history.sort_by_key(|entry| entry.contract);
    let mut retired_ids: BTreeSet<u32> =
        retired_history.iter().map(|entry| entry.contract).collect();
    let mut retired_slugs: BTreeSet<String> = retired_history
        .iter()
        .filter(|entry| !entry.symbol.trim().is_empty())
        .map(|entry| entry.symbol.clone())
        .collect();

    let existing_slots: Vec<(u16, String)> = catalog
        .deployments
        .values()
        .filter(|deployment| {
            deployment.spec.shard_ref == shard_name
                && deployment.spec.desired_state != DeploymentState::Disabled
        })
        .map(|deployment| {
            (
                deployment.spec.placement.slot,
                deployment.spec.symbol_ref.clone(),
            )
        })
        .collect();
    let existing_symbols: BTreeSet<String> = catalog.symbols.keys().cloned().collect();
    let plan = delivery_plan::plan_quarters(
        listing,
        &PlanContext {
            now_ms,
            service: &service.name,
            asset: &service.spec.asset,
            existing_slots: &existing_slots,
            existing_symbols: &existing_symbols,
            shard_capacity: Some(u32::from(shard.spec.packing.max_processes_per_pod)),
            http_base_port: Some(shard.spec.network.http_base_port),
            retired_contracts: &retired_ids,
            retired_symbols: &retired_slugs,
        },
    );
    if !plan.conflicts.is_empty() {
        return Err(format!(
            "delivery planner conflicts: {}",
            plan.conflicts
                .iter()
                .map(|conflict| format!("{}: {}", conflict.code, conflict.message))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let planned: Vec<delivery_plan::PlannedDeliveryContract> = plan
        .current
        .clone()
        .into_iter()
        .chain(plan.next.clone())
        .collect();
    if planned.len() != 2 {
        return Err("delivery planner did not produce current and next quarters".to_string());
    }
    let planned_symbols: BTreeSet<String> = planned
        .iter()
        .map(|contract| contract.contract.symbol.clone())
        .collect();
    let planned_contract_ids: BTreeSet<u32> = planned
        .iter()
        .map(|contract| contract.contract.contract)
        .collect();

    // Keep manually declared contracts (symbol owned by something else).
    let mut static_contracts = Vec::new();
    let mut generated_contracts = Vec::new();
    let mut bound_generated_symbols = BTreeSet::new();
    for contract in &service.spec.contracts {
        match catalog.symbols.get(&contract.symbol) {
            Some(symbol) if symbol.spec.owner == service.name => {
                generated_contracts.push(contract.clone());
                bound_generated_symbols.insert(contract.symbol.clone());
            }
            Some(_) => static_contracts.push(contract.clone()),
            None => {
                // A missing symbol under an enabled listing is a stale
                // generated binding; static contracts must reference a symbol.
                generated_contracts.push(contract.clone());
                bound_generated_symbols.insert(contract.symbol.clone());
            }
        }
    }
    let mut orphan_generated_symbols: BTreeSet<String> = BTreeSet::new();
    for (name, symbol) in &catalog.symbols {
        if symbol.spec.owner == service.name && !bound_generated_symbols.contains(name) {
            orphan_generated_symbols.insert(name.clone());
        }
    }

    let mut retiring_contracts: Vec<DeliveryContractSpec> = Vec::new();
    let mut retiring_generated_symbols = BTreeSet::new();
    for contract in &generated_contracts {
        if planned_symbols.contains(&contract.symbol) {
            continue;
        }
        retiring_contracts.push(contract.clone());
        retiring_generated_symbols.insert(contract.symbol.clone());
        if retired_ids.insert(contract.contract) {
            retired_slugs.insert(contract.symbol.clone());
            retired_history.push(DeliveryRetiredContract {
                contract: contract.contract,
                symbol: contract.symbol.clone(),
                retired_at_ms: now_ms,
            });
        } else if let Some(entry) = retired_history
            .iter_mut()
            .find(|entry| entry.contract == contract.contract)
            && entry.symbol.trim().is_empty()
        {
            entry.symbol = contract.symbol.clone();
        }
    }
    for contract in &static_contracts {
        if retired_ids.contains(&contract.contract) {
            retiring_contracts.push(contract.clone());
            if retired_history
                .iter()
                .all(|entry| entry.contract != contract.contract)
            {
                retired_contracts_entry_fixup(&mut retired_history, contract, now_ms);
            }
        }
    }
    retired_history.sort_by_key(|entry| entry.contract);

    let mut contracts = Vec::new();
    for contract in &static_contracts {
        if retired_ids.contains(&contract.contract)
            && contract_delisted(ledger_statuses, contract.contract)
        {
            continue;
        }
        contracts.push(contract.clone());
    }
    for contract in &generated_contracts {
        if planned_symbols.contains(&contract.symbol) {
            continue;
        }
        if contract_delisted(ledger_statuses, contract.contract) {
            continue;
        }
        contracts.push(contract.clone());
    }
    contracts.extend(planned.iter().map(|contract| contract.contract.clone()));
    contracts.sort_by_key(|contract| contract.contract);

    // Preserve the caller's spec.contracts ordering for static entries only
    // where possible; contracts are sorted by contract id like the model.
    let mut ids = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut symbols_seen = BTreeSet::new();
    for contract in &contracts {
        if !ids.insert(contract.contract)
            || !targets.insert(contract.target)
            || !symbols_seen.insert(contract.symbol.as_str())
        {
            return Err(format!(
                "delivery contract {} ({}) collides with an existing contract/target",
                contract.contract, contract.symbol
            ));
        }
    }
    // Planned contract ids must be current fields, never stale generated.
    if let Some(contract) = contracts.iter().find(|contract| {
        planned_contract_ids.contains(&contract.contract)
            && !planned_symbols.contains(&contract.symbol)
    }) {
        return Err(format!(
            "contract id {} is bound to stale symbol {}",
            contract.contract, contract.symbol
        ));
    }
    for contract in &planned {
        if retired_ids.contains(&contract.contract.contract)
            || retired_slugs.contains(&contract.contract.symbol)
        {
            return Err(format!(
                "planner selected retired contract {} ({})",
                contract.contract.contract, contract.contract.symbol
            ));
        }
    }

    let mut retired_symbols: BTreeSet<String> = retiring_generated_symbols;
    retired_symbols.extend(orphan_generated_symbols);
    retired_symbols.extend(
        bound_generated_symbols
            .into_iter()
            .filter(|symbol| !planned_symbols.contains(symbol)),
    );
    let retired_symbols: Vec<String> = retired_symbols.into_iter().collect();

    let (base, quote) = delivery_plan::planned_symbol_assets(listing, &service.spec.asset);
    let mut symbols = Vec::new();
    let mut deployments = Vec::new();
    let mut routes = Vec::new();
    for contract in &planned {
        let spec = TradingSymbolSpec {
            symbol_id: contract.symbol_id,
            base: base.clone(),
            quote: quote.clone(),
            price_decimals: crate::validate::decimal_places(&contract.contract.price_tick)
                .ok_or_else(|| {
                    format!(
                        "invalid priceTick {:?} for {}",
                        contract.contract.price_tick, contract.contract.symbol
                    )
                })?,
            price_tick: contract.contract.price_tick.clone(),
            base_lot: contract.contract.qty_step.clone(),
            fee_asset_policy: listing.contract.fee_asset_policy,
            stp: listing.contract.stp,
            owner: service.name.clone(),
            generation: 1,

            market_hours: None,
        };
        match catalog.symbols.get(&contract.contract.symbol) {
            Some(existing) if existing.spec == spec => {}
            Some(_) => {
                return Err(format!(
                    "TradingSymbol {} exists with different terms",
                    contract.contract.symbol
                ));
            }
            None => {
                symbols.push(TradingSymbol {
                    name: contract.contract.symbol.clone(),
                    namespace: namespace.clone(),
                    spec,
                    status: Default::default(),
                });
            }
        }

        let deployment_name = format!("{}-q1", contract.contract.symbol);
        let deployment_spec = DeploymentSpec {
            symbol_ref: contract.contract.symbol.clone(),
            generation: 1,
            shard_ref: shard_name.to_string(),
            placement: Placement {
                slot: contract.slot,
                http_port: contract.http_port,
            },
            raft_id_offset: 0,
            image: None,
            resources: None,
            config_hash: String::new(),
            desired_state: DeploymentState::Active,
        };
        if let Some(existing) = catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == contract.contract.symbol)
        {
            if existing.name != deployment_name || existing.spec != deployment_spec {
                return Err(format!(
                    "SymbolDeployment {} for {} has different immutable terms",
                    existing.name, contract.contract.symbol
                ));
            }
        } else {
            deployments.push(SymbolDeployment {
                name: deployment_name.clone(),
                namespace: namespace.clone(),
                spec: deployment_spec,
                status: Default::default(),
            });
        }

        let route_spec = RouteSpec {
            symbol_ref: contract.contract.symbol.clone(),
            cell_ref: service.spec.cell.clone(),
            active_deployment_ref: deployment_name,
            previous_deployment_ref: None,
            state: RouteState::Active,
        };
        match catalog.routes.get(&contract.contract.symbol) {
            Some(existing) if existing.spec == route_spec => {}
            Some(_) => {
                return Err(format!(
                    "SymbolRoute {} exists with different terms",
                    contract.contract.symbol
                ));
            }
            None => {
                routes.push(SymbolRoute {
                    name: contract.contract.symbol.clone(),
                    namespace: namespace.clone(),
                    spec: route_spec,
                    status: Default::default(),
                });
            }
        }
    }
    let changed = contracts != service.spec.contracts
        || retired_history != service.spec.retired_contracts
        || !symbols.is_empty()
        || !deployments.is_empty()
        || !routes.is_empty();
    Ok(DeliveryChainMaterialization {
        plan,
        contracts,
        retired_contracts: retired_history,
        retiring_contracts,
        symbols,
        deployments,
        routes,
        retired_symbols,
        changed,
    })
}

fn retired_contracts_entry_fixup(
    history: &mut Vec<DeliveryRetiredContract>,
    contract: &DeliveryContractSpec,
    now_ms: u64,
) {
    history.push(DeliveryRetiredContract {
        contract: contract.contract,
        symbol: contract.symbol.clone(),
        retired_at_ms: now_ms,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Cell;
    use crate::model::DeliveryContractType;
    use crate::model::LedgerService;
    use crate::model::SymbolShard;
    use crate::store::demo_catalog;

    fn now_ms() -> u64 {
        1_798_142_400_000
    }

    fn catalog_with_delivery() -> Catalog {
        let mut catalog = demo_catalog();
        let cell = Cell {
            name: "eu-1".to_string(),
            namespace: "match-eu-1".to_string(),
            ..catalog.cells.values().next().unwrap().clone()
        };
        catalog.cells.insert(cell.name.clone(), cell);
        let spot: LedgerService = serde_json::from_value(serde_json::json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": { "cell": "eu-1", "image": "matchengine-ledger:v1" }
        }))
        .unwrap();
        catalog.ledger_services.insert(spot.name.clone(), spot);
        catalog.shards.insert(
            "quick-delivery".to_string(),
            SymbolShard {
                name: "quick-delivery".to_string(),
                namespace: "match-eu-1".to_string(),
                spec: crate::model::ShardSpec {
                    cell: "eu-1".to_string(),
                    environment: "lab".to_string(),
                    class: crate::model::ShardClass::Packed,
                    replicas: 3,
                    packing: crate::model::Packing {
                        mode: crate::model::PackingMode::Supervisor,
                        max_processes_per_pod: 4,
                        ..Default::default()
                    },
                    image: crate::DEFAULT_IMAGE.to_string(),
                    network: crate::model::NetworkSettings {
                        http_base_port: 21301,
                    },
                    ..Default::default()
                },
                status: Default::default(),
            },
        );
        let service: DeliveryLedgerService = serde_json::from_value(serde_json::json!({
            "name": "delivery-btc",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:v1",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "listing": {
                    "enabled": true,
                    "dryRun": false,
                    "placement": {
                        "shard": "quick-delivery",
                        "firstContractId": 1,
                        "firstSymbolId": 101,
                        "epochYear": 2026
                    },
                    "contract": {
                        "mark": { "live": true, "mockIndex": "60000" }
                    }
                }
            }
        }))
        .unwrap();
        catalog
            .delivery_ledger_services
            .insert(service.name.clone(), service);
        catalog
    }

    #[test]
    fn materializes_deterministic_current_next_objects_and_bindings() {
        let catalog = catalog_with_delivery();
        let service = &catalog.delivery_ledger_services["delivery-btc"];
        let materialized = materialize(&catalog, service, now_ms()).unwrap();
        assert!(materialized.changed);
        assert_eq!(materialized.contracts.len(), 2);
        assert_eq!(materialized.contracts[0].symbol, "btcusd-261225");
        assert_eq!(materialized.contracts[0].contract, 4);
        assert_eq!(materialized.contracts[1].symbol, "btcusd-270326");
        assert_eq!(materialized.contracts[1].contract, 5);
        assert_eq!(materialized.symbols.len(), 2);
        assert_eq!(materialized.deployments.len(), 2);
        assert_eq!(materialized.routes.len(), 2);
        assert_eq!(materialized.symbols[0].spec.owner, "delivery-btc");
        assert_eq!(materialized.symbols[0].spec.base.code, "BTC");
        assert_eq!(materialized.symbols[0].spec.quote.code, "USD");
        assert_eq!(materialized.deployments[0].spec.placement.slot, 0);
        assert_eq!(materialized.deployments[0].spec.placement.http_port, 21301);
        assert_eq!(materialized.deployments[1].spec.placement.slot, 1);
        assert_eq!(
            materialized.routes[0].spec.active_deployment_ref,
            "btcusd-261225-q1"
        );
        assert!(materialized.retired_symbols.is_empty());

        // Applying the materialization is idempotent.
        let mut applied = catalog.clone();
        for symbol in &materialized.symbols {
            applied.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &materialized.deployments {
            applied
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &materialized.routes {
            applied.routes.insert(route.name.clone(), route.clone());
        }
        applied
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .contracts = materialized.contracts.clone();
        let again = materialize(
            &applied,
            &applied.delivery_ledger_services["delivery-btc"],
            now_ms(),
        )
        .unwrap();
        assert!(!again.changed);
        assert!(again.symbols.is_empty());
        assert!(again.deployments.is_empty());
        assert!(again.routes.is_empty());
    }

    #[test]
    fn rollover_promotes_next_updates_alias_and_retires_old_current() {
        let catalog = catalog_with_delivery();
        let service = &catalog.delivery_ledger_services["delivery-btc"];
        let first = materialize(&catalog, service, now_ms()).unwrap();
        let mut applied = catalog.clone();
        for symbol in &first.symbols {
            applied.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &first.deployments {
            applied
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &first.routes {
            applied.routes.insert(route.name.clone(), route.clone());
        }
        applied
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .contracts = first.contracts.clone();

        // Cross the Q4 2026 rollover into Q1 2027.
        let after = materialize(
            &applied,
            &applied.delivery_ledger_services["delivery-btc"],
            1_798_189_205_000,
        )
        .unwrap();
        assert!(after.changed);
        // Without ledger observations the old current contract stays bound
        // (pending close) while the new next quarter materializes.
        assert_eq!(after.contracts.len(), 3);
        assert_eq!(after.contracts[0].contract, 4);
        assert_eq!(after.contracts[0].symbol, "btcusd-261225");
        assert_eq!(after.contracts[1].symbol, "btcusd-270326");
        assert_eq!(after.contracts[1].contract_type.as_str(), "currentQuarter");
        assert_eq!(
            after.contracts[1].display_alias.as_deref(),
            Some("BTCUSD_QUARTER")
        );
        assert_eq!(after.contracts[2].symbol, "btcusd-270625");
        assert_eq!(after.contracts[2].contract, 6);
        assert_eq!(after.contracts[2].contract_type.as_str(), "nextQuarter");
        assert_eq!(after.retired_symbols, vec!["btcusd-261225"]);
        assert_eq!(after.retiring_contracts.len(), 1);
        assert_eq!(after.retiring_contracts[0].contract, 4);
        assert_eq!(after.retired_contracts.len(), 1);
        assert_eq!(after.retired_contracts[0].contract, 4);
        assert_eq!(after.retired_contracts[0].symbol, "btcusd-261225");
        assert_eq!(after.symbols.len(), 1);
        assert_eq!(after.symbols[0].name, "btcusd-270625");
        assert_eq!(after.deployments[0].spec.placement.slot, 2);
        assert_eq!(after.deployments[0].spec.placement.http_port, 21303);

        // Applying the rollover plus ledger `Delisted` observation drops the
        // retired contract binding while keeping its history record.
        let mut rolled = applied;
        for symbol in &after.symbols {
            rolled.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &after.deployments {
            rolled
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &after.routes {
            rolled.routes.insert(route.name.clone(), route.clone());
        }
        {
            let service = rolled
                .delivery_ledger_services
                .get_mut("delivery-btc")
                .unwrap();
            service.spec.contracts = after.contracts.clone();
            service.spec.retired_contracts = after.retired_contracts.clone();
        }
        let statuses = BTreeMap::from([(4u32, "Delisted".to_string())]);
        let cleaned = materialize_with_status(
            &rolled,
            &rolled.delivery_ledger_services["delivery-btc"],
            1_798_189_205_000,
            Some(&statuses),
        )
        .unwrap();
        assert_eq!(cleaned.contracts.len(), 2);
        assert!(
            cleaned
                .contracts
                .iter()
                .all(|contract| contract.contract != 4)
        );
        assert_eq!(cleaned.retired_contracts.len(), 1);
        assert_eq!(cleaned.retired_contracts[0].contract, 4);
        assert!(cleaned.symbols.is_empty());
        assert!(cleaned.deployments.is_empty());
        assert!(cleaned.routes.is_empty());
    }

    #[test]
    fn retired_history_suppresses_rematerialization_of_same_id_and_slug() {
        let mut catalog = catalog_with_delivery();
        let service = catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap();
        service.spec.retired_contracts = vec![DeliveryRetiredContract {
            contract: 4,
            symbol: "btcusd-261225".to_string(),
            retired_at_ms: now_ms(),
        }];
        let service = &catalog.delivery_ledger_services["delivery-btc"];
        let materialized = materialize(&catalog, service, now_ms()).unwrap();
        // The retired current-quarter date is skipped; next becomes current
        // and the following quarter is listed as next.
        assert_eq!(materialized.contracts.len(), 2);
        assert_eq!(materialized.contracts[0].contract, 5);
        assert_eq!(materialized.contracts[0].symbol, "btcusd-270326");
        assert_eq!(
            materialized.contracts[0].contract_type,
            DeliveryContractType::CurrentQuarter
        );
        assert_eq!(
            materialized.contracts[0].display_alias.as_deref(),
            Some("BTCUSD_QUARTER")
        );
        assert_eq!(materialized.contracts[1].contract, 6);
        assert_eq!(materialized.contracts[1].symbol, "btcusd-270625");
        assert_eq!(
            materialized.contracts[1].contract_type,
            DeliveryContractType::NextQuarter
        );
    }

    #[test]
    fn preserves_static_contracts_and_is_inert_when_disabled() {
        let mut catalog = catalog_with_delivery();
        let static_symbol: TradingSymbol = serde_json::from_value(serde_json::json!({
            "name": "btcusd-static",
            "namespace": "match-eu-1",
            "spec": {
                "symbolId": 99,
                "base": { "code": "BTC", "class": "crypto", "decimals": 8 },
                "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                "priceDecimals": 1,
                "priceTick": "0.1",
                "baseLot": "1",
                "feeAssetPolicy": "quote",
                "stp": "cancel_resting",
                "owner": "quickstart",
                "generation": 1
            }
        }))
        .unwrap();
        catalog
            .symbols
            .insert(static_symbol.name.clone(), static_symbol);
        let static_contract: DeliveryContractSpec = serde_json::from_value(serde_json::json!({
            "symbol": "btcusd-static",
            "target": 99,
            "contract": 99,
            "expiryTs": 1798185600000u64
        }))
        .unwrap();
        catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .contracts = vec![static_contract.clone()];
        let service = &catalog.delivery_ledger_services["delivery-btc"];
        let materialized = materialize(&catalog, service, now_ms()).unwrap();
        assert_eq!(materialized.contracts.len(), 3);
        assert!(
            materialized
                .contracts
                .iter()
                .any(|contract| contract.contract == 99)
        );
        assert_eq!(materialized.contracts.len(), 3);

        let mut disabled = catalog.clone();
        let listing = disabled
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .listing
            .as_mut()
            .unwrap();
        listing.enabled = false;
        let error = materialize(
            &disabled,
            &disabled.delivery_ledger_services["delivery-btc"],
            now_ms(),
        )
        .unwrap_err();
        assert!(error.contains("enabled is false"), "{error}");
    }
}
