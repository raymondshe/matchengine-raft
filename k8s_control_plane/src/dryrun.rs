//! Read-only change dry-run: validate a candidate desired-state change, render the affected
//! manifests, and return CR + manifest diffs without touching the store or emitting audit rows.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::ApiError;
use crate::model::{
    LedgerServiceSpec, MarketDataServiceSpec, OptionLedgerServiceSpec, OrderSystemSpec,
    PerpLedgerServiceSpec, Release, SymbolDeployment, TradingSymbolSpec, TradingTerminalSpec,
};
use crate::render::{
    RenderOptions, render_ledger_service, render_market_data_service, render_option_ledger_service,
    render_order_system, render_perp_ledger_service, render_shard, render_trading_terminal,
};
use crate::store::Catalog;
use crate::validate::{Issue, Report, per_pod_totals, validate_catalog};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Shard,
    Symbol,
    MarketData,
    OrderSystem,
    TradingTerminal,
    Ledger,
    PerpLedger,
    OptionLedger,
}

impl TargetKind {
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase().replace('_', "-");
        match normalized.as_str() {
            "shard" | "symbolshard" | "symbol-shard" => Some(Self::Shard),
            "symbol" | "tradingsymbol" | "trading-symbol" => Some(Self::Symbol),
            "market-data-service" | "market-data" | "marketdata" | "marketdataservice" => {
                Some(Self::MarketData)
            }
            "order-system" | "ordersystem" => Some(Self::OrderSystem),
            "trading-terminal" | "tradingterminal" | "terminal" => Some(Self::TradingTerminal),
            "ledger-service" | "ledger" | "ledgerservice" => Some(Self::Ledger),
            "perp-ledger-service" | "perp-ledger" | "perp" | "perp-ledgerservice" => {
                Some(Self::PerpLedger)
            }
            "option-ledger-service" | "option-ledger" | "options" | "option-ledgerservice" => {
                Some(Self::OptionLedger)
            }
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shard => "shard",
            Self::Symbol => "symbol",
            Self::MarketData => "market-data-service",
            Self::OrderSystem => "order-system",
            Self::TradingTerminal => "trading-terminal",
            Self::Ledger => "ledger-service",
            Self::PerpLedger => "perp-ledger-service",
            Self::OptionLedger => "option-ledger-service",
        }
    }

    fn not_found_code(self) -> &'static str {
        match self {
            Self::Shard => "shard_not_found",
            Self::Symbol => "symbol_not_found",
            Self::MarketData => "market_data_not_found",
            Self::OrderSystem => "order_system_not_found",
            Self::TradingTerminal => "trading_terminal_not_found",
            Self::Ledger => "ledger_service_not_found",
            Self::PerpLedger => "perp_ledger_service_not_found",
            Self::OptionLedger => "option_ledger_service_not_found",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunRequest {
    /// Target kind (`shard`, `market-data-service`, `order-system`, …).
    #[serde(alias = "targetKind", alias = "resourceKind")]
    pub kind: String,
    #[serde(alias = "targetName", alias = "resourceName")]
    pub name: String,
    /// `patch` (default when spec/patch is present), `upgrade`, `scale`, `rollback`,
    /// `pause`, `resume`, or `noop`.
    #[serde(default)]
    pub action: Option<String>,
    /// Full replacement spec.
    #[serde(default, alias = "candidate")]
    pub spec: Option<Value>,
    /// JSON merge patch applied to the current spec.
    #[serde(default)]
    pub patch: Option<Value>,
    /// Upgrade convenience field: image reference.
    #[serde(default)]
    pub image: Option<String>,
    /// Upgrade convenience field: release object (defaults to the current release).
    #[serde(default)]
    pub release: Option<Value>,
    /// Scale convenience fields.
    #[serde(default)]
    pub replicas: Option<u32>,
    #[serde(default)]
    pub min_replicas: Option<u32>,
    #[serde(default)]
    pub max_replicas: Option<u32>,
    /// Pause/resume convenience field.
    #[serde(default)]
    pub paused: Option<bool>,
    /// Ask for the live reconcile plan after the candidate change (default true).
    #[serde(default)]
    pub live_plan: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunIssue {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<Issue>,
}

impl DryRunIssue {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            object: None,
            issues: Vec::new(),
        }
    }

    fn with_object(mut self, object: impl Into<String>) -> Self {
        self.object = Some(object.into());
        self
    }
}

