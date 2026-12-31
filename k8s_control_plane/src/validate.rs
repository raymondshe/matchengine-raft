//! Preflight and placement validation.
//!
//! The rules encode the constraints that are expensive to discover at runtime: port/slot
//! uniqueness, the fixed `raft = http + 1000` offset, the four-voter requirement when WAL fsync
//! is unset, asset/fee-policy compatibility and resource sanity. Rendering refuses to emit a
//! manifest set when validation produces errors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;

use crate::bundle::ShardBundle;
use crate::model::{
    AssetClass, Cell, DeploymentState, FeeAssetPolicy, FsyncMode, MarketDataTransportMode,
    PackingMode, ShardClass, SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol, WalFsync,
    aeron_channel_endpoint, aeron_channel_param, dns_label, is_multicast_ipv4,
};
use crate::store::Catalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub severity: Severity,
    pub code: String,
    pub object: String,
    pub message: String,
    /// Best-effort schema field path derived from the issue code. The GUI
    /// shows this as the field-level summary and expands to the full issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

/// Map stable validation codes to a human-friendly field path without
/// rewriting every validation call site. Unknown codes stay `None`.
fn issue_field(code: &str) -> Option<String> {
    let field = match code {
        "shard_name"
        | "market_data_name"
        | "order_system_name"
        | "ledger_service_name"
        | "perp_ledger_service_name"
        | "trading_terminal_name" => "metadata.name",
        "cell_name" | "cell_namespace" | "cell_capacity" | "cell_max_shards"
        | "cell_storage_class" => "spec",
        "shard_workload_name" | "shard_workload_duplicate" | "shard_workload_shadow" => {
            "spec.workloadName"
        }
        "market_data_image"
        | "order_system_image"
        | "ledger_service_image"
        | "perp_ledger_service_image"
        | "trading_terminal_image"
        | "image" => "spec.image",
        "market_data_cell"
        | "order_system_cell"
        | "ledger_service_cell"
        | "perp_ledger_service_cell"
        | "trading_terminal_cell" => "spec.cell",
        "market_data_replicas"
        | "order_system_replicas"
        | "ledger_service_replicas"
        | "perp_ledger_service_replicas"
        | "trading_terminal_replicas"
        | "replicas" => "spec.replicas",
        "market_data_min_replicas"
        | "order_system_min_replicas"
        | "trading_terminal_min_replicas" => "spec.autoscaling.minReplicas",
        "market_data_max_replicas"
        | "order_system_max_replicas"
        | "trading_terminal_max_replicas" => "spec.autoscaling.maxReplicas",
        "market_data_target_cpu" | "order_system_target_cpu" | "trading_terminal_target_cpu" => {
            "spec.autoscaling.targetCpuUtilization"
        }
        "market_data_ws_port" | "market_data_ws_port_conflict" => "spec.websocket.port",
        "market_data_ws_connections" => "spec.websocket.maxConnections",
        "market_data_ws_streams" => "spec.websocket.maxStreamsPerConnection",
        "market_data_channel"
        | "market_data_channel_even"
        | "market_data_channel_interface"
        | "market_data_channel_ttl"
        | "market_data_channel_unicast" => "spec.transport.multicast",
        "market_data_nats_url" | "market_data_nats_group" | "market_data_nats_stream_conflict" => {
            "spec.transport.nats"
        }
        "market_data_stream_base" | "market_data_stream_overlap" => "spec.feedGroups",
        "market_data_symbol" | "market_data_symbol_duplicate" | "market_data_symbols" => {
            "spec.symbols"
        }
        "market_data_history_keep" => "spec.history.keepDays",
        "market_data_history_replica" => "spec.history.replica",
        "market_data_history_vgroups" => "spec.history.vgroups",
        "market_data_options_url" => "spec.optionsMark.pricerUrl",
        "market_data_options_underlying" => "spec.optionsMark.underlying",
        "market_data_options_underlying_id" => "spec.optionsMark.underlyingId",
        "market_data_options_subject" => "spec.optionsMark.natsSubject",
        "market_data_options_oi_url" => "spec.optionsMark.oiUrl",
        "market_data_options_source" => "spec.optionsMark",
        "order_system_port" | "order_system_port_conflict" => "spec.port",
        "order_system_ingress" => "spec.ingress",
        "order_system_shard"
        | "order_system_shard_name"
        | "order_system_user_overlap"
        | "order_system_user_range" => "spec.shards",
        "order_system_targets"
        | "order_system_target_duplicate"
        | "order_system_symbol"
        | "order_system_ledger_required"
        | "order_system_deployment" => "spec.targets",
        "market_hours_timezone"
        | "market_hours_weekdays"
        | "market_hours_open_time"
        | "market_hours_close_time"
        | "market_hours_range"
        | "market_hours_holiday"
        | "market_hours_early_close" => "spec.marketHours",
        "order_system_shared_listen_keys" => "spec.optionsListenKeyBucket",
        "ledger_service_port" => "spec.apiPort",
        "ledger_service_instance_prefix" => "spec.instancePrefix",
        "ledger_service_storage" => "spec.storage",
        "ledger_service_target" | "ledger_service_no_targets" => "spec.targets",
        "ledger_service_ingestor_replicas" => "spec.workers.ingestorMaxReplicas",
        "ledger_service_ingestor_cpu" => "spec.workers.ingestorCpuPercent",
        "perp_ledger_service_port" => "spec.apiPort",
        "perp_ledger_service_instance_prefix" => "spec.instancePrefix",
        "perp_ledger_service_storage" => "spec.storage",
        "perp_ledger_service_spot_ledger" => "spec.spotLedger",
        "perp_ledger_service_markets"
        | "perp_ledger_service_market"
        | "perp_ledger_service_symbol"
        | "perp_ledger_service_symbol_id" => "spec.markets",
        "perp_ledger_service_shard" => "spec.shardId",
        "perp_ledger_service_mark_prefix"
        | "perp_ledger_service_mark_sources"
        | "perp_ledger_service_mark_symbol"
        | "perp_ledger_service_mark_venues"
        | "perp_ledger_service_mark_proxy" => "spec.mark",
        "perp_ledger_service_workers" => "spec.workers",
        "perp_ledger_service_snapshot_cap" => "spec.snapshot",
        "delivery_ledger_service_port" | "delivery_ledger_service_port_conflict" => "spec.apiPort",
        "delivery_ledger_service_instance_prefix" => "spec.instancePrefix",
        "delivery_ledger_service_storage" => "spec.storage",
        "delivery_ledger_service_release" => "spec.release",
        "delivery_ledger_service_image" | "delivery_ledger_service_image_tag" => "spec.image",
        "delivery_ledger_service_asset" => "spec.asset",
        "delivery_ledger_service_spot_ledger" => "spec.spotLedger",
        "delivery_ledger_service_spot_route" => "spec.spotRoutes",
        "delivery_ledger_service_contracts"
        | "delivery_ledger_service_contract"
        | "delivery_ledger_service_symbol"
        | "delivery_ledger_service_symbol_id" => "spec.contracts",
        "delivery_ledger_service_listing" => "spec.listing",
        "delivery_ledger_service_shard" => "spec.contracts",
        "delivery_ledger_service_workers" => "spec.workers",
        "delivery_ledger_service_snapshot_cap" => "spec.maxSnapshotBytes",
        "delivery_ledger_service_console_host" => "spec.consoleHost",
        "delivery_ledger_service_mark_prefix" => "spec.markNatsSubjectPrefix",
        "trading_terminal_port" | "trading_terminal_port_conflict" => "spec.port",
        "trading_terminal_ingress" | "trading_terminal_ingress_conflict" => "spec.ingress",
        "trading_terminal_md_upstream" => "spec.mdUpstream",
        "trading_terminal_desk_upstream" => "spec.deskUpstream",
        "port_conflict" | "port_convention" | "port_range" | "raft_port_conflict" => "spec.network",
        "http_base_port" => "spec.network.httpBasePort",
        "slot_conflict" | "slot_range" | "packing" => "spec.packing",
        "dedicated_packing" | "dedicated_symbols" => "spec.class",
        "storage" => "spec.storage",
        "supervisor_isolation"
        | "supervisor_resources"
        | "cpu_request"
        | "cpu_limit"
        | "memory_request"
        | "memory_limit"
        | "cpu_quantity"
        | "memory_quantity" => "spec.defaultProcessResources",
        "max_events" | "max_inflight_writes" => "spec.quotas.perProcess",
        "symbol_id" | "symbol_name" | "asset_class" | "asset_code" | "asset_decimals"
        | "price_decimals" | "price_tick" | "base_lot" | "fee_asset_policy" => "spec",
        "deployment_shard"
        | "deployment_symbol"
        | "deployment_generation"
        | "deployment_image"
        | "symbol_deployment" => "spec",
        "route_symbol" | "route_deployment" | "route_name" | "route_duplicate"
        | "route_dangling" | "route_previous" => "spec",
        "generation" => "metadata.generation",
        "cluster_id" => "spec.clusterId",
        "a" | "b" | "c" => "spec",
        _ => {
            if code.ends_with("_image_tag") || code.ends_with("_image") {
                "spec.image"
            } else if code.ends_with("_name") {
                "metadata.name"
            } else if code.ends_with("_replicas") {
                "spec.replicas"
            } else if code.ends_with("_port") || code.ends_with("_port_conflict") {
                "spec.port"
            } else if code.ends_with("_storage") {
                "spec.storage"
            } else if code.ends_with("_cell") {
                "spec.cell"
            } else {
                return None;
            }
        }
    };
    Some(field.to_string())
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub errors: Vec<Issue>,
    pub warnings: Vec<Issue>,
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn merge(&mut self, other: Report) {
        self.errors.extend(other.errors);
        self.warnings.extend(other.warnings);
    }

    pub fn error(&mut self, code: &str, object: &str, message: impl Into<String>) {
        self.errors.push(Issue {
            severity: Severity::Error,
            code: code.to_string(),
            object: object.to_string(),
            message: message.into(),
            field: issue_field(code),
        });
    }

    pub fn warn(&mut self, code: &str, object: &str, message: impl Into<String>) {
        self.warnings.push(Issue {
            severity: Severity::Warning,
            code: code.to_string(),
            object: object.to_string(),
            message: message.into(),
            field: issue_field(code),
        });
    }

    /// Keep only issues that did not already exist in `baseline`.
    ///
    /// Used by candidate-scoped mutations (for example reserving a new shard)
    /// so pre-existing unrelated catalog errors do not block an otherwise safe
    /// change while new errors introduced by the candidate are still reported.
    pub fn new_issues_since(&self, baseline: &Report) -> Report {
        fn subtract(current: &[Issue], baseline: &[Issue]) -> Vec<Issue> {
            let mut remaining: Vec<&Issue> = baseline.iter().collect();
            let mut out = Vec::new();
            for issue in current {
                if let Some(index) = remaining.iter().position(|candidate| *candidate == issue) {
                    remaining.swap_remove(index);
                } else {
                    out.push(issue.clone());
                }
            }
            out
        }
        Report {
            errors: subtract(&self.errors, &baseline.errors),
            warnings: subtract(&self.warnings, &baseline.warnings),
        }
    }

    /// Keep only issues whose `object` is in `scope`.
    ///
    /// The catalog report is the source of truth; the manager endpoint uses this to show a
    /// shard-scoped view without hiding cross-shard errors from `/api/v1/validate`.
    pub fn scoped(&self, scope: &BTreeSet<String>) -> Report {
        let keep = |issue: &Issue| scope.contains(&issue.object);
        Report {
            errors: self.errors.iter().filter(|i| keep(i)).cloned().collect(),
            warnings: self.warnings.iter().filter(|i| keep(i)).cloned().collect(),
        }
    }

    pub fn require_ok(self) -> Result<(), Report> {
        if self.is_ok() { Ok(()) } else { Err(self) }
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for issue in self.errors.iter().chain(self.warnings.iter()) {
            let _ = writeln!(
                out,
                "{:?} [{}] {}: {}",
                issue.severity, issue.code, issue.object, issue.message
            );
        }
        out
    }
}

/// Aggregate resource request of one pod (all engine processes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PodTotals {
    pub processes: usize,
    pub cpu_request_millis: u64,
    pub memory_request_bytes: u64,
    pub storage_request_bytes: u64,
}

/// Validate one bundle (cell + shard + its symbols/deployments/routes).
pub fn validate_bundle(bundle: &ShardBundle) -> Report {
    let symbols: BTreeMap<&str, &TradingSymbol> = bundle
        .symbols
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let deployments: Vec<&SymbolDeployment> = bundle.deployments.iter().collect();
    let routes: Vec<&SymbolRoute> = bundle.routes.iter().collect();
    let mut report = Report::default();
    validate_cell(&bundle.cell, &[&bundle.shard], &mut report);
    for symbol in &bundle.symbols {
        report.merge(validate_symbol(symbol));
    }
    validate_shard(&bundle.shard, &symbols, &deployments, &routes, &mut report);
    report
}

/// Validate the whole catalog: all cells, shards, symbols, deployments and routes.
pub fn validate_catalog(catalog: &Catalog) -> Report {
    let mut report = Report::default();

    let shards: Vec<&SymbolShard> = catalog.shards.values().collect();
    for cell in catalog.cells.values() {
        let cell_shards: Vec<&SymbolShard> = shards
            .iter()
            .copied()
            .filter(|s| s.spec.cell == cell.name)
            .collect();
        validate_cell(cell, &cell_shards, &mut report);
    }

    let symbols: BTreeMap<&str, &TradingSymbol> = catalog
        .symbols
        .values()
        .map(|s| (s.name.as_str(), s))
        .collect();
    for symbol in catalog.symbols.values() {
        report.merge(validate_symbol(symbol));
    }
    for shard in catalog.shards.values() {
        let deployments = catalog.shard_deployments(&shard.name);
        let shard_symbols: BTreeMap<&str, &TradingSymbol> = deployments
            .iter()
            .filter_map(|d| {
                symbols
                    .get(d.spec.symbol_ref.as_str())
                    .map(|s| (s.name.as_str(), *s))
            })
            .collect();
        let routes: Vec<&SymbolRoute> = catalog
            .routes
            .values()
            .filter(|r| {
                catalog
                    .deployment(&r.spec.active_deployment_ref)
                    .is_some_and(|d| d.spec.shard_ref == shard.name)
            })
            .collect();
        validate_shard(shard, &shard_symbols, &deployments, &routes, &mut report);
    }
    validate_symbol_ids(catalog, &mut report);
    validate_shard_workloads(catalog, &mut report);
    validate_market_data_services(catalog, &mut report);
    validate_order_systems(catalog, &mut report);
    validate_ledger_services(catalog, &mut report);
    validate_perp_ledger_services(catalog, &mut report);
    validate_delivery_ledger_services(catalog, &mut report);
    validate_trading_terminals(catalog, &mut report);
    report
}

/// Object names that participate in one shard's scoped validation.
///
/// Lifecycle and upgrade actions on one shard must not be blocked by
/// validation errors on unrelated shards or services (for example a paused
/// option shard that is intentionally scaled outside its normal replica set).
pub fn shard_validation_scope(catalog: &Catalog, shard_name: &str) -> BTreeSet<String> {
    let mut scope = BTreeSet::new();
    let Some(shard) = catalog.shards.get(shard_name) else {
        return scope;
    };
    scope.insert(shard.name.clone());
    if !shard.spec.workload_name.trim().is_empty() {
        scope.insert(shard.spec.workload_name.trim().to_string());
    }
    if let Some(cell) = catalog.cells.get(&shard.spec.cell) {
        scope.insert(cell.name.clone());
    }
    for deployment in catalog.shard_deployments(shard_name) {
        scope.insert(deployment.name.clone());
        scope.insert(deployment.spec.symbol_ref.clone());
        if let Some(symbol) = catalog.symbols.get(&deployment.spec.symbol_ref) {
            scope.insert(symbol.name.clone());
        }
        for route in catalog
            .routes
            .values()
            .filter(|route| route.spec.symbol_ref == deployment.spec.symbol_ref)
        {
            scope.insert(route.name.clone());
        }
    }
    scope
}

