//! `LiveContract` read-model projection (#53a).
//!
//! The operator is the only writer. It joins the product CRDs and the
//! observed engine/feed/ledger facts into one document per contract, so
//! readers do not have to rediscover the join. The billboard is metadata, not
//! state: balances, positions, orders and market data stay in their products.
//!
//! Specs are immutable in normal operation. A changed deliverable is a new
//! contract id; a status/phase/readiness change bumps the per-contract
//! `status.revision`. An unchanged projection is not written.

use std::collections::BTreeMap;

use crate::model::{
    DeploymentState, LiveContract, LiveContractEngine, LiveContractEngineMember, LiveContractFeed,
    LiveContractGroup, LiveContractGrouping, LiveContractLedger, LiveContractPhase,
    LiveContractSource, LiveContractSpec, LiveContractStatus, LiveContractTerms,
    LiveContractTombstone, LiveProduct, MarketDataService, OptionExpirySpec, OptionLedgerService,
    Phase, RouteState, SymbolDeployment, SymbolShard, TradingSymbol, dns_label,
    option_expiry_phase,
};
use crate::operator::{Observations, OptionLedgerObservation, PerpLedgerObservation};
use crate::reconcile::MarketDataObservation;
use crate::store::Catalog;

/// One changed projection. `created` selects create vs patch; `spec_changed`
/// selects a spec patch in addition to the always-needed status patch.
#[derive(Debug)]
pub struct LiveContractUpdate {
    pub contract: LiveContract,
    pub created: bool,
    pub spec_changed: bool,
}

/// One projection pass: changed documents plus the current contract names.
pub struct Projection {
    pub updates: Vec<LiveContractUpdate>,
    /// Names of every contract the catalog still projects. Existing read
    /// models outside this set are tombstoned/pruned (#53d).
    pub current: std::collections::BTreeSet<String>,
}

/// Project every live contract, returning only new or changed documents.
pub fn project(
    catalog: &Catalog,
    observations: &Observations,
    market_data: &BTreeMap<String, MarketDataObservation>,
    option_ledger: &BTreeMap<String, OptionLedgerObservation>,
    delivery_ledger: &BTreeMap<String, PerpLedgerObservation>,
    existing: &BTreeMap<String, LiveContract>,
    now_ms: u64,
) -> Vec<LiveContractUpdate> {
    project_with_current(
        catalog,
        observations,
        market_data,
        option_ledger,
        delivery_ledger,
        existing,
        now_ms,
    )
    .updates
}