/// Pure result of evaluating a candidate change against a catalog clone.
pub struct DryRunOutcome {
    pub kind: TargetKind,
    pub name: String,
    pub action: String,
    pub changed: bool,
    pub valid: bool,
    pub errors: Vec<DryRunIssue>,
    pub validation: Report,
    pub catalog_diff: Value,
    pub before_spec: Value,
    pub after_spec: Value,
    pub manifest_diff: Vec<Value>,
    pub rendered: Vec<Value>,
    pub capacity: Option<Value>,
    pub target_image: Option<String>,
    pub target_release: Option<Value>,
    pub candidate: Catalog,
}

fn spec_value(catalog: &Catalog, kind: TargetKind, name: &str) -> Option<Value> {
    let value = match kind {
        TargetKind::Shard => serde_json::to_value(&catalog.shards.get(name)?.spec).ok()?,
        TargetKind::Symbol => serde_json::to_value(&catalog.symbols.get(name)?.spec).ok()?,
        TargetKind::MarketData => {
            serde_json::to_value(&catalog.market_data_services.get(name)?.spec).ok()?
        }
        TargetKind::OrderSystem => {
            serde_json::to_value(&catalog.order_systems.get(name)?.spec).ok()?
        }
        TargetKind::TradingTerminal => {
            serde_json::to_value(&catalog.trading_terminals.get(name)?.spec).ok()?
        }
        TargetKind::Ledger => {
            serde_json::to_value(&catalog.ledger_services.get(name)?.spec).ok()?
        }
        TargetKind::PerpLedger => {
            serde_json::to_value(&catalog.perp_ledger_services.get(name)?.spec).ok()?
        }
        TargetKind::OptionLedger => {
            serde_json::to_value(&catalog.option_ledger_services.get(name)?.spec).ok()?
        }
    };
    Some(value)
}

fn entity_value(catalog: &Catalog, kind: TargetKind, name: &str) -> Option<Value> {
    match kind {
        TargetKind::Shard => serde_json::to_value(catalog.shards.get(name)?).ok(),
        TargetKind::Symbol => serde_json::to_value(catalog.symbols.get(name)?).ok(),
        TargetKind::MarketData => {
            serde_json::to_value(catalog.market_data_services.get(name)?).ok()
        }
        TargetKind::OrderSystem => serde_json::to_value(catalog.order_systems.get(name)?).ok(),
        TargetKind::TradingTerminal => {
            serde_json::to_value(catalog.trading_terminals.get(name)?).ok()
        }
        TargetKind::Ledger => serde_json::to_value(catalog.ledger_services.get(name)?).ok(),
        TargetKind::PerpLedger => {
            serde_json::to_value(catalog.perp_ledger_services.get(name)?).ok()
        }
        TargetKind::OptionLedger => {
            serde_json::to_value(catalog.option_ledger_services.get(name)?).ok()
        }
    }
}