fn validate_market_data_services(catalog: &Catalog, report: &mut Report) {
    let mut ws_ports: BTreeMap<(&str, u16), &str> = BTreeMap::new();
    for service in catalog.market_data_services.values() {
        let object = &service.name;
        if service.name.trim().is_empty() {
            report.error("market_data_name", object, "name must not be empty");
        } else if dns_label(&service.name) != service.name || service.name.len() > 63 {
            report.error(
                "market_data_name",
                object,
                "name must be a lowercase DNS label of at most 63 characters (it is also a label value)",
            );
        }
        if !catalog.cells.contains_key(&service.spec.cell) {
            report.error(
                "market_data_cell",
                object,
                format!("cell {} is not in the catalog", service.spec.cell),
            );
        }
        if service.spec.image.trim().is_empty() {
            report.error("market_data_image", object, "spec.image is required");
        } else if !service.spec.image.contains("@sha256:") {
            report.warn(
                "market_data_image_tag",
                object,
                "pin the market-data image by digest in production; a mutable tag cannot gate upgrades",
            );
        }
        // A paused service renders zero replicas regardless of the desired count, so zero is a
        // valid paused state (and the scale endpoint allows it). A running service needs at
        // least one replica.
        if service.spec.replicas == 0 && !service.spec.paused {
            report.error(
                "market_data_replicas",
                object,
                "replicas must be greater than zero",
            );
        }
        if service.spec.autoscaling.min_replicas == 0 {
            report.error(
                "market_data_min_replicas",
                object,
                "autoscaling.minReplicas must be at least 1",
            );
        }
        if service.spec.autoscaling.max_replicas != 0
            && service.spec.autoscaling.max_replicas < service.spec.min_replicas()
        {
            report.error(
                "market_data_max_replicas",
                object,
                "autoscaling.maxReplicas must be greater than or equal to minReplicas",
            );
        }
        if !(1..=100).contains(&service.spec.autoscaling.target_cpu_utilization) {
            report.error(
                "market_data_target_cpu",
                object,
                "autoscaling.targetCpuUtilization must be between 1 and 100",
            );
        }
        let cpu_request = service
            .spec
            .resources
            .as_ref()
            .map(|resources| resources.requests.cpu.as_str())
            .unwrap_or("100m");
        if cpu_request.is_empty() {
            report.warn(
                "market_data_hpa_cpu",
                object,
                "HPA CPU utilization needs a CPU request; the default is 100m",
            );
        }
        if let Some(options) = &service.spec.options_mark {
            if options.underlying.trim().is_empty() {
                report.error(
                    "market_data_options_underlying",
                    object,
                    "optionsMark.underlying must not be empty",
                );
            }
            if options.underlying_id == 0 {
                report.error(
                    "market_data_options_underlying_id",
                    object,
                    "optionsMark.underlyingId must be positive",
                );
            }
            let url = options.pricer_url.trim();
            if !(url.is_empty() || url.starts_with("http://") || url.starts_with("https://")) {
                report.error(
                    "market_data_options_url",
                    object,
                    "optionsMark.pricerUrl must be an http(s) URL",
                );
            }
            let oi_url = options.oi_url.trim();
            if !(oi_url.is_empty()
                || oi_url.starts_with("http://")
                || oi_url.starts_with("https://"))
            {
                report.error(
                    "market_data_options_oi_url",
                    object,
                    "optionsMark.oiUrl must be an http(s) URL",
                );
            }
            let subject = options
                .nats_subject
                .as_deref()
                .map(str::trim)
                .filter(|subject| !subject.is_empty());
            if let Some(subject) = subject
                && let Err(error) = crate::render::validate_mark_nats_subject(subject)
            {
                report.error(
                    "market_data_options_subject",
                    object,
                    format!("optionsMark.natsSubject: {error}"),
                );
            }
            if url.is_empty() && subject.is_none() {
                report.error(
                    "market_data_options_source",
                    object,
                    "optionsMark needs pricerUrl or natsSubject",
                );
            }
        }
        let quorum = service
            .spec
            .discovery
            .ready_quorum
            .trim()
            .to_ascii_lowercase();
        if !matches!(quorum.as_str(), "" | "all" | "majority" | "any")
            && !quorum.parse::<usize>().is_ok_and(|count| count > 0)
        {
            report.error(
                "market_data_discovery_quorum",
                object,
                "discovery.readyQuorum must be all, majority, any or a positive count",
            );
        }
        let names = service.spec.symbol_names();
        if names.is_empty() && !service.spec.discovery.k8s {
            report.error(
                "market_data_symbols",
                object,
                "declare at least one symbol or feed group",
            );
        }
        let mut declared: Vec<&str> = Vec::new();
        for group in &service.spec.feed_groups {
            declared.extend(group.symbols.iter().map(String::as_str));
        }
        declared.extend(service.spec.symbols.iter().map(String::as_str));
        let mut seen = BTreeSet::new();
        for name in declared {
            if !seen.insert(name) {
                report.error(
                    "market_data_symbol_duplicate",
                    object,
                    format!("symbol {name} is declared more than once"),
                );
            }
        }
        for name in &names {
            if !catalog.symbols.contains_key(name) {
                report.error(
                    "market_data_symbol",
                    object,
                    format!("unknown symbol {name}"),
                );
                continue;
            }
            if let Some(deployment) = catalog
                .deployments
                .values()
                .find(|deployment| deployment.spec.symbol_ref == *name)
                && let Some(shard) = catalog.shards.get(&deployment.spec.shard_ref)
                && shard.spec.release.wire_version != service.spec.release.wire_version
            {
                report.error(
                    "market_data_release",
                    object,
                    format!(
                        "market-data wire version {} does not match shard {} wire version {}",
                        service.spec.release.wire_version,
                        shard.name,
                        shard.spec.release.wire_version
                    ),
                );
            }
        }

        let mut group_names = BTreeSet::new();
        let mut stream_ranges: Vec<(u16, u16, &str, &str)> = Vec::new();
        if let Some(history) = &service.spec.history {
            if history.vgroups == 0 {
                report.error(
                    "market_data_history_vgroups",
                    object,
                    "history vgroups must be at least 1",
                );
            }
            if history.replica == 0 {
                report.error(
                    "market_data_history_replica",
                    object,
                    "history replica must be at least 1",
                );
            }
            if history.replica > history.vgroups {
                report.error(
                    "market_data_history_replica",
                    object,
                    format!(
                        "history replica {} exceeds vgroups {}",
                        history.replica, history.vgroups
                    ),
                );
            }
            if history.keep_days == 0 {
                report.error(
                    "market_data_history_keep",
                    object,
                    "history KEEP must be at least one day",
                );
            }
            if !history.read_only && history.auto_create && history.replica < 3 {
                report.warn(
                    "market_data_history_replica",
                    object,
                    format!(
                        "history database replica {} is not HA; production should use replica 3",
                        history.replica
                    ),
                );
            }
            if let Some(cidr) = &history.lease_api_cidr
                && !valid_cidr(cidr)
            {
                report.error(
                    "market_data_history_lease_cidr",
                    object,
                    format!("invalid leaseApiCidr {cidr:?}"),
                );
            }
            if let Some(ports) = &history.lease_api_ports
                && (ports.is_empty() || ports.contains(&0))
            {
                report.error(
                    "market_data_history_lease_ports",
                    object,
                    "leaseApiPorts must be a non-empty list of TCP ports",
                );
            }
            if let Some(claim) = &history.spool_claim_name {
                let claim = claim.trim();
                if history.read_only {
                    report.error(
                        "market_data_history_spool_claim",
                        object,
                        "history.spoolClaimName is only valid for a writable history writer",
                    );
                } else if claim.is_empty()
                    || claim.len() > 63
                    || crate::model::dns_label(claim) != claim
                {
                    report.error(
                        "market_data_history_spool_claim",
                        object,
                        "history.spoolClaimName must be a lowercase DNS label of at most 63 characters",
                    );
                }
            }
        }
        let service_channel = service.spec.transport.channel.as_deref().unwrap_or("");
        for group in &service.spec.effective_feed_groups() {
            if group.name.trim().is_empty() || !group_names.insert(group.name.clone()) {
                report.error(
                    "market_data_feed_group",
                    object,
                    "feed group names must be non-empty and unique",
                );
            }
            if group.symbols.is_empty() {
                report.warn(
                    "market_data_feed_group_empty",
                    object,
                    format!("feed group {} declares no symbols", group.name),
                );
            }
            if service.spec.transport.mode == MarketDataTransportMode::Nats
                && group.symbols.len() > 1
            {
                report.error(
                    "market_data_nats_group",
                    object,
                    format!(
                        "NATS feed group {} must contain exactly one symbol; the subject has no symbol token",
                        group.name
                    ),
                );
            }
            let first = group.stream_base;
            let last = first.saturating_add(9);
            // NATS subjects include the feed-group name, so two groups with
            // the same stream base do not collide unless their names match
            // (names are already checked to be unique above).
            let channel = if service.spec.transport.mode == MarketDataTransportMode::Multicast {
                group.channel.as_deref().unwrap_or(service_channel)
            } else {
                group.name.as_str()
            };
            if first < 2001 || last == u16::MAX {
                report.error(
                    "market_data_stream_base",
                    object,
                    format!(
                        "feed group {} stream base {first} is outside the engine range (>= 2001)",
                        group.name
                    ),
                );
            }
            for (other_first, other_last, other_name, other_channel) in &stream_ranges {
                if channel == *other_channel && first <= *other_last && *other_first <= last {
                    report.error(
                        "market_data_stream_overlap",
                        object,
                        format!(
                            "feed group {} streams {first}-{last} on {channel} overlap {} streams {other_first}-{other_last}",
                            group.name, other_name
                        ),
                    );
                }
            }
            stream_ranges.push((first, last, group.name.as_str(), channel));
        }

        match service.spec.transport.mode {
            MarketDataTransportMode::Multicast => {
                let groups = service.spec.effective_feed_groups();
                let mut channels: Vec<&str> = Vec::new();
                for group in &groups {
                    match group
                        .channel
                        .as_deref()
                        .or(service.spec.transport.channel.as_deref())
                    {
                        Some(channel) => {
                            if !channels.contains(&channel) {
                                channels.push(channel);
                            }
                        }
                        None => report.error(
                            "market_data_channel",
                            object,
                            format!(
                                "feed group {} needs its own channel or spec.transport.channel",
                                group.name
                            ),
                        ),
                    }
                }
                if channels.is_empty() && groups.is_empty() {
                    report.error(
                        "market_data_channel",
                        object,
                        "multicast transport requires spec.transport.channel",
                    );
                }
                for channel in channels {
                    let Some((host, _port)) = aeron_channel_endpoint(channel) else {
                        report.error(
                            "market_data_channel",
                            object,
                            format!("cannot parse endpoint from Aeron channel {channel}"),
                        );
                        continue;
                    };
                    if !is_multicast_ipv4(&host) {
                        report.warn(
                            "market_data_channel_unicast",
                            object,
                            format!(
                                "{host} is not an IPv4 multicast address; Profile A expects 239.0.0.0/8"
                            ),
                        );
                    } else if let Ok(address) = host.parse::<std::net::Ipv4Addr>()
                        && address.octets()[3] % 2 == 0
                    {
                        report.error(
                            "market_data_channel_even",
                            object,
                            format!(
                                "Aeron requires an odd multicast data address; {host} has an even last octet"
                            ),
                        );
                    }
                    if aeron_channel_param(channel, "ttl").is_none() {
                        report.warn(
                            "market_data_channel_ttl",
                            object,
                            "set |ttl=1 (or higher) so multicast leaves the pod network namespace",
                        );
                    }
                    match aeron_channel_param(channel, "interface") {
                        Some("{pod_ip}") => {}
                        Some("eth0") => report.warn(
                            "market_data_channel_interface",
                            object,
                            "Aeron does not resolve interface=eth0 here; use interface={pod_ip} so each pod binds its own address",
                        ),
                        None => report.warn(
                            "market_data_channel_interface",
                            object,
                            "set interface={pod_ip} so each pod binds its own address",
                        ),
                        Some(_) => {}
                    }
                }
            }
            MarketDataTransportMode::Nats => {
                let url = service
                    .spec
                    .transport
                    .nats_url
                    .as_deref()
                    .unwrap_or("")
                    .trim();
                if url.is_empty() {
                    report.error(
                        "market_data_nats_url",
                        object,
                        "NATS transport requires spec.transport.natsUrl",
                    );
                } else if !(url.starts_with("nats://") || url.starts_with("tls://")) {
                    report.error(
                        "market_data_nats_url",
                        object,
                        format!("NATS URL {url} must start with nats:// or tls://"),
                    );
                }
            }
            MarketDataTransportMode::Bridge => {}
        }

        if service.spec.websocket.port == 0 {
            report.error(
                "market_data_ws_port",
                object,
                "websocket.port must be greater than zero",
            );
        } else if let Some(previous) = ws_ports.insert(
            (service.namespace.as_str(), service.spec.websocket.port),
            service.name.as_str(),
        ) {
            report.error(
                "market_data_ws_port_conflict",
                object,
                format!(
                    "websocket port {} is already used by {previous} in namespace {}",
                    service.spec.websocket.port, service.namespace
                ),
            );
        }
        if service.spec.websocket.max_connections == 0 {
            report.error(
                "market_data_ws_connections",
                object,
                "websocket.maxConnections must be greater than zero",
            );
        }
        if service.spec.websocket.max_streams_per_connection == 0 {
            report.error(
                "market_data_ws_streams",
                object,
                "websocket.maxStreamsPerConnection must be greater than zero",
            );
        }
    }

    // The same symbol may be served by both its shard-local fast service and a
    // global terminal service. They must consume the identical engine feed;
    // otherwise the engine would publish on one channel while the other
    // service subscribes elsewhere.
    let mut nats_feeds: BTreeMap<String, (String, u16)> = BTreeMap::new();
    for service in catalog.market_data_services.values() {
        if service.spec.transport.mode != MarketDataTransportMode::Nats {
            continue;
        }
        for group in service.spec.effective_feed_groups() {
            for symbol in &group.symbols {
                if let Some(previous) = nats_feeds.get(symbol) {
                    if previous.1 != group.stream_base {
                        report.error(
                            "market_data_nats_stream_conflict",
                            &service.name,
                            format!(
                                "symbol {symbol} uses NATS stream base {} in {} but {} in {}",
                                previous.1, previous.0, group.stream_base, service.name
                            ),
                        );
                    }
                } else {
                    nats_feeds.insert(symbol.clone(), (service.name.clone(), group.stream_base));
                }
            }
        }
    }

    let mut feeds: BTreeMap<String, (String, String, u16)> = BTreeMap::new();
    for service in catalog.market_data_services.values() {
        if service.spec.transport.mode != MarketDataTransportMode::Multicast {
            continue;
        }
        for group in service.spec.effective_feed_groups() {
            let Some(channel) = group.channel.as_deref().or(service
                .spec
                .transport
                .channel
                .as_deref())
            else {
                continue;
            };
            for symbol in &group.symbols {
                let feed = (service.name.clone(), channel.to_string(), group.stream_base);
                if let Some(previous) = feeds.get(symbol)
                    && (previous.1 != feed.1 || previous.2 != feed.2)
                {
                    report.error(
                        "market_data_feed_conflict",
                        &service.name,
                        format!(
                            "symbol {symbol} is fed by {} on {}:{} but {} declares {}:{}",
                            previous.0, previous.1, previous.2, feed.0, feed.1, feed.2
                        ),
                    );
                } else {
                    feeds.insert(symbol.clone(), feed);
                }
            }
        }
    }
}