/// Project every live contract and return the current catalog name set.
pub fn project_with_current(
    catalog: &Catalog,
    observations: &Observations,
    market_data: &BTreeMap<String, MarketDataObservation>,
    option_ledger: &BTreeMap<String, OptionLedgerObservation>,
    delivery_ledger: &BTreeMap<String, PerpLedgerObservation>,
    existing: &BTreeMap<String, LiveContract>,
    now_ms: u64,
) -> Projection {
    let mut updates = Vec::new();
    let mut current = std::collections::BTreeSet::new();
    let mut push = |next: LiveContract| {
        current.insert(next.name.clone());
        if let Some(update) = diff_against(next, existing, now_ms) {
            updates.push(update);
        }
    };
    for service in catalog.option_ledger_services.values() {
        for binding in &service.spec.contracts {
            let Some(series) = catalog.option_series.get(&binding.series) else {
                continue;
            };
            let Some(expiry) = catalog.option_expiry(&series.spec.expiry) else {
                continue;
            };
            let Some(underlying) = catalog.option_underlying(&series.spec.underlying) else {
                continue;
            };
            let Some(symbol) = catalog.symbols.get(&series.spec.symbol) else {
                continue;
            };
            let deployment = active_deployment(catalog, &symbol.name);
            let shard =
                deployment.and_then(|deployment| catalog.shards.get(&deployment.spec.shard_ref));
            let observation = deployment.and_then(|deployment| observations.get(&deployment.name));
            let engine = engine_block(deployment, shard, symbol, &service.namespace);
            let (feed, feed_ready) = option_feed(
                catalog,
                service,
                series.spec.symbol.as_str(),
                binding.contract,
                shard,
                deployment,
                option_ledger,
            );
            let ledger_status = option_ledger
                .get(&service.name)
                .and_then(|observation| observation.ledger_contracts.get(&binding.contract))
                .cloned();
            let contract_applied = ledger_status.is_some();
            let calendar_phase = ledger_status
                .as_deref()
                .and_then(phase_from_ledger)
                .unwrap_or_else(|| option_expiry_phase(&expiry.spec, now_ms).0);
            let engine_ready =
                observation.is_some_and(|observation| observation.ready && observation.configured);
            let phase = option_contract_phase(
                deployment.is_some(),
                engine_ready,
                feed_ready,
                contract_applied,
                calendar_phase,
            );
            let reason = if phase == LiveContractPhase::Announced {
                "no active deployment".to_string()
            } else if phase == LiveContractPhase::Initializing {
                if !engine_ready {
                    "engine not ready".to_string()
                } else {
                    "ledger contract not applied".to_string()
                }
            } else if phase == LiveContractPhase::FeedPending {
                "market data not ready".to_string()
            } else {
                option_phase_message(&expiry.spec, &calendar_phase, now_ms)
            };
            let terms = option_terms(&underlying.spec, &series.spec, &expiry.spec, symbol);
            let family = option_family(&underlying.spec.code, &expiry.name);
            let spec = LiveContractSpec {
                schema: 1,
                cell: cell_for_shard(catalog, shard, &service.namespace),
                product: LiveProduct::Option,
                contract_id: series.name.clone(),
                symbol: symbol.name.clone(),
                symbol_id: symbol.spec.symbol_id,
                family: family.clone(),
                generation: series.spec.generation,
                contract_hash: contract_hash(&terms),
                terms,
                engine,
                feed,
                ledger: Some(LiveContractLedger {
                    kind: "option".to_string(),
                    service: service.name.clone(),
                    addr: ledger_addr(&service.name, &service.namespace, service.spec.api_port),
                    target: binding.target,
                    contract: binding.contract,
                }),
                grouping: LiveContractGrouping {
                    group: family.clone(),
                    underlying: underlying.spec.code.clone(),
                    expiry_ts: Some(expiry.spec.expiry_ts),
                },
                source: LiveContractSource {
                    owner: "match-operator".to_string(),
                    observed_generation: series.spec.generation,
                    projected_from: {
                        let mut sources = vec![
                            format!("OptionSeries/{}", series.name),
                            format!("OptionExpiry/{}", expiry.name),
                            format!("TradingSymbol/{}", symbol.name),
                            format!("OptionLedgerService/{}", service.name),
                            format!(
                                "MarketDataRegistration/{}-{}",
                                dns_label(&service.name),
                                binding.contract
                            ),
                        ];
                        if let Some(deployment) = deployment {
                            sources.push(format!("SymbolDeployment/{}", deployment.name));
                        }
                        sources
                    },
                },
                created_at_ms: 0,
            };
            let chain_revision = service
                .status
                .chain
                .as_ref()
                .map_or(0, |chain| chain.revision);
            let chain_entry = service.status.chain.as_ref().and_then(|chain| {
                chain
                    .expiries
                    .iter()
                    .find(|entry| entry.expiry == expiry.name)
            });
            let chain_phase = chain_entry.map(|entry| phase_from_chain(entry.phase));
            let group_phase = if phase_is_closed(phase) || chain_phase.is_some_and(phase_is_closed)
            {
                latest_phase(phase, chain_phase.unwrap_or(phase))
            } else {
                phase
            };
            let group = LiveContractGroup {
                name: family.clone(),
                underlying: underlying.spec.code.clone(),
                expiry_ts: Some(expiry.spec.expiry_ts),
                phase: group_phase,
                close_only: phase_is_closed(group_phase),
                chain_revision: chain_entry
                    .map(|entry| entry.revision)
                    .filter(|revision| *revision > 0)
                    .unwrap_or(chain_revision),
                contracts: chain_entry.map_or(1, |entry| entry.contracts),
                ready_contracts: chain_entry.map_or(
                    u32::from(engine_ready && feed_ready && contract_applied),
                    |entry| entry.ready,
                ),
            };
            let status = LiveContractStatus {
                phase,
                ready: engine_ready && feed_ready && contract_applied && !phase_is_closed(phase),
                close_only: phase == LiveContractPhase::CloseOnly,
                message: reason,
                engine_ready,
                leader: observation.and_then(|observation| observation.leader_addr.clone()),
                feed_ready,
                history_ready: false,
                feed_observed_at_ms: now_ms,
                ledger_applied_seq: None,
                contract_applied,
                chain_revision,
                group: Some(group),
                family_shard: family_shard_status(catalog, shard),
                risk: None,
                settlement: option_ledger
                    .get(&service.name)
                    .and_then(|observation| observation.settlements.get(&binding.contract))
                    .cloned(),
                tombstone: (phase == LiveContractPhase::Delisted).then(|| LiveContractTombstone {
                    retired_at_ms: now_ms,
                    retention_until_ms: option_retention_until(service, &expiry.spec, now_ms),
                    reason: "delisted".to_string(),
                }),
                ..LiveContractStatus::default()
            };
            push(LiveContract {
                name: contract_name(LiveProduct::Option, &series.name),
                namespace: service_namespace(&service.namespace),
                spec,
                status,
            });
        }
    }

    let perp_symbols: std::collections::BTreeSet<&str> = catalog
        .perp_ledger_services
        .values()
        .flat_map(|service| service.spec.markets.iter())
        .map(|market| market.symbol.as_str())
        .collect();
    let mut projected_delivery_symbols = std::collections::BTreeSet::new();
    let delivery_symbols: std::collections::BTreeSet<&str> = catalog
        .delivery_ledger_services
        .values()
        .flat_map(|service| service.spec.contracts.iter())
        .map(|contract| contract.symbol.as_str())
        .collect();
    for service in catalog.delivery_ledger_services.values() {
        for contract in &service.spec.contracts {
            if !projected_delivery_symbols.insert(contract.symbol.as_str()) {
                continue;
            }
            let Some(symbol) = catalog.symbols.get(&contract.symbol) else {
                continue;
            };
            let deployment = active_deployment(catalog, &symbol.name);
            let shard =
                deployment.and_then(|deployment| catalog.shards.get(&deployment.spec.shard_ref));
            let observation = deployment.and_then(|deployment| observations.get(&deployment.name));
            let engine = engine_block(deployment, shard, symbol, &service.namespace);
            let (feed, feed_ready) = spot_feed(catalog, symbol, shard, deployment, market_data);
            let engine_ready =
                observation.is_some_and(|observation| observation.ready && observation.configured);
            let disabled = deployment.is_none()
                || deployment.is_some_and(|deployment| {
                    deployment.spec.desired_state == DeploymentState::Disabled
                });
            let ledger_phase = delivery_ledger
                .get(&service.name)
                .and_then(|observation| observation.ledger_contracts.get(&contract.contract))
                .and_then(|status| delivery_phase_from_ledger(status));
            let phase =
                delivery_contract_phase(contract, ledger_phase, disabled, engine_ready, feed_ready);
            let reason = delivery_phase_message(phase, disabled);
            let terms = delivery_terms(symbol, contract);
            let family = crate::model::delivery_display_symbol(
                &symbol.spec.base.code,
                &symbol.spec.quote.code,
                contract.expiry_ts,
            );
            let contract_applied = !matches!(
                phase,
                LiveContractPhase::Announced
                    | LiveContractPhase::Initializing
                    | LiveContractPhase::FeedPending
                    | LiveContractPhase::Delisted
            );
            let spec = LiveContractSpec {
                schema: 1,
                cell: cell_for_shard(catalog, shard, &service.namespace),
                product: LiveProduct::Delivery,
                contract_id: contract.symbol.clone(),
                symbol: symbol.name.clone(),
                symbol_id: symbol.spec.symbol_id,
                family: family.clone(),
                generation: symbol.spec.generation,
                contract_hash: contract_hash(&terms),
                terms,
                engine,
                feed,
                ledger: Some(LiveContractLedger {
                    kind: "delivery".to_string(),
                    service: service.name.clone(),
                    addr: ledger_addr(&service.name, &service.namespace, service.spec.api_port),
                    target: contract.target,
                    contract: contract.contract,
                }),
                grouping: LiveContractGrouping {
                    group: family,
                    underlying: symbol.spec.base.code.clone(),
                    expiry_ts: Some(contract.expiry_ts),
                },
                source: LiveContractSource {
                    owner: "match-operator".to_string(),
                    observed_generation: symbol.spec.generation,
                    projected_from: {
                        let mut sources = vec![
                            format!("TradingSymbol/{}", symbol.name),
                            format!("DeliveryLedgerService/{}", service.name),
                            format!(
                                "MarketDataRegistration/{}",
                                crate::feed::registration_name(LiveProduct::Delivery, &symbol.name)
                            ),
                        ];
                        if let Some(deployment) = deployment {
                            sources.push(format!("SymbolDeployment/{}", deployment.name));
                        }
                        if let Some(md) = market_data_for(catalog, &symbol.name) {
                            sources.push(format!("MarketDataService/{}", md.name));
                        }
                        sources
                    },
                },
                created_at_ms: 0,
            };
            let status = LiveContractStatus {
                phase,
                ready: engine_ready && feed_ready && !disabled,
                close_only: phase == LiveContractPhase::CloseOnly,
                message: reason,
                engine_ready,
                leader: observation.and_then(|observation| observation.leader_addr.clone()),
                feed_ready,
                history_ready: false,
                feed_observed_at_ms: now_ms,
                contract_applied,
                tombstone: (phase == LiveContractPhase::Delisted).then(|| LiveContractTombstone {
                    retired_at_ms: now_ms,
                    retention_until_ms: now_ms.saturating_add(
                        contract.delist_after_ms.max(DEFAULT_TOMBSTONE_RETENTION_MS),
                    ),
                    reason: if disabled {
                        "deployment disabled".to_string()
                    } else {
                        "delisted".to_string()
                    },
                }),
                ..LiveContractStatus::default()
            };
            push(LiveContract {
                name: contract_name(LiveProduct::Delivery, &contract.symbol),
                namespace: service_namespace(&service.namespace),
                spec,
                status,
            });
        }
    }
    for symbol in catalog.symbols.values() {
        if is_option_symbol(catalog, &symbol.name)
            || perp_symbols.contains(symbol.name.as_str())
            || delivery_symbols.contains(symbol.name.as_str())
        {
            continue;
        }
        let deployment = active_deployment(catalog, &symbol.name);
        let shard =
            deployment.and_then(|deployment| catalog.shards.get(&deployment.spec.shard_ref));
        let observation = deployment.and_then(|deployment| observations.get(&deployment.name));
        let route = catalog.route_for_symbol(&symbol.name);
        let engine = engine_block(deployment, shard, symbol, "");
        let (feed, feed_ready) = spot_feed(catalog, symbol, shard, deployment, market_data);
        let engine_ready =
            observation.is_some_and(|observation| observation.ready && observation.configured);
        let disabled = deployment.is_none()
            || deployment.is_some_and(|deployment| {
                deployment.spec.desired_state == DeploymentState::Disabled
            })
            || route.is_some_and(|route| route.spec.state == RouteState::Disabled);
        let phase = generic_phase(deployment.is_some(), disabled, engine_ready, feed_ready);
        let reason = generic_message(phase, disabled);
        let terms = spot_terms(symbol);
        let spec = LiveContractSpec {
            schema: 1,
            cell: cell_for_shard(catalog, shard, &symbol.namespace),
            product: LiveProduct::Spot,
            contract_id: symbol.name.clone(),
            symbol: symbol.name.clone(),
            symbol_id: symbol.spec.symbol_id,
            family: symbol.name.clone(),
            generation: symbol.spec.generation,
            contract_hash: contract_hash(&terms),
            terms,
            engine,
            feed,
            ledger: None,
            grouping: LiveContractGrouping {
                group: symbol.name.clone(),
                underlying: symbol.spec.base.code.clone(),
                expiry_ts: None,
            },
            source: LiveContractSource {
                owner: "match-operator".to_string(),
                observed_generation: symbol.spec.generation,
                projected_from: {
                    let mut sources = vec![format!("TradingSymbol/{}", symbol.name)];
                    if let Some(deployment) = deployment {
                        sources.push(format!("SymbolDeployment/{}", deployment.name));
                    }
                    if let Some(route) = route {
                        sources.push(format!("SymbolRoute/{}", route.name));
                    }
                    if let Some(md) = market_data_for(catalog, &symbol.name) {
                        sources.push(format!("MarketDataService/{}", md.name));
                    }
                    sources
                },
            },
            created_at_ms: 0,
        };
        let status = LiveContractStatus {
            phase,
            ready: engine_ready && feed_ready && !disabled,
            close_only: false,
            message: reason,
            engine_ready,
            leader: observation.and_then(|observation| observation.leader_addr.clone()),
            feed_ready,
            history_ready: false,
            feed_observed_at_ms: now_ms,
            tombstone: (phase == LiveContractPhase::Delisted).then(|| LiveContractTombstone {
                retired_at_ms: now_ms,
                retention_until_ms: now_ms.saturating_add(DEFAULT_TOMBSTONE_RETENTION_MS),
                reason: "deployment or route disabled".to_string(),
            }),
            ..LiveContractStatus::default()
        };
        push(LiveContract {
            name: contract_name(LiveProduct::Spot, &symbol.name),
            namespace: service_namespace(&symbol.namespace),
            spec,
            status,
        });
    }

    // User-range shards each carry the same market list so every shard can
    // configure its instruments, but a market is one contract on the
    // billboard: project it once from the first (name-ordered) service.
    let mut projected_perp_symbols = std::collections::BTreeSet::new();
    for service in catalog.perp_ledger_services.values() {
        for market in &service.spec.markets {
            if !projected_perp_symbols.insert(market.symbol.clone()) {
                continue;
            }
            let Some(symbol) = catalog.symbols.get(&market.symbol) else {
                continue;
            };
            let deployment = active_deployment(catalog, &symbol.name);
            let shard =
                deployment.and_then(|deployment| catalog.shards.get(&deployment.spec.shard_ref));
            let observation = deployment.and_then(|deployment| observations.get(&deployment.name));
            let engine = engine_block(deployment, shard, symbol, &service.namespace);
            let (feed, feed_ready) = spot_feed(catalog, symbol, shard, deployment, market_data);
            let engine_ready =
                observation.is_some_and(|observation| observation.ready && observation.configured);
            let disabled = deployment.is_none()
                || deployment.is_some_and(|deployment| {
                    deployment.spec.desired_state == DeploymentState::Disabled
                });
            let phase = generic_phase(deployment.is_some(), disabled, engine_ready, feed_ready);
            let reason = generic_message(phase, disabled);
            let terms = perp_terms(symbol, market);
            let family = symbol.name.clone();
            let spec = LiveContractSpec {
                schema: 1,
                cell: cell_for_shard(catalog, shard, &service.namespace),
                product: LiveProduct::Perp,
                contract_id: symbol.name.clone(),
                symbol: symbol.name.clone(),
                symbol_id: symbol.spec.symbol_id,
                family: family.clone(),
                generation: symbol.spec.generation,
                contract_hash: contract_hash(&terms),
                terms,
                engine,
                feed,
                ledger: None,
                grouping: LiveContractGrouping {
                    group: family,
                    underlying: symbol.spec.base.code.clone(),
                    expiry_ts: None,
                },
                source: LiveContractSource {
                    owner: "match-operator".to_string(),
                    observed_generation: symbol.spec.generation,
                    projected_from: {
                        let mut sources = vec![
                            format!("TradingSymbol/{}", symbol.name),
                            format!("PerpLedgerService/{}", service.name),
                        ];
                        if let Some(deployment) = deployment {
                            sources.push(format!("SymbolDeployment/{}", deployment.name));
                        }
                        if let Some(md) = market_data_for(catalog, &symbol.name) {
                            sources.push(format!("MarketDataService/{}", md.name));
                        }
                        sources
                    },
                },
                created_at_ms: 0,
            };
            let status = LiveContractStatus {
                phase,
                ready: engine_ready && feed_ready && !disabled,
                close_only: false,
                message: reason,
                engine_ready,
                leader: observation.and_then(|observation| observation.leader_addr.clone()),
                feed_ready,
                history_ready: false,
                feed_observed_at_ms: now_ms,
                tombstone: (phase == LiveContractPhase::Delisted).then(|| LiveContractTombstone {
                    retired_at_ms: now_ms,
                    retention_until_ms: now_ms.saturating_add(DEFAULT_TOMBSTONE_RETENTION_MS),
                    reason: "deployment disabled".to_string(),
                }),
                ..LiveContractStatus::default()
            };
            push(LiveContract {
                name: contract_name(LiveProduct::Perp, &symbol.name),
                namespace: service_namespace(&service.namespace),
                spec,
                status,
            });
        }
    }
    updates.sort_by(|left, right| left.contract.name.cmp(&right.contract.name));
    Projection { updates, current }
}

