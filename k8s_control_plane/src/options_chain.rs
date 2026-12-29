//! Pure materialization of a daily options chain.
//!
//! `materialize` turns one planner result into the exact catalog objects a
//! date needs: `OptionExpiry`, `OptionSeries`, `TradingSymbol`,
//! `SymbolDeployment`, `SymbolRoute` and the `OptionLedgerService` binding
//! union. It never talks to Kubernetes; the operator applies the returned
//! objects and reports immutable conflicts instead of overwriting them.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use crate::model::AssetClass;
use crate::model::AssetId;
use crate::model::DeploymentSpec;
use crate::model::DeploymentState;
use crate::model::FeeAssetPolicy;
use crate::model::OptionContractBinding;
use crate::model::OptionExpiry;
use crate::model::OptionExpirySpec;
use crate::model::OptionLedgerService;
use crate::model::OptionSeries;
use crate::model::OptionSeriesSpec;
use crate::model::Placement;
use crate::model::RouteSpec;
use crate::model::RouteState;
use crate::model::StpMode;
use crate::model::SymbolDeployment;
use crate::model::SymbolRoute;
use crate::model::SymbolShard;
use crate::model::TradingSymbol;
use crate::model::TradingSymbolSpec;
use crate::options_plan;
use crate::options_plan::ChainPlan;
use crate::options_plan::PlanContext;
use crate::store::Catalog;

/// Objects that do not exist yet. Existing objects are verified against the
/// desired spec and omitted from the create lists.
#[derive(Debug, Clone)]
pub struct ChainMaterialization {
    pub plan: ChainPlan,
    pub expiries: Vec<OptionExpiry>,
    pub series: Vec<OptionSeries>,
    pub symbols: Vec<TradingSymbol>,
    /// Per-expiry supervisor shards to create before their deployments.
    pub shards: Vec<SymbolShard>,
    pub deployments: Vec<SymbolDeployment>,
    pub routes: Vec<SymbolRoute>,
    /// Full sorted binding union for the ledger service.
    pub bindings: Vec<OptionContractBinding>,
    pub changed: bool,
}

/// Build the desired objects for one `OptionLedgerService` listing.
///
/// `anchor` is the resolved strike anchor (fixed, live index or previous
/// close). Any planner conflict, immutable-field mismatch, missing shard or
/// occupied slot is an error: the operator must not partially materialize a
/// date.
pub fn materialize(
    catalog: &Catalog,
    service: &OptionLedgerService,
    now_ms: u64,
    anchor: Option<&str>,
) -> Result<ChainMaterialization, String> {
    materialize_with_retired(catalog, service, now_ms, anchor, &BTreeSet::new())
}

/// Date suffix (`YYMMDD`) of a generated `OptionExpiry` name.
pub fn option_date_label(expiry_name: &str) -> &str {
    expiry_name
        .rsplit_once('-')
        .map_or(expiry_name, |(_, date)| date)
}