fn validate_ledger_services(catalog: &Catalog, report: &mut Report) {
    for service in catalog.ledger_services.values() {
        let object = &service.name;
        if service.name.trim().is_empty()
            || dns_label(&service.name) != service.name
            || service.name.len() > 63
        {
            report.error(
                "ledger_service_name",
                object,
                "name must be a lowercase DNS label of at most 63 characters",
            );
        }
        if !catalog.cells.contains_key(&service.spec.cell) {
            report.error(
                "ledger_service_cell",
                object,
                format!("cell {} is not in the catalog", service.spec.cell),
            );
        }
        if service.spec.image.trim().is_empty() {
            report.error("ledger_service_image", object, "spec.image is required");
        } else if !service.spec.image.contains("@sha256:") {
            report.warn(
                "ledger_service_image_tag",
                object,
                "pin the ledger image by digest in production; a mutable tag cannot gate upgrades",
            );
        }
        if service.spec.replicas == 0
            || service.spec.replicas.is_multiple_of(2)
            || service.spec.replicas > 9
        {
            report.error(
                "ledger_service_replicas",
                object,
                "replicas must be an odd number from 1 to 9 (3 is the production default)",
            );
        }
        if service.spec.api_port < 1024 || service.spec.api_port == u16::MAX - 2 {
            report.error(
                "ledger_service_port",
                object,
                "apiPort must leave room for the derived raft and status ports",
            );
        }
        if service.spec.instance_prefix.trim().is_empty() {
            report.error(
                "ledger_service_instance_prefix",
                object,
                "instancePrefix is required",
            );
        }
        if service.spec.storage.size.trim().is_empty() {
            report.error("ledger_service_storage", object, "storage.size is required");
        }
        let mut targets = BTreeSet::new();
        for target in &service.spec.targets {
            if target.engine_addr.trim().is_empty() {
                report.error(
                    "ledger_service_target",
                    object,
                    format!("target {} has an empty engineAddr", target.target),
                );
            }
            if !targets.insert(target.target) {
                report.error(
                    "ledger_service_target",
                    object,
                    format!("target {} is declared more than once", target.target),
                );
            }
        }
        if service.spec.workers.ingestor && service.spec.targets.is_empty() {
            report.warn(
                "ledger_service_no_targets",
                object,
                "worker ingestors are enabled but no targets are declared; no ingestors will be rendered",
            );
        }
        if service.spec.workers.ingestor {
            if service.spec.workers.ingestor_max_replicas == 0
                || service.spec.workers.ingestor_max_replicas > 20
            {
                report.error(
                    "ledger_service_ingestor_replicas",
                    object,
                    "ingestorMaxReplicas must be 1..=20",
                );
            }
            if service.spec.workers.ingestor_cpu_percent == 0
                || service.spec.workers.ingestor_cpu_percent > 100
            {
                report.error(
                    "ledger_service_ingestor_cpu",
                    object,
                    "ingestorCpuPercent must be 1..=100",
                );
            }
        }
    }
}

fn validate_perp_ledger_services(catalog: &Catalog, report: &mut Report) {
    for service in catalog.perp_ledger_services.values() {
        let object = &service.name;
        if service.name.trim().is_empty()
            || dns_label(&service.name) != service.name
            || service.name.len() > 63
        {
            report.error(
                "perp_ledger_service_name",
                object,
                "name must be a lowercase DNS label of at most 63 characters",
            );
        }
        if !catalog.cells.contains_key(&service.spec.cell) {
            report.error(
                "perp_ledger_service_cell",
                object,
                format!("cell {} is not in the catalog", service.spec.cell),
            );
        }
        if service.spec.image.trim().is_empty() {
            report.error(
                "perp_ledger_service_image",
                object,
                "spec.image is required",
            );
        } else if !service.spec.image.contains("@sha256:") {
            report.warn(
                "perp_ledger_service_image_tag",
                object,
                "pin the perp-ledger image by digest in production; a mutable tag cannot gate an image roll",
            );
        }
        if service.spec.replicas == 0
            || service.spec.replicas.is_multiple_of(2)
            || service.spec.replicas > 9
        {
            report.error(
                "perp_ledger_service_replicas",
                object,
                "replicas must be an odd number from 1 to 9",
            );
        } else if service.spec.replicas > 1 {
            report.warn(
                "perp_ledger_service_replicas",
                object,
                "a multi-voter cell is supported by the leader-aware client; scaling an existing cell still requires AddLearner/ChangeMembership",
            );
        }
        if service.spec.api_port < 1024 || service.spec.api_port == u16::MAX {
            report.error(
                "perp_ledger_service_port",
                object,
                "apiPort must leave room for the derived raft port",
            );
        }
        if service.spec.instance_prefix.trim().is_empty() {
            report.error(
                "perp_ledger_service_instance_prefix",
                object,
                "instancePrefix is required",
            );
        }
        if service.spec.max_snapshot_bytes == 0 {
            report.error(
                "perp_ledger_service_snapshot_cap",
                object,
                "maxSnapshotBytes must be positive; the default is 256 MiB",
            );
        }
        if service.spec.storage.size.trim().is_empty() {
            report.error(
                "perp_ledger_service_storage",
                object,
                "storage.size is required",
            );
        }
        if service.spec.spot_ledger.trim().is_empty() {
            report.error(
                "perp_ledger_service_spot_ledger",
                object,
                "spec.spotLedger is required",
            );
        } else if let Some(spot) = catalog.ledger_services.get(&service.spec.spot_ledger) {
            let perp_ns = if service.namespace.is_empty() {
                catalog
                    .cells
                    .get(&service.spec.cell)
                    .map(|cell| cell.namespace.as_str())
                    .unwrap_or_default()
            } else {
                service.namespace.as_str()
            };
            let spot_ns = if spot.namespace.is_empty() {
                catalog
                    .cells
                    .get(&spot.spec.cell)
                    .map(|cell| cell.namespace.as_str())
                    .unwrap_or_default()
            } else {
                spot.namespace.as_str()
            };
            if perp_ns != spot_ns {
                report.error(
                    "perp_ledger_service_spot_ledger",
                    object,
                    format!(
                        "spot ledger {} is in namespace {spot_ns}; the bridge requires the perp ledger in the same namespace",
                        spot.name
                    ),
                );
            }
        } else {
            report.error(
                "perp_ledger_service_spot_ledger",
                object,
                format!(
                    "spot ledger {} is not in the catalog",
                    service.spec.spot_ledger
                ),
            );
        }
        if service.spec.markets.is_empty() {
            report.error(
                "perp_ledger_service_markets",
                object,
                "declare at least one market",
            );
        }
        let mut targets = BTreeSet::new();
        let mut instruments = BTreeSet::new();
        for market in &service.spec.markets {
            if !targets.insert(market.target) {
                report.error(
                    "perp_ledger_service_market",
                    object,
                    format!("target {} is declared more than once", market.target),
                );
            }
            if !instruments.insert(market.instrument) {
                report.error(
                    "perp_ledger_service_market",
                    object,
                    format!(
                        "instrument {} is declared more than once",
                        market.instrument
                    ),
                );
            }
            if market.target == 0 || market.instrument == 0 {
                report.error(
                    "perp_ledger_service_market",
                    object,
                    "market target and instrument must be non-zero",
                );
            }
            let Some(symbol) = catalog.symbols.get(&market.symbol) else {
                report.error(
                    "perp_ledger_service_symbol",
                    object,
                    format!("unknown symbol {}", market.symbol),
                );
                continue;
            };
            let Some(deployment) = catalog.deployments.values().find(|deployment| {
                deployment.spec.symbol_ref == market.symbol
                    && deployment.spec.desired_state != DeploymentState::Disabled
            }) else {
                report.error(
                    "perp_ledger_service_symbol",
                    object,
                    format!("symbol {} has no active engine deployment", market.symbol),
                );
                continue;
            };
            let Some(shard) = catalog.shards.get(&deployment.spec.shard_ref) else {
                report.error(
                    "perp_ledger_service_shard",
                    object,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                );
                continue;
            };
            let dedicated = shard.spec.class == ShardClass::Dedicated
                && catalog.shard_deployments(&shard.name).len() == 1;
            let supervisor = shard.spec.class == ShardClass::Packed
                && shard.spec.packing.mode == PackingMode::Supervisor;
            if !(dedicated || supervisor) {
                report.error(
                    "perp_ledger_service_shard",
                    object,
                    format!(
                        "symbol {} must run in a dedicated single-symbol shard or a packed supervisor shard so its engine Service is stable",
                        market.symbol
                    ),
                );
            }
            if symbol.spec.symbol_id == 0 {
                report.error(
                    "perp_ledger_service_symbol_id",
                    object,
                    format!("symbol {} has symbolId 0", market.symbol),
                );
            }
            let venues: Vec<&str> = if market.mark.venues.is_empty() {
                vec!["binance", "bybit", "gate"]
            } else {
                market.mark.venues.iter().map(String::as_str).collect()
            };
            if venues
                .iter()
                .any(|venue| !matches!(*venue, "binance" | "okx" | "bybit" | "gate" | "gateio"))
            {
                report.error(
                    "perp_ledger_service_mark_venues",
                    object,
                    format!(
                        "market {} mark venues must use binance, okx, bybit or gate",
                        market.symbol
                    ),
                );
            }
            if venues.len() > 1 {
                let mut unique = venues.clone();
                unique.sort_unstable();
                unique.dedup();
                if unique.len() != venues.len() {
                    report.error(
                        "perp_ledger_service_mark_venues",
                        object,
                        format!("market {} lists a duplicate mark venue", market.symbol),
                    );
                }
            }
            let min_sources = market.mark.min_sources.unwrap_or(2);
            if min_sources == 0 || min_sources > venues.len() {
                report.error(
                    "perp_ledger_service_mark_sources",
                    object,
                    format!(
                        "market {} minSources must be between 1 and the declared venue count {}",
                        market.symbol,
                        venues.len()
                    ),
                );
            }
            for (field, value) in [
                ("binanceSymbol", market.mark.binance_symbol.as_str()),
                ("bybitSymbol", market.mark.bybit_symbol.as_str()),
                ("gateContract", market.mark.gate_contract.as_str()),
            ] {
                if value.chars().any(char::is_whitespace) {
                    report.error(
                        "perp_ledger_service_mark_symbol",
                        object,
                        format!(
                            "market {} {field} must not contain whitespace",
                            market.symbol
                        ),
                    );
                }
            }
            let proxy = market.mark.proxy.trim();
            if !proxy.is_empty() && !proxy.starts_with("http://") && !proxy.starts_with("https://")
            {
                report.error(
                    "perp_ledger_service_mark_proxy",
                    object,
                    format!("market {} mark proxy must be an http(s) URL", market.symbol),
                );
            }
        }
        if !service.spec.mark_nats_subject_prefix.trim().is_empty()
            && let Err(error) = crate::render::validate_mark_nats_subject(
                service.spec.mark_nats_subject_prefix.trim(),
            )
        {
            report.error(
                "perp_ledger_service_mark_prefix",
                object,
                format!("spec.markNatsSubjectPrefix: {error}"),
            );
        }
        if service.spec.workers.page_limit == 0 || service.spec.workers.page_limit > 128 {
            report.error(
                "perp_ledger_service_workers",
                object,
                "workers.pageLimit must be 1..=128",
            );
        }
        if service.spec.workers.poll_ms > 60_000 {
            report.error(
                "perp_ledger_service_workers",
                object,
                "workers.pollMs must be at most 60000",
            );
        }
    }
}