/// True when a projected spec differs. Terms are gated by `contract_hash`;
/// the remaining metadata is compared directly so placement/feed/grouping
/// changes still patch the object.
fn spec_changed(previous: &LiveContractSpec, next: &LiveContractSpec) -> bool {
    if previous.contract_hash != next.contract_hash {
        return true;
    }
    let mut comparable = next.clone();
    comparable.terms = previous.terms.clone();
    comparable.contract_hash = previous.contract_hash.clone();
    comparable != *previous
}

fn diff_against(
    mut next: LiveContract,
    existing: &BTreeMap<String, LiveContract>,
    now_ms: u64,
) -> Option<LiveContractUpdate> {
    if let Some(previous) = existing.get(&next.name) {
        next.spec.created_at_ms = previous.spec.created_at_ms;
        // `contract_hash` is the canonical terms-change gate: equal hashes let
        // the diff skip deep term comparison and compare only placement/feed/
        // ledger/grouping metadata; a differing hash always patches the spec.
        let spec_changed = spec_changed(&previous.spec, &next.spec);
        let mut status = next.status;
        status.revision = previous.status.revision;
        status.observed_revision = previous.status.observed_revision;
        status.updated_at_ms = previous.status.updated_at_ms;
        status.feed_observed_at_ms = previous.status.feed_observed_at_ms;
        // Settlement and retirement facts are immutable once written. A
        // delayed/replayed projection cannot replace them; a mismatch keeps the
        // first record and leaves a visible message (#53d).
        let settlement_conflict = match (&previous.status.settlement, &status.settlement) {
            (Some(previous), Some(next)) => previous != next,
            _ => false,
        };
        status.settlement = previous
            .status
            .settlement
            .clone()
            .or(status.settlement.take());
        status.tombstone = previous
            .status
            .tombstone
            .clone()
            .or(status.tombstone.take());
        if settlement_conflict {
            let seq = status
                .settlement
                .as_ref()
                .map(|settlement| settlement.ledger_seq)
                .unwrap_or(0);
            status.message = format!("settlement mismatch; keeping immutable ledger_seq {seq}");
        }
        let feed_changed = status.feed_ready != previous.status.feed_ready
            || status.history_ready != previous.status.history_ready;
        let status_changed = status != previous.status;
        if !spec_changed && !status_changed {
            return None;
        }
        status.revision = previous.status.revision.saturating_add(1);
        status.observed_revision = status.revision;
        status.updated_at_ms = now_ms;
        if feed_changed {
            status.feed_observed_at_ms = now_ms;
        }
        Some(LiveContractUpdate {
            contract: LiveContract {
                spec: next.spec,
                status,
                ..next
            },
            created: false,
            spec_changed,
        })
    } else {
        next.spec.created_at_ms = now_ms;
        next.status.revision = 1;
        next.status.observed_revision = 1;
        next.status.updated_at_ms = now_ms;
        next.status.feed_observed_at_ms = now_ms;
        Some(LiveContractUpdate {
            contract: next,
            created: true,
            spec_changed: true,
        })
    }
}