fn replace_spec(
    catalog: &mut Catalog,
    kind: TargetKind,
    name: &str,
    value: Value,
) -> Result<(), String> {
    match kind {
        TargetKind::Shard => {
            let target = catalog
                .shards
                .get_mut(name)
                .ok_or_else(|| format!("unknown shard {name}"))?;
            target.spec = serde_json::from_value::<crate::model::ShardSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::Symbol => {
            let target = catalog
                .symbols
                .get_mut(name)
                .ok_or_else(|| format!("unknown symbol {name}"))?;
            target.spec = serde_json::from_value::<TradingSymbolSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::MarketData => {
            let target = catalog
                .market_data_services
                .get_mut(name)
                .ok_or_else(|| format!("unknown market-data service {name}"))?;
            target.spec = serde_json::from_value::<MarketDataServiceSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::OrderSystem => {
            let target = catalog
                .order_systems
                .get_mut(name)
                .ok_or_else(|| format!("unknown order system {name}"))?;
            target.spec = serde_json::from_value::<OrderSystemSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::TradingTerminal => {
            let target = catalog
                .trading_terminals
                .get_mut(name)
                .ok_or_else(|| format!("unknown trading terminal {name}"))?;
            target.spec = serde_json::from_value::<TradingTerminalSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::Ledger => {
            let target = catalog
                .ledger_services
                .get_mut(name)
                .ok_or_else(|| format!("unknown ledger service {name}"))?;
            target.spec = serde_json::from_value::<LedgerServiceSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::PerpLedger => {
            let target = catalog
                .perp_ledger_services
                .get_mut(name)
                .ok_or_else(|| format!("unknown perp ledger service {name}"))?;
            target.spec = serde_json::from_value::<PerpLedgerServiceSpec>(value)
                .map_err(|error| error.to_string())?;
        }
        TargetKind::OptionLedger => {
            let target = catalog
                .option_ledger_services
                .get_mut(name)
                .ok_or_else(|| format!("unknown option ledger service {name}"))?;
            target.spec = serde_json::from_value::<OptionLedgerServiceSpec>(value)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn merge_patch(target: &mut Value, patch: &Value) {
    match patch {
        Value::Object(patch_map) => {
            if !target.is_object() {
                *target = Value::Object(Map::new());
            }
            let target_map = target.as_object_mut().expect("object");
            for (key, value) in patch_map {
                if value.is_null() {
                    target_map.remove(key);
                } else if let Some(existing) = target_map.get_mut(key) {
                    merge_patch(existing, value);
                } else {
                    target_map.insert(key.clone(), value.clone());
                }
            }
        }
        _ => *target = patch.clone(),
    }
}

fn obj_set(object: &mut Map<String, Value>, key: &str, value: Value) {
    object.insert(key.to_string(), value);
}

fn action_name(action: &str) -> Result<&'static str, ApiError> {
    match action.trim().to_ascii_lowercase().as_str() {
        "patch" | "edit" | "update" => Ok("patch"),
        "upgrade" | "rollout" => Ok("upgrade"),
        "scale" => Ok("scale"),
        "rollback" => Ok("rollback"),
        "pause" | "stop" => Ok("pause"),
        "resume" | "start" => Ok("resume"),
        "noop" | "diff" | "plan" => Ok("noop"),
        other => Err(ApiError::bad_request(
            "dry_run_action",
            format!(
                "unknown action {other:?}; use patch, upgrade, scale, rollback, pause, resume or noop"
            ),
        )),
    }
}

fn infer_action(request: &DryRunRequest) -> &'static str {
    if request.spec.is_some() || request.patch.is_some() {
        "patch"
    } else if request.image.is_some() {
        "upgrade"
    } else if request.replicas.is_some()
        || request.min_replicas.is_some()
        || request.max_replicas.is_some()
    {
        "scale"
    } else if let Some(paused) = request.paused {
        if paused { "pause" } else { "resume" }
    } else {
        "noop"
    }
}

fn apply_convenience(
    object: &mut Map<String, Value>,
    request: &DryRunRequest,
) -> Result<(), ApiError> {
    if let Some(image) = request.image.as_deref() {
        let image = image.trim();
        if image.is_empty() {
            return Err(ApiError::bad_request(
                "image_required",
                "target image must not be empty",
            ));
        }
        obj_set(object, "image", json!(image));
    }
    if let Some(release) = &request.release {
        obj_set(object, "release", release.clone());
    }
    if let Some(replicas) = request.replicas {
        obj_set(object, "replicas", json!(replicas));
    }
    if request.min_replicas.is_some() || request.max_replicas.is_some() {
        let autoscaling = object
            .entry("autoscaling".to_string())
            .or_insert_with(|| json!({}));
        if !autoscaling.is_object() {
            *autoscaling = json!({});
        }
        let autoscaling = autoscaling.as_object_mut().expect("object");
        if let Some(min) = request.min_replicas {
            obj_set(autoscaling, "minReplicas", json!(min));
        }
        if let Some(max) = request.max_replicas {
            obj_set(autoscaling, "maxReplicas", json!(max));
        }
    }
    if let Some(paused) = request.paused
        && object.contains_key("paused")
    {
        obj_set(object, "paused", json!(paused));
    }
    Ok(())
}

fn previous_image(kind: TargetKind, entity: &Value) -> Option<String> {
    let pointer = if kind == TargetKind::TradingTerminal {
        "/spec/previousImage"
    } else {
        "/status/previousImage"
    };
    entity
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|image| !image.is_empty())
        .map(str::to_string)
}

fn previous_release(entity: &Value) -> Option<Value> {
    entity
        .pointer("/status/previousRelease")
        .filter(|value| !value.is_null())
        .cloned()
}

fn build_candidate_spec(
    action: &'static str,
    current: &Value,
    request: &DryRunRequest,
) -> Result<Option<Value>, ApiError> {
    let mut object = current.as_object().cloned().unwrap_or_default();
    match action {
        "noop" => Ok(Some(Value::Object(object))),
        "patch" => {
            let mut candidate = if let Some(spec) = &request.spec {
                if !spec.is_object() {
                    return Ok(None);
                }
                spec.clone()
            } else {
                Value::Object(object.clone())
            };
            if let Some(patch) = &request.patch {
                merge_patch(&mut candidate, patch);
            }
            let mut object = candidate.as_object().cloned().unwrap_or_default();
            apply_convenience(&mut object, request)?;
            Ok(Some(Value::Object(object)))
        }
        "upgrade" => {
            let Some(image) = request.image.as_deref() else {
                return Err(ApiError::bad_request(
                    "image_required",
                    "upgrade dry-run requires image",
                ));
            };
            let image = image.trim();
            if image.is_empty() {
                return Err(ApiError::bad_request(
                    "image_required",
                    "target image must not be empty",
                ));
            }
            obj_set(&mut object, "image", json!(image));
            if let Some(release) = &request.release {
                obj_set(&mut object, "release", release.clone());
            }
            Ok(Some(Value::Object(object)))
        }
        "scale" => {
            let Some(replicas) = request.replicas else {
                return Err(ApiError::bad_request(
                    "replicas_required",
                    "scale dry-run requires replicas",
                ));
            };
            obj_set(&mut object, "replicas", json!(replicas));
            if request.min_replicas.is_some() || request.max_replicas.is_some() {
                let autoscaling = object
                    .entry("autoscaling".to_string())
                    .or_insert_with(|| json!({}));
                if !autoscaling.is_object() {
                    *autoscaling = json!({});
                }
                let autoscaling = autoscaling.as_object_mut().expect("object");
                if let Some(min) = request.min_replicas {
                    obj_set(autoscaling, "minReplicas", json!(min));
                }
                if let Some(max) = request.max_replicas {
                    obj_set(autoscaling, "maxReplicas", json!(max));
                }
            }
            Ok(Some(Value::Object(object)))
        }
        "pause" | "resume" => {
            if !object.contains_key("paused") {
                return Ok(None);
            }
            obj_set(&mut object, "paused", json!(action == "pause"));
            Ok(Some(Value::Object(object)))
        }
        _ => Ok(Some(Value::Object(object))),
    }
}

fn validate_candidate(catalog: &Catalog, kind: TargetKind, name: &str) -> Report {
    let mut scope: BTreeSet<String> = BTreeSet::from([name.to_string()]);
    match kind {
        TargetKind::Shard => {
            if let Some(shard) = catalog.shards.get(name) {
                scope.insert(shard.spec.cell.clone());
                for deployment in catalog.shard_deployments(name) {
                    scope.insert(deployment.name.clone());
                    scope.insert(deployment.spec.symbol_ref.clone());
                }
                for route in catalog.routes.values() {
                    if catalog
                        .shard_deployments(name)
                        .iter()
                        .any(|deployment| deployment.spec.symbol_ref == route.spec.symbol_ref)
                    {
                        scope.insert(route.name.clone());
                    }
                }
            }
        }
        TargetKind::Symbol => {
            scope.insert(name.to_string());
            for deployment in catalog
                .deployments
                .values()
                .filter(|deployment| deployment.spec.symbol_ref == name)
            {
                scope.insert(deployment.name.clone());
                scope.insert(deployment.spec.shard_ref.clone());
            }
            for route in catalog
                .routes
                .values()
                .filter(|route| route.spec.symbol_ref == name)
            {
                scope.insert(route.name.clone());
            }
        }
        TargetKind::MarketData => {
            if let Some(service) = catalog.market_data_services.get(name) {
                for symbol in service.spec.symbol_names() {
                    scope.insert(symbol);
                }
            }
        }
        TargetKind::OrderSystem => {
            if let Some(system) = catalog.order_systems.get(name) {
                for target in &system.spec.targets {
                    scope.insert(target.symbol.clone());
                }
            }
        }
        TargetKind::TradingTerminal => {}
        TargetKind::Ledger => {
            if let Some(service) = catalog.ledger_services.get(name) {
                for target in &service.spec.targets {
                    if let Some(deployment) = catalog
                        .deployments
                        .values()
                        .find(|deployment| deployment.name == target.engine_addr)
                    {
                        scope.insert(deployment.name.clone());
                    }
                }
            }
        }
        TargetKind::PerpLedger => {}
        TargetKind::OptionLedger => {
            if let Some(service) = catalog.option_ledger_services.get(name) {
                scope.insert(service.spec.spot_ledger.clone());
            }
        }
    }
    validate_catalog(catalog).scoped(&scope)
}

fn guard_errors(
    before_catalog: &Catalog,
    after_catalog: &Catalog,
    kind: TargetKind,
    name: &str,
    action: &'static str,
    before_spec: &Value,
    after_spec: &Value,
) -> Vec<DryRunIssue> {
    let mut errors = Vec::new();
    if before_spec == after_spec {
        // Rollback without a previous image is still an explicit failure even when nothing changed.
        if action == "rollback" {
            let code = if kind == TargetKind::MarketData {
                "previous_image_missing"
            } else {
                "no_previous_image"
            };
            errors.push(
                DryRunIssue::new(
                    code,
                    format!("{name} has no previous image to roll back to"),
                )
                .with_object(name),
            );
        }
        return errors;
    }
    let old_image = before_spec
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("");
    let new_image = after_spec
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("");
    let image_changed = old_image != new_image;
    let paused = before_spec.get("paused").and_then(Value::as_bool) == Some(true);
    let release_changed = before_spec.get("release") != after_spec.get("release");
    if image_changed && new_image.trim().is_empty() {
        errors.push(
            DryRunIssue::new("image_required", "target image must not be empty").with_object(name),
        );
    }
    if release_changed
        && let Some(release) = after_spec.get("release")
        && release.is_object()
    {
        let wire = release
            .get("wireVersion")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let snapshot = release
            .get("snapshotVersion")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if wire == 0 || snapshot == 0 {
            errors.push(
                DryRunIssue::new(
                    "release",
                    "wireVersion and snapshotVersion must be greater than zero",
                )
                .with_object(name),
            );
        }
    }
    match kind {
        TargetKind::Shard => {
            if (image_changed || release_changed) && paused {
                errors.push(
                    DryRunIssue::new(
                        "shard_paused",
                        format!("shard {name} is paused; resume it before changing the image"),
                    )
                    .with_object(name),
                );
            }
            if let (Some(before), Some(after)) = (
                before_catalog.shards.get(name),
                after_catalog.shards.get(name),
            ) && image_changed
            {
                let overrides: Vec<String> = after_catalog
                    .deployments
                    .values()
                    .filter(|deployment| {
                        deployment.spec.shard_ref == name && deployment.spec.image.is_some()
                    })
                    .map(|deployment| deployment.name.clone())
                    .collect();
                if !overrides.is_empty() {
                    errors.push(
                        DryRunIssue::new(
                            "deployment_image_override",
                            format!(
                                "shard {name} has per-deployment image overrides ({}); update or clear them before a shard-wide upgrade",
                                overrides.join(", ")
                            ),
                        )
                        .with_object(name),
                    );
                }
                if !before.spec.release.can_roll_to(&after.spec.release) {
                    errors.push(
                        DryRunIssue::new(
                            "release_incompatible",
                            format!(
                                "current wire v{}/snapshot v{} cannot roll to target wire v{}/snapshot v{}; use a stop-the-world upgrade or set mixedVersionSafe only when the target image supports mixed peers",
                                before.spec.release.wire_version,
                                before.spec.release.snapshot_version,
                                after.spec.release.wire_version,
                                after.spec.release.snapshot_version
                            ),
                        )
                        .with_object(name),
                    );
                }
            }
        }
        TargetKind::MarketData => {
            if (image_changed || release_changed) && paused {
                errors.push(
                    DryRunIssue::new(
                        "market_data_paused",
                        format!("market-data service {name} is paused; resume it before changing the image"),
                    )
                    .with_object(name),
                );
            }
            if let Some(after) = after_catalog.market_data_services.get(name) {
                let replicas = after.spec.replicas;
                if replicas == 0 && !after.spec.paused {
                    errors.push(
                        DryRunIssue::new(
                            "invalid_replicas",
                            "replicas must be greater than zero; pause the service to scale to zero",
                        )
                        .with_object(name),
                    );
                }
                let min = after.spec.autoscaling.min_replicas;
                let max = after.spec.autoscaling.max_replicas;
                if action == "scale" && min == 0 {
                    errors.push(
                        DryRunIssue::new(
                            "invalid_min_replicas",
                            "min_replicas must be greater than zero",
                        )
                        .with_object(name),
                    );
                }
                if max > 0 && (min > replicas || replicas > max) {
                    errors.push(
                        DryRunIssue::new(
                            "invalid_replica_bounds",
                            format!(
                                "replicas {replicas} must be between minReplicas {min} and maxReplicas {max}"
                            ),
                        )
                        .with_object(name),
                    );
                }
                if release_changed {
                    let wire = after.spec.release.wire_version;
                    for symbol in after.spec.symbol_names() {
                        if let Some(deployment) = after_catalog
                            .deployments
                            .values()
                            .find(|deployment| deployment.spec.symbol_ref == symbol)
                            && let Some(shard) =
                                after_catalog.shards.get(&deployment.spec.shard_ref)
                            && shard.spec.release.wire_version != wire
                        {
                            errors.push(
                                DryRunIssue::new(
                                    "release_incompatible",
                                    format!(
                                        "market-data wire v{wire} cannot read shard {} wire v{} for symbol {symbol}",
                                        shard.name, shard.spec.release.wire_version
                                    ),
                                )
                                .with_object(name),
                            );
                            break;
                        }
                    }
                }
            }
        }
        TargetKind::OrderSystem => {
            if image_changed && paused {
                errors.push(
                    DryRunIssue::new(
                        "order_system_paused",
                        format!(
                            "order system {name} is paused; resume it before changing the image"
                        ),
                    )
                    .with_object(name),
                );
            }
        }
        TargetKind::TradingTerminal => {
            if image_changed && paused {
                errors.push(
                    DryRunIssue::new(
                        "trading_terminal_paused",
                        format!(
                            "trading terminal {name} is paused; resume it before changing the image"
                        ),
                    )
                    .with_object(name),
                );
            }
        }
        TargetKind::Ledger => {
            if image_changed && paused {
                errors.push(
                    DryRunIssue::new(
                        "ledger_service_paused",
                        format!(
                            "ledger service {name} is paused; resume it before changing the image"
                        ),
                    )
                    .with_object(name),
                );
            }
            if action == "scale" {
                let before_replicas = before_spec.get("replicas").and_then(Value::as_u64);
                let after_replicas = after_spec.get("replicas").and_then(Value::as_u64);
                if before_replicas != after_replicas {
                    errors.push(
                        DryRunIssue::new(
                            "ledger_membership_manual",
                            format!(
                                "changing a ledger voter set requires add-learner/change-membership; use ledger-cli on {name} or create a new cell"
                            ),
                        )
                        .with_object(name),
                    );
                }
            }
        }
        TargetKind::PerpLedger => {
            if image_changed && paused {
                errors.push(
                    DryRunIssue::new(
                        "perp_ledger_service_paused",
                        format!("perp ledger service {name} is paused; resume it before changing the image"),
                    )
                    .with_object(name),
                );
            }
        }
        TargetKind::OptionLedger => {
            if image_changed && paused {
                errors.push(
                    DryRunIssue::new(
                        "option_ledger_service_paused",
                        format!("option ledger service {name} is paused; resume it before changing the image"),
                    )
                    .with_object(name),
                );
            }
            if action == "scale" {
                let replicas = after_spec
                    .get("replicas")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if replicas == 0 || replicas.is_multiple_of(2) || replicas > 9 {
                    errors.push(
                        DryRunIssue::new(
                            "invalid_replicas",
                            "replicas must be an odd number from 1 to 9",
                        )
                        .with_object(name),
                    );
                }
                if paused {
                    errors.push(
                        DryRunIssue::new(
                            "option_ledger_service_paused",
                            format!(
                                "option ledger service {name} is paused; resume it before scaling"
                            ),
                        )
                        .with_object(name),
                    );
                }
            }
        }
        TargetKind::Symbol => {}
    }
    errors
}

fn rendered_for_kind(
    catalog: &Catalog,
    kind: TargetKind,
    name: &str,
) -> Result<Vec<Value>, String> {
    match kind {
        TargetKind::Shard => {
            render_shard(catalog, name, &RenderOptions::default()).map_err(|error| error.message)
        }
        TargetKind::Symbol => {
            let mut objects = Vec::new();
            let mut shards: BTreeSet<String> = BTreeSet::new();
            for deployment in catalog
                .deployments
                .values()
                .filter(|deployment| deployment.spec.symbol_ref == name)
            {
                shards.insert(deployment.spec.shard_ref.clone());
            }
            for shard in shards {
                if let Ok(mut rendered) = render_shard(catalog, &shard, &RenderOptions::default()) {
                    objects.append(&mut rendered);
                }
            }
            Ok(objects)
        }
        TargetKind::MarketData => {
            render_market_data_service(catalog, name, None).map_err(|error| error.message)
        }
        TargetKind::OrderSystem => {
            render_order_system(catalog, name, None).map_err(|error| error.message)
        }
        TargetKind::TradingTerminal => {
            let terminal = catalog
                .trading_terminals
                .get(name)
                .ok_or_else(|| format!("unknown trading terminal {name}"))?;
            let namespace = if !terminal.namespace.trim().is_empty() {
                terminal.namespace.clone()
            } else {
                catalog
                    .cells
                    .get(&terminal.spec.cell)
                    .map(|cell| cell.namespace.clone())
                    .filter(|namespace| !namespace.trim().is_empty())
                    .unwrap_or_else(|| crate::crd::DEFAULT_NAMESPACE.to_string())
            };
            render_trading_terminal(catalog, name, &namespace).map_err(|error| error.message)
        }
        TargetKind::Ledger => {
            render_ledger_service(catalog, name, None).map_err(|error| error.message)
        }
        TargetKind::PerpLedger => {
            render_perp_ledger_service(catalog, name, None).map_err(|error| error.message)
        }
        TargetKind::OptionLedger => {
            render_option_ledger_service(catalog, name, None).map_err(|error| error.message)
        }
    }
}

fn manifest_map(objects: Vec<Value>) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    for (index, object) in objects.into_iter().enumerate() {
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("object")
            .to_string();
        let name = object
            .get("metadata")
            .and_then(|metadata| metadata.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("object-{index}"));
        map.insert(format!("{kind}/{name}"), object);
    }
    map
}

fn manifest_diff(before: Vec<Value>, after: Vec<Value>) -> Vec<Value> {
    let left = manifest_map(before);
    let right = manifest_map(after);
    let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut diff = Vec::new();
    for key in keys {
        let entry = match (left.get(key), right.get(key)) {
            (None, Some(object)) => json!({
                "key": key,
                "kind": object.get("kind").cloned().unwrap_or(Value::Null),
                "name": object.pointer("/metadata/name").cloned().unwrap_or(Value::Null),
                "action": "added",
            }),
            (Some(object), None) => json!({
                "key": key,
                "kind": object.get("kind").cloned().unwrap_or(Value::Null),
                "name": object.pointer("/metadata/name").cloned().unwrap_or(Value::Null),
                "action": "removed",
            }),
            (Some(old), Some(new)) if old != new => {
                let mut changes = Vec::new();
                crate::audit::value_diff("", old, new, &mut changes);
                json!({
                    "key": key,
                    "kind": new.get("kind").cloned().unwrap_or(Value::Null),
                    "name": new.pointer("/metadata/name").cloned().unwrap_or(Value::Null),
                    "action": "changed",
                    "changes": changes,
                })
            }
            _ => continue,
        };
        diff.push(entry);
    }
    diff
}

fn target_image_and_release(
    catalog: &Catalog,
    kind: TargetKind,
    name: &str,
) -> (Option<String>, Option<Value>) {
    match kind {
        TargetKind::Shard => catalog.shards.get(name).map(|shard| {
            (
                Some(shard.spec.image.clone()),
                serde_json::to_value(&shard.spec.release).ok(),
            )
        }),
        TargetKind::MarketData => catalog.market_data_services.get(name).map(|service| {
            (
                Some(service.spec.image.clone()),
                serde_json::to_value(&service.spec.release).ok(),
            )
        }),
        _ => None,
    }
    .unwrap_or((None, None))
}

fn shard_capacity(catalog: &Catalog, name: &str) -> Option<Value> {
    let shard = catalog.shards.get(name)?;
    let active: Vec<&SymbolDeployment> = catalog
        .shard_deployments(name)
        .into_iter()
        .filter(|deployment| {
            deployment.spec.desired_state != crate::model::DeploymentState::Disabled
        })
        .collect();
    serde_json::to_value(per_pod_totals(shard, &active)).ok()
}

fn map_validation_error(issue: Issue) -> DryRunIssue {
    DryRunIssue {
        code: issue.code.clone(),
        message: format!("{}: {}", issue.object, issue.message),
        object: Some(issue.object.clone()),
        issues: vec![issue],
    }
}

/// Evaluate a dry-run request against the catalog without applying anything.
pub fn evaluate(catalog: &Catalog, request: &DryRunRequest) -> Result<DryRunOutcome, ApiError> {
    let kind = TargetKind::parse(&request.kind).ok_or_else(|| {
        ApiError::bad_request(
            "dry_run_kind",
            "kind must be one of shard, symbol, market-data-service, order-system, trading-terminal, ledger-service, perp-ledger-service or option-ledger-service",
        )
    })?;
    let name = request.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "dry_run_name",
            "target name must not be empty",
        ));
    }
    let current = spec_value(catalog, kind, name).ok_or_else(|| {
        ApiError::not_found(
            kind.not_found_code(),
            format!("unknown {} {name}", kind.as_str()),
        )
    })?;
    let action = match request.action.as_deref() {
        Some(value) => action_name(value)?,
        None => infer_action(request),
    };
    if action == "rollback"
        && !matches!(
            kind,
            TargetKind::MarketData
                | TargetKind::TradingTerminal
                | TargetKind::Ledger
                | TargetKind::PerpLedger
                | TargetKind::OptionLedger
        )
    {
        return Err(ApiError::bad_request(
            "dry_run_action",
            format!("{} does not support rollback", kind.as_str()),
        ));
    }

    let mut candidate = catalog.clone();
    let mut errors: Vec<DryRunIssue> = Vec::new();
    let build = if action == "rollback" {
        let entity = entity_value(catalog, kind, name).unwrap_or(Value::Null);
        let mut object = current.as_object().cloned().unwrap_or_default();
        if let Some(image) = previous_image(kind, &entity) {
            let current_image = object
                .get("image")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            obj_set(&mut object, "image", json!(image));
            if kind == TargetKind::TradingTerminal {
                obj_set(&mut object, "previousImage", json!(current_image));
            } else if let Some(release) = previous_release(&entity) {
                obj_set(&mut object, "release", release);
            }
        }
        Ok(Some(Value::Object(object)))
    } else {
        build_candidate_spec(action, &current, request)
    };
    let next_spec = match build {
        Ok(Some(spec)) => spec,
        Ok(None) => {
            let code = match (action, kind) {
                ("pause" | "resume", _) => "paused_unsupported",
                _ => "invalid_spec",
            };
            errors.push(DryRunIssue::new(
                code,
                format!(
                    "{} {} has no compatible spec field for this change",
                    kind.as_str(),
                    name
                ),
            ));
            current.clone()
        }
        Err(error) => return Err(error),
    };
    if next_spec != current
        && let Err(reason) = replace_spec(&mut candidate, kind, name, next_spec.clone())
    {
        errors.push(DryRunIssue::new("invalid_spec", reason).with_object(name));
    }
    let changed = next_spec != current && errors.iter().all(|error| error.code != "invalid_spec");
    let applied_spec = spec_value(&candidate, kind, name).unwrap_or_else(|| current.clone());
    errors.extend(guard_errors(
        catalog,
        &candidate,
        kind,
        name,
        action,
        &current,
        &applied_spec,
    ));
    let report = validate_candidate(&candidate, kind, name);
    for issue in &report.errors {
        errors.push(map_validation_error(issue.clone()));
    }

    let mut rendered_after = Vec::new();
    let mut manifest_diff_value = Vec::new();
    let mut capacity = None;
    if errors.is_empty() {
        let before_render = rendered_for_kind(catalog, kind, name);
        let after_render = rendered_for_kind(&candidate, kind, name);
        match after_render {
            Ok(after) => {
                rendered_after = after.clone();
                match before_render {
                    Ok(before) => {
                        manifest_diff_value = manifest_diff(before, after);
                    }
                    Err(error) => {
                        errors.push(DryRunIssue::new("render_failed", error).with_object(name));
                    }
                }
            }
            Err(error) => {
                errors.push(DryRunIssue::new("render_failed", error).with_object(name));
            }
        }
        if kind == TargetKind::Shard {
            let before_totals = shard_capacity(catalog, name);
            let after_totals = shard_capacity(&candidate, name);
            capacity = Some(json!({
                "before": before_totals,
                "after": after_totals,
            }));
        }
    }
    let valid = errors.is_empty() && report.is_ok();
    let catalog_diff = crate::audit::catalog_diff(catalog, &candidate).diff;
    let (target_image, target_release) = target_image_and_release(&candidate, kind, name);
    Ok(DryRunOutcome {
        kind,
        name: name.to_string(),
        action: action.to_string(),
        changed,
        valid,
        errors,
        validation: report,
        catalog_diff,
        before_spec: current,
        after_spec: applied_spec,
        manifest_diff: manifest_diff_value,
        rendered: rendered_after,
        capacity,
        target_image,
        target_release,
        candidate,
    })
}

/// Parse a shard's candidate release for follow-up plan calls.
pub fn shard_release(catalog: &Catalog, name: &str) -> Option<Release> {
    Some(catalog.shards.get(name)?.spec.release.clone())
}

/// Parse a market-data service's candidate release for follow-up plan calls.
pub fn market_data_release(catalog: &Catalog, name: &str) -> Option<Release> {
    Some(catalog.market_data_services.get(name)?.spec.release.clone())
}

/// Helper used by the API to translate a request into a typed shard target.
pub fn is_live_plan_kind(kind: TargetKind) -> bool {
    matches!(kind, TargetKind::Shard | TargetKind::MarketData)
}