fn validate_delivery_ledger_services(catalog: &Catalog, report: &mut Report) {
    fn ns(catalog: &Catalog, namespace: &str, cell: &str) -> String {
        if namespace.is_empty() {
            catalog
                .cells
                .get(cell)
                .map(|cell| cell.namespace.clone())
                .unwrap_or_default()
        } else {
            namespace.to_string()
        }
    }
    fn positive_decimal(value: &str) -> bool {
        decimal_places(value).is_some() && is_positive_decimal(value)
    }
    fn nonnegative_decimal(value: &str) -> bool {
        decimal_places(value).is_some()
    }
    fn rate_below_one(value: &str) -> bool {
        if decimal_places(value).is_none() {
            return false;
        }
        let trimmed = value.trim();
        trimmed == "0" || trimmed.starts_with("0.")
    }
    fn decimal_cmp(left: &str, right: &str) -> Option<std::cmp::Ordering> {
        fn parts(value: &str) -> Option<(String, String)> {
            decimal_places(value)?;
            let value = value.trim();
            let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
            let whole = whole.trim_start_matches('0');
            let whole = if whole.is_empty() { "0" } else { whole };
            Some((whole.to_string(), fraction.to_string()))
        }
        let (left_whole, left_fraction) = parts(left)?;
        let (right_whole, right_fraction) = parts(right)?;
        let whole = left_whole
            .len()
            .cmp(&right_whole.len())
            .then_with(|| left_whole.cmp(&right_whole));
        if whole != std::cmp::Ordering::Equal {
            return Some(whole);
        }
        let fraction_len = left_fraction.len().max(right_fraction.len());
        let left_fraction = format!("{left_fraction:0<fraction_len$}");
        let right_fraction = format!("{right_fraction:0<fraction_len$}");
        Some(left_fraction.cmp(&right_fraction))
    }

    let mut occupied: Vec<(String, u16, u16, String)> = Vec::new();
    for ledger in catalog.ledger_services.values() {
        let start = ledger.spec.api_port;
        occupied.push((
            ns(catalog, &ledger.namespace, &ledger.spec.cell),
            start,
            start.saturating_add(3),
            format!("LedgerService/{}", ledger.name),
        ));
    }
    for service in catalog.perp_ledger_services.values() {
        let start = service.spec.api_port;
        occupied.push((
            ns(catalog, &service.namespace, &service.spec.cell),
            start,
            start.saturating_add(2),
            format!("PerpLedgerService/{}", service.name),
        ));
    }
    for service in catalog.option_ledger_services.values() {
        let start = service.spec.api_port;
        occupied.push((
            ns(catalog, &service.namespace, &service.spec.cell),
            start,
            start.saturating_add(2),
            format!("OptionLedgerService/{}", service.name),
        ));
    }

    for service in catalog.delivery_ledger_services.values() {
        let object = &service.name;
        if service.name.trim().is_empty()
            || dns_label(&service.name) != service.name
            || service.name.len() > 63
        {
            report.error(
                "delivery_ledger_service_name",
                object,
                "name must be a lowercase DNS label of at most 63 characters",
            );
        }
        if !catalog.cells.contains_key(&service.spec.cell) {
            report.error(
                "delivery_ledger_service_cell",
                object,
                format!("cell {} is not in the catalog", service.spec.cell),
            );
        }
        if service.spec.image.trim().is_empty() {
            report.error(
                "delivery_ledger_service_image",
                object,
                "spec.image is required",
            );
        } else if !service.spec.image.contains("@sha256:") {
            report.warn(
                "delivery_ledger_service_image_tag",
                object,
                "pin the delivery-ledger image by digest in production; a mutable tag cannot gate an image roll",
            );
        }
        if !service.spec.console_host.trim().is_empty()
            && (service.spec.console_host.contains("://")
                || service.spec.console_host.contains('/'))
        {
            report.error(
                "delivery_ledger_service_console_host",
                object,
                "consoleHost must be a host name without a scheme or path",
            );
        }
        if service.spec.release.wire_version != 1 || service.spec.release.snapshot_version != 1 {
            report.error(
                "delivery_ledger_service_release",
                object,
                "delivery ledger release must be wireVersion 1 / snapshotVersion 1",
            );
        }
        if service.spec.replicas == 0
            || service.spec.replicas.is_multiple_of(2)
            || service.spec.replicas > 9
        {
            report.error(
                "delivery_ledger_service_replicas",
                object,
                "replicas must be an odd number from 1 to 9",
            );
        }
        let port_valid = service.spec.api_port >= 1024
            && u32::from(service.spec.api_port) + 2 <= u32::from(u16::MAX);
        if !port_valid {
            report.error(
                "delivery_ledger_service_port",
                object,
                "apiPort must leave room for the derived raft and status ports",
            );
        }
        let service_ns = ns(catalog, &service.namespace, &service.spec.cell);
        if port_valid {
            let start = service.spec.api_port;
            let end = start.saturating_add(2);
            for (other_ns, other_start, other_end, other) in &occupied {
                if *other_ns == service_ns && start <= *other_end && *other_start <= end {
                    report.error(
                        "delivery_ledger_service_port_conflict",
                        object,
                        format!(
                            "apiPort {start} (using {start}-{end}) conflicts with {other} ({other_start}-{other_end}) in namespace {service_ns}"
                        ),
                    );
                }
            }
            occupied.push((
                service_ns.clone(),
                start,
                end,
                format!("DeliveryLedgerService/{}", service.name),
            ));
        }
        if service.spec.instance_prefix.trim().is_empty() {
            report.error(
                "delivery_ledger_service_instance_prefix",
                object,
                "instancePrefix is required",
            );
        }
        if service.spec.max_snapshot_bytes == 0 {
            report.error(
                "delivery_ledger_service_snapshot_cap",
                object,
                "maxSnapshotBytes must be positive; the default is 256 MiB",
            );
        }
        if service.spec.storage.size.trim().is_empty() {
            report.error(
                "delivery_ledger_service_storage",
                object,
                "storage.size is required",
            );
        }
        if service.spec.asset.trim().is_empty() {
            report.error(
                "delivery_ledger_service_asset",
                object,
                "spec.asset is required",
            );
        }
        if !service.spec.mark_nats_subject_prefix.trim().is_empty()
            && let Err(error) = crate::render::validate_mark_nats_subject(
                service.spec.mark_nats_subject_prefix.trim(),
            )
        {
            report.error(
                "delivery_ledger_service_mark_prefix",
                object,
                format!("spec.markNatsSubjectPrefix: {error}"),
            );
        }
        if service.spec.spot_ledger.trim().is_empty() {
            report.error(
                "delivery_ledger_service_spot_ledger",
                object,
                "spec.spotLedger is required",
            );
        } else if let Some(spot) = catalog.ledger_services.get(&service.spec.spot_ledger) {
            let spot_ns = ns(catalog, &spot.namespace, &spot.spec.cell);
            if service_ns != spot_ns {
                report.error(
                    "delivery_ledger_service_spot_ledger",
                    object,
                    format!(
                        "spot ledger {} is in namespace {spot_ns}; the bridge requires the delivery ledger in the same namespace",
                        spot.name
                    ),
                );
            }
        } else {
            report.error(
                "delivery_ledger_service_spot_ledger",
                object,
                format!(
                    "spot ledger {} is not in the catalog",
                    service.spec.spot_ledger
                ),
            );
        }
        for route in &service.spec.spot_routes {
            let ledger_name = route.ledger_service.trim();
            if ledger_name.is_empty() {
                report.error(
                    "delivery_ledger_service_spot_route",
                    object,
                    "spotRoutes entries need ledgerService",
                );
                continue;
            }
            if route.to_user.is_some_and(|to| to <= route.from_user) {
                report.error(
                    "delivery_ledger_service_spot_route",
                    object,
                    format!("spotRoutes range for {ledger_name} is empty or reversed"),
                );
            }
            match catalog.ledger_services.get(ledger_name) {
                Some(spot) => {
                    let spot_ns = ns(catalog, &spot.namespace, &spot.spec.cell);
                    if service_ns != spot_ns {
                        report.error(
                            "delivery_ledger_service_spot_route",
                            object,
                            format!(
                                "spot ledger {ledger_name} is in namespace {spot_ns}; the bridge requires {service_ns}"
                            ),
                        );
                    }
                }
                None => report.error(
                    "delivery_ledger_service_spot_route",
                    object,
                    format!("spot ledger {ledger_name} is not in the catalog"),
                ),
            }
        }
        let workers = &service.spec.workers;
        if !(1..=128).contains(&workers.page_limit) {
            report.error(
                "delivery_ledger_service_workers",
                object,
                "workers.pageLimit must be 1..=128",
            );
        }
        if workers.poll_ms > 60_000 {
            report.error(
                "delivery_ledger_service_workers",
                object,
                "workers.pollMs must be at most 60000",
            );
        }
        if workers.mark_interval_ms == 0
            || workers.expiry_interval_ms == 0
            || workers.liquidator_interval_ms == 0
            || workers.expiry_max_positions == 0
            || workers.expiry_max_positions > 4_096
            || workers.max_decisions == 0
        {
            report.error(
                "delivery_ledger_service_workers",
                object,
                "worker interval/max-position/max-decision bounds are invalid",
            );
        }
        let listing_enabled = service
            .spec
            .listing
            .as_ref()
            .is_some_and(|listing| listing.enabled);
        if service.spec.contracts.is_empty() && !listing_enabled {
            report.error(
                "delivery_ledger_service_contracts",
                object,
                "declare at least one delivery contract or enable spec.listing",
            );
        }
        if let Some(listing) = service.spec.listing.as_ref().filter(|_| listing_enabled) {
            if let Err(message) = crate::delivery_plan::validate_listing(listing) {
                report.error("delivery_ledger_service_listing", object, message);
            }
            let shard_name = listing.placement.shard.trim();
            match catalog.shards.get(shard_name) {
                Some(shard) => {
                    if shard.spec.cell != service.spec.cell {
                        report.error(
                            "delivery_ledger_service_listing",
                            object,
                            format!(
                                "listing placement shard {shard_name} is in cell {}; the delivery ledger is in {}",
                                shard.spec.cell, service.spec.cell
                            ),
                        );
                    }
                    if ns(catalog, &shard.namespace, &shard.spec.cell)
                        != ns(catalog, &service.namespace, &service.spec.cell)
                    {
                        report.error(
                            "delivery_ledger_service_listing",
                            object,
                            format!(
                                "listing placement shard {shard_name} must share the delivery ledger namespace"
                            ),
                        );
                    }
                    if shard.spec.packing.mode != crate::model::PackingMode::Supervisor
                        || shard.spec.packing.max_processes_per_pod < 2
                    {
                        report.error(
                            "delivery_ledger_service_listing",
                            object,
                            format!(
                                "listing placement shard {shard_name} must be a packed supervisor shard with maxProcessesPerPod >= 2"
                            ),
                        );
                    }
                }
                None => report.error(
                    "delivery_ledger_service_listing",
                    object,
                    format!("listing placement shard {shard_name} is not in the catalog"),
                ),
            }
        }
        let mut targets = BTreeSet::new();
        let mut contract_ids = BTreeSet::new();
        let mut symbols = BTreeSet::new();
        for contract in &service.spec.contracts {
            if contract.target == 0 {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!("contract {} target must be non-zero", contract.contract),
                );
            }
            if contract.contract == 0 {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!("symbol {} contract id must be non-zero", contract.symbol),
                );
            }
            if !targets.insert(contract.target) {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!("target {} is declared more than once", contract.target),
                );
            }
            if !contract_ids.insert(contract.contract) {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!("contract {} is declared more than once", contract.contract),
                );
            }
            if !symbols.insert(contract.symbol.clone()) {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!("symbol {} is declared more than once", contract.symbol),
                );
            }
            let Some(symbol) = catalog.symbols.get(&contract.symbol) else {
                report.error(
                    "delivery_ledger_service_symbol",
                    object,
                    format!("unknown symbol {}", contract.symbol),
                );
                continue;
            };
            if symbol.spec.symbol_id == 0 {
                report.error(
                    "delivery_ledger_service_symbol_id",
                    object,
                    format!("symbol {} has symbolId 0", contract.symbol),
                );
            }
            if !service.spec.asset.trim().is_empty()
                && !symbol
                    .spec
                    .base
                    .code
                    .trim()
                    .eq_ignore_ascii_case(service.spec.asset.trim())
            {
                report.error(
                    "delivery_ledger_service_asset",
                    object,
                    format!(
                        "contract {} base asset {} does not match spec.asset {}",
                        contract.symbol, symbol.spec.base.code, service.spec.asset
                    ),
                );
            }
            let Some(deployment) = catalog.deployments.values().find(|deployment| {
                deployment.spec.symbol_ref == contract.symbol
                    && deployment.spec.desired_state != DeploymentState::Disabled
            }) else {
                report.error(
                    "delivery_ledger_service_symbol",
                    object,
                    format!("symbol {} has no active engine deployment", contract.symbol),
                );
                continue;
            };
            match catalog.shards.get(&deployment.spec.shard_ref) {
                None => report.error(
                    "delivery_ledger_service_shard",
                    object,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                ),
                Some(shard) => {
                    let dedicated = shard.spec.class == ShardClass::Dedicated
                        && catalog.shard_deployments(&shard.name).len() == 1;
                    let supervisor = shard.spec.class == ShardClass::Packed
                        && shard.spec.packing.mode == PackingMode::Supervisor;
                    if !(dedicated || supervisor) {
                        report.error(
                            "delivery_ledger_service_shard",
                            object,
                            format!(
                                "symbol {} must run in a dedicated single-symbol shard or a packed supervisor shard so its engine Service is stable",
                                contract.symbol
                            ),
                        );
                    }
                    let shard_ns = ns(catalog, &shard.namespace, &shard.spec.cell);
                    if shard_ns != service_ns {
                        report.error(
                            "delivery_ledger_service_shard",
                            object,
                            format!(
                                "symbol {} engine shard {} is in namespace {shard_ns}; the delivery ledger is in {service_ns}",
                                contract.symbol, shard.name
                            ),
                        );
                    }
                }
            }
            for (field, value) in [
                ("multiplier", contract.multiplier.as_str()),
                ("priceTick", contract.price_tick.as_str()),
                ("qtyStep", contract.qty_step.as_str()),
                ("minOrder", contract.min_order.as_str()),
                ("maxOrder", contract.max_order.as_str()),
                ("maxPosition", contract.max_position.as_str()),
            ] {
                if !positive_decimal(value) {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} {field} must be a positive decimal",
                            contract.contract
                        ),
                    );
                }
            }
            if decimal_cmp(&contract.min_order, &contract.max_order)
                == Some(std::cmp::Ordering::Greater)
            {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} minOrder must not exceed maxOrder",
                        contract.contract
                    ),
                );
            }
            if contract.max_leverage == 0 {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} maxLeverage must be positive",
                        contract.contract
                    ),
                );
            }
            for (field, value) in [
                ("makerFee", contract.maker_fee.as_str()),
                ("takerFee", contract.taker_fee.as_str()),
                ("liquidationFee", contract.liquidation_fee.as_str()),
                ("maintenanceMargin", contract.maintenance_margin.as_str()),
            ] {
                if !rate_below_one(value) {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} {field} must be a decimal in [0, 1)",
                            contract.contract
                        ),
                    );
                }
            }
            if let Some(value) = contract
                .settlement_fee
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                && !rate_below_one(value)
            {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} settlementFee must be a decimal in [0, 1)",
                        contract.contract
                    ),
                );
            }
            if !nonnegative_decimal(&contract.maintenance_amount) {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} maintenanceAmount must be a non-negative decimal",
                        contract.contract
                    ),
                );
            }
            if contract.expiry_ts == 0 {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!("contract {} expiryTs must be positive", contract.contract),
                );
            }
            let last_trade = contract.effective_last_trade_ts();
            let settlement = contract.effective_settlement_ts();
            if contract.expiry_ts > 0 {
                if last_trade > contract.expiry_ts {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} lastTradeTs must not be after expiryTs",
                            contract.contract
                        ),
                    );
                }
                if settlement < contract.expiry_ts {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} settlementTs must not be before expiryTs",
                            contract.contract
                        ),
                    );
                }
                if contract.cutoff_before_expiry_ms >= contract.expiry_ts {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} cutoffBeforeExpiryMs must be below expiryTs",
                            contract.contract
                        ),
                    );
                }
            }
            if contract.settlement_window_ms == 0
                || contract.min_settlement_samples == 0
                || u64::from(contract.min_settlement_samples)
                    > contract.settlement_window_ms / 1_000
            {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} minSettlementSamples must be 1..=settlementWindowMs/1000",
                        contract.contract
                    ),
                );
            }
            for source in &contract.settlement_sources {
                if source.trim().is_empty() {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} settlementSources must not contain empty entries",
                            contract.contract
                        ),
                    );
                }
            }
            if contract.price_band_bps == 0
                || contract.insurance_pool == 0
                || contract.max_mark_age_ms == 0
                || contract.max_mark_deviation_bps == 0
            {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} priceBandBps, insurancePool and mark bounds must be positive",
                        contract.contract
                    ),
                );
            }
            for tier in &contract.margin_tiers {
                if !positive_decimal(&tier.max_notional_base)
                    || tier.max_leverage == 0
                    || !rate_below_one(&tier.maintenance_margin_rate)
                    || !nonnegative_decimal(&tier.maintenance_amount_base)
                {
                    report.error(
                        "delivery_ledger_service_contract",
                        object,
                        format!(
                            "contract {} marginTiers must have positive notional/leverage and a maintenance rate in [0, 1)",
                            contract.contract
                        ),
                    );
                }
            }
            if let Some(mock_index) = contract
                .mark
                .mock_index
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                && !positive_decimal(mock_index)
            {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} mark.mockIndex must be a positive decimal",
                        contract.contract
                    ),
                );
            }
            let close_price = contract.admin_close_price.trim();
            if !close_price.is_empty() && !positive_decimal(close_price) {
                report.error(
                    "delivery_ledger_service_contract",
                    object,
                    format!(
                        "contract {} adminClosePrice must be a positive decimal",
                        contract.contract
                    ),
                );
            }
        }
    }
}