pub(crate) fn active_deployment<'a>(
    catalog: &'a Catalog,
    symbol: &str,
) -> Option<&'a SymbolDeployment> {
    catalog
        .deployments
        .values()
        .filter(|deployment| {
            deployment.spec.symbol_ref == symbol
                && deployment.spec.desired_state != DeploymentState::Disabled
        })
        .min_by_key(|deployment| match deployment.spec.desired_state {
            DeploymentState::Active => 0,
            DeploymentState::Shadow => 1,
            DeploymentState::Draining => 2,
            DeploymentState::Disabled => 3,
        })
}

fn engine_block(
    deployment: Option<&SymbolDeployment>,
    shard: Option<&SymbolShard>,
    symbol: &TradingSymbol,
    fallback_namespace: &str,
) -> LiveContractEngine {
    let mut engine = LiveContractEngine {
        symbol_id: symbol.spec.symbol_id,
        ..LiveContractEngine::default()
    };
    let Some(deployment) = deployment else {
        return engine;
    };
    let namespace = service_namespace(&deployment.namespace);
    let namespace = if namespace == crate::crd::DEFAULT_NAMESPACE && !fallback_namespace.is_empty()
    {
        service_namespace(fallback_namespace)
    } else {
        namespace
    };
    let workload = shard.map_or(
        deployment.spec.shard_ref.as_str(),
        SymbolShard::workload_name,
    );
    let port = deployment.spec.placement.http_port;
    let supervisor =
        shard.is_some_and(|shard| shard.spec.packing.mode == crate::model::PackingMode::Supervisor);
    engine.engine_id = deployment.name.clone();
    engine.shard = deployment.spec.shard_ref.clone();
    engine.packing = if supervisor {
        "supervisor"
    } else {
        "dedicated"
    }
    .to_string();
    if supervisor {
        let slot = deployment.spec.placement.slot;
        engine.http_addr = format!("{workload}-slot-{slot}.{namespace}.svc.cluster.local:{port}");
        engine.grpc_addr = format!(
            "{workload}-slot-{slot}.{namespace}.svc.cluster.local:{}",
            port.saturating_add(1000)
        );
    } else {
        engine.http_addr = format!("{workload}-leader.{namespace}.svc.cluster.local:{port}");
        engine.grpc_addr = format!(
            "{workload}-leader.{namespace}.svc.cluster.local:{}",
            port.saturating_add(1000)
        );
    }
    if let Some(shard) = shard {
        engine.release = shard.spec.image.clone();
        engine.members = (0..shard.spec.replicas)
            .map(|pod| LiveContractEngineMember {
                pod: format!("{workload}-{pod}"),
                raft_id: deployment
                    .spec
                    .raft_id_offset
                    .saturating_add(u64::from(pod)),
                http_addr: format!(
                    "{workload}-{pod}.{workload}-headless.{namespace}.svc.cluster.local:{port}"
                ),
                raft_addr: format!(
                    "{workload}-{pod}.{workload}-headless.{namespace}.svc.cluster.local:{}",
                    port.saturating_add(1000)
                ),
            })
            .collect();
    }
    engine
}