/// Materialize a listing while suppressing dates the operator already retired.
///
/// A date can retire before its calendar expires (for example an explicitly
/// closed lab chain) or after its expiry while the planner clock still sees the
/// trading day. The persistent retired-date annotation prevents the planner
/// from resurrecting its generated objects on the next reconcile.
pub fn materialize_with_retired(
    catalog: &Catalog,
    service: &OptionLedgerService,
    now_ms: u64,
    anchor: Option<&str>,
    retired_dates: &BTreeSet<String>,
) -> Result<ChainMaterialization, String> {
    let listing = service
        .spec
        .listing
        .as_ref()
        .ok_or_else(|| "spec.listing is not configured".to_string())?;
    if !listing.enabled {
        return Err("spec.listing.enabled is false".to_string());
    }
    let namespace = service_namespace(catalog, service);
    let underlying = catalog
        .option_underlying(&listing.underlying)
        .ok_or_else(|| format!("unknown option underlying {}", listing.underlying))?;
    let template_shard_name = listing.placement.template_shard_name();
    let template = resolve_template_shard(catalog, service)
        .ok_or_else(|| format!("unknown placement shard {template_shard_name}"))?;
    let shard = &template;
    let per_expiry = listing.placement.shard_per_expiry;
    let existing_slots: Vec<(u16, String)> = catalog
        .deployments
        .values()
        .filter(|deployment| {
            deployment.spec.shard_ref == template_shard_name
                && deployment.spec.desired_state != DeploymentState::Disabled
        })
        .map(|deployment| {
            (
                deployment.spec.placement.slot,
                deployment.spec.symbol_ref.clone(),
            )
        })
        .collect();
    let existing_series: BTreeSet<String> = catalog.option_series.keys().cloned().collect();
    // Reapplying the checked-in OptionLedgerService manifest replaces its
    // operator-maintained `spec.contracts` with only the static bindings.
    // Recover active generated bindings from the live OptionSeries/TradingSymbol
    // CRs, and use paused generated dates only to freeze their planning dates
    // without adding invalid bindings to the ledger service.
    let mut recovered_bindings = recover_generated_bindings(catalog, service);
    if !retired_dates.is_empty() {
        recovered_bindings.retain(|binding| {
            catalog
                .option_series
                .get(&binding.series)
                .is_none_or(|series| {
                    !retired_dates.contains(option_date_label(&series.spec.expiry))
                })
        });
    }
    let bindings_recovered = recovered_bindings != service.spec.contracts;
    let mut plan_bindings = recovered_bindings.clone();
    for binding in paused_generated_bindings(catalog, service) {
        if !retired_dates.is_empty()
            && catalog
                .option_series
                .get(&binding.series)
                .is_some_and(|series| {
                    retired_dates.contains(option_date_label(&series.spec.expiry))
                })
        {
            continue;
        }
        if !plan_bindings.iter().any(|existing| {
            existing.series == binding.series
                || existing.contract == binding.contract
                || existing.target == binding.target
        }) {
            plan_bindings.push(binding);
        }
    }
    // In per-expiry mode each date gets its own shard, so the planner's
    // single-shard capacity/slot context would be wrong. Allocate per shard
    // below after the date list and the shard templates are known.
    let (shard_capacity, http_base_port, plan_slots) = if per_expiry {
        (None, None, Vec::new())
    } else {
        (
            Some(u32::from(shard.spec.packing.max_processes_per_pod)),
            Some(shard.spec.network.http_base_port),
            existing_slots.clone(),
        )
    };
    let listing_for_plan;
    let listing = if retired_dates.is_empty() {
        listing
    } else {
        let mut with_retired = listing.clone();
        with_retired.retired_dates = retired_dates.iter().cloned().collect();
        listing_for_plan = with_retired;
        &listing_for_plan
    };
    let mut plan = options_plan::plan_chain(
        listing,
        &PlanContext {
            now_ms,
            underlying: &listing.underlying,
            anchor,
            bindings: &plan_bindings,
            existing_series: &existing_series,
            shard_capacity,
            http_base_port,
            existing_slots: &plan_slots,
        },
    );
    if !retired_dates.is_empty() && !plan.expiries.is_empty() {
        let planned_before = plan
            .expiries
            .iter()
            .flat_map(|expiry| expiry.contracts.iter())
            .filter(|contract| !contract.existing)
            .count() as u32;
        plan.expiries
            .retain(|planned| !retired_dates.contains(option_date_label(&planned.expiry)));
        if let Some(capacity) = plan.capacity.as_mut() {
            let planned_after = plan
                .expiries
                .iter()
                .flat_map(|expiry| expiry.contracts.iter())
                .filter(|contract| !contract.existing)
                .count() as u32;
            let removed = planned_before.saturating_sub(planned_after);
            capacity.planned_contracts = capacity.planned_contracts.saturating_sub(removed);
            capacity.remaining = capacity.remaining.saturating_add(i64::from(removed));
        }
        if plan
            .capacity
            .as_ref()
            .is_some_and(|capacity| capacity.remaining >= 0)
        {
            plan.conflicts
                .retain(|conflict| conflict.code != "capacity_exceeded");
        }
    }
    if !plan.conflicts.is_empty() {
        return Err(format!(
            "planner conflicts: {}",
            plan.conflicts
                .iter()
                .map(|conflict| format!("{}: {}", conflict.code, conflict.message))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    // An empty plan is a no-op: every live date may already be frozen by its
    // bindings, or the calendar may have no upcoming session. Missing anchors
    // are reported as planner conflicts above.
    let mut expiries = Vec::new();
    let mut series_objects = Vec::new();
    let mut symbols = Vec::new();
    let mut shards = Vec::new();
    let mut deployments = Vec::new();
    let mut routes = Vec::new();
    let mut bindings = recovered_bindings;
    let mut changed = bindings_recovered;
    let mut per_expiry_index = 0u16;

    for planned_expiry in &plan.expiries {
        if planned_expiry.contracts.is_empty() {
            continue;
        }
        // A date created before the current naming policy keeps its existing
        // shard: renaming a generated shard would recreate its StatefulSet and
        // discard the per-contract order books. New dates use the deterministic
        // `<target>-<YYMMDD>` name.
        let existing_shard = if per_expiry {
            let planned: BTreeSet<&str> = planned_expiry
                .contracts
                .iter()
                .map(|contract| contract.series.as_str())
                .collect();
            let mut refs: BTreeSet<String> = catalog
                .deployments
                .values()
                .filter(|deployment| {
                    planned.contains(deployment.spec.symbol_ref.as_str())
                        && deployment.spec.desired_state != DeploymentState::Disabled
                })
                .map(|deployment| deployment.spec.shard_ref.clone())
                .collect();
            if refs.len() > 1 {
                return Err(format!(
                    "expiry {} is split across shards {}",
                    planned_expiry.expiry,
                    refs.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
            refs.pop_first()
        } else {
            None
        };
        let shard_name = existing_shard.unwrap_or_else(|| {
            if per_expiry {
                per_expiry_shard_name(&listing.placement.shard, &planned_expiry.expiry)
            } else {
                template_shard_name.to_string()
            }
        });
        let (expiry_shard, shard_is_new) = match catalog.shards.get(&shard_name) {
            Some(existing) => (existing.clone(), false),
            None if per_expiry => (
                per_expiry_shard(
                    shard,
                    service,
                    &namespace,
                    &shard_name,
                    &planned_expiry.expiry,
                    per_expiry_index,
                )?,
                true,
            ),
            None => {
                return Err(format!("unknown placement shard {shard_name}"));
            }
        };
        if shard_is_new {
            shards.push(expiry_shard.clone());
            changed = true;
        }
        let mut used_slots: BTreeSet<u16> = catalog
            .deployments
            .values()
            .filter(|deployment| {
                deployment.spec.shard_ref == expiry_shard.name
                    && deployment.spec.desired_state != DeploymentState::Disabled
            })
            .map(|deployment| deployment.spec.placement.slot)
            .collect();
        let mut next_slot = 0u16;
        let expiry = OptionExpiry {
            name: planned_expiry.expiry.clone(),
            namespace: namespace.clone(),
            spec: OptionExpirySpec {
                expiry_ts: planned_expiry.expiry_ts,
                last_trade_ts: planned_expiry.last_trade_ts,
                settlement_ts: planned_expiry.settlement_ts,
                open_ts: planned_expiry.open_ts,
                cutoff_ms: listing.session.cutoff_ms,
                settlement_delay_ms: listing.session.settlement_delay_ms,
                delist_after_ms: listing.session.delist_after_ms,
                settlement_sources: listing.settlement.sources.clone(),
                settlement_price: listing.settlement.fallback_price.clone(),
                // The fallback price is one settlement source. A lab policy
                // with no external sources must not require a quorum it can
                // never satisfy; keep the generated CR inside the configured
                // source budget.
                min_sources: {
                    let available = listing.settlement.sources.len()
                        + usize::from(!listing.settlement.fallback_price.trim().is_empty());
                    listing.settlement.min_sources.clamp(1, available.max(1))
                },
                quorum_bps: f64::from(listing.settlement.quorum_bps),
                max_source_age_ms: listing.settlement.max_source_age_ms,
                auto_exercise: true,
                admin_close: false,
                admin_close_price: String::new(),
            },
            status: Default::default(),
        };
        match catalog.option_expiries.get(&expiry.name) {
            Some(existing) if existing.spec == expiry.spec => {}
            Some(_) => {
                return Err(format!(
                    "OptionExpiry {} exists with different terms",
                    expiry.name
                ));
            }
            None => {
                expiries.push(expiry.clone());
                changed = true;
            }
        }

        for contract in &planned_expiry.contracts {
            let existing_deployment = catalog
                .deployments
                .values()
                .find(|deployment| deployment.spec.symbol_ref == contract.series);
            let (slot, http_port) = if per_expiry {
                let slot = if let Some(existing) = existing_deployment {
                    if existing.spec.shard_ref != expiry_shard.name {
                        return Err(format!(
                            "SymbolDeployment {} is attached to shard {}; delete it before moving the contract to {}",
                            existing.name, existing.spec.shard_ref, expiry_shard.name
                        ));
                    }
                    existing.spec.placement.slot
                } else {
                    while used_slots.contains(&next_slot) {
                        next_slot = next_slot.saturating_add(1);
                    }
                    let slot = next_slot;
                    next_slot = next_slot.saturating_add(1);
                    slot
                };
                let http_port = expiry_shard
                    .spec
                    .network
                    .http_base_port
                    .checked_add(slot)
                    .ok_or_else(|| {
                        format!(
                            "shard {} http port overflows for slot {slot}",
                            expiry_shard.name
                        )
                    })?;
                (slot, http_port)
            } else {
                (contract.slot, contract.http_port)
            };
            let capacity = expiry_shard.spec.packing.max_processes_per_pod;
            if u32::from(slot) >= u32::from(capacity) {
                return Err(format!(
                    "shard {} hosts {capacity} children per pod; {} needs slot {slot}",
                    expiry_shard.name, contract.series
                ));
            }
            used_slots.insert(slot);
            let series = OptionSeries {
                name: contract.series.clone(),
                namespace: namespace.clone(),
                spec: OptionSeriesSpec {
                    underlying: listing.underlying.clone(),
                    expiry: planned_expiry.expiry.clone(),
                    symbol: contract.symbol.clone(),
                    strike: contract.strike.clone(),
                    right: contract.right.clone(),
                    multiplier: listing.contract.multiplier.clone(),
                    price_tick: listing.contract.price_tick.clone(),
                    qty_step: listing.contract.qty_step.clone(),
                    min_order: listing.contract.min_order.clone(),
                    max_order: listing.contract.max_order.clone(),
                    max_position: listing.contract.max_position.clone(),
                    max_exercise: listing.contract.max_exercise.clone(),
                    maker_fee: listing.contract.maker_fee.clone(),
                    taker_fee: listing.contract.taker_fee.clone(),
                    exercise_fee: listing.contract.exercise_fee.clone(),
                    settlement_fee: listing.contract.settlement_fee.clone(),
                    price_band_bps: listing.contract.price_band_bps,
                    max_leverage: listing.contract.max_leverage,
                    insurance_pool: listing.contract.insurance_pool,
                    exercise_style: listing.contract.exercise_style.clone(),
                    settlement_style: listing.contract.settlement_style.clone(),
                    generation: 1,
                },
                status: Default::default(),
            };
            match catalog.option_series.get(&series.name) {
                Some(existing) if existing.spec == series.spec => {}
                Some(_) => {
                    return Err(format!(
                        "OptionSeries {} exists with different terms",
                        series.name
                    ));
                }
                None => {
                    series_objects.push(series.clone());
                    changed = true;
                }
            }

            let symbol = TradingSymbol {
                name: contract.symbol.clone(),
                namespace: namespace.clone(),
                spec: TradingSymbolSpec {
                    symbol_id: contract.symbol_id,
                    base: AssetId {
                        code: underlying.spec.code.clone(),
                        class: parse_asset_class(&listing.contract.base_class)?,
                        decimals: listing.contract.base_decimals,
                    },
                    quote: AssetId {
                        code: underlying.spec.quote.clone(),
                        class: parse_asset_class(&listing.contract.quote_class)?,
                        decimals: listing.contract.quote_decimals,
                    },
                    price_decimals: decimal_places(&listing.contract.price_tick)?,
                    price_tick: listing.contract.price_tick.clone(),
                    base_lot: listing.contract.qty_step.clone(),
                    fee_asset_policy: parse_fee_asset_policy(&listing.contract.fee_asset_policy)?,
                    stp: parse_stp(&listing.contract.stp)?,
                    owner: service.name.clone(),
                    generation: 1,

                    market_hours: None,
                },
                status: Default::default(),
            };
            match catalog.symbols.get(&symbol.name) {
                Some(existing) if existing.spec == symbol.spec => {}
                Some(_) => {
                    return Err(format!(
                        "TradingSymbol {} exists with different terms",
                        symbol.name
                    ));
                }
                None => {
                    symbols.push(symbol.clone());
                    changed = true;
                }
            }

            let deployment_name = format!("{}-q1", contract.series);
            if let Some(existing) = catalog.deployments.values().find(|deployment| {
                deployment.spec.symbol_ref == contract.series && deployment.name != deployment_name
            }) {
                return Err(format!(
                    "TradingSymbol {} already has deployment {}",
                    contract.series, existing.name
                ));
            }
            let deployment = SymbolDeployment {
                name: deployment_name.clone(),
                namespace: namespace.clone(),
                spec: DeploymentSpec {
                    symbol_ref: contract.series.clone(),
                    generation: 1,
                    shard_ref: expiry_shard.name.clone(),
                    placement: Placement { slot, http_port },
                    raft_id_offset: 0,
                    image: None,
                    resources: None,
                    config_hash: String::new(),
                    desired_state: DeploymentState::Active,
                },
                status: Default::default(),
            };
            match catalog.deployments.get(&deployment.name) {
                Some(existing) if existing.spec == deployment.spec => {}
                Some(_) => {
                    return Err(format!(
                        "SymbolDeployment {} exists with different terms",
                        deployment.name
                    ));
                }
                None => {
                    deployments.push(deployment.clone());
                    changed = true;
                }
            }

            let route = SymbolRoute {
                name: contract.series.clone(),
                namespace: namespace.clone(),
                spec: RouteSpec {
                    symbol_ref: contract.series.clone(),
                    cell_ref: service.spec.cell.clone(),
                    active_deployment_ref: deployment_name.clone(),
                    previous_deployment_ref: None,
                    state: RouteState::Active,
                },
                status: Default::default(),
            };
            match catalog.routes.get(&route.name) {
                Some(existing) if existing.spec == route.spec => {}
                Some(_) => {
                    return Err(format!(
                        "SymbolRoute {} exists with different terms",
                        route.name
                    ));
                }
                None => {
                    routes.push(route.clone());
                    changed = true;
                }
            }

            let binding = OptionContractBinding {
                contract: contract.contract,
                target: contract.target,
                series: contract.series.clone(),
                // The BFF's `engineId` is a Raft leader hint, not the
                // contract id; 0 is a valid member ordinal for a supervisor
                // target. The deterministic contract id is `contract` and
                // `target`, which the ledger and BFF use for routing.
                engine_id: 0,
            };
            if let Some(existing) = bindings.iter().find(|existing| {
                existing.contract == binding.contract
                    || existing.target == binding.target
                    || existing.series == binding.series
            }) {
                if existing.contract != binding.contract
                    || existing.target != binding.target
                    || existing.series != binding.series
                {
                    return Err(format!(
                        "contract binding {} collides with existing contract={} target={} series={}",
                        binding.series, existing.contract, existing.target, existing.series
                    ));
                }
            } else {
                bindings.push(binding);
                changed = true;
            }
        }
        if per_expiry {
            per_expiry_index = per_expiry_index.saturating_add(1);
        }
    }

    bindings.sort_by_key(|binding| binding.contract);
    let mut seen = BTreeMap::new();
    for binding in &bindings {
        if let Some(existing) = seen.insert(binding.contract, binding.series.clone())
            && existing != binding.series
        {
            return Err(format!(
                "contract {} is bound to both {} and {}",
                binding.contract, existing, binding.series
            ));
        }
    }
    if bindings != service.spec.contracts {
        changed = true;
    }

    Ok(ChainMaterialization {
        plan,
        expiries,
        series: series_objects,
        symbols,
        shards,
        deployments,
        routes,
        bindings,
        changed,
    })
}

/// Resolve the supervisor shard used to clone per-expiry date shards. Prefer
/// the live `SymbolShard` CR (so edits to it are picked up immediately) and
/// fall back to the status snapshot recorded by the operator before an expired
/// template shard was deleted.
pub fn resolve_template_shard(
    catalog: &Catalog,
    service: &OptionLedgerService,
) -> Option<SymbolShard> {
    let listing = service.spec.listing.as_ref()?;
    let name = listing.placement.template_shard_name();
    if let Some(shard) = catalog.shards.get(name) {
        return Some(shard.clone());
    }
    if !listing.placement.shard_per_expiry {
        return None;
    }
    service
        .status
        .template_shard
        .as_ref()
        .filter(|template| template.name == name)
        .map(|template| SymbolShard {
            name: template.name.clone(),
            namespace: service_namespace(catalog, service),
            spec: template.spec.clone(),
            status: Default::default(),
        })
}

/// Restore generated bindings that are present as live `OptionSeries` and
/// `TradingSymbol` CRs but missing from `service.spec.contracts` (for example
/// after a declarative manifest re-apply reset the binding union).
fn recover_generated_bindings(
    catalog: &Catalog,
    service: &OptionLedgerService,
) -> Vec<OptionContractBinding> {
    let Some(listing) = service.spec.listing.as_ref() else {
        return service.spec.contracts.clone();
    };
    let active_deployment = |series: &str| {
        catalog.deployments.values().any(|deployment| {
            deployment.spec.symbol_ref == series
                && deployment.spec.desired_state != DeploymentState::Disabled
        })
    };
    let generated_series: BTreeSet<&str> = catalog
        .option_series
        .values()
        .filter(|series| series.spec.underlying == listing.underlying)
        .filter(|series| {
            catalog
                .symbols
                .get(&series.spec.symbol)
                .is_some_and(|symbol| symbol.spec.owner == service.name)
        })
        .map(|series| series.name.as_str())
        .collect();
    // A declarative manifest re-apply can leave bindings for generated dates
    // whose shard was paused (deployments Disabled). Those bindings fail
    // render validation, so keep only active generated dates and let the
    // immutable OptionSeries/TradingSymbol CRs freeze paused dates below.
    let mut bindings: Vec<OptionContractBinding> = service
        .spec
        .contracts
        .iter()
        .filter(|binding| {
            !generated_series.contains(binding.series.as_str())
                || active_deployment(&binding.series)
        })
        .cloned()
        .collect();
    let mut inferred = Vec::new();
    for series in catalog.option_series.values() {
        if series.spec.underlying != listing.underlying {
            continue;
        }
        let Some(symbol) = catalog.symbols.get(&series.spec.symbol) else {
            continue;
        };
        // Generated chain symbols are owned by this OptionLedgerService;
        // static manifest contracts have their own bindings already.
        if symbol.spec.owner != service.name {
            continue;
        }
        let Some(_expiry) = catalog.option_expiry(&series.spec.expiry) else {
            continue;
        };
        // Keep recovering active generated bindings, even after the calendar
        // date's Delisted/Settled phase: the ledger may still be settling an
        // old date, and retirement (`retire_option_chains`) deletes the
        // objects only after the ledger reports Delisted. Paused generated
        // dates with no active deployment are intentionally left unbound.
        if !active_deployment(&series.name) {
            continue;
        }
        let contract = symbol.spec.symbol_id;
        let target = u64::from(contract);
        if bindings.iter().any(|binding| {
            binding.series == series.name
                || binding.contract == contract
                || binding.target == target
        }) || inferred.iter().any(|binding: &OptionContractBinding| {
            binding.series == series.name
                || binding.contract == contract
                || binding.target == target
        }) {
            continue;
        }
        inferred.push(OptionContractBinding {
            contract,
            target,
            series: series.name.clone(),
            // Generated daily bindings use the supervisor leader hint 0.
            engine_id: 0,
        });
    }
    bindings.extend(inferred);
    bindings
}

fn paused_generated_bindings(
    catalog: &Catalog,
    service: &OptionLedgerService,
) -> Vec<OptionContractBinding> {
    let Some(listing) = service.spec.listing.as_ref() else {
        return Vec::new();
    };
    let active_deployment = |series: &str| {
        catalog.deployments.values().any(|deployment| {
            deployment.spec.symbol_ref == series
                && deployment.spec.desired_state != DeploymentState::Disabled
        })
    };
    catalog
        .option_series
        .values()
        .filter(|series| series.spec.underlying == listing.underlying)
        .filter(|series| catalog.option_expiry(&series.spec.expiry).is_some())
        .filter(|series| {
            catalog
                .symbols
                .get(&series.spec.symbol)
                .is_some_and(|symbol| symbol.spec.owner == service.name)
        })
        .filter(|series| !active_deployment(&series.name))
        .filter_map(|series| {
            let contract = catalog.symbols.get(&series.spec.symbol)?.spec.symbol_id;
            Some(OptionContractBinding {
                contract,
                target: u64::from(contract),
                series: series.name.clone(),
                engine_id: 0,
            })
        })
        .collect()
}

fn service_namespace(catalog: &Catalog, service: &OptionLedgerService) -> String {
    if !service.namespace.is_empty() {
        return service.namespace.clone();
    }
    catalog
        .cells
        .get(&service.spec.cell)
        .map(|cell| cell.namespace.clone())
        .unwrap_or_default()
}

/// Deterministic supervisor shard name for one expiry date:
/// `<target>-<YYMMDD>`. `target` is the `placement.shard` prefix (for example
/// `quick-options`); the date suffix comes from the `OptionExpiry` name.
fn per_expiry_shard_name(base: &str, expiry: &str) -> String {
    let suffix = expiry.rsplit_once('-').map_or(expiry, |(_, suffix)| suffix);
    format!("{}-{suffix}", base.trim_end_matches('-'))
}

/// Clone the placement shard for one expiry date so the chain gets its own pod
/// set and child budget. The clone keeps the template's replicas/resources but
/// gets a unique NATS subject prefix and stream range; otherwise contracts at
/// the same slot in different date shards would publish to the same subject.
fn per_expiry_shard(
    base: &SymbolShard,
    service: &OptionLedgerService,
    namespace: &str,
    name: &str,
    expiry: &str,
    index: u16,
) -> Result<SymbolShard, String> {
    if base.spec.packing.mode != crate::model::PackingMode::Supervisor {
        return Err(format!(
            "placement shard {} is not a supervisor shard; shardPerExpiry needs a supervisor template",
            base.name
        ));
    }
    let mut shard = base.clone();
    shard.name = name.to_string();
    shard.namespace = namespace.to_string();
    shard.status = Default::default();
    // The template may be scaled down to zero after its own date retires; a
    // generated chain always runs with the template's replica count.
    shard.spec.paused = false;
    // A pinned workload name belongs to the template's own StatefulSet; every
    // generated date must render its own workload names.
    shard.spec.workload_name.clear();
    // A smaller per-date ladder can use a lower request than the template's
    // full-size budget so capacity preflight still admits the clone beside
    // the static shard; the limit and sizing policy stay inherited.
    if let Some(memory) = service
        .spec
        .listing
        .as_ref()
        .map(|listing| listing.placement.shard_memory_request.trim())
        .filter(|memory| !memory.is_empty())
    {
        shard.spec.default_process_resources.requests.memory = memory.to_string();
    }
    let suffix = expiry
        .rsplit_once('-')
        .map(|(_, suffix)| suffix)
        .unwrap_or(expiry);
    if let Some(prefix) = base
        .spec
        .market_data_nats_subject_prefix
        .as_deref()
        .filter(|prefix| !prefix.trim().is_empty())
    {
        shard.spec.market_data_nats_subject_prefix =
            Some(format!("{}.{}", prefix.trim_end_matches('.'), suffix));
    } else {
        shard.spec.market_data_nats_subject_prefix = Some(format!(
            "md.{}.{}.{}",
            service.spec.cell,
            crate::model::dns_label(&service.name),
            suffix
        ));
    }
    let base_stream = u32::from(base.spec.market_data_stream_base.unwrap_or(2001));
    let stream = base_stream
        .checked_add(u32::from(index).saturating_add(1).saturating_mul(600))
        .filter(|stream| *stream <= u32::from(u16::MAX))
        .ok_or_else(|| {
            format!(
                "per-expiry shard stream base overflows u16 at index {index}; reduce liveExpiries or the template stream base"
            )
        })?;
    shard.spec.market_data_stream_base = Some(stream as u16);
    Ok(shard)
}

fn parse_asset_class(value: &str) -> Result<AssetClass, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "fiat" => Ok(AssetClass::Fiat),
        "stablecoin" => Ok(AssetClass::Stablecoin),
        "crypto" => Ok(AssetClass::Crypto),
        "equity" => Ok(AssetClass::Equity),
        "etf" => Ok(AssetClass::Etf),
        "unknown" | "" => Ok(AssetClass::Unknown),
        other => Err(format!("unknown asset class {other:?}")),
    }
}

fn parse_fee_asset_policy(value: &str) -> Result<FeeAssetPolicy, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "received" => Ok(FeeAssetPolicy::Received),
        "quote" => Ok(FeeAssetPolicy::Quote),
        "base" => Ok(FeeAssetPolicy::Base),
        other => Err(format!("unknown fee asset policy {other:?}")),
    }
}

fn parse_stp(value: &str) -> Result<StpMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(StpMode::Off),
        "cancel_resting" => Ok(StpMode::CancelResting),
        "cancel_aggressor" => Ok(StpMode::CancelAggressor),
        "cancel_both" => Ok(StpMode::CancelBoth),
        other => Err(format!("unknown STP mode {other:?}")),
    }
}