fn validate_order_systems(catalog: &Catalog, report: &mut Report) {
    let mut ports: BTreeMap<(&str, u16), &str> = BTreeMap::new();
    for system in catalog.order_systems.values() {
        let object = &system.name;
        if system.name.trim().is_empty()
            || dns_label(&system.name) != system.name
            || system.name.len() > 63
        {
            report.error(
                "order_system_name",
                object,
                "name must be a lowercase DNS label of at most 63 characters",
            );
        }
        if !catalog.cells.contains_key(&system.spec.cell) {
            report.error(
                "order_system_cell",
                object,
                format!("cell {} is not in the catalog", system.spec.cell),
            );
        }
        if system.spec.image.trim().is_empty() {
            report.error("order_system_image", object, "spec.image is required");
        }
        if system.spec.require_ledger
            && system
                .spec
                .targets
                .iter()
                .any(|target| match target.product {
                    crate::model::OrderSystemProduct::Spot => {
                        target.ledger_addr.is_none() || target.ledger_target.is_none()
                    }
                    crate::model::OrderSystemProduct::Perpetual => {
                        target.perp_ledger_addr.is_none()
                    }
                    crate::model::OrderSystemProduct::Options => {
                        target.options_ledger_addr.is_none()
                    }
                    crate::model::OrderSystemProduct::Delivery => {
                        target.delivery_ledger_addr.is_none()
                    }
                })
        {
            report.error(
                "order_system_ledger_required",
                object,
                "requireLedger is true; spot targets need ledgerAddr/ledgerTarget, perpetual targets need perpLedgerAddr, options targets need optionsLedgerAddr and delivery targets need deliveryLedgerAddr",
            );
        }
        if system.spec.replicas == 0 {
            report.error(
                "order_system_replicas",
                object,
                "replicas must be greater than zero",
            );
        }
        if system.spec.autoscaling.min_replicas == 0 {
            report.error(
                "order_system_min_replicas",
                object,
                "autoscaling.minReplicas must be at least 1",
            );
        }
        if system.spec.autoscaling.max_replicas != 0
            && system.spec.autoscaling.max_replicas < system.spec.min_replicas()
        {
            report.error(
                "order_system_max_replicas",
                object,
                "autoscaling.maxReplicas must be greater than or equal to minReplicas",
            );
        }
        if !(1..=100).contains(&system.spec.autoscaling.target_cpu_utilization) {
            report.error(
                "order_system_target_cpu",
                object,
                "autoscaling.targetCpuUtilization must be between 1 and 100",
            );
        }
        // HPA CPU utilization is a percentage of the container CPU request.
        // Without a positive request the autoscaler reports ScalingActive=False
        // (FailedGetResourceMetric) and the workload silently never scales.
        if let Some(resources) = &system.spec.resources
            && !matches!(parse_cpu_millis(&resources.requests.cpu), Ok(millis) if millis > 0)
        {
            report.error(
                "order_system_hpa_cpu",
                object,
                "autoscaling requires a positive resources.requests.cpu for HPA CPU utilization",
            );
        }
        if system.spec.max_replicas() > 1 {
            if system.spec.nats_url.trim().is_empty() {
                report.error(
                    "order_system_shared_listen_keys",
                    object,
                    "maxReplicas > 1 requires natsUrl for shared listen keys",
                );
            }
            if system.spec.options_listen_key_bucket.trim().is_empty() {
                report.error(
                    "order_system_shared_listen_keys",
                    object,
                    "maxReplicas > 1 requires optionsListenKeyBucket for shared listen keys",
                );
            }
        }
        if system.spec.port == 0 {
            report.error(
                "order_system_port",
                object,
                "port must be greater than zero",
            );
        } else if system.spec.port == u16::MAX {
            report.error(
                "order_system_port",
                object,
                "port must be below 65535 so the dedicated health port (port + 1) is valid",
            );
        } else if let Some(previous) =
            ports.insert((system.namespace.as_str(), system.spec.port), object)
        {
            report.error(
                "order_system_port_conflict",
                object,
                format!(
                    "port {} is already used by {previous} in namespace {}",
                    system.spec.port, system.namespace
                ),
            );
        }
        if system.spec.targets.is_empty() {
            report.error(
                "order_system_targets",
                object,
                "declare at least one engine/symbol target",
            );
        }
        let mut seen_targets = BTreeSet::new();
        for target in &system.spec.targets {
            if !seen_targets.insert(target.symbol.clone()) {
                report.error(
                    "order_system_target_duplicate",
                    object,
                    format!("symbol {} is declared more than once", target.symbol),
                );
            }
            if !catalog.symbols.contains_key(&target.symbol) {
                report.error(
                    "order_system_symbol",
                    object,
                    format!("unknown symbol {}", target.symbol),
                );
                continue;
            }
            if !catalog
                .deployments
                .values()
                .any(|deployment| deployment.spec.symbol_ref == target.symbol)
            {
                report.error(
                    "order_system_deployment",
                    object,
                    format!("symbol {} has no engine deployment", target.symbol),
                );
            }
        }
        let mut shard_names = BTreeSet::new();
        let mut ranges: Vec<(u64, u64, &str)> = Vec::new();
        for shard in &system.spec.shards {
            if shard.name.trim().is_empty() || !shard_names.insert(shard.name.clone()) {
                report.error(
                    "order_system_shard",
                    object,
                    "shard names must be non-empty and unique",
                );
            }
            if !shard.name.trim().is_empty() && dns_label(&shard.name) != shard.name {
                report.error(
                    "order_system_shard_name",
                    object,
                    format!("shard {} must be a lowercase DNS label", shard.name),
                );
            }
            if shard.user_id_min > shard.user_id_max {
                report.error(
                    "order_system_user_range",
                    object,
                    format!(
                        "shard {} has user_id_min {} greater than user_id_max {}",
                        shard.name, shard.user_id_min, shard.user_id_max
                    ),
                );
            }
            for (other_min, other_max, other_name) in &ranges {
                if shard.user_id_min <= *other_max && *other_min <= shard.user_id_max {
                    report.error(
                        "order_system_user_overlap",
                        object,
                        format!(
                            "shard {} range {}-{} overlaps {other_name} range {other_min}-{other_max}",
                            shard.name, shard.user_id_min, shard.user_id_max
                        ),
                    );
                }
            }
            ranges.push((shard.user_id_min, shard.user_id_max, shard.name.as_str()));
        }
    }
}

/// A terminal SPA is stateless: no Raft quorum, no leader transfer, no durable volume. The
/// checks here are the ones that would otherwise surface as a broken Ingress or a silently
/// unreachable upstream, plus the shared namespace/port convention of the other workloads.
fn validate_trading_terminals(catalog: &Catalog, report: &mut Report) {
    // Ports are unique per namespace across the workloads rendered as Services. The engine's
    // HTTP ports, the market-data WebSocket ports and the order-system port all count.
    let mut ports: BTreeMap<(&str, u16), &str> = BTreeMap::new();
    for deployment in catalog.deployments.values() {
        ports.insert(
            (
                deployment.namespace.as_str(),
                deployment.spec.placement.http_port,
            ),
            deployment.name.as_str(),
        );
    }
    for service in catalog.market_data_services.values() {
        ports.insert(
            (service.namespace.as_str(), service.spec.websocket.port),
            service.name.as_str(),
        );
    }
    for system in catalog.order_systems.values() {
        ports.insert(
            (system.namespace.as_str(), system.spec.port),
            system.name.as_str(),
        );
    }

    let mut ingress_hosts: BTreeMap<&str, &str> = BTreeMap::new();
    for terminal in catalog.trading_terminals.values() {
        let object = &terminal.name;
        if dns_label(&terminal.name) != terminal.name || terminal.name.len() > 63 {
            report.error(
                "trading_terminal_name",
                object,
                "name must be a lowercase DNS label of at most 63 characters",
            );
        }
        if !catalog.cells.contains_key(&terminal.spec.cell) {
            report.error(
                "trading_terminal_cell",
                object,
                format!("cell {} is not in the catalog", terminal.spec.cell),
            );
        }
        if terminal.spec.image.trim().is_empty() {
            report.error("trading_terminal_image", object, "spec.image is required");
        } else if !terminal.spec.image.contains("@sha256:") {
            report.warn(
                "trading_terminal_image_tag",
                object,
                "pin the terminal image by digest in production; a mutable tag cannot gate an image roll",
            );
        }
        if terminal.spec.replicas == 0 && !terminal.spec.paused {
            report.error(
                "trading_terminal_replicas",
                object,
                "replicas must be greater than zero unless the terminal is paused",
            );
        }
        if terminal.spec.autoscaling.min_replicas == 0 {
            report.error(
                "trading_terminal_min_replicas",
                object,
                "autoscaling.minReplicas must be at least 1",
            );
        }
        if terminal.spec.autoscaling.max_replicas != 0
            && terminal.spec.autoscaling.max_replicas < terminal.spec.min_replicas()
        {
            report.error(
                "trading_terminal_max_replicas",
                object,
                "autoscaling.maxReplicas must be greater than or equal to minReplicas",
            );
        }
        if !(1..=100).contains(&terminal.spec.autoscaling.target_cpu_utilization) {
            report.error(
                "trading_terminal_target_cpu",
                object,
                "autoscaling.targetCpuUtilization must be between 1 and 100",
            );
        }
        if terminal.spec.port == 0 {
            report.error(
                "trading_terminal_port",
                object,
                "port must be greater than zero",
            );
        } else if let Some(previous) =
            ports.insert((terminal.namespace.as_str(), terminal.spec.port), object)
        {
            let message = format!(
                "port {} is already used by {previous} in namespace {}",
                terminal.spec.port, terminal.namespace
            );
            // Report on both objects so a scoped validation of either one sees the conflict.
            report.error("trading_terminal_port_conflict", object, &message);
            if previous != object {
                report.error("trading_terminal_port_conflict", previous, message);
            }
        }
        // An empty host is allowed: the renderer supplies a `terminal.<cell>` default. A
        // non-empty one must be a bare DNS host (the value used by the Ingress rule).
        let host = terminal.spec.ingress.trim().trim_end_matches('.');
        if !host.is_empty() {
            if !plausible_ingress_host(host) {
                report.error(
                    "trading_terminal_ingress",
                    object,
                    format!("ingress {host} must be a bare lowercase DNS host"),
                );
            } else if let Some(previous) = ingress_hosts.insert(host, object) {
                let message = format!("ingress host {host} is already served by {previous}");
                report.error("trading_terminal_ingress_conflict", object, &message);
                if previous != object {
                    report.error("trading_terminal_ingress_conflict", previous, message);
                }
            }
        }
        if !valid_http_upstream(&terminal.spec.md_upstream) {
            report.error(
                "trading_terminal_md_upstream",
                object,
                "mdUpstream must be an http(s) URL (the market-data WebSocket service)",
            );
        }
        if !valid_http_upstream(&terminal.spec.desk_upstream) {
            report.error(
                "trading_terminal_desk_upstream",
                object,
                "deskUpstream must be an http(s) URL (the order-system BFF)",
            );
        }
    }
}

fn valid_cidr(value: &str) -> bool {
    let Some((address, prefix)) = value.split_once('/') else {
        return false;
    };
    let Ok(address) = address.parse::<std::net::IpAddr>() else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    prefix <= if address.is_ipv4() { 32 } else { 128 }
}

fn plausible_ingress_host(host: &str) -> bool {
    host.split('.').count() >= 2
        && host
            .split('.')
            .all(|label| !label.is_empty() && dns_label(label) == label)
}

fn valid_http_upstream(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains(char::is_whitespace)
        && !authority.starts_with(':')
        && authority
            .split(':')
            .next()
            .is_some_and(|host| !host.is_empty())
}

fn validate_cell(cell: &Cell, shards: &[&SymbolShard], report: &mut Report) {
    if cell.name.trim().is_empty() {
        report.error("cell_name", "Cell", "name must not be empty");
    }
    if cell.spec.cluster_id.trim().is_empty() {
        report.error("cluster_id", &cell.name, "spec.clusterId is required");
    }
    if cell.spec.capacity.max_shards == 0 {
        report.error(
            "cell_capacity",
            &cell.name,
            "maxShards must be greater than zero",
        );
    }
    if shards.len() as u32 > cell.spec.capacity.max_shards {
        report.error(
            "cell_max_shards",
            &cell.name,
            format!(
                "{} shards exceed the cell limit of {}",
                shards.len(),
                cell.spec.capacity.max_shards
            ),
        );
    }
    for shard in shards {
        if !cell.spec.namespaces.is_empty() && !cell.spec.namespaces.contains(&shard.namespace) {
            report.warn(
                "cell_namespace",
                &shard.name,
                format!(
                    "namespace {} is not listed in cell {} namespaces",
                    shard.namespace, cell.name
                ),
            );
        }
        if !cell.spec.storage_classes.is_empty()
            && !cell
                .spec
                .storage_classes
                .contains(&shard.spec.storage.class_name)
        {
            report.warn(
                "cell_storage_class",
                &shard.name,
                format!(
                    "storage class {} is not offered by cell {}",
                    shard.spec.storage.class_name, cell.name
                ),
            );
        }
    }
}