#[allow(clippy::too_many_arguments)]
fn option_feed(
    catalog: &Catalog,
    service: &OptionLedgerService,
    symbol: &str,
    contract: u32,
    shard: Option<&SymbolShard>,
    deployment: Option<&SymbolDeployment>,
    option_ledger: &BTreeMap<String, OptionLedgerObservation>,
) -> (LiveContractFeed, bool) {
    let slot = deployment.map_or(0, |deployment| deployment.spec.placement.slot);
    let mut feed =
        contract_feed(catalog, shard, slot, symbol).unwrap_or_else(|| LiveContractFeed {
            transport: "unknown".to_string(),
            ..LiveContractFeed::default()
        });
    // Options registrations are named by cell + contract id, matching the
    // object rendered by the options ledger service (not the generic
    // `option-<symbol>` name).
    feed.registration = format!("{}-{contract}", dns_label(&service.name));
    let ready = option_ledger
        .get(&service.name)
        .and_then(|observation| observation.symbol_ready.get(symbol))
        .copied()
        .unwrap_or(false);
    (feed, ready)
}

fn spot_feed(
    catalog: &Catalog,
    symbol: &TradingSymbol,
    shard: Option<&SymbolShard>,
    deployment: Option<&SymbolDeployment>,
    market_data: &BTreeMap<String, MarketDataObservation>,
) -> (LiveContractFeed, bool) {
    let slot = deployment.map_or(0, |deployment| deployment.spec.placement.slot);
    let feed =
        contract_feed(catalog, shard, slot, &symbol.name).unwrap_or_else(|| LiveContractFeed {
            transport: "unknown".to_string(),
            ..LiveContractFeed::default()
        });
    // A discovered spot/perp symbol is not declared in a feed group; its
    // readiness is reported by the discovery-only service for the cell.
    let md = market_data_for(catalog, &symbol.name)
        .or_else(|| shard.and_then(|shard| discovery_market_data(catalog, &shard.spec.cell)));
    let ready = md
        .and_then(|md| market_data.get(&md.name))
        .and_then(|observation| {
            observation
                .symbols
                .iter()
                .find(|row| row.name == symbol.name)
        })
        .is_some_and(|row| row.ready);
    (feed, ready)
}

/// The registration/`LiveContract.feed` block. Uses the same shared
/// derivation as the engine publisher; see [`crate::feed`].
fn contract_feed(
    catalog: &Catalog,
    shard: Option<&SymbolShard>,
    slot: u16,
    symbol: &str,
) -> Option<LiveContractFeed> {
    let shard = shard?;
    let feed = crate::feed::symbol_feed(catalog, shard, symbol, slot)?;
    Some(LiveContractFeed {
        registration: crate::feed::registration_name(
            crate::feed::product_for_symbol(catalog, symbol),
            symbol,
        ),
        transport: feed.transport_label().to_string(),
        subject_prefix: feed.subject_prefix.unwrap_or_default(),
        channel: feed.channel.unwrap_or_default(),
        stream_base: feed.stream_base,
        wire_version: shard.spec.release.wire_version,
    })
}

fn market_data_for<'a>(catalog: &'a Catalog, symbol: &str) -> Option<&'a MarketDataService> {
    catalog
        .market_data_services
        .values()
        .filter(|service| {
            !service.spec.paused
                && catalog
                    .market_data_symbols(service)
                    .iter()
                    .any(|name| name == symbol)
        })
        .min_by_key(|service| {
            (
                catalog.market_data_symbols(service).len(),
                service.name.as_str(),
            )
        })
}

/// Discovery-enabled service for a cell. Options and new spot/perp symbols are
/// not declared statically in the service feed groups; the registration is the
/// feed slice.
fn discovery_market_data<'a>(catalog: &'a Catalog, cell: &str) -> Option<&'a MarketDataService> {
    catalog
        .market_data_services
        .values()
        .filter(|service| {
            !service.spec.paused && service.spec.cell == cell && service.spec.discovery.k8s
        })
        .min_by_key(|service| service.name.as_str())
}

fn option_contract_phase(
    has_deployment: bool,
    engine_ready: bool,
    feed_ready: bool,
    contract_applied: bool,
    calendar: Phase,
) -> LiveContractPhase {
    let calendar_phase = match calendar {
        Phase::CloseOnly => Some(LiveContractPhase::CloseOnly),
        Phase::Expired => Some(LiveContractPhase::Expired),
        Phase::Settling => Some(LiveContractPhase::Settling),
        Phase::Settled => Some(LiveContractPhase::Settled),
        Phase::Delisted => Some(LiveContractPhase::Delisted),
        _ => None,
    };
    if let Some(phase) = calendar_phase {
        return phase;
    }
    if !has_deployment {
        LiveContractPhase::Announced
    } else if !engine_ready {
        LiveContractPhase::Initializing
    } else if !feed_ready {
        LiveContractPhase::FeedPending
    } else if !contract_applied {
        LiveContractPhase::Initializing
    } else {
        match calendar {
            Phase::Listed => LiveContractPhase::Ready,
            Phase::Trading => LiveContractPhase::Trading,
            _ => LiveContractPhase::Ready,
        }
    }
}

fn family_shard_status(
    catalog: &Catalog,
    shard: Option<&SymbolShard>,
) -> Option<crate::model::LiveContractFamilyShard> {
    let shard = shard?;
    if shard.spec.packing.mode != crate::model::PackingMode::Supervisor {
        return None;
    }
    Some(crate::model::LiveContractFamilyShard {
        name: shard.name.clone(),
        phase: format!("{:?}", shard.status.phase).to_ascii_lowercase(),
        ready: shard.status.phase == Phase::Ready,
        replicas: shard.spec.replicas,
        children: catalog.shard_processes(&shard.name) as u32,
    })
}

fn generic_phase(
    has_deployment: bool,
    disabled: bool,
    engine_ready: bool,
    feed_ready: bool,
) -> LiveContractPhase {
    if disabled {
        LiveContractPhase::Delisted
    } else if !has_deployment {
        LiveContractPhase::Announced
    } else if !engine_ready {
        LiveContractPhase::Initializing
    } else if !feed_ready {
        LiveContractPhase::FeedPending
    } else {
        LiveContractPhase::Trading
    }
}