fn decimal_places(value: &str) -> Result<u8, String> {
    let value = value.trim();
    let fraction = value.split_once('.').map_or("", |(_, fraction)| fraction);
    u8::try_from(fraction.len()).map_err(|_| format!("priceTick {value:?} has too many decimals"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::demo_catalog;
    use serde_json::json;

    fn test_catalog() -> Catalog {
        let mut catalog = demo_catalog();
        let shard: crate::model::SymbolShard = serde_json::from_value(json!({
            "name": "quick-options",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "class": "Packed",
                "image": "matchengine-raft:test",
                "replicas": 3,
                "network": { "httpBasePort": 21201 },
                "packing": { "mode": "supervisor", "maxProcessesPerPod": 100 }
            }
        }))
        .unwrap();
        catalog.shards.insert(shard.name.clone(), shard);
        let underlying: crate::model::OptionUnderlying = serde_json::from_value(json!({
            "name": "qqq",
            "namespace": "match-eu-1",
            "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
        }))
        .unwrap();
        catalog
            .option_underlyings
            .insert(underlying.name.clone(), underlying);
        catalog
    }

    fn service() -> OptionLedgerService {
        serde_json::from_value(json!({
            "name": "options-daily",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "replicas": 1,
                "spotLedger": "ledger-ha",
                "asset": "USD",
                "listing": {
                    "enabled": true,
                    "dryRun": false,
                    "cadence": "daily",
                    "timezone": "America/New_York",
                    "underlying": "qqq",
                    "session": { "liveExpiries": 1, "listingLeadTradingDays": 1 },
                    "strike": {
                        "anchor": "fixed",
                        "fixedAnchor": "650",
                        "spacing": "10",
                        "eachSide": 0,
                        "minStrikes": 1
                    },
                    "placement": {
                        "shard": "quick-options",
                        "firstContractId": 300000000,
                        "contractIdBlock": 4096
                    }
                }
            }
        }))
        .unwrap()
    }

    fn now() -> u64 {
        // Friday 2026-12-11 22:00 UTC (17:00 ET).
        1_797_026_400_000
    }

    #[test]
    fn materializes_a_clean_date_and_is_idempotent() {
        let catalog = test_catalog();
        let service = service();
        let first = materialize(&catalog, &service, now(), Some("650")).unwrap();
        assert!(first.changed);
        assert_eq!(first.expiries.len(), 1);
        assert_eq!(first.series.len(), 2);
        assert_eq!(first.symbols.len(), 2);
        assert_eq!(first.deployments.len(), 2);
        assert_eq!(first.routes.len(), 2);
        assert_eq!(first.bindings.len(), 2);
        assert!(first.expiries[0].spec.open_ts > 0);
        let call = first
            .series
            .iter()
            .find(|series| series.spec.right == "call")
            .unwrap();
        let contract = first
            .bindings
            .iter()
            .find(|binding| binding.series == call.name)
            .unwrap();
        assert_eq!(contract.engine_id, 0);
        let deployment = first
            .deployments
            .iter()
            .find(|deployment| deployment.spec.symbol_ref == call.name)
            .unwrap();
        assert_eq!(
            deployment.spec.placement.http_port,
            21201 + deployment.spec.placement.slot
        );

        let mut second_catalog = catalog.clone();
        for expiry in &first.expiries {
            second_catalog
                .option_expiries
                .insert(expiry.name.clone(), expiry.clone());
        }
        for series in &first.series {
            second_catalog
                .option_series
                .insert(series.name.clone(), series.clone());
        }
        for symbol in &first.symbols {
            second_catalog
                .symbols
                .insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &first.deployments {
            second_catalog
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &first.routes {
            second_catalog
                .routes
                .insert(route.name.clone(), route.clone());
        }
        let mut second_service = service.clone();
        second_service.spec.contracts = first.bindings.clone();
        let second = materialize(&second_catalog, &second_service, now(), Some("650")).unwrap();
        assert!(!second.changed);
        assert!(second.expiries.is_empty());
        assert!(second.series.is_empty());
        assert!(second.deployments.is_empty());
        assert_eq!(second.bindings, first.bindings);
    }

    #[test]
    fn recovers_generated_bindings_after_binding_list_is_reset() {
        let service = service();
        let first = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();
        let mut catalog = test_catalog();
        for expiry in &first.expiries {
            catalog
                .option_expiries
                .insert(expiry.name.clone(), expiry.clone());
        }
        for series in &first.series {
            catalog
                .option_series
                .insert(series.name.clone(), series.clone());
        }
        for symbol in &first.symbols {
            catalog.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &first.deployments {
            catalog
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &first.routes {
            catalog.routes.insert(route.name.clone(), route.clone());
        }
        // Simulate a declarative manifest re-apply resetting spec.contracts to
        // the static bindings while the generated CRs still run.
        let mut reset = service.clone();
        reset.spec.contracts.clear();
        let recovered = materialize(&catalog, &reset, now(), Some("650")).unwrap();
        assert!(recovered.changed);
        assert!(recovered.expiries.is_empty());
        assert!(recovered.series.is_empty());
        assert!(recovered.symbols.is_empty());
        assert_eq!(recovered.bindings, first.bindings);

        let mut restored = reset;
        restored.spec.contracts = recovered.bindings.clone();
        let again = materialize(&catalog, &restored, now(), Some("650")).unwrap();
        assert!(!again.changed);
        assert_eq!(again.bindings, recovered.bindings);
    }

    #[test]
    fn recovers_generated_bindings_for_paused_generated_dates_after_binding_reset() {
        let service = service();
        let first = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();
        let mut catalog = test_catalog();
        for expiry in &first.expiries {
            catalog
                .option_expiries
                .insert(expiry.name.clone(), expiry.clone());
        }
        for series in &first.series {
            catalog
                .option_series
                .insert(series.name.clone(), series.clone());
        }
        for symbol in &first.symbols {
            catalog.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &first.deployments {
            let mut deployment = deployment.clone();
            deployment.spec.desired_state = DeploymentState::Disabled;
            catalog
                .deployments
                .insert(deployment.name.clone(), deployment);
        }
        for route in &first.routes {
            catalog.routes.insert(route.name.clone(), route.clone());
        }
        let mut stale = service.clone();
        stale.spec.contracts = first.bindings.clone();
        // A shifted live anchor must not re-center a paused generated date
        // whose immutable OptionSeries/TradingSymbol CRs still exist, and
        // stale bindings to its Disabled deployments must be pruned so the
        // rendered ledger cannot resolve them to an active engine.
        let recovered = materialize(&catalog, &stale, now(), Some("700")).unwrap();
        assert!(recovered.changed);
        assert!(recovered.expiries.is_empty());
        assert!(recovered.series.is_empty());
        assert!(recovered.symbols.is_empty());
        assert!(recovered.bindings.is_empty());

        let mut reset = service.clone();
        reset.spec.contracts.clear();
        let again = materialize(&catalog, &reset, now(), Some("700")).unwrap();
        assert!(!again.changed);
        assert!(again.bindings.is_empty());
    }

    #[test]
    fn recovers_generated_bindings_after_the_calendar_date_is_delisted() {
        let service = service();
        let first = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();
        let mut catalog = test_catalog();
        for expiry in &first.expiries {
            let mut expiry = expiry.clone();
            // Calendar says Delisted while the ledger may still be ExpiryHalt/
            // Settling. The binding must stay recovered until the operator
            // retires the generated objects after the ledger reports Delisted.
            expiry.spec.open_ts = 1_000;
            expiry.spec.last_trade_ts = 2_000;
            expiry.spec.expiry_ts = 3_000;
            expiry.spec.settlement_ts = 4_000;
            catalog.option_expiries.insert(expiry.name.clone(), expiry);
        }
        for series in &first.series {
            catalog
                .option_series
                .insert(series.name.clone(), series.clone());
        }
        for symbol in &first.symbols {
            catalog.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &first.deployments {
            catalog
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &first.routes {
            catalog.routes.insert(route.name.clone(), route.clone());
        }
        let mut reset = service.clone();
        reset.spec.contracts.clear();
        let recovered = recover_generated_bindings(&catalog, &reset);
        assert_eq!(recovered, first.bindings);
    }

    #[test]
    fn two_live_dates_fit_one_supervisor_shard() {
        let mut service = service();
        service.spec.listing.as_mut().unwrap().session.live_expiries = 2;
        let materialized = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();
        assert_eq!(materialized.expiries.len(), 2);
        assert_eq!(materialized.series.len(), 4);
        let mut slots: Vec<u16> = materialized
            .deployments
            .iter()
            .map(|deployment| deployment.spec.placement.slot)
            .collect();
        slots.sort_unstable();
        assert_eq!(slots, vec![0, 1, 2, 3]);
        assert_eq!(
            materialized.bindings.len(),
            4,
            "one binding per contract across both dates"
        );
    }

    #[test]
    fn per_expiry_shards_isolate_dates_and_stream_ranges() {
        let mut service = service();
        let listing = service.spec.listing.as_mut().unwrap();
        listing.session.live_expiries = 2;
        listing.strike.each_side = 1;
        listing.strike.min_strikes = 1;
        listing.placement.shard_per_expiry = true;
        let materialized = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();
        assert_eq!(materialized.shards.len(), 2);
        assert_eq!(materialized.expiries.len(), 2);
        assert_eq!(materialized.series.len(), 12);
        assert_eq!(materialized.deployments.len(), 12);

        let mut lowered = service.clone();
        lowered
            .spec
            .listing
            .as_mut()
            .unwrap()
            .placement
            .shard_memory_request = "384Mi".to_string();
        let cloned = materialize(&test_catalog(), &lowered, now(), Some("650")).unwrap();
        assert_eq!(cloned.shards.len(), 2);
        assert!(
            cloned
                .shards
                .iter()
                .all(|shard| shard.spec.default_process_resources.requests.memory == "384Mi")
        );
        let template = test_catalog().shards.get("quick-options").unwrap().clone();
        assert_eq!(template.spec.default_process_resources.requests.memory, "");

        let shard_names: BTreeSet<String> = materialized
            .deployments
            .iter()
            .map(|deployment| deployment.spec.shard_ref.clone())
            .collect();
        assert_eq!(shard_names.len(), 2);
        let expected_shards: BTreeSet<String> = materialized
            .expiries
            .iter()
            .map(|expiry| {
                let suffix = expiry
                    .name
                    .rsplit_once('-')
                    .map(|(_, suffix)| suffix)
                    .unwrap_or(&expiry.name);
                format!("quick-options-{suffix}")
            })
            .collect();
        assert_eq!(shard_names, expected_shards);
        let prefixes: BTreeSet<_> = materialized
            .shards
            .iter()
            .filter_map(|shard| shard.spec.market_data_nats_subject_prefix.clone())
            .collect();
        let streams: BTreeSet<_> = materialized
            .shards
            .iter()
            .filter_map(|shard| shard.spec.market_data_stream_base)
            .collect();
        assert_eq!(prefixes.len(), 2);
        assert_eq!(streams.len(), 2);
        for shard in &materialized.shards {
            let slots: BTreeSet<u16> = materialized
                .deployments
                .iter()
                .filter(|deployment| deployment.spec.shard_ref == shard.name)
                .map(|deployment| deployment.spec.placement.slot)
                .collect();
            assert_eq!(slots, BTreeSet::from([0, 1, 2, 3, 4, 5]));
        }
    }

    #[test]
    fn existing_date_shards_are_reused() {
        let mut service = service();
        let listing = service.spec.listing.as_mut().unwrap();
        listing.session.live_expiries = 2;
        listing.strike.each_side = 1;
        listing.strike.min_strikes = 1;
        listing.placement.shard_per_expiry = true;
        let first = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();

        let mut catalog = test_catalog();
        for shard in &first.shards {
            catalog.shards.insert(shard.name.clone(), shard.clone());
        }
        for expiry in &first.expiries {
            catalog
                .option_expiries
                .insert(expiry.name.clone(), expiry.clone());
        }
        for series in &first.series {
            catalog
                .option_series
                .insert(series.name.clone(), series.clone());
        }
        for symbol in &first.symbols {
            catalog.symbols.insert(symbol.name.clone(), symbol.clone());
        }
        for deployment in &first.deployments {
            catalog
                .deployments
                .insert(deployment.name.clone(), deployment.clone());
        }
        for route in &first.routes {
            catalog.routes.insert(route.name.clone(), route.clone());
        }
        service.spec.contracts = first.bindings.clone();
        let second = materialize(&catalog, &service, now(), Some("650")).unwrap();
        assert!(!second.changed);
        assert!(second.shards.is_empty());
        assert!(second.deployments.is_empty());
        assert_eq!(second.bindings, first.bindings);
    }

    #[test]
    fn per_expiry_shard_name_uses_target_and_date() {
        assert_eq!(
            per_expiry_shard_name("quick-options", "qqq-261225"),
            "quick-options-261225"
        );
        assert_eq!(
            per_expiry_shard_name("quick-options-", "qqq-261225"),
            "quick-options-261225"
        );
    }

    #[test]
    fn template_shard_keeps_the_generated_prefix_flat() {
        let mut catalog = test_catalog();
        let mut template = catalog.shards.get("quick-options").unwrap().clone();
        template.name = "quick-options-261225".to_string();
        catalog.shards.insert(template.name.clone(), template);
        let mut service = service();
        let listing = service.spec.listing.as_mut().unwrap();
        listing.session.live_expiries = 2;
        listing.strike.each_side = 1;
        listing.strike.min_strikes = 1;
        listing.placement.shard_per_expiry = true;
        listing.placement.template_shard = "quick-options-261225".to_string();
        let materialized = materialize(&catalog, &service, now(), Some("650")).unwrap();
        assert_eq!(materialized.shards.len(), 2);
        for shard in &materialized.shards {
            assert!(
                shard.name.starts_with("quick-options-2"),
                "unexpected generated shard {}",
                shard.name
            );
            assert!(
                !shard.name.contains("261225"),
                "template date leaked into {}",
                shard.name
            );
        }
    }

    #[test]
    fn snapshot_template_shard_materializes_after_shard_is_deleted() {
        let mut catalog = test_catalog();
        let mut template = catalog.shards.get("quick-options").unwrap().clone();
        template.name = "quick-options-261225".to_string();
        let snapshot = crate::model::OptionShardTemplate {
            name: template.name.clone(),
            spec: template.spec.clone(),
        };
        catalog.shards.remove("quick-options");
        let mut service = service();
        let listing = service.spec.listing.as_mut().unwrap();
        listing.session.live_expiries = 1;
        listing.strike.each_side = 1;
        listing.strike.min_strikes = 1;
        listing.placement.shard_per_expiry = true;
        listing.placement.template_shard = "quick-options-261225".to_string();
        service.status.template_shard = Some(snapshot);
        let materialized = materialize(&catalog, &service, now(), Some("650")).unwrap();
        assert_eq!(materialized.shards.len(), 1);
        assert!(materialized.shards[0].name.starts_with("quick-options-2"));
        assert!(!materialized.shards[0].name.contains("261225"));
        assert!(!catalog.shards.contains_key("quick-options-261225"));

        let mut stale = service.clone();
        stale.status.template_shard.as_mut().unwrap().name = "other-shard".to_string();
        let error = materialize(&catalog, &stale, now(), Some("650")).unwrap_err();
        assert!(error.contains("unknown placement shard"), "{error}");
    }

    #[test]
    fn retired_dates_are_suppressed_from_materialization() {
        let retired = BTreeSet::from(["261214".to_string()]);
        let materialized =
            materialize_with_retired(&test_catalog(), &service(), now(), Some("650"), &retired)
                .unwrap();
        assert!(materialized.changed, "{materialized:?}");
        // The retired Monday date does not consume the only live slot; the
        // next trading date (Tuesday) is materialized instead.
        assert_eq!(materialized.expiries.len(), 1);
        assert_eq!(materialized.expiries[0].name, "qqq-261215");
        assert_eq!(materialized.series.len(), 2);
        assert!(
            materialized
                .series
                .iter()
                .all(|series| series.spec.expiry == "qqq-261215")
        );
    }

    #[test]
    fn fallback_only_settlement_clamps_min_sources() {
        let mut service = service();
        let listing = service.spec.listing.as_mut().unwrap();
        listing.settlement.fallback_price = "650".to_string();
        listing.settlement.sources.clear();
        listing.settlement.min_sources = 2;
        let materialized = materialize(&test_catalog(), &service, now(), Some("650")).unwrap();
        assert_eq!(materialized.expiries[0].spec.min_sources, 1);
        assert_eq!(materialized.expiries[0].spec.settlement_price, "650");
    }

    #[test]
    fn conflicting_series_or_slot_is_rejected() {
        let mut catalog = test_catalog();
        let service = service();
        let series: OptionSeries = serde_json::from_value(json!({
            "name": "qqq-261214-650-c",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-261214",
                "symbol": "qqq-261214-650-c",
                "strike": "999",
                "right": "call",
                "priceTick": "0.01",
                "qtyStep": "1"
            }
        }))
        .unwrap();
        catalog.option_series.insert(series.name.clone(), series);
        let error = materialize(&catalog, &service, now(), Some("650")).unwrap_err();
        assert!(error.contains("different terms"), "{error}");

        let mut catalog = test_catalog();
        let deployment: SymbolDeployment = serde_json::from_value(json!({
            "name": "other-q1",
            "namespace": "match-eu-1",
            "spec": {
                "symbolRef": "other",
                "shardRef": "quick-options",
                "placement": { "slot": 0, "httpPort": 21201 }
            }
        }))
        .unwrap();
        catalog
            .deployments
            .insert(deployment.name.clone(), deployment);
        // A live static deployment owns slot 0; the planner probes to the
        // next free slots instead of failing the whole date.
        let materialized = materialize(&catalog, &service, now(), Some("650")).unwrap();
        let mut slots: Vec<u16> = materialized
            .deployments
            .iter()
            .map(|deployment| deployment.spec.placement.slot)
            .collect();
        slots.sort_unstable();
        assert_eq!(slots, vec![1, 2]);
    }

    #[test]
    fn missing_underlying_and_capacity_are_errors() {
        let mut catalog = test_catalog();
        catalog.option_underlyings.clear();
        let error = materialize(&catalog, &service(), now(), Some("650")).unwrap_err();
        assert!(error.contains("unknown option underlying"), "{error}");

        let mut catalog = test_catalog();
        catalog
            .shards
            .get_mut("quick-options")
            .unwrap()
            .spec
            .packing
            .max_processes_per_pod = 1;
        let error = materialize(&catalog, &service(), now(), Some("650")).unwrap_err();
        assert!(error.contains("capacity_exceeded"), "{error}");
    }
}