fn validate_shard(
    shard: &SymbolShard,
    symbols: &BTreeMap<&str, &TradingSymbol>,
    deployments: &[&SymbolDeployment],
    routes: &[&SymbolRoute],
    report: &mut Report,
) {
    let object = shard.name.as_str();
    if dns_label(&shard.name) != shard.name {
        report.error("shard_name", object, "name must be a DNS-1123 label");
    }
    if !shard.spec.workload_name.trim().is_empty() {
        let workload = shard.spec.workload_name.trim();
        if dns_label(workload) != workload || workload.len() > 45 {
            report.error(
                "shard_workload_name",
                object,
                "spec.workloadName must be a DNS-1123 label no longer than 45 characters (the StatefulSet appends pod ordinals to it)",
            );
        }
    }
    if shard.spec.image.trim().is_empty() {
        report.error("image", object, "spec.image is required");
    } else if !shard.spec.image.contains("@sha256:") {
        report.warn(
            "image_tag",
            object,
            "pin the image by digest in production; a mutable tag cannot gate upgrades",
        );
    }
    if shard.spec.replicas < 3 {
        report.error(
            "replicas",
            object,
            "at least three voters are required for a fault-tolerant shard",
        );
    } else if shard.spec.replicas > 9 {
        report.error(
            "replicas",
            object,
            "more than nine voters is not supported by this demo",
        );
    }
    if shard.spec.raft.wal_fsync.mode == FsyncMode::None && shard.spec.replicas < 4 {
        report.error(
            "min_voters",
            object,
            "RAFT_WAL_FSYNC_MS is unset with fewer than four voters; set walFsync to every/interval or use four replicas",
        );
    } else if shard.spec.raft.wal_fsync.mode != FsyncMode::None && shard.spec.replicas < 4 {
        report.warn(
            "replicas",
            object,
            "four voters are recommended even with fsync enabled",
        );
    }
    if let WalFsync {
        mode: FsyncMode::Interval,
        interval_ms,
    } = shard.spec.raft.wal_fsync
    {
        match interval_ms {
            None | Some(0) => report.error(
                "fsync_interval",
                object,
                "interval fsync needs intervalMs greater than zero",
            ),
            Some(ms) if ms > 60_000 => report.warn(
                "fsync_interval",
                object,
                format!("a {ms} ms fsync interval makes the RPO large"),
            ),
            Some(_) => {}
        }
    }
    if shard.spec.raft.async_wal && shard.spec.raft.wal_fsync.mode != FsyncMode::Every {
        report.error(
            "async_wal_fsync",
            object,
            "raft.asyncWal requires walFsync.mode every (RAFT_WAL_FSYNC_MS=0)",
        );
    }
    if shard.spec.raft.core_workers > 16 {
        report.error(
            "raft_core_workers",
            object,
            "raft.coreWorkers must be at most 16",
        );
    }

    let max_processes = shard.spec.packing.max_processes_per_pod;
    if max_processes == 0 {
        report.error(
            "packing",
            object,
            "maxProcessesPerPod must be greater than zero",
        );
    }
    if max_processes > 128 {
        report.error(
            "packing",
            object,
            "more than 128 processes per pod exceeds the lab full-chain profile; split the shard",
        );
    }
    if shard.spec.class == ShardClass::Dedicated && max_processes != 1 {
        report.error(
            "dedicated_packing",
            object,
            "a dedicated shard must set maxProcessesPerPod to 1",
        );
    }
    if shard.spec.packing.mode == PackingMode::Supervisor
        && max_processes > 1
        && !shard.spec.packing.resources_sized_for_aggregate
    {
        report.warn(
            "supervisor_resources",
            object,
            "supervisor mode shares one container CPU/memory limit across its processes; size defaultProcessResources for the aggregate and set packing.resourcesSizedForAggregate=true",
        );
    }
    if shard.spec.packing.log_dir.is_some()
        && (shard.spec.packing.log_max_bytes == 0 || shard.spec.packing.log_max_files == 0)
    {
        report.error(
            "log_rotation",
            object,
            "logMaxBytes and logMaxFiles must be greater than zero",
        );
    }
    if shard.spec.packing.mode != PackingMode::Supervisor
        && (shard.spec.packing.cgroup_root.is_some()
            || shard.spec.packing.child_memory_max.is_some()
            || shard.spec.packing.child_cpu_max.is_some()
            || shard.spec.packing.log_dir.is_some())
    {
        report.warn(
            "supervisor_isolation",
            object,
            "cgroupRoot/child limits/logDir only apply to supervisor mode; containers mode uses the container runtime",
        );
    }
    if shard.spec.class == ShardClass::Dedicated && deployments.len() > 1 {
        report.error(
            "dedicated_symbols",
            object,
            "a dedicated shard hosts exactly one symbol generation",
        );
    }

    // Port range: HTTP base .. base + max - 1, Raft base+1000 .. +1000 + max - 1.
    let base = shard.spec.network.http_base_port;
    if base < 1024 {
        report.error("http_base_port", object, "httpBasePort must be >= 1024");
    }
    let raft_base = base.saturating_add(1000);
    if u32::from(raft_base) + u32::from(max_processes) > 65_535 {
        report.error(
            "port_range",
            object,
            "HTTP + Raft port ranges exceed the TCP port space; lower httpBasePort or maxProcessesPerPod",
        );
    }

    validate_resources(shard, object, report);

    if shard.spec.quotas.per_process.max_events == 0 {
        report.error("max_events", object, "maxEvents must be greater than zero");
    } else if shard.spec.quotas.per_process.max_events > 1_000_000 {
        report.warn(
            "max_events",
            object,
            "a very large event window increases snapshot size and memory",
        );
    }
    if shard.spec.quotas.per_process.max_inflight_writes == 0 {
        report.warn(
            "max_inflight_writes",
            object,
            "0 disables admission rejection; a bounded value protects the shard",
        );
    }
    if let Some(backup) = &shard.spec.backup
        && backup.destination.trim().is_empty()
    {
        report.error("backup", object, "backup destination must not be empty");
    }

    // Slot/port ownership and uniqueness.
    let mut slots: BTreeMap<u16, &str> = BTreeMap::new();
    let mut ports: BTreeMap<u16, &str> = BTreeMap::new();
    for deployment in deployments {
        let dobj = deployment.name.as_str();
        let placement = &deployment.spec.placement;
        if placement.slot >= max_processes {
            report.error(
                "slot_range",
                dobj,
                format!(
                    "slot {} is outside 0..{}",
                    placement.slot,
                    max_processes.saturating_sub(1)
                ),
            );
        }
        // Widen to u32 so a high httpBasePort with a larger slot cannot wrap u16.
        let expected = u32::from(base) + u32::from(placement.slot);
        if u32::from(placement.http_port) != expected {
            report.error(
                "port_convention",
                dobj,
                format!(
                    "httpPort {} does not match httpBasePort {base} + slot {} = {expected}",
                    placement.http_port, placement.slot
                ),
            );
        }
        if let Some(previous) = slots.insert(placement.slot, dobj) {
            report.error(
                "slot_conflict",
                dobj,
                format!("slot {} is also used by {previous}", placement.slot),
            );
        }
        if let Some(previous) = ports.insert(placement.http_port, dobj) {
            report.error(
                "port_conflict",
                dobj,
                format!(
                    "httpPort {} is also used by {previous}",
                    placement.http_port
                ),
            );
        }
        if ports.contains_key(&placement.raft_port()) {
            report.error(
                "raft_port_conflict",
                dobj,
                format!(
                    "raft port {} collides with an HTTP port in the same shard",
                    placement.raft_port()
                ),
            );
        }
        if deployment.spec.shard_ref != shard.name {
            report.error(
                "deployment_shard",
                dobj,
                format!(
                    "deployment is bound to shard {} but is rendered with {}",
                    deployment.spec.shard_ref, shard.name
                ),
            );
        }
        match symbols.get(deployment.spec.symbol_ref.as_str()) {
            None => report.error(
                "deployment_symbol",
                dobj,
                format!("unknown symbol {}", deployment.spec.symbol_ref),
            ),
            Some(symbol) => validate_deployment_symbol(deployment, symbol, shard, report),
        }
    }

    // Routes.
    let mut routed: BTreeSet<&str> = BTreeSet::new();
    for route in routes {
        let robj = route.name.as_str();
        if !routed.insert(route.spec.symbol_ref.as_str()) {
            report.error(
                "route_duplicate",
                robj,
                format!("more than one route for symbol {}", route.spec.symbol_ref),
            );
        }
        if route.name != route.spec.symbol_ref {
            report.warn(
                "route_name",
                robj,
                "name the SymbolRoute after its symbol so lookups stay unambiguous",
            );
        }
        match symbols.get(route.spec.symbol_ref.as_str()) {
            None => report.error("route_symbol", robj, "unknown symbol reference"),
            Some(symbol) => {
                if let Some(deployment) =
                    deployment_by_ref(deployments, &route.spec.active_deployment_ref)
                {
                    if deployment.spec.symbol_ref != symbol.name {
                        report.error(
                            "route_deployment",
                            robj,
                            "active deployment belongs to a different symbol",
                        );
                    }
                } else {
                    report.error(
                        "route_deployment",
                        robj,
                        format!(
                            "unknown active deployment {}",
                            route.spec.active_deployment_ref
                        ),
                    );
                }
            }
        }
        if let Some(previous) = &route.spec.previous_deployment_ref {
            if previous == &route.spec.active_deployment_ref {
                report.error(
                    "route_previous",
                    robj,
                    "previous and active deployment must differ",
                );
            } else if deployment_by_ref(deployments, previous).is_none() {
                report.error(
                    "route_previous",
                    robj,
                    format!("unknown previous deployment {previous}"),
                );
            }
        }
        if route.name == route.spec.symbol_ref
            && !deployments
                .iter()
                .any(|d| d.name == route.spec.active_deployment_ref)
        {
            report.error(
                "route_dangling",
                robj,
                "route points at a deployment outside this shard",
            );
        }
    }
    for symbol in symbols.values() {
        if !deployments.iter().any(|d| d.spec.symbol_ref == symbol.name) {
            report.error(
                "symbol_deployment",
                &symbol.name,
                "symbol has no SymbolDeployment in the shard",
            );
        }
    }
}

fn deployment_by_ref<'a>(
    deployments: &[&'a SymbolDeployment],
    reference: &str,
) -> Option<&'a SymbolDeployment> {
    deployments.iter().find(|d| d.name == reference).copied()
}

fn validate_deployment_symbol(
    deployment: &SymbolDeployment,
    symbol: &TradingSymbol,
    shard: &SymbolShard,
    report: &mut Report,
) {
    let object = deployment.name.as_str();
    if let Some(image) = &deployment.spec.image {
        if image.trim().is_empty() {
            report.error(
                "deployment_image",
                object,
                "image override must not be empty",
            );
        } else if image != &shard.spec.image {
            report.warn(
                "deployment_image",
                object,
                "a per-generation image must stay in the shard's wire/snapshot compatibility set",
            );
        }
    }
    if deployment.spec.generation != symbol.spec.generation {
        report.error(
            "deployment_generation",
            object,
            format!(
                "deployment generation {} does not match symbol generation {}",
                deployment.spec.generation, symbol.spec.generation
            ),
        );
    }
}

fn validate_resources(shard: &SymbolShard, object: &str, report: &mut Report) {
    let label = "defaultProcessResources";
    let resources = &shard.spec.default_process_resources;
    let requests = &resources.requests;
    let limits = &resources.limits;
    match (
        parse_cpu_millis(&requests.cpu),
        parse_cpu_millis(&limits.cpu),
    ) {
        (Ok(0), _) => report.error(
            "cpu_request",
            object,
            format!("{label}.requests.cpu must be greater than zero"),
        ),
        (Ok(request), Ok(limit)) if request > limit => report.error(
            "cpu_limit",
            object,
            format!("{label}.requests.cpu exceeds limits.cpu"),
        ),
        (Err(e), _) | (_, Err(e)) => report.error("cpu_quantity", object, e),
        _ => {}
    }
    match (
        parse_memory_bytes(&requests.memory),
        parse_memory_bytes(&limits.memory),
    ) {
        (Ok(0), _) => report.error(
            "memory_request",
            object,
            format!("{label}.requests.memory must be greater than zero"),
        ),
        (Ok(request), Ok(limit)) if request > limit => report.error(
            "memory_limit",
            object,
            format!("{label}.requests.memory exceeds limits.memory"),
        ),
        (Err(e), _) | (_, Err(e)) => report.error("memory_quantity", object, e),
        _ => {}
    }
    if shard.spec.storage.size.trim().is_empty() {
        report.error("storage", object, "storage.size is required");
    }
}

fn validate_shard_workloads(catalog: &Catalog, report: &mut Report) {
    // A renamed catalog shard pins its previous workload name; that name still
    // owns a StatefulSet, Services, PVCs and pod DNS. Two shards must never
    // resolve to the same workload, and a pinned workload must not shadow
    // another catalog shard's own name.
    let object_names: BTreeSet<&str> = catalog.shards.keys().map(String::as_str).collect();
    let mut workloads: BTreeMap<&str, &str> = BTreeMap::new();
    for shard in catalog.shards.values() {
        let workload = shard.workload_name();
        if let Some(other) = workloads.insert(workload, &shard.name) {
            report.error(
                "shard_workload_duplicate",
                &shard.name,
                format!(
                    "workload name {workload} is already used by shard {other}; every shard must render a distinct StatefulSet"
                ),
            );
        }
        if workload != shard.name.as_str() && object_names.contains(workload) {
            report.error(
                "shard_workload_shadow",
                &shard.name,
                format!(
                    "pinned workload {workload} would shadow catalog shard {workload}; rename or remove that shard first"
                ),
            );
        }
    }
}

fn validate_symbol_ids(catalog: &Catalog, report: &mut Report) {
    let mut seen: BTreeMap<(String, u32), &str> = BTreeMap::new();
    for symbol in catalog.symbols.values() {
        // Resolve the cell through any deployment for this symbol.
        let cell = catalog
            .deployments
            .values()
            .find(|d| d.spec.symbol_ref == symbol.name)
            .and_then(|d| catalog.shards.get(&d.spec.shard_ref))
            .map(|s| s.spec.cell.clone());
        let Some(cell) = cell else { continue };
        if let Some(previous) =
            seen.insert((cell.clone(), symbol.spec.symbol_id), symbol.name.as_str())
            && previous != symbol.name.as_str()
        {
            report.error(
                "symbol_id",
                &symbol.name,
                format!(
                    "symbolId {} is already used by {previous} in cell {cell}",
                    symbol.spec.symbol_id
                ),
            );
        }
    }
}

/// Validate symbol fields that do not depend on placement.
pub fn validate_symbol(symbol: &TradingSymbol) -> Report {
    let mut report = Report::default();
    let object = symbol.name.as_str();
    if dns_label(&symbol.name) != symbol.name {
        report.error("symbol_name", object, "name must be a DNS-1123 label");
    }
    for (role, asset) in [("base", &symbol.spec.base), ("quote", &symbol.spec.quote)] {
        if asset.code.trim().is_empty() {
            report.error(
                "asset_code",
                object,
                format!("{role} asset code is required"),
            );
        } else if asset.code.len() > 16 || !asset.code.chars().all(|c| c.is_ascii_alphanumeric()) {
            report.error(
                "asset_code",
                object,
                format!("{role} asset code must be 1..=16 ASCII alphanumerics"),
            );
        }
        if asset.decimals > 18 {
            report.error(
                "asset_decimals",
                object,
                format!("{role} asset decimals must be <= 18"),
            );
        }
    }
    if symbol.spec.price_decimals > 18 {
        report.error("price_decimals", object, "priceDecimals must be <= 18");
    }
    match decimal_places(&symbol.spec.price_tick) {
        None => report.error("price_tick", object, "priceTick must be a decimal number"),
        Some(places) => {
            if !is_positive_decimal(&symbol.spec.price_tick) {
                report.error("price_tick", object, "priceTick must be greater than zero");
            }
            if places > symbol.spec.price_decimals {
                report.error(
                    "price_tick",
                    object,
                    format!(
                        "priceTick has {places} decimals but priceDecimals is {}",
                        symbol.spec.price_decimals
                    ),
                );
            }
        }
    }
    match decimal_places(&symbol.spec.base_lot) {
        None => report.error("base_lot", object, "baseLot must be a decimal number"),
        Some(places) => {
            if !is_positive_decimal(&symbol.spec.base_lot) {
                report.error("base_lot", object, "baseLot must be greater than zero");
            }
            if places > symbol.spec.base.decimals {
                report.error(
                    "base_lot",
                    object,
                    format!(
                        "baseLot has {places} decimals but the base asset has {}",
                        symbol.spec.base.decimals
                    ),
                );
            }
        }
    }
    if symbol.spec.base.class.is_equity_like()
        && symbol.spec.fee_asset_policy != FeeAssetPolicy::Quote
    {
        report.error(
            "fee_asset_policy",
            object,
            "ETF/equity bases force feeAssetPolicy=quote (brokerage fees are charged in cash)",
        );
    }
    if symbol.spec.generation == 0 {
        report.error("generation", object, "generation starts at 1");
    }
    if symbol.spec.base.class == AssetClass::Unknown
        || symbol.spec.quote.class == AssetClass::Unknown
    {
        report.warn(
            "asset_class",
            object,
            "asset class is unknown; downstream fee/settlement logic will treat it as legacy",
        );
    }
    if let Some(hours) = &symbol.spec.market_hours {
        validate_market_hours(hours, object, &mut report);
    }
    report
}

fn market_weekday(value: &str) -> Option<u8> {
    match value.trim().to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some(0),
        "tue" | "tues" | "tuesday" => Some(1),
        "wed" | "weds" | "wednesday" => Some(2),
        "thu" | "thur" | "thurs" | "thursday" => Some(3),
        "fri" | "friday" => Some(4),
        "sat" | "saturday" => Some(5),
        "sun" | "sunday" => Some(6),
        _ => None,
    }
}

fn market_hhmm(value: &str) -> Option<u32> {
    let mut parts = value.trim().split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || minute > 59 || hour > 24 || (hour == 24 && minute != 0) {
        return None;
    }
    Some(hour * 3_600 + minute * 60)
}

fn market_date(value: &str) -> Option<(i32, u32, u32)> {
    let mut parts = value.trim().split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    };
    (day <= days).then_some((year, month, day))
}

fn validate_market_hours(hours: &crate::model::MarketHoursSpec, object: &str, report: &mut Report) {
    if !matches!(
        hours.timezone.trim().to_ascii_lowercase().as_str(),
        "utc" | "etc/utc" | "america/new_york" | "us/eastern"
    ) {
        report.error(
            "market_hours_timezone",
            object,
            format!(
                "marketHours.timezone {:?} is not supported; use UTC or America/New_York",
                hours.timezone
            ),
        );
    }
    if hours.weekdays.is_empty() {
        report.error(
            "market_hours_weekdays",
            object,
            "marketHours.weekdays must contain at least one trading day",
        );
    }
    for weekday in &hours.weekdays {
        if market_weekday(weekday).is_none() {
            report.error(
                "market_hours_weekdays",
                object,
                format!("marketHours weekday {weekday:?} is invalid; use Mon..Sun"),
            );
        }
    }
    let open = match market_hhmm(&hours.open_time) {
        Some(seconds) => Some(seconds),
        None => {
            report.error(
                "market_hours_open_time",
                object,
                format!("marketHours.openTime {:?} must be HH:MM", hours.open_time),
            );
            None
        }
    };
    let close = match market_hhmm(&hours.close_time) {
        Some(seconds) => Some(seconds),
        None => {
            report.error(
                "market_hours_close_time",
                object,
                format!("marketHours.closeTime {:?} must be HH:MM", hours.close_time),
            );
            None
        }
    };
    if let (Some(open), Some(close)) = (open, close)
        && open >= close
    {
        report.error(
            "market_hours_range",
            object,
            "marketHours.openTime must be before closeTime",
        );
    }
    let mut holidays = BTreeSet::new();
    for holiday in &hours.holidays {
        match market_date(holiday) {
            Some(date) if holidays.insert(date) => {}
            Some(_) => report.error(
                "market_hours_holiday",
                object,
                format!("marketHours holiday {holiday:?} is duplicated"),
            ),
            None => report.error(
                "market_hours_holiday",
                object,
                format!("marketHours holiday {holiday:?} must be YYYY-MM-DD"),
            ),
        }
    }
    let mut early_dates = BTreeSet::new();
    for early in &hours.early_closes {
        match market_date(&early.date) {
            Some(date) if early_dates.insert(date) => {}
            Some(_) => report.error(
                "market_hours_early_close",
                object,
                format!("marketHours early close {:?} is duplicated", early.date),
            ),
            None => report.error(
                "market_hours_early_close",
                object,
                format!(
                    "marketHours early close {:?} must be YYYY-MM-DD",
                    early.date
                ),
            ),
        }
        match market_hhmm(&early.close_time) {
            None => report.error(
                "market_hours_early_close",
                object,
                format!(
                    "marketHours early close {:?} closeTime {:?} must be HH:MM",
                    early.date, early.close_time
                ),
            ),
            Some(early_close) if close.is_some_and(|close| early_close > close) => report.error(
                "market_hours_early_close",
                object,
                format!(
                    "marketHours early close {:?} cannot be after closeTime {}",
                    early.date, hours.close_time
                ),
            ),
            Some(_) => {}
        }
    }
}