fn generic_message(phase: LiveContractPhase, disabled: bool) -> String {
    match phase {
        LiveContractPhase::Delisted if disabled => "deployment or route disabled".to_string(),
        LiveContractPhase::Announced => "no active deployment".to_string(),
        LiveContractPhase::Initializing => "engine not ready".to_string(),
        LiveContractPhase::FeedPending => "market data not ready".to_string(),
        LiveContractPhase::Trading => "trading".to_string(),
        other => other.as_str().to_string(),
    }
}

fn option_phase_message(spec: &OptionExpirySpec, phase: &Phase, now_ms: u64) -> String {
    match phase {
        Phase::CloseOnly => "close only".to_string(),
        Phase::Expired => "expired; settlement pending".to_string(),
        Phase::Settling => "settling".to_string(),
        Phase::Settled => "settled".to_string(),
        Phase::Delisted => "delisted".to_string(),
        _ => option_expiry_phase(spec, now_ms).1,
    }
}

fn phase_from_chain(phase: Phase) -> LiveContractPhase {
    match phase {
        Phase::Listed => LiveContractPhase::Ready,
        Phase::Trading => LiveContractPhase::Trading,
        Phase::CloseOnly => LiveContractPhase::CloseOnly,
        Phase::Expired => LiveContractPhase::Expired,
        Phase::Settling => LiveContractPhase::Settling,
        Phase::Settled => LiveContractPhase::Settled,
        Phase::Delisted => LiveContractPhase::Delisted,
        _ => LiveContractPhase::Ready,
    }
}

/// The more restrictive of two lifecycle phases. A family stays close-only or
/// settling until every contract leaves that phase.
fn latest_phase(left: LiveContractPhase, right: LiveContractPhase) -> LiveContractPhase {
    fn rank(phase: LiveContractPhase) -> u8 {
        match phase {
            LiveContractPhase::Announced => 0,
            LiveContractPhase::Initializing => 1,
            LiveContractPhase::FeedPending => 2,
            LiveContractPhase::Ready => 3,
            LiveContractPhase::Trading => 4,
            LiveContractPhase::CloseOnly => 5,
            LiveContractPhase::Expired => 6,
            LiveContractPhase::Settling => 7,
            LiveContractPhase::Settled => 8,
            LiveContractPhase::Delisted => 9,
            LiveContractPhase::Failed => 10,
        }
    }
    if rank(left) >= rank(right) {
        left
    } else {
        right
    }
}

/// Phases in which new risk must be refused.
fn phase_is_closed(phase: LiveContractPhase) -> bool {
    matches!(
        phase,
        LiveContractPhase::CloseOnly
            | LiveContractPhase::Expired
            | LiveContractPhase::Settling
            | LiveContractPhase::Settled
            | LiveContractPhase::Delisted
            | LiveContractPhase::Failed
    )
}

fn phase_from_ledger(status: &str) -> Option<Phase> {
    match status.trim().to_ascii_lowercase().as_str() {
        "listed" => Some(Phase::Listed),
        "trading" => Some(Phase::Trading),
        "closeonly" | "close_only" => Some(Phase::CloseOnly),
        "expired" => Some(Phase::Expired),
        "settling" => Some(Phase::Settling),
        "settled" => Some(Phase::Settled),
        "delisted" => Some(Phase::Delisted),
        _ => None,
    }
}

fn option_terms(
    underlying: &crate::model::OptionUnderlyingSpec,
    series: &crate::model::OptionSeriesSpec,
    expiry: &OptionExpirySpec,
    symbol: &TradingSymbol,
) -> LiveContractTerms {
    LiveContractTerms {
        asset_class: symbol.spec.base.class.as_str().to_string(),
        base: underlying.code.clone(),
        quote: underlying.quote.clone(),
        settlement: Some(underlying.settlement.clone()),
        tick: series.price_tick.clone(),
        lot: series.qty_step.clone(),
        price_decimals: crate::validate::decimal_places(&series.price_tick),
        quantity_decimals: crate::validate::decimal_places(&series.qty_step),
        min_order: series.min_order.clone(),
        max_order: series.max_order.clone(),
        max_position: Some(series.max_position.clone()),
        multiplier: Some(series.multiplier.clone()),
        strike: Some(series.strike.clone()),
        right: Some(series.right.clone()),
        exercise_style: Some(series.exercise_style.clone()),
        settlement_style: Some(series.settlement_style.clone()),
        contract_type: None,
        display_alias: None,
        cutoff_before_expiry_ms: None,
        settlement_window_ms: None,
        settlement_fee: None,
        expiry_ts: Some(expiry.expiry_ts),
        last_trade_ts: Some(expiry.last_trade_ts),
        settlement_ts: Some(expiry.settlement_ts),
        fee: crate::model::LiveContractFee {
            maker: series.maker_fee.clone(),
            taker: series.taker_fee.clone(),
        },
        price_band_bps: Some(series.price_band_bps),
        max_leverage: Some(series.max_leverage),
        maintenance_margin: None,
        funding_interval_ms: None,
        fee_asset_policy: Some(symbol.spec.fee_asset_policy.as_str().to_string()),
        stp: Some(symbol.spec.stp.as_str().to_string()),
        volume_unit: Some("base".to_string()),
    }
}

/// Parse the replicated delivery ledger status from its console summary.
/// Delivery statuses serialize as PascalCase (`CloseOnly`, `ExpiryHalt`), so
/// normalize both those and their lowercase wire spellings.
fn delivery_phase_from_ledger(status: &str) -> Option<LiveContractPhase> {
    match status.trim().to_ascii_lowercase().as_str() {
        "listed" => Some(LiveContractPhase::Ready),
        "trading" => Some(LiveContractPhase::Trading),
        "closeonly" | "close_only" => Some(LiveContractPhase::CloseOnly),
        "expiryhalt" | "expiry_halt" | "expired" => Some(LiveContractPhase::Expired),
        "settling" => Some(LiveContractPhase::Settling),
        "settled" => Some(LiveContractPhase::Settled),
        "delisted" => Some(LiveContractPhase::Delisted),
        _ => None,
    }
}

fn delivery_contract_phase(
    contract: &crate::model::DeliveryContractSpec,
    ledger: Option<LiveContractPhase>,
    disabled: bool,
    engine_ready: bool,
    feed_ready: bool,
) -> LiveContractPhase {
    if disabled {
        return LiveContractPhase::Delisted;
    }
    let configured = match contract.status {
        crate::model::DeliveryContractStatus::Listed => LiveContractPhase::Ready,
        crate::model::DeliveryContractStatus::Trading => LiveContractPhase::Trading,
        crate::model::DeliveryContractStatus::CloseOnly => LiveContractPhase::CloseOnly,
        crate::model::DeliveryContractStatus::ExpiryHalt => LiveContractPhase::Expired,
        crate::model::DeliveryContractStatus::Settling => LiveContractPhase::Settling,
        crate::model::DeliveryContractStatus::Settled => LiveContractPhase::Settled,
        crate::model::DeliveryContractStatus::Delisted => LiveContractPhase::Delisted,
    };
    // The desired CR spec is only the initial lifecycle. Once the expiry worker
    // advances the replicated contract, that observed phase is authoritative
    // and must not be regressed to `trading` by the stale spec.
    let lifecycle = ledger.unwrap_or(configured);
    if phase_is_closed(lifecycle) {
        return lifecycle;
    }
    if !engine_ready {
        return LiveContractPhase::Initializing;
    }
    if !feed_ready {
        return LiveContractPhase::FeedPending;
    }
    lifecycle
}