/// Per-pod totals for a shard's deployments, using their per-process resources.
pub fn per_pod_totals(shard: &SymbolShard, deployments: &[&SymbolDeployment]) -> PodTotals {
    let mut totals = PodTotals {
        storage_request_bytes: parse_memory_bytes(&shard.spec.storage.size).unwrap_or(0),
        ..Default::default()
    };
    for deployment in deployments {
        let resources = deployment
            .spec
            .resources
            .as_ref()
            .unwrap_or(&shard.spec.default_process_resources);
        totals.processes += 1;
        totals.cpu_request_millis += parse_cpu_millis(&resources.requests.cpu).unwrap_or(0);
        totals.memory_request_bytes += parse_memory_bytes(&resources.requests.memory).unwrap_or(0);
    }
    totals
}

// ---------------------------------------------------------------------------
// Quantity and decimal helpers
// ---------------------------------------------------------------------------

pub fn parse_cpu_millis(input: &str) -> Result<u64, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("CPU quantity is empty".to_string());
    }
    let value = if let Some(millis) = raw.strip_suffix('m') {
        millis
            .parse::<u64>()
            .map_err(|_| format!("invalid CPU quantity {input:?}"))?
    } else {
        let cores = raw
            .parse::<f64>()
            .map_err(|_| format!("invalid CPU quantity {input:?}"))?;
        (cores * 1000.0).round() as u64
    };
    Ok(value)
}

pub fn parse_memory_bytes(input: &str) -> Result<u64, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("memory quantity is empty".to_string());
    }
    let (number, multiplier) = if let Some(v) = raw.strip_suffix("Ki") {
        (v, 1024u64)
    } else if let Some(v) = raw.strip_suffix("Mi") {
        (v, 1024u64.pow(2))
    } else if let Some(v) = raw.strip_suffix("Gi") {
        (v, 1024u64.pow(3))
    } else if let Some(v) = raw.strip_suffix("Ti") {
        (v, 1024u64.pow(4))
    } else if let Some(v) = raw.strip_suffix('K') {
        (v, 1000)
    } else if let Some(v) = raw.strip_suffix('M') {
        (v, 1_000_000)
    } else if let Some(v) = raw.strip_suffix('G') {
        (v, 1_000_000_000)
    } else {
        (raw, 1)
    };
    let value = number
        .parse::<f64>()
        .map_err(|_| format!("invalid memory quantity {input:?}"))?;
    Ok((value * multiplier as f64).round() as u64)
}

/// Number of fractional digits for a plain decimal string (`"0.00100"` -> `Some(5)`).
pub fn decimal_places(input: &str) -> Option<u8> {
    let raw = input.trim();
    if raw.is_empty() || raw.starts_with('-') || raw.starts_with('+') {
        return None;
    }
    let mut parts = raw.split('.');
    let whole = parts.next()?;
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match parts.next() {
        None => Some(0),
        Some(fraction) => {
            if parts.next().is_some()
                || fraction.is_empty()
                || !fraction.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            u8::try_from(fraction.len()).ok()
        }
    }
}

pub fn is_positive_decimal(input: &str) -> bool {
    input.trim().chars().any(|c| c.is_ascii_digit() && c != '0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::demo_bundles;

    #[test]
    fn quantity_parsing() {
        assert_eq!(parse_cpu_millis("250m").unwrap(), 250);
        assert_eq!(parse_cpu_millis("2").unwrap(), 2000);
        assert_eq!(parse_cpu_millis("0.5").unwrap(), 500);
        assert_eq!(parse_memory_bytes("512Mi").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_memory_bytes("1Gi").unwrap(), 1024u64.pow(3));
        assert!(parse_cpu_millis("").is_err());
        assert!(parse_memory_bytes("lots").is_err());
    }

    #[test]
    fn shard_workload_names_must_be_unique_and_not_shadow_a_catalog_shard() {
        let mut catalog = crate::store::demo_catalog();
        // Pin a workload that another catalog shard already owns.
        catalog
            .shards
            .get_mut("fx-eu-01")
            .expect("fx-eu-01")
            .spec
            .workload_name = "me-btcusdt".to_string();
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "shard_workload_duplicate"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "shard_workload_shadow"),
            "{}",
            report.to_text()
        );

        // Two different catalog shards must not share one pinned workload.
        catalog
            .shards
            .get_mut("fx-eu-01")
            .expect("fx-eu-01")
            .spec
            .workload_name = "fx-legacy".to_string();
        if let Some(other) = catalog.shards.get_mut("fx-eu-02") {
            other.spec.workload_name = "fx-legacy".to_string();
            let report = validate_catalog(&catalog);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|issue| issue.code == "shard_workload_duplicate"),
                "{}",
                report.to_text()
            );
        }
    }

    #[test]
    fn shard_workload_name_must_be_a_dns_label() {
        let mut catalog = crate::store::demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-01")
            .expect("fx-eu-01")
            .spec
            .workload_name = "FX Legacy!".to_string();
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "shard_workload_name"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn order_system_require_ledger_is_validated() {
        use crate::model::{
            OrderSystem, OrderSystemAutoscaling, OrderSystemSpec, OrderSystemTarget,
        };

        let mut catalog = crate::store::demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:test".to_string(),
                replicas: 1,
                autoscaling: OrderSystemAutoscaling::default(),
                port: 24300,
                require_ledger: true,
                targets: vec![OrderSystemTarget {
                    symbol: "eurusd".to_string(),
                    label: "EUR/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: None,
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: Vec::new(),
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "order_system_ledger_required"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn order_system_autoscaling_is_validated() {
        use crate::model::{
            OrderSystem, OrderSystemAutoscaling, OrderSystemShard, OrderSystemSpec,
        };

        let mut catalog = crate::store::demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:arm64-v2".to_string(),
                replicas: 1,
                autoscaling: OrderSystemAutoscaling {
                    min_replicas: 0,
                    max_replicas: 0,
                    target_cpu_utilization: 0,
                },
                port: 24300,
                require_ledger: false,
                targets: vec![crate::model::OrderSystemTarget {
                    symbol: "eurusd".to_string(),
                    label: "EUR/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: None,
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 999,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "order_system_min_replicas"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "order_system_target_cpu"),
            "{}",
            report.to_text()
        );

        let autoscaling = &mut catalog
            .order_systems
            .get_mut("orders")
            .unwrap()
            .spec
            .autoscaling;
        autoscaling.min_replicas = 2;
        autoscaling.max_replicas = 1;
        autoscaling.target_cpu_utilization = 70;
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "order_system_max_replicas"),
            "{}",
            report.to_text()
        );
        // HPA CPU utilization needs a positive CPU request when resources are set.
        catalog
            .order_systems
            .get_mut("orders")
            .unwrap()
            .spec
            .resources = Some(crate::model::Resources::new("", "128Mi", "500m", "256Mi"));
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "order_system_hpa_cpu"),
            "{}",
            report.to_text()
        );
        catalog
            .order_systems
            .get_mut("orders")
            .unwrap()
            .spec
            .resources = Some(crate::model::Resources::new(
            "100m", "128Mi", "500m", "256Mi",
        ));
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|error| error.code == "order_system_hpa_cpu"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn order_system_shared_listen_keys_are_validated() {
        use crate::model::{
            OrderSystem, OrderSystemAutoscaling, OrderSystemShard, OrderSystemSpec,
        };

        let mut catalog = crate::store::demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:arm64-v2".to_string(),
                replicas: 1,
                autoscaling: OrderSystemAutoscaling {
                    min_replicas: 1,
                    max_replicas: 1,
                    target_cpu_utilization: 70,
                },
                port: 24300,
                require_ledger: false,
                targets: vec![crate::model::OrderSystemTarget {
                    symbol: "eurusd".to_string(),
                    label: "EUR/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: None,
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 999,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        // Single replica: process-local listen keys are allowed.
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|error| error.code == "order_system_shared_listen_keys"),
            "{}",
            report.to_text()
        );

        // HPA max > 1 without NATS fields is rejected.
        catalog
            .order_systems
            .get_mut("orders")
            .unwrap()
            .spec
            .autoscaling
            .max_replicas = 3;
        let report = validate_catalog(&catalog);
        let errors: Vec<&str> = report
            .errors
            .iter()
            .filter(|error| error.code == "order_system_shared_listen_keys")
            .map(|error| error.message.as_str())
            .collect();
        assert_eq!(2, errors.len(), "{}", report.to_text());
        assert!(errors.iter().any(|message| message.contains("natsUrl")));
        assert!(
            errors
                .iter()
                .any(|message| message.contains("optionsListenKeyBucket"))
        );

        // Derived max from spec.replicas is also rejected.
        let spec = &mut catalog.order_systems.get_mut("orders").unwrap().spec;
        spec.autoscaling.max_replicas = 0;
        spec.replicas = 2;
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.code == "order_system_shared_listen_keys"),
            "{}",
            report.to_text()
        );

        // Both shared fields satisfy multi-replica validation.
        let spec = &mut catalog.order_systems.get_mut("orders").unwrap().spec;
        spec.nats_url = "nats://nats.match-eu-1.svc.cluster.local:4222".to_string();
        spec.options_listen_key_bucket = "orders-listenkeys".to_string();
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|error| error.code == "order_system_shared_listen_keys"),
            "{}",
            report.to_text()
        );
    }

    fn trading_terminal(name: &str, port: u16) -> crate::model::TradingTerminal {
        use crate::model::{TradingTerminal, TradingTerminalAutoscaling, TradingTerminalSpec};
        TradingTerminal {
            name: name.to_string(),
            namespace: "match-eu-1".to_string(),
            spec: TradingTerminalSpec {
                cell: "eu-1".to_string(),
                image: "registry.example.com/matchengine-trading-terminal@sha256:abc".to_string(),
                replicas: 1,
                autoscaling: TradingTerminalAutoscaling {
                    min_replicas: 1,
                    max_replicas: 0,
                    target_cpu_utilization: 70,
                },
                port,
                ingress: format!("{name}.match-eu-1.example"),
                tls_secret: String::new(),
                md_upstream: "http://global-marketdata.match-eu-1.svc.cluster.local:24804"
                    .to_string(),
                desk_upstream: "http://orders.match-eu-1.svc.cluster.local:24300".to_string(),
                dns_upstream: String::new(),
                resources: None,
                paused: false,
                previous_image: None,
            },
            status: Default::default(),
        }
    }

    #[test]
    fn trading_terminal_shape_is_validated() {
        let mut catalog = crate::store::demo_catalog();
        catalog
            .trading_terminals
            .insert("terminal".to_string(), trading_terminal("terminal", 8080));
        let report = validate_catalog(&catalog);
        assert!(report.is_ok(), "{}", report.to_text());

        let terminal = catalog.trading_terminals.get_mut("terminal").unwrap();
        terminal.name = "Bad_Name".to_string();
        terminal.spec.cell = "nope".to_string();
        terminal.spec.image.clear();
        terminal.spec.replicas = 0;
        terminal.spec.autoscaling.min_replicas = 0;
        terminal.spec.autoscaling.max_replicas = 0;
        terminal.spec.autoscaling.target_cpu_utilization = 0;
        terminal.spec.port = 0;
        let report = validate_catalog(&catalog);
        for code in [
            "trading_terminal_name",
            "trading_terminal_cell",
            "trading_terminal_image",
            "trading_terminal_replicas",
            "trading_terminal_min_replicas",
            "trading_terminal_target_cpu",
            "trading_terminal_port",
        ] {
            assert!(
                report.errors.iter().any(|issue| issue.code == code),
                "missing {code}: {}",
                report.to_text()
            );
        }

        let terminal = catalog.trading_terminals.get_mut("terminal").unwrap();
        terminal.name = "terminal".to_string();
        terminal.spec.cell = "eu-1".to_string();
        terminal.spec.image = "registry.example.com/terminal:latest".to_string();
        terminal.spec.replicas = 1;
        terminal.spec.autoscaling.min_replicas = 2;
        terminal.spec.autoscaling.max_replicas = 1;
        terminal.spec.autoscaling.target_cpu_utilization = 70;
        terminal.spec.port = 21001; // already used by an engine deployment in match-eu-1
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "trading_terminal_max_replicas"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "trading_terminal_port_conflict"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|issue| issue.code == "trading_terminal_image_tag"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn trading_terminal_ingress_and_upstreams_are_validated() {
        let mut catalog = crate::store::demo_catalog();
        catalog
            .trading_terminals
            .insert("terminal".to_string(), trading_terminal("terminal", 8080));
        catalog
            .trading_terminals
            .insert("other".to_string(), trading_terminal("other", 8081));
        // Two terminals must not claim the same Ingress host.
        catalog
            .trading_terminals
            .get_mut("other")
            .unwrap()
            .spec
            .ingress = "terminal.match-eu-1.example".to_string();
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "trading_terminal_ingress_conflict"),
            "{}",
            report.to_text()
        );

        let terminal = catalog.trading_terminals.get_mut("other").unwrap();
        terminal.spec.ingress = "https://terminal.match-eu-1.example/".to_string();
        terminal.spec.md_upstream = "not-a-url".to_string();
        terminal.spec.desk_upstream = "tcp://orders:24300".to_string();
        let report = validate_catalog(&catalog);
        for code in [
            "trading_terminal_ingress",
            "trading_terminal_md_upstream",
            "trading_terminal_desk_upstream",
        ] {
            assert!(
                report.errors.iter().any(|issue| issue.code == code),
                "missing {code}: {}",
                report.to_text()
            );
        }

        // An empty ingress is allowed; the renderer supplies a `terminal.<cell>` default.
        let terminal = catalog.trading_terminals.get_mut("other").unwrap();
        terminal.spec.ingress.clear();
        terminal.spec.md_upstream = "https://md.match-eu-1.svc.cluster.local:24804".to_string();
        terminal.spec.desk_upstream =
            "http://orders.match-eu-1.svc.cluster.local:24300".to_string();
        let report = validate_catalog(&catalog);
        assert!(
            !report.errors.iter().any(|issue| issue.object == "other"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn decimal_helpers() {
        assert_eq!(decimal_places("0.00001"), Some(5));
        assert_eq!(decimal_places("1"), Some(0));
        assert_eq!(decimal_places("1."), None);
        assert_eq!(decimal_places("1.2.3"), None);
        assert!(is_positive_decimal("0.10"));
        assert!(!is_positive_decimal("0.000"));
    }

    #[test]
    fn scoped_report_keeps_only_matching_objects() {
        let mut report = Report::default();
        report.error("a", "fx-eu-01", "error on the shard");
        report.warn("b", "me-btcusdt", "warning on the other shard");
        report.warn("c", "eurusd", "warning on a symbol");
        let scope = BTreeSet::from(["fx-eu-01".to_string(), "eurusd".to_string()]);
        let scoped = report.scoped(&scope);
        assert_eq!(scoped.errors.len(), 1);
        assert_eq!(scoped.warnings.len(), 1);
        assert_eq!(scoped.warnings[0].object, "eurusd");
        // The original report is unchanged.
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.warnings.len(), 2);
    }

    #[test]
    fn demo_bundles_validate() {
        for bundle in demo_bundles() {
            let report = validate_bundle(&bundle);
            assert!(
                report.is_ok(),
                "{} failed validation: {}",
                bundle.shard.name,
                report.to_text()
            );
        }
    }

    #[test]
    fn slot_and_port_conflicts_are_rejected() {
        let mut bundle = demo_bundles().remove(0);
        let mut duplicate = bundle.deployments[1].clone();
        duplicate.name = "gbpusd-dup".to_string();
        bundle.deployments.push(duplicate);
        let report = validate_bundle(&bundle);
        let codes: Vec<&str> = report.errors.iter().map(|e| e.code.as_str()).collect();
        assert!(codes.contains(&"slot_conflict"), "{}", report.to_text());
        assert!(codes.contains(&"port_conflict"), "{}", report.to_text());
    }

    #[test]
    fn port_convention_is_enforced() {
        let mut bundle = demo_bundles().remove(0);
        bundle.deployments[0].spec.placement.http_port = 21009;
        let report = validate_bundle(&bundle);
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code == "port_convention" && e.object == "eurusd-g1"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn no_fsync_requires_four_voters() {
        let mut bundle = demo_bundles().remove(0);
        bundle.shard.spec.replicas = 3;
        bundle.shard.spec.raft.wal_fsync = WalFsync::none();
        let report = validate_bundle(&bundle);
        assert!(
            report.errors.iter().any(|e| e.code == "min_voters"),
            "{}",
            report.to_text()
        );
        bundle.shard.spec.raft.wal_fsync = WalFsync::every();
        assert!(validate_bundle(&bundle).is_ok());
    }

    #[test]
    fn async_wal_requires_every_append_fsync() {
        let mut bundle = demo_bundles().remove(0);
        bundle.shard.spec.raft.async_wal = true;
        bundle.shard.spec.raft.wal_fsync = WalFsync::every();
        assert!(validate_bundle(&bundle).is_ok());
        bundle.shard.spec.raft.wal_fsync = WalFsync::interval(10);
        let report = validate_bundle(&bundle);
        assert!(
            report.errors.iter().any(|e| e.code == "async_wal_fsync"),
            "{}",
            report.to_text()
        );
        bundle.shard.spec.raft.wal_fsync = WalFsync::none();
        let report = validate_bundle(&bundle);
        assert!(
            report.errors.iter().any(|e| e.code == "async_wal_fsync"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn equity_base_requires_quote_fees() {
        let mut bundle = demo_bundles().remove(0);
        bundle.symbols[0].spec.base.class = AssetClass::Equity;
        bundle.symbols[0].spec.fee_asset_policy = FeeAssetPolicy::Received;
        let report = validate_bundle(&bundle);
        assert!(
            report.errors.iter().any(|e| e.code == "fee_asset_policy"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn tick_precision_cannot_exceed_price_decimals() {
        let mut bundle = demo_bundles().remove(0);
        bundle.symbols[0].spec.price_decimals = 2;
        bundle.symbols[0].spec.price_tick = "0.00001".to_string();
        let report = validate_bundle(&bundle);
        assert!(
            report.errors.iter().any(|e| e.code == "price_tick"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn supervisor_packing_is_supported() {
        let mut bundle = demo_bundles().remove(0);
        bundle.shard.spec.packing.mode = PackingMode::Supervisor;
        let report = validate_bundle(&bundle);
        assert!(
            !report.errors.iter().any(|e| e.code == "packing_mode"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.code == "supervisor_resources"),
            "{}",
            report.to_text()
        );
        bundle.shard.spec.packing.resources_sized_for_aggregate = true;
        let report = validate_bundle(&bundle);
        assert!(
            !report
                .warnings
                .iter()
                .any(|w| w.code == "supervisor_resources"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn dedicated_shard_has_one_process_per_pod() {
        let mut bundle = demo_bundles()
            .into_iter()
            .find(|bundle| bundle.shard.name == "me-btcusdt")
            .expect("dedicated demo shard");
        bundle.shard.spec.packing.max_processes_per_pod = 4;
        let report = validate_bundle(&bundle);
        assert!(
            report.errors.iter().any(|e| e.code == "dedicated_packing"),
            "{}",
            report.to_text()
        );
    }

    fn market_data_service() -> crate::model::MarketDataService {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
        };
        MarketDataService {
            name: "btc-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "btc".to_string(),
                    symbols: vec!["btcusdt".to_string()],
                    stream_base: 2001,
                    channel: None,
                }],
                image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                release: Default::default(),
                replicas: 2,
                transport: MarketDataTransport {
                    channel: Some(
                        "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1".to_string(),
                    ),
                    ..Default::default()
                },
                websocket: Default::default(),
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        }
    }

    #[test]
    fn market_data_services_validate_options_marks() {
        let mut catalog = crate::store::demo_catalog();
        let mut service = market_data_service();
        service.spec.options_mark = Some(crate::model::MarketDataOptionsMark {
            underlying: String::new(),
            underlying_id: 0,
            pricer_url: "ftp://pricer".to_string(),
            nats_subject: Some("bad subject".to_string()),
            oi_url: "ftp://oi".to_string(),
            poll_ms: 1_000,
        });
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let report = validate_catalog(&catalog);
        for code in [
            "market_data_options_underlying",
            "market_data_options_underlying_id",
            "market_data_options_url",
            "market_data_options_subject",
        ] {
            assert!(
                report.errors.iter().any(|issue| issue.code == code),
                "missing {code}: {}",
                report.to_text()
            );
        }
    }

    #[test]
    fn market_data_discovery_quorum_rejects_unknown_values() {
        let mut catalog = crate::store::demo_catalog();
        let mut service = market_data_service();
        service.spec.discovery.ready_quorum = "most".to_string();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_discovery_quorum"),
            "{}",
            report.to_text()
        );

        let mut service = catalog
            .market_data_services
            .get("btc-marketdata")
            .cloned()
            .expect("market-data service");
        service.spec.discovery.ready_quorum = "2".to_string();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_discovery_quorum"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn market_data_services_validate_channel_and_symbols() {
        let mut catalog = crate::store::demo_catalog();
        catalog
            .market_data_services
            .insert("btc-marketdata".to_string(), market_data_service());
        let report = validate_catalog(&catalog);
        assert!(report.is_ok(), "{}", report.to_text());

        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .transport
            .channel = Some("aeron:udp?endpoint=239.1.2.50:24001|interface={pod_ip}".to_string());
        let service = catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap();
        service
            .spec
            .feed_groups
            .push(crate::model::MarketDataFeedGroup {
                name: "dup".to_string(),
                symbols: vec!["btcusdt".to_string()],
                stream_base: 2001,
                channel: None,
            });
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_channel_even"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_symbol_duplicate"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_stream_overlap"),
            "{}",
            report.to_text()
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|issue| issue.code == "market_data_channel_ttl"),
            "{}",
            report.to_text()
        );
    }

    #[test]
    fn market_data_nats_requires_a_valid_url() {
        let mut catalog = crate::store::demo_catalog();
        let mut service = market_data_service();
        service.spec.transport.mode = MarketDataTransportMode::Nats;
        service.spec.transport.channel = None;
        service.spec.transport.nats_url = None;
        catalog
            .market_data_services
            .insert("btc-marketdata".to_string(), service);
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_nats_url"),
            "{}",
            report.to_text()
        );

        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .transport
            .nats_url = Some("http://nats:4222".to_string());
        let report = validate_catalog(&catalog);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_nats_url"),
            "{}",
            report.to_text()
        );

        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .transport
            .nats_url = Some("nats://nats:4222".to_string());
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|issue| issue.code == "market_data_nats_url"),
            "{}",
            report.to_text()
        );
    }

    fn delivery_service_catalog() -> Catalog {
        use crate::model::{DeliveryLedgerService, LedgerService};
        let mut catalog = crate::store::demo_catalog();
        let ledger: LedgerService = serde_json::from_value(serde_json::json!({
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
        let service: DeliveryLedgerService = serde_json::from_value(serde_json::json!({
            "name": "delivery-btc",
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
                    "expiryTs": 1798185600000_u64,
                    "mark": { "mockIndex": "60000" }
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
    fn delivery_ledger_services_validate_shape_and_contracts() {
        let catalog = delivery_service_catalog();
        let report = validate_catalog(&catalog);
        let delivery_errors: Vec<_> = report
            .errors
            .iter()
            .filter(|issue| issue.object == "delivery-btc")
            .collect();
        assert!(delivery_errors.is_empty(), "{}", report.to_text());

        let assert_rejects = |mutate: &dyn Fn(&mut Catalog), code: &str| {
            let mut catalog = delivery_service_catalog();
            mutate(&mut catalog);
            let report = validate_catalog(&catalog);
            assert!(
                report
                    .errors
                    .iter()
                    .any(|issue| issue.object == "delivery-btc" && issue.code == code),
                "expected {code} on delivery-btc, got:\n{}",
                report.to_text()
            );
        };

        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .replicas = 2;
            },
            "delivery_ledger_service_replicas",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .release
                    .wire_version = 2;
            },
            "delivery_ledger_service_release",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .api_port = 7100;
            },
            "delivery_ledger_service_port_conflict",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .spot_ledger = "missing".to_string();
            },
            "delivery_ledger_service_spot_ledger",
        );
        assert_rejects(
            &|catalog| {
                let service = catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap();
                service.spec.spot_routes = vec![crate::model::SpotLedgerRoute {
                    ledger_service: "missing".to_string(),
                    from_user: 0,
                    to_user: None,
                }];
            },
            "delivery_ledger_service_spot_route",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .asset = "ETH".to_string();
            },
            "delivery_ledger_service_asset",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts
                    .clear();
            },
            "delivery_ledger_service_contracts",
        );
        assert_rejects(
            &|catalog| {
                let service = catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap();
                let mut duplicate = service.spec.contracts[0].clone();
                duplicate.contract = 2;
                service.spec.contracts.push(duplicate);
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .symbol = "missing".to_string();
            },
            "delivery_ledger_service_symbol",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .expiry_ts = 0;
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .last_trade_ts = 1_798_185_700_000;
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .settlement_ts = 1_798_185_000_000;
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .min_settlement_samples = 5_000;
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .multiplier = "0".to_string();
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .maker_fee = "1".to_string();
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .min_order = "2000000".to_string();
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                let service = catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap();
                service.spec.contracts[0]
                    .margin_tiers
                    .push(crate::model::DeliveryMarginTierSpec {
                        max_notional_base: "0".to_string(),
                        max_leverage: 20,
                        maintenance_margin_rate: "0.01".to_string(),
                        maintenance_amount_base: "0".to_string(),
                    });
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .contracts[0]
                    .insurance_pool = 0;
            },
            "delivery_ledger_service_contract",
        );
        assert_rejects(
            &|catalog| {
                catalog
                    .delivery_ledger_services
                    .get_mut("delivery-btc")
                    .unwrap()
                    .spec
                    .workers
                    .page_limit = 0;
            },
            "delivery_ledger_service_workers",
        );
    }

    #[test]
    fn market_hours_validation_rejects_bad_calendars() {
        use crate::model::{MarketEarlyClose, MarketHoursSpec};
        let valid = MarketHoursSpec {
            timezone: "America/New_York".to_string(),
            weekdays: vec![
                "Mon".to_string(),
                "Tue".to_string(),
                "Wed".to_string(),
                "Thu".to_string(),
                "Fri".to_string(),
            ],
            open_time: "09:30".to_string(),
            close_time: "16:00".to_string(),
            holidays: vec!["2026-12-25".to_string()],
            early_closes: vec![MarketEarlyClose {
                date: "2026-12-24".to_string(),
                close_time: "13:00".to_string(),
            }],
        };
        let mut catalog = crate::store::demo_catalog();
        catalog
            .symbols
            .get_mut("eurusd")
            .expect("eurusd")
            .spec
            .market_hours = Some(valid.clone());
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|issue| issue.code.starts_with("market_hours_")),
            "{}",
            report.to_text()
        );

        for (spec, code) in [
            (
                MarketHoursSpec {
                    timezone: "Europe/London".to_string(),
                    ..valid.clone()
                },
                "market_hours_timezone",
            ),
            (
                MarketHoursSpec {
                    weekdays: vec!["Funday".to_string()],
                    ..valid.clone()
                },
                "market_hours_weekdays",
            ),
            (
                MarketHoursSpec {
                    open_time: "25:00".to_string(),
                    ..valid.clone()
                },
                "market_hours_open_time",
            ),
            (
                MarketHoursSpec {
                    close_time: "16:00:00".to_string(),
                    ..valid.clone()
                },
                "market_hours_close_time",
            ),
            (
                MarketHoursSpec {
                    open_time: "16:00".to_string(),
                    close_time: "09:30".to_string(),
                    ..valid.clone()
                },
                "market_hours_range",
            ),
            (
                MarketHoursSpec {
                    holidays: vec!["12/25/2026".to_string()],
                    ..valid.clone()
                },
                "market_hours_holiday",
            ),
            (
                MarketHoursSpec {
                    early_closes: vec![MarketEarlyClose {
                        date: "2026-12-24".to_string(),
                        close_time: "17:00".to_string(),
                    }],
                    ..valid.clone()
                },
                "market_hours_early_close",
            ),
        ] {
            let mut bad = catalog.clone();
            bad.symbols
                .get_mut("eurusd")
                .expect("eurusd")
                .spec
                .market_hours = Some(spec);
            let report = validate_catalog(&bad);
            assert!(
                report.errors.iter().any(|issue| issue.code == code),
                "expected {code}, got:\n{}",
                report.to_text()
            );
        }
    }

    #[test]
    fn delivery_listing_allows_empty_contracts_and_validates_placement() {
        let mut catalog = delivery_service_catalog();
        let shard: crate::model::SymbolShard = serde_json::from_value(serde_json::json!({
            "name": "quick-delivery",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "environment": "lab",
                "class": "Packed",
                "image": "matchengine-raft:test",
                "packing": { "mode": "supervisor", "maxProcessesPerPod": 4 },
                "network": { "httpBasePort": 21301 }
            }
        }))
        .unwrap();
        catalog.shards.insert(shard.name.clone(), shard);
        let service = catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap();
        service.spec.contracts.clear();
        service.spec.listing = Some(
            serde_json::from_value(serde_json::json!({
                "enabled": true,
                "dryRun": false,
                "placement": {
                    "shard": "quick-delivery",
                    "firstContractId": 1,
                    "firstSymbolId": 101,
                    "epochYear": 2026
                },
                "contract": { "mark": { "live": true, "mockIndex": "60000" } }
            }))
            .unwrap(),
        );
        let report = validate_catalog(&catalog);
        assert!(
            !report
                .errors
                .iter()
                .any(|issue| issue.object == "delivery-btc"),
            "{}",
            report.to_text()
        );

        let mut bad = catalog.clone();
        bad.delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .listing
            .as_mut()
            .unwrap()
            .placement
            .shard = "missing".to_string();
        let report = validate_catalog(&bad);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.object == "delivery-btc"
                    && issue.code == "delivery_ledger_service_listing"),
            "{}",
            report.to_text()
        );

        let mut bad = catalog.clone();
        bad.delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .listing
            .as_mut()
            .unwrap()
            .expiry_weekday = "monday".to_string();
        let report = validate_catalog(&bad);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.object == "delivery-btc"
                    && issue.code == "delivery_ledger_service_listing"),
            "{}",
            report.to_text()
        );

        let mut bad = catalog.clone();
        bad.delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .listing = None;
        let report = validate_catalog(&bad);
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.object == "delivery-btc"
                    && issue.code == "delivery_ledger_service_contracts"),
            "{}",
            report.to_text()
        );
    }
}