fn delivery_phase_message(phase: LiveContractPhase, disabled: bool) -> String {
    match phase {
        LiveContractPhase::Delisted if disabled => "deployment disabled".to_string(),
        LiveContractPhase::Initializing => "engine not ready".to_string(),
        LiveContractPhase::FeedPending => "market data not ready".to_string(),
        LiveContractPhase::Ready => "listed; waiting for trading".to_string(),
        LiveContractPhase::Trading => "trading".to_string(),
        LiveContractPhase::CloseOnly => "close only".to_string(),
        LiveContractPhase::Expired => "expiry halt; settlement pending".to_string(),
        LiveContractPhase::Settling => "settling".to_string(),
        LiveContractPhase::Settled => "settled".to_string(),
        LiveContractPhase::Delisted => "delisted".to_string(),
        other => other.as_str().to_string(),
    }
}

fn delivery_terms(
    symbol: &TradingSymbol,
    contract: &crate::model::DeliveryContractSpec,
) -> LiveContractTerms {
    LiveContractTerms {
        asset_class: symbol.spec.base.class.as_str().to_string(),
        base: symbol.spec.base.code.clone(),
        quote: symbol.spec.quote.code.clone(),
        settlement: Some(symbol.spec.base.code.clone()),
        tick: contract.price_tick.clone(),
        lot: contract.qty_step.clone(),
        price_decimals: Some(crate::validate::decimal_places(&contract.price_tick).unwrap_or(0)),
        quantity_decimals: Some(crate::validate::decimal_places(&contract.qty_step).unwrap_or(0)),
        min_order: contract.min_order.clone(),
        max_order: contract.max_order.clone(),
        max_position: Some(contract.max_position.clone()),
        multiplier: Some(contract.multiplier.clone()),
        strike: None,
        right: None,
        exercise_style: None,
        settlement_style: Some("cash".to_string()),
        contract_type: Some(contract.contract_type.as_str().to_string()),
        display_alias: contract.display_alias.clone(),
        expiry_ts: Some(contract.expiry_ts),
        last_trade_ts: Some(contract.effective_last_trade_ts()),
        settlement_ts: Some(contract.effective_settlement_ts()),
        cutoff_before_expiry_ms: Some(contract.cutoff_before_expiry_ms),
        settlement_window_ms: Some(contract.settlement_window_ms),
        settlement_fee: Some(contract.effective_settlement_fee()),
        fee: crate::model::LiveContractFee {
            maker: contract.maker_fee.clone(),
            taker: contract.taker_fee.clone(),
        },
        price_band_bps: Some(contract.price_band_bps),
        max_leverage: Some(contract.max_leverage),
        maintenance_margin: Some(contract.maintenance_margin.clone()),
        funding_interval_ms: None,
        fee_asset_policy: Some("base".to_string()),
        stp: Some(symbol.spec.stp.as_str().to_string()),
        volume_unit: Some("base".to_string()),
    }
}

fn spot_terms(symbol: &TradingSymbol) -> LiveContractTerms {
    LiveContractTerms {
        asset_class: symbol.spec.base.class.as_str().to_string(),
        base: symbol.spec.base.code.clone(),
        quote: symbol.spec.quote.code.clone(),
        settlement: Some(symbol.spec.quote.code.clone()),
        tick: symbol.spec.price_tick.clone(),
        lot: symbol.spec.base_lot.clone(),
        price_decimals: Some(symbol.spec.price_decimals),
        quantity_decimals: crate::validate::decimal_places(&symbol.spec.base_lot),
        min_order: String::new(),
        max_order: String::new(),
        max_position: None,
        multiplier: Some("1".to_string()),
        strike: None,
        right: None,
        exercise_style: None,
        settlement_style: None,
        contract_type: None,
        display_alias: None,
        cutoff_before_expiry_ms: None,
        settlement_window_ms: None,
        settlement_fee: None,
        expiry_ts: None,
        last_trade_ts: None,
        settlement_ts: None,
        fee: crate::model::LiveContractFee::default(),
        price_band_bps: None,
        max_leverage: None,
        maintenance_margin: None,
        funding_interval_ms: None,
        fee_asset_policy: Some(symbol.spec.fee_asset_policy.as_str().to_string()),
        stp: Some(symbol.spec.stp.as_str().to_string()),
        volume_unit: Some("base".to_string()),
    }
}

fn perp_terms(symbol: &TradingSymbol, market: &crate::model::PerpMarket) -> LiveContractTerms {
    LiveContractTerms {
        asset_class: symbol.spec.base.class.as_str().to_string(),
        base: symbol.spec.base.code.clone(),
        quote: symbol.spec.quote.code.clone(),
        settlement: Some(symbol.spec.quote.code.clone()),
        tick: symbol.spec.price_tick.clone(),
        lot: symbol.spec.base_lot.clone(),
        price_decimals: Some(symbol.spec.price_decimals),
        quantity_decimals: crate::validate::decimal_places(&symbol.spec.base_lot),
        min_order: String::new(),
        max_order: market.max_order.clone(),
        max_position: Some(market.max_position.clone()),
        multiplier: Some("1".to_string()),
        strike: None,
        right: None,
        exercise_style: None,
        settlement_style: None,
        contract_type: None,
        display_alias: None,
        cutoff_before_expiry_ms: None,
        settlement_window_ms: None,
        settlement_fee: None,
        expiry_ts: None,
        last_trade_ts: None,
        settlement_ts: None,
        fee: crate::model::LiveContractFee {
            maker: market.maker_fee.clone(),
            taker: market.taker_fee.clone(),
        },
        price_band_bps: Some(market.price_band_bps),
        max_leverage: Some(market.max_leverage),
        maintenance_margin: Some(market.maintenance_margin.clone()),
        funding_interval_ms: Some(market.funding_interval_ms),
        fee_asset_policy: Some(symbol.spec.fee_asset_policy.as_str().to_string()),
        stp: Some(symbol.spec.stp.as_str().to_string()),
        volume_unit: Some("base".to_string()),
    }
}

/// Fallback tombstone retention for products without a listing calendar.
pub const DEFAULT_TOMBSTONE_RETENTION_MS: u64 = 7 * 86_400_000;

fn option_retention_until(
    service: &OptionLedgerService,
    expiry: &OptionExpirySpec,
    now_ms: u64,
) -> u64 {
    let keep_days = service
        .spec
        .listing
        .as_ref()
        .map_or(7, |listing| listing.retention.keep_expired_days);
    expiry
        .settlement_ts
        .saturating_add(expiry.settlement_delay_ms)
        .saturating_add(u64::from(keep_days).saturating_mul(86_400_000))
        .max(now_ms)
}

pub(crate) fn option_family(code: &str, expiry: &str) -> String {
    let suffix = expiry.rsplit_once('-').map_or(expiry, |(_, suffix)| suffix);
    format!("{}-{suffix}", code.to_ascii_uppercase())
}

fn contract_name(product: LiveProduct, contract_id: &str) -> String {
    dns_label(&format!("{}-{contract_id}", product.as_str()))
}

fn contract_hash(terms: &LiveContractTerms) -> String {
    let bytes = serde_json::to_vec(terms).unwrap_or_default();
    format!("blake3:{}", blake3::hash(&bytes).to_hex())
}

fn ledger_addr(name: &str, namespace: &str, api_port: u16) -> String {
    format!(
        "{}.{}.svc.cluster.local:{api_port}",
        dns_label(name),
        service_namespace(namespace)
    )
}

fn service_namespace(namespace: &str) -> String {
    if namespace.trim().is_empty() {
        crate::crd::DEFAULT_NAMESPACE.to_string()
    } else {
        namespace.to_string()
    }
}

fn cell_for_shard(catalog: &Catalog, shard: Option<&SymbolShard>, fallback: &str) -> String {
    shard
        .map(|shard| shard.spec.cell.clone())
        .filter(|cell| !cell.is_empty())
        .or_else(|| {
            catalog
                .cells
                .values()
                .find(|cell| cell.name == fallback || cell.namespace == fallback)
                .map(|cell| cell.name.clone())
        })
        .unwrap_or_default()
}

fn is_option_symbol(catalog: &Catalog, symbol: &str) -> bool {
    catalog
        .option_series
        .values()
        .any(|series| series.spec.symbol == symbol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spot_terms_carry_the_symbol_precision_configuration() {
        let symbol = TradingSymbol {
            name: "btcusdt".to_string(),
            namespace: String::new(),
            spec: crate::model::TradingSymbolSpec {
                symbol_id: 1,
                base: crate::model::AssetId {
                    code: "BTC".to_string(),
                    class: crate::model::AssetClass::Crypto,
                    decimals: 8,
                },
                quote: crate::model::AssetId {
                    code: "USDT".to_string(),
                    class: crate::model::AssetClass::Stablecoin,
                    decimals: 6,
                },
                price_decimals: 2,
                price_tick: "0.01".to_string(),
                base_lot: "0.0001".to_string(),
                fee_asset_policy: crate::model::FeeAssetPolicy::Quote,
                stp: crate::model::StpMode::CancelResting,
                owner: String::new(),
                generation: 1,

                market_hours: None,
            },
            status: Default::default(),
        };
        let terms = spot_terms(&symbol);
        assert_eq!(terms.tick, "0.01");
        assert_eq!(terms.lot, "0.0001");
        assert_eq!(terms.price_decimals, Some(2));
        assert_eq!(terms.quantity_decimals, Some(4));
    }

    #[test]
    fn option_families_are_expiry_scoped() {
        assert_eq!(option_family("QQQ", "qqq-261225"), "QQQ-261225");
        assert_eq!(option_family("qqq", "qqq-261226"), "QQQ-261226");
        assert_ne!(
            option_family("QQQ", "qqq-261225"),
            option_family("QQQ", "qqq-261226")
        );
    }

    fn delivery_contract(status: &str) -> crate::model::DeliveryContractSpec {
        serde_json::from_value(serde_json::json!({
            "symbol": "btcusd-270326",
            "expiryTs": 1_806_048_000_000u64,
            "status": status,
        }))
        .expect("delivery contract fixture")
    }

    #[test]
    fn delivery_ledger_status_is_parsed_from_console_summary_spellings() {
        for (status, expected) in [
            ("Listed", LiveContractPhase::Ready),
            ("Trading", LiveContractPhase::Trading),
            ("CloseOnly", LiveContractPhase::CloseOnly),
            ("close_only", LiveContractPhase::CloseOnly),
            ("ExpiryHalt", LiveContractPhase::Expired),
            ("expiry_halt", LiveContractPhase::Expired),
            ("Settling", LiveContractPhase::Settling),
            ("Settled", LiveContractPhase::Settled),
            ("Delisted", LiveContractPhase::Delisted),
        ] {
            assert_eq!(
                delivery_phase_from_ledger(status),
                Some(expected),
                "{status}"
            );
        }
        assert_eq!(delivery_phase_from_ledger("unknown"), None);
    }

    #[test]
    fn delivery_phase_never_regresses_to_a_stale_spec_status() {
        let contract = delivery_contract("Trading");
        assert_eq!(
            delivery_contract_phase(
                &contract,
                Some(LiveContractPhase::Delisted),
                false,
                true,
                true,
            ),
            LiveContractPhase::Delisted
        );
        assert_eq!(
            delivery_contract_phase(
                &contract,
                Some(LiveContractPhase::CloseOnly),
                false,
                true,
                true,
            ),
            LiveContractPhase::CloseOnly
        );
        assert_eq!(
            delivery_contract_phase(
                &contract,
                Some(LiveContractPhase::Trading),
                false,
                true,
                true,
            ),
            LiveContractPhase::Trading
        );
        assert_eq!(
            delivery_phase_message(LiveContractPhase::Delisted, false),
            "delisted"
        );
    }

    #[test]
    fn delivery_phase_keeps_engine_and_feed_readiness_until_lifecycle_progresses() {
        let contract = delivery_contract("Trading");
        assert_eq!(
            delivery_contract_phase(&contract, None, false, false, true),
            LiveContractPhase::Initializing
        );
        assert_eq!(
            delivery_contract_phase(&contract, None, false, true, false),
            LiveContractPhase::FeedPending
        );
        assert_eq!(
            delivery_contract_phase(&contract, None, false, true, true),
            LiveContractPhase::Trading
        );
        // A terminal ledger phase is reported even while the engine is down;
        // otherwise a delisted contract could fall back to "initializing".
        assert_eq!(
            delivery_contract_phase(
                &contract,
                Some(LiveContractPhase::Delisted),
                false,
                false,
                false,
            ),
            LiveContractPhase::Delisted
        );
        assert_eq!(
            delivery_contract_phase(
                &contract,
                Some(LiveContractPhase::Trading),
                true,
                true,
                true,
            ),
            LiveContractPhase::Delisted
        );
    }
}
