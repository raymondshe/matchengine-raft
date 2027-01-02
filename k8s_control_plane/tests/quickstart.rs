//! Validates the checked-in quickstart catalog without a cluster.
//!
//! The quickstart is a hand-written YAML profile; this test keeps it in sync
//! with the CRD model and the renderer. It catches a missing field, an
//! inconsistent port/target and an invalid ledger/worker combination before a
//! user ever runs `kubectl apply`.

use std::collections::BTreeMap;

use matchengine_k8s_control_plane::billboard;
use matchengine_k8s_control_plane::model::{
    Cell, DeliveryLedgerService, LedgerService, LiveContractPhase, LiveContractSettlement,
    LiveProduct, MarketDataService, MarketDataSymbolStatus, OptionChainExpiry, OptionExpiry,
    OptionLedgerService, OptionSeries, OptionUnderlying, OptionsRiskPolicy, OrderSystem,
    PerpLedgerService, Phase, SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol,
    TradingTerminal,
};
use matchengine_k8s_control_plane::operator::{
    DeploymentObservation, Observations, OptionLedgerObservation,
};
use matchengine_k8s_control_plane::reconcile::MarketDataObservation;
use matchengine_k8s_control_plane::render::{
    render_delivery_ledger_service, render_ledger_service, render_market_data_service,
    render_option_ledger_service, render_order_system, render_order_system_with_live,
    render_perp_ledger_service, render_shard, render_trading_terminal,
};
use matchengine_k8s_control_plane::store::Catalog;
use matchengine_k8s_control_plane::validate::decimal_places;
use matchengine_k8s_control_plane::validate::validate_catalog;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn catalog() -> Catalog {
    let mut catalog = Catalog::default();
    for text in [
        include_str!("../deploy/quickstart/platform.yaml"),
        include_str!("../deploy/quickstart/delivery.yaml"),
    ] {
        for document in serde_yaml::Deserializer::from_str(text) {
            let yaml = serde_yaml::Value::deserialize(document).unwrap();
            let value: Value = serde_json::to_value(yaml).unwrap();
            let kind = value["kind"].as_str().unwrap_or_default();
            match kind {
                "Cell" => insert(&mut catalog.cells, model(&value)),
                "TradingSymbol" => insert(&mut catalog.symbols, model(&value)),
                "SymbolShard" => insert(&mut catalog.shards, model(&value)),
                "SymbolDeployment" => insert(&mut catalog.deployments, model(&value)),
                "SymbolRoute" => insert(&mut catalog.routes, model(&value)),
                "MarketDataService" => insert(&mut catalog.market_data_services, model(&value)),
                "LedgerService" => insert(&mut catalog.ledger_services, model(&value)),
                "PerpLedgerService" => insert(&mut catalog.perp_ledger_services, model(&value)),
                "DeliveryLedgerService" => {
                    insert(&mut catalog.delivery_ledger_services, model(&value))
                }
                "OptionUnderlying" => insert(&mut catalog.option_underlyings, model(&value)),
                "OptionExpiry" => insert(&mut catalog.option_expiries, model(&value)),
                "OptionSeries" => insert(&mut catalog.option_series, model(&value)),
                "OptionsRiskPolicy" => insert(&mut catalog.options_risk_policies, model(&value)),
                "OptionLedgerService" => insert(&mut catalog.option_ledger_services, model(&value)),
                "OrderSystem" => insert(&mut catalog.order_systems, model(&value)),
                "TradingTerminal" => {
                    let terminal: TradingTerminal = model(&value);
                    catalog
                        .trading_terminals
                        .insert(terminal.name.clone(), terminal);
                }
                _ => {}
            }
        }
    }
    catalog
}

/// The CRD store lifts metadata into the model's top-level `name`/`namespace`.
fn model<T: DeserializeOwned>(value: &Value) -> T {
    let mut object = serde_json::Map::new();
    object.insert("name".into(), value["metadata"]["name"].clone());
    object.insert("namespace".into(), value["metadata"]["namespace"].clone());
    object.insert("spec".into(), value["spec"].clone());
    if value.get("status").is_some() {
        object.insert("status".into(), value["status"].clone());
    }
    serde_json::from_value(Value::Object(object)).unwrap()
}

fn insert<T>(map: &mut std::collections::BTreeMap<String, T>, value: T)
where
    T: HasName,
{
    map.insert(value.name().to_string(), value);
}

trait HasName {
    fn name(&self) -> &str;
}

macro_rules! named {
    ($($ty:ty),+ $(,)?) => {
        $(impl HasName for $ty {
            fn name(&self) -> &str {
                &self.name
            }
        })+
    };
}

named!(
    Cell,
    TradingSymbol,
    SymbolShard,
    SymbolDeployment,
    SymbolRoute,
    MarketDataService,
    LedgerService,
    PerpLedgerService,
    DeliveryLedgerService,
    OptionUnderlying,
    OptionExpiry,
    OptionSeries,
    OptionsRiskPolicy,
    OptionLedgerService,
    OrderSystem,
);

fn yaml_documents(text: &str) -> Vec<Value> {
    serde_yaml::Deserializer::from_str(text)
        .map(|document| {
            let yaml = serde_yaml::Value::deserialize(document).unwrap();
            serde_json::to_value(yaml).unwrap()
        })
        .collect()
}

fn assert_nats_cluster(manifest: &str, namespace: &str) {
    let documents = yaml_documents(manifest);
    let config = documents
        .iter()
        .find(|document| {
            document["kind"] == "ConfigMap" && document["metadata"]["name"] == "nats-config"
        })
        .expect("nats-config ConfigMap");
    let config = config["data"]["nats.conf"].as_str().expect("nats.conf");
    assert!(config.contains("jetstream {"), "{config}");
    assert!(
        config.contains("store_dir: \"/data/jetstream\""),
        "{config}"
    );
    for ordinal in 0..3 {
        assert!(
            config.contains(&format!("nats-route://nats-{ordinal}.nats-headless:6222")),
            "missing route {ordinal}: {config}"
        );
    }

    let pdb = documents
        .iter()
        .find(|document| document["kind"] == "PodDisruptionBudget")
        .expect("NATS PodDisruptionBudget");
    assert_eq!(pdb["metadata"]["name"], "nats");
    assert_eq!(pdb["spec"]["minAvailable"], 2);

    let headless = documents
        .iter()
        .find(|document| {
            document["kind"] == "Service" && document["metadata"]["name"] == "nats-headless"
        })
        .expect("nats-headless Service");
    assert_eq!(headless["spec"]["clusterIP"], "None");
    assert_eq!(headless["spec"]["publishNotReadyAddresses"], true);

    let stateful_set = documents
        .iter()
        .find(|document| {
            document["kind"] == "StatefulSet" && document["metadata"]["name"] == "nats"
        })
        .expect("nats StatefulSet");
    assert_eq!(stateful_set["metadata"]["namespace"], namespace);
    assert_eq!(stateful_set["spec"]["replicas"], 3);
    assert_eq!(stateful_set["spec"]["serviceName"], "nats-headless");
    assert!(
        stateful_set["spec"]["volumeClaimTemplates"]
            .as_array()
            .is_some_and(|templates| templates
                .iter()
                .any(|template| template["metadata"]["name"] == "data")),
        "{stateful_set}"
    );
    let container = &stateful_set["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(container["name"], "nats");
    assert!(
        container["args"]
            .as_array()
            .is_some_and(|args| args.iter().any(|arg| arg == "--name")),
        "{container}"
    );
    assert!(container["startupProbe"].is_object(), "{container}");
    let init = &stateful_set["spec"]["template"]["spec"]["initContainers"][0];
    assert_eq!(init["name"], "wait-for-route-dns");
    assert!(
        init["command"]
            .as_array()
            .is_some_and(|command| command.iter().any(|part| part
                .as_str()
                .is_some_and(|part| part.contains("nats-0.nats-headless")))),
        "{init}"
    );
}

#[test]
fn quickstart_ingresses_publish_terminal_console_and_orders() {
    let docs = yaml_documents(include_str!("../deploy/quickstart/ingress.yaml"));
    assert_eq!(docs.len(), 2);
    let expected = [
        (
            "quickstart-manager",
            "console.match-quickstart.example",
            "quickstart-manager",
            8099,
        ),
        (
            "quick-orders",
            "orders.match-quickstart.example",
            "quick-orders",
            24300,
        ),
    ];
    for (name, host, service, port) in expected {
        let ingress = docs
            .iter()
            .find(|doc| doc["kind"] == "Ingress" && doc["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("missing Ingress {name}"));
        assert_eq!(ingress["metadata"]["namespace"], "match-quickstart");
        assert_eq!(ingress["spec"]["ingressClassName"], "nginx");
        let rule = &ingress["spec"]["rules"][0];
        assert_eq!(rule["host"], host);
        let path = &rule["http"]["paths"][0];
        assert_eq!(path["path"], "/");
        let backend = &path["backend"]["service"];
        assert_eq!(backend["name"], service);
        assert_eq!(backend["port"]["number"], port);
        assert_eq!(
            ingress["metadata"]["annotations"]["nginx.ingress.kubernetes.io/proxy-read-timeout"],
            "3600"
        );
    }

    // The terminal Ingress/Service/Deployment come from the TradingTerminal CR
    // in platform.yaml, rendered by the operator.
    let catalog = catalog();
    let terminal = catalog
        .trading_terminals
        .get("quick-terminal")
        .expect("quickstart TradingTerminal");
    assert_eq!(terminal.spec.cell, "quickstart");
    assert_eq!(terminal.spec.ingress, "terminal.match-quickstart.example");
    assert_eq!(
        terminal.spec.md_upstream,
        "http://quickstart-marketdata.match-quickstart.svc.cluster.local:24804"
    );
    assert_eq!(
        terminal.spec.desk_upstream,
        "http://quick-orders.match-quickstart.svc.cluster.local:24300"
    );
    let objects = render_trading_terminal(&catalog, "quick-terminal", "").unwrap();
    let ingress = objects
        .iter()
        .find(|object| object["kind"] == "Ingress")
        .expect("rendered terminal Ingress");
    assert_eq!(ingress["metadata"]["namespace"], "match-quickstart");
    let rule = &ingress["spec"]["rules"][0];
    assert_eq!(rule["host"], "terminal.match-quickstart.example");
    let backend = &rule["http"]["paths"][0]["backend"]["service"];
    assert_eq!(backend["name"], "quick-terminal");
    assert_eq!(backend["port"]["number"], 80);
    let deployment = objects
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .expect("rendered terminal Deployment");
    assert_eq!(
        deployment["spec"]["template"]["spec"]["containers"][0]["image"],
        "matchengine-trading-terminal:0.5.0"
    );
    let kustomization = include_str!("../deploy/quickstart/kustomization.yaml");
    assert!(kustomization.contains("- ingress.yaml"));
    let script = include_str!("../../scripts/quickstart-orbstack.sh");
    assert!(script.contains("start_frontdoor"));
    assert!(!script.contains("scripts/quickstart-port-forward.sh"));
}

#[test]
fn nats_manifests_run_a_three_pod_jetstream_cluster() {
    assert_nats_cluster(include_str!("../deploy/nats.yaml"), "match-eu-1");
    assert_nats_cluster(
        include_str!("../deploy/quickstart/platform.yaml"),
        "match-quickstart",
    );
}

#[test]
fn quickstart_postgres_and_projectors_cover_spot_and_perp_shards() {
    let docs = yaml_documents(include_str!("../deploy/quickstart/postgres.yaml"));
    assert!(
        docs.iter()
            .any(|doc| doc["kind"] == "Deployment"
                && doc["metadata"]["name"] == "quickstart-postgres"),
        "missing quickstart-postgres Deployment"
    );
    let pvc = docs
        .iter()
        .find(|doc| doc["kind"] == "PersistentVolumeClaim")
        .expect("postgres PVC");
    assert_eq!(pvc["metadata"]["name"], "quickstart-postgres-data");
    let pg = docs
        .iter()
        .find(|doc| doc["kind"] == "Deployment" && doc["metadata"]["name"] == "quickstart-postgres")
        .unwrap();
    let image = pg["spec"]["template"]["spec"]["containers"][0]["image"]
        .as_str()
        .unwrap();
    assert!(image.starts_with("postgres:16-alpine@sha256:"), "{image}");
    let policy = docs
        .iter()
        .find(|doc| doc["kind"] == "NetworkPolicy")
        .expect("postgres NetworkPolicy");
    assert_eq!(
        policy["spec"]["ingress"][0]["from"][0]["podSelector"]["matchLabels"]["matching.io/projector"],
        "true"
    );
    assert_eq!(
        policy["spec"]["ingress"][0]["from"][1]["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
        "match-order-system"
    );
    for (name, ledger, stream, label, command) in [
        (
            "quick-spot-ledger-projector",
            "quick-spot-ledger.match-quickstart.svc.cluster.local:7100",
            "quick-spot-ledger",
            "match-ledger",
            "/usr/local/bin/projector",
        ),
        (
            "quick-spot-ledger-1-projector",
            "quick-spot-ledger-1.match-quickstart.svc.cluster.local:7110",
            "quick-spot-ledger-1",
            "match-ledger",
            "/usr/local/bin/projector",
        ),
        (
            "quick-perp-ledger-projector",
            "quick-perp-ledger.match-quickstart.svc.cluster.local:7200",
            "quick-perp-ledger",
            "match-perp-ledger",
            "/usr/local/bin/perp-projector",
        ),
        (
            "quick-perp-ledger-1-projector",
            "quick-perp-ledger-1.match-quickstart.svc.cluster.local:7210",
            "quick-perp-ledger-1",
            "match-perp-ledger",
            "/usr/local/bin/perp-projector",
        ),
    ] {
        let deployment = docs
            .iter()
            .find(|doc| doc["kind"] == "Deployment" && doc["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("missing projector {name}"));
        let template = &deployment["spec"]["template"];
        let labels = &template["metadata"]["labels"];
        assert_eq!(labels["app.kubernetes.io/name"], label);
        assert_eq!(labels["matching.io/projector"], "true");
        assert_ne!(labels["app.kubernetes.io/instance"], "quick-spot-ledger");
        assert_eq!(template["spec"]["containers"][0]["command"][0], command);
        let args = template["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--ledger-addr", ledger]),
            "{args:?}"
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--stream", stream]),
            "{args:?}"
        );
        for pair in [
            ["--commit-max-entries", "1024"],
            ["--commit-max-bytes", "4194304"],
            ["--commit-max-age-ms", "1000"],
        ] {
            assert!(args.windows(2).any(|window| window == pair), "{args:?}");
        }
    }
    let catalog = catalog();
    for name in ["quick-spot-ledger", "quick-spot-ledger-1"] {
        let service = catalog
            .ledger_services
            .get(name)
            .unwrap_or_else(|| panic!("missing spot ledger {name}"));
        assert_eq!(service.spec.release.wire_version, 10, "{name}");
        assert_eq!(service.spec.release.snapshot_version, 14, "{name}");
    }
    let kustomization = include_str!("../deploy/quickstart/kustomization.yaml");
    assert!(kustomization.contains("- postgres.yaml"));
    let script = include_str!("../../scripts/quickstart-orbstack.sh");
    assert!(script.contains("wait_rollout deployment quickstart-postgres"));
    assert!(script.contains("quick-spot-ledger-projector"));
    assert!(script.contains("quick-perp-ledger-projector"));

    // The quickstart BFF reads projected history from the secret URL and the
    // perp ledger policy admits projector pods to the API port.
    let system = catalog.order_systems.get("quick-orders").unwrap();
    assert_eq!(
        system.spec.projection_database_secret,
        "quickstart-postgres"
    );
    let objects = render_order_system(&catalog, "quick-orders", None).unwrap();
    let deployment = objects
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .expect("rendered quick-orders Deployment");
    assert!(
        deployment["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|env| env["name"] == "PROJECTION_DATABASE_URL"
                && env["valueFrom"]["secretKeyRef"]["name"] == "quickstart-postgres"
                && env["valueFrom"]["secretKeyRef"]["key"] == "url")
    );
    let perp_objects = render_perp_ledger_service(&catalog, "quick-perp-ledger", None).unwrap();
    let policy = perp_objects
        .iter()
        .find(|object| object["kind"] == "NetworkPolicy")
        .expect("rendered perp ledger NetworkPolicy");
    assert!(
        policy["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["from"][0]["podSelector"]["matchLabels"]["matching.io/projector"] == "true"
            })
    );
}

#[test]
fn quickstart_tdengine_reserves_bounded_host_memory() {
    let text = include_str!("../deploy/quickstart/tdengine.yaml");
    assert!(
        text.contains("forceReadConfig           1"),
        "TDengine must load local limits from taos.cfg instead of the persisted mnode copy"
    );
    assert!(
        text.contains("minReservedMemorySize     1024"),
        "TDengine must use its minimum accepted 1 GiB reserve on a small OrbStack VM"
    );
    assert!(
        !text.contains("ipv4-bridge") && !text.contains("TAOS_ADAPTER_PORT"),
        "taosAdapter serves dual-stack on 6041 directly; no bridge sidecar is needed"
    );
}

#[test]
fn quickstart_ledger_voters_have_snapshot_cpu_headroom() {
    let mut checked = 0;
    for text in [
        include_str!("../deploy/quickstart/platform.yaml"),
        include_str!("../deploy/quickstart/delivery.yaml"),
    ] {
        for document in yaml_documents(text) {
            let kind = document["kind"].as_str().unwrap_or_default();
            if !matches!(
                kind,
                "LedgerService"
                    | "PerpLedgerService"
                    | "OptionLedgerService"
                    | "DeliveryLedgerService"
            ) {
                continue;
            }
            let name = document["metadata"]["name"].as_str().unwrap_or_default();
            let cpu = document["spec"]["resources"]["limits"]["cpu"]
                .as_str()
                .unwrap_or_else(|| panic!("{kind}/{name} must set a string CPU limit"));
            let millis = cpu
                .strip_suffix('m')
                .and_then(|value| value.parse::<u64>().ok())
                .or_else(|| {
                    cpu.parse::<f64>()
                        .ok()
                        .map(|cores| (cores * 1000.0).round() as u64)
                })
                .unwrap_or_else(|| panic!("{kind}/{name} has invalid CPU limit {cpu:?}"));
            assert!(
                millis >= 2_000,
                "{kind}/{name} CPU limit {cpu} cannot absorb a 30–54 MiB snapshot encode alongside health/Raft work"
            );
            checked += 1;
        }
    }
    assert_eq!(
        checked, 7,
        "expected both spot/perp ledgers, options and both delivery ledgers"
    );
}

#[test]
fn quickstart_control_plane_has_oom_and_throttle_headroom() {
    fn cpu_millis(value: &str) -> u64 {
        value
            .strip_suffix('m')
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| value.parse::<f64>().ok().map(|v| (v * 1000.0) as u64))
            .unwrap_or(0)
    }
    fn memory_bytes(value: &str) -> u64 {
        if let Some(v) = value.strip_suffix("Gi") {
            v.parse::<u64>().unwrap_or(0) * 1024 * 1024 * 1024
        } else if let Some(v) = value.strip_suffix("Mi") {
            v.parse::<u64>().unwrap_or(0) * 1024 * 1024
        } else if let Some(v) = value.strip_suffix("Ki") {
            v.parse::<u64>().unwrap_or(0) * 1024
        } else {
            value.parse::<u64>().unwrap_or(0)
        }
    }
    let text = include_str!("../deploy/quickstart/control-plane.yaml");
    let mut checked = 0;
    for document in yaml_documents(text) {
        if document["kind"] != "Deployment" {
            continue;
        }
        let name = document["metadata"]["name"].as_str().unwrap_or_default();
        if !matches!(name, "quickstart-manager" | "quickstart-operator") {
            continue;
        }
        let limits = &document["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"];
        let cpu = limits["cpu"].as_str().unwrap_or_default();
        let memory = limits["memory"].as_str().unwrap_or_default();
        assert!(
            cpu_millis(cpu) >= 500,
            "{name} CPU limit {cpu} cannot keep liveness probes responsive under catalog churn"
        );
        assert!(
            memory_bytes(memory) >= 512 * 1024 * 1024,
            "{name} memory limit {memory} OOM-kills the 200+ MiB CRD catalog cache"
        );
        checked += 1;
    }
    assert_eq!(checked, 2);
}

#[test]
fn quickstart_catalog_is_valid_and_renders() {
    let catalog = catalog();
    let report = validate_catalog(&catalog);
    assert!(report.is_ok(), "catalog validation failed: {report:?}");

    let labels = catalog.symbol_labels();
    assert_eq!(labels.get("gbpusd"), Some(&"GBP-USD".to_string()));
    assert_eq!(labels.get("spyiusd"), Some(&"SPYI-USD".to_string()));
    assert_eq!(labels.get("xauusd"), Some(&"XAU-USD".to_string()));
    assert_eq!(
        labels.get("btcusdt-perp"),
        Some(&"BTC-USDT-PERP".to_string())
    );
    assert_eq!(
        labels.get("ethusdt-perp"),
        Some(&"ETH-USDT-PERP".to_string())
    );
    assert_eq!(
        labels.get("qqq-640c"),
        Some(&"QQQ-261225-640-C".to_string())
    );
    assert_eq!(
        labels.get("qqq-600p"),
        Some(&"QQQ-261225-600-P".to_string())
    );
    assert_eq!(
        labels.get("qqq-690c"),
        Some(&"QQQ-261225-690-C".to_string())
    );

    assert_eq!(catalog.option_series.len(), 20);
    assert_eq!(
        catalog
            .option_series
            .values()
            .filter(|series| series.spec.right.eq_ignore_ascii_case("call"))
            .count(),
        10
    );
    assert_eq!(
        catalog
            .option_series
            .values()
            .filter(|series| series.spec.right.eq_ignore_ascii_case("put"))
            .count(),
        10
    );
    assert_eq!(
        catalog
            .option_ledger_services
            .get("quick-options-ledger")
            .expect("quickstart options ledger")
            .spec
            .contracts
            .len(),
        20
    );
    let expiry = catalog
        .option_expiry("qqq-261225")
        .expect("quickstart static option expiry");
    assert_eq!(
        expiry.spec.expiry_ts, 1_798_232_400_000,
        "static QQQ expiry must close at 16:00 America/New_York (21:00 UTC in winter)"
    );
    assert_eq!(expiry.spec.last_trade_ts, expiry.spec.expiry_ts);
    assert_eq!(expiry.spec.settlement_ts, expiry.spec.expiry_ts + 60_000);

    let market_data = catalog
        .market_data_services
        .get("quickstart-marketdata")
        .expect("quickstart market data");
    let history = market_data.spec.history.as_ref().expect("history");
    assert!(
        history.read_only,
        "the HPA-scaled client-facing market-data service must be a read-only history reader"
    );
    assert_eq!(history.database, "market_bars");
    assert_eq!(history.replica, 1);
    assert_eq!(market_data.spec.min_replicas(), 2);
    assert_eq!(market_data.spec.max_replicas(), 2);
    assert_eq!(market_data.spec.replicas, 2);

    let writer = catalog
        .market_data_services
        .get("quickstart-marketdata-history")
        .expect("quickstart market-data history writer");
    let writer_history = writer.spec.history.as_ref().expect("writer history");
    assert!(!writer_history.read_only);
    assert_eq!(
        writer_history.lease_prefix.as_deref(),
        Some("historical-bars"),
        "the writer must hold per-symbol Leases across cutover"
    );
    assert_eq!(writer.spec.replicas, 1);
    assert_eq!(writer.spec.min_replicas(), 1);
    assert_eq!(writer.spec.max_replicas(), 1);
    assert_eq!(writer.spec.websocket.port, 24805);
    assert_ne!(
        market_data.spec.websocket.port, writer.spec.websocket.port,
        "services in one namespace must not share a WebSocket port"
    );
    let reader_objects =
        render_market_data_service(&catalog, "quickstart-marketdata", None).unwrap();
    let reader_hpa = reader_objects
        .iter()
        .find(|object| object["kind"] == "HorizontalPodAutoscaler")
        .expect("reader HPA");
    assert_eq!(reader_hpa["spec"]["minReplicas"], 2);
    assert_eq!(reader_hpa["spec"]["maxReplicas"], 2);
    assert!(
        !reader_objects
            .iter()
            .any(|object| object["kind"] == "PersistentVolumeClaim"),
        "the read-only reader must not mount the writer's spool PVC"
    );
    let writer_objects =
        render_market_data_service(&catalog, "quickstart-marketdata-history", None).unwrap();
    let writer_hpa = writer_objects
        .iter()
        .find(|object| object["kind"] == "HorizontalPodAutoscaler")
        .expect("writer HPA");
    assert_eq!(writer_hpa["spec"]["minReplicas"], 1);
    assert_eq!(writer_hpa["spec"]["maxReplicas"], 1);
    let writer_deployment = writer_objects
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .expect("writer Deployment");
    assert_eq!(writer_deployment["spec"]["replicas"], 1);
    assert_eq!(writer_deployment["spec"]["strategy"]["type"], "Recreate");
    assert!(
        writer_objects
            .iter()
            .any(|object| object["kind"] == "PersistentVolumeClaim"),
        "the writable writer owns the history spool PVC"
    );
    let writer_pvc = writer_objects
        .iter()
        .find(|object| object["kind"] == "PersistentVolumeClaim")
        .expect("writer spool PVC");
    assert_eq!(
        writer_pvc["metadata"]["name"], "quickstart-marketdata-history-spool",
        "the replacement writer adopts the existing spool claim"
    );
    let writer_pod = &writer_deployment["spec"]["template"]["spec"];
    assert!(
        writer_pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|volume| {
                volume["name"] == "history-spool"
                    && volume["persistentVolumeClaim"]["claimName"]
                        == "quickstart-marketdata-history-spool"
            }),
        "writer pod must mount the adopted spool claim"
    );

    for name in [
        "quick-spot",
        "quick-perp",
        "quick-delivery",
        "quick-options-261225",
    ] {
        let objects = render_shard(&catalog, name, &Default::default())
            .unwrap_or_else(|error| panic!("render {name}: {error:?}"));
        assert!(objects.iter().any(|object| object["kind"] == "StatefulSet"));
    }
    let delivery = catalog
        .shards
        .get("quick-delivery")
        .expect("delivery shard");
    assert_eq!(
        delivery.spec.quotas.per_process.max_events, 4096,
        "delivery shard must bound per-pod heap growth below its 512Mi limit"
    );

    // The static chain keeps the workload names created before the shard was
    // renamed; recreating `quick-options-*` would reset every engine's log.
    let options = catalog
        .shards
        .get("quick-options-261225")
        .expect("static option shard");
    assert_eq!(options.workload_name(), "quick-options");
    let objects = render_shard(&catalog, "quick-options-261225", &Default::default()).unwrap();
    let stateful_set = objects
        .iter()
        .find(|object| object["kind"] == "StatefulSet")
        .expect("static option shard StatefulSet");
    assert_eq!(stateful_set["metadata"]["name"], "quick-options");
    assert_eq!(
        stateful_set["spec"]["serviceName"],
        "quick-options-headless"
    );

    for (name, objects) in [
        (
            "quickstart-marketdata",
            render_market_data_service(&catalog, "quickstart-marketdata", None),
        ),
        (
            "quickstart-marketdata-history",
            render_market_data_service(&catalog, "quickstart-marketdata-history", None),
        ),
        (
            "quick-spot-ledger",
            render_ledger_service(&catalog, "quick-spot-ledger", None),
        ),
        (
            "quick-perp-ledger",
            render_perp_ledger_service(&catalog, "quick-perp-ledger", None),
        ),
        (
            "delivery-btc",
            render_delivery_ledger_service(&catalog, "delivery-btc", None),
        ),
        (
            "delivery-eth",
            render_delivery_ledger_service(&catalog, "delivery-eth", None),
        ),
        (
            "quick-options-ledger",
            render_option_ledger_service(&catalog, "quick-options-ledger", None),
        ),
        (
            "quick-orders",
            render_order_system(&catalog, "quick-orders", None),
        ),
    ] {
        let objects = objects.unwrap_or_else(|error| panic!("render {name}: {error:?}"));
        assert!(!objects.is_empty(), "{name} rendered no objects");
    }
}

#[test]
fn quickstart_weekly_rotation_lists_the_next_unretired_date_trading() {
    let catalog = catalog();
    let service = catalog
        .option_ledger_services
        .get("quick-options-ledger")
        .expect("quickstart options ledger");
    let listing = service.spec.listing.as_ref().expect("listing policy");
    assert!(listing.enabled, "the quickstart planner must rotate dates");
    assert_eq!(listing.session.live_expiries, 1);
    assert_eq!(listing.session.listing_lead_trading_days, 34);
    assert_eq!(
        listing.session.open_time, "",
        "an empty openTime omits the pre-open gate"
    );
    assert_eq!(listing.strike.each_side, 3);
    assert_eq!(listing.strike.min_strikes, 7);
    assert_eq!(listing.placement.shard_memory_request, "384Mi");
    assert_eq!(
        listing.retired_dates.last().map(String::as_str),
        Some("270205")
    );

    // Friday 2026-12-25 16:30 ET, just after the static chain expired.
    let now = 1_798_234_200_000u64;
    let materialized = matchengine_k8s_control_plane::options_chain::materialize(
        &catalog,
        service,
        now,
        Some("680"),
    )
    .expect("materialize the next weekly chain");
    assert_eq!(materialized.expiries.len(), 1);
    let expiry = &materialized.expiries[0];
    assert_eq!(expiry.name, "qqq-270212");
    assert_eq!(expiry.spec.open_ts, 0);
    assert!(expiry.spec.last_trade_ts > now);
    let (phase, _) = matchengine_k8s_control_plane::model::option_expiry_phase(&expiry.spec, now);
    assert_eq!(phase, Phase::Trading);
    assert_eq!(materialized.series.len(), 14);
    assert_eq!(materialized.symbols.len(), 14);
    assert_eq!(materialized.deployments.len(), 14);
    assert_eq!(materialized.routes.len(), 14);
    assert_eq!(materialized.shards.len(), 1);
    assert_eq!(materialized.shards[0].name, "quick-options-270212");
    assert_eq!(
        materialized.shards[0]
            .spec
            .default_process_resources
            .requests
            .memory,
        "384Mi"
    );
    assert_eq!(
        materialized.bindings.len(),
        34,
        "20 historical static bindings stay plus 14 new contracts"
    );
}

#[test]
fn quickstart_spot_and_perp_registrations_match_the_engine_feed() {
    let catalog = catalog();
    for (shard, name, product, symbol, prefix, stream_base) in [
        (
            "quick-spot",
            "spot-gbpusd",
            "spot",
            "gbpusd",
            "md.quickstart.spot",
            2001,
        ),
        (
            "quick-spot",
            "spot-spyiusd",
            "spot",
            "spyiusd",
            "md.quickstart.spyiusd",
            2001,
        ),
        (
            "quick-spot",
            "spot-xauusd",
            "spot",
            "xauusd",
            "md.quickstart.xauusd",
            2001,
        ),
        (
            "quick-perp",
            "perp-btcusdt-perp",
            "perp",
            "btcusdt-perp",
            "md.quickstart.perp",
            2001,
        ),
        (
            "quick-perp",
            "perp-ethusdt-perp",
            "perp",
            "ethusdt-perp",
            "md.quickstart.perp-eth",
            2001,
        ),
    ] {
        let objects = render_shard(&catalog, shard, &Default::default()).unwrap();
        let registration = objects
            .iter()
            .find(|object| {
                object["kind"] == "MarketDataRegistration" && object["metadata"]["name"] == name
            })
            .unwrap_or_else(|| panic!("{shard} has no {name} registration: {objects:?}"));
        assert_eq!(registration["spec"]["product"], product);
        assert_eq!(registration["spec"]["symbol"], symbol);
        let config = catalog
            .symbols
            .get(symbol)
            .expect("quickstart TradingSymbol");
        assert_eq!(
            registration["spec"]["price_decimals"],
            config.spec.price_decimals
        );
        assert_eq!(registration["spec"]["price_tick"], config.spec.price_tick);
        assert_eq!(registration["spec"]["quantity_step"], config.spec.base_lot);
        assert_eq!(
            registration["spec"]["quantity_decimals"],
            decimal_places(&config.spec.base_lot).unwrap_or(0)
        );
        assert_eq!(registration["spec"]["feed"]["transport"], "nats");
        assert_eq!(registration["spec"]["feed"]["subject_prefix"], prefix);
        assert_eq!(registration["spec"]["feed"]["stream_base"], stream_base);
        assert_eq!(
            registration["spec"]["feed"]["wire_version"],
            catalog
                .shards
                .get(shard)
                .expect("shard")
                .spec
                .release
                .wire_version
        );

        // The engine publisher uses the same subject tree as the
        // registration; this is the contract the market-data service relies
        // on. Supervisor shards carry it in processes.json; containers shards
        // pass it directly to the engine container.
        let shard_spec = &catalog.shards.get(shard).expect("shard").spec;
        if shard_spec.packing.mode == matchengine_k8s_control_plane::model::PackingMode::Supervisor
        {
            let config_map = objects
                .iter()
                .find(|object| {
                    object["kind"] == "ConfigMap"
                        && object["metadata"]["name"] == format!("{shard}-shard")
                })
                .expect("supervisor shard ConfigMap");
            let processes: Value = serde_json::from_str(
                config_map["data"]["processes.json"]
                    .as_str()
                    .expect("processes.json"),
            )
            .unwrap();
            let process = processes["processes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|process| process["name"] == symbol)
                .unwrap_or_else(|| panic!("{shard} has no process {symbol}"));
            assert_eq!(process["marketData"]["natsSubjectPrefix"], prefix);
            assert_eq!(process["marketData"]["streamBase"], stream_base);
        } else {
            let stateful_set = objects
                .iter()
                .find(|object| object["kind"] == "StatefulSet")
                .expect("engine StatefulSet");
            let args = stateful_set["spec"]["template"]["spec"]["containers"][0]["args"]
                .as_array()
                .unwrap();
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "--market-data-nats-subject-prefix" && pair[1] == prefix),
                "{args:?}"
            );
        }
    }

    // The service is discovery-first: the registrations are the symbol source,
    // so the Deployment does not bake the static symbol list (which would
    // force a rollout for every new spot/perp contract).
    let objects = render_market_data_service(&catalog, "quickstart-marketdata", None).unwrap();
    let deployment = objects
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .expect("market-data Deployment");
    let args = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap();
    assert!(args.iter().any(|arg| arg == "--discovery-k8s"));
    assert!(
        !args.iter().any(|arg| arg == "--symbol"),
        "static --symbol entries would duplicate the registrations: {args:?}"
    );
}

#[test]
fn quickstart_perp_supervisor_uses_slot_services() {
    let catalog = catalog();
    let objects = render_perp_ledger_service(&catalog, "quick-perp-ledger", None)
        .expect("render perp ledger");
    assert!(
        !objects.iter().any(|object| {
            object["kind"] == "Deployment"
                && object["metadata"]["name"] == "quick-perp-ledger-ingestor"
        }),
        "the quickstart runs the shared router instead of a per-shard ingestor"
    );
    let text = include_str!("../deploy/quickstart/platform.yaml");
    let router = serde_yaml::Deserializer::from_str(text)
        .filter_map(|document| serde_yaml::Value::deserialize(document).ok())
        .map(|yaml| serde_json::to_value(yaml).unwrap())
        .find(|value| {
            value["kind"] == "Deployment" && value["metadata"]["name"] == "quick-perp-router"
        })
        .expect("quick-perp-router Deployment");
    let args = router["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect::<Vec<_>>();
    for expected in [
        "0=quick-perp-ledger.match-quickstart.svc.cluster.local:7200",
        "1=quick-perp-ledger-1.match-quickstart.svc.cluster.local:7210",
    ] {
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--cell" && pair[1] == expected),
            "missing router cell {expected}: {args:?}"
        );
    }
    for expected in [
        "1=quick-perp-slot-0.match-quickstart.svc.cluster.local:21101=1=1",
        "3=quick-perp-slot-1.match-quickstart.svc.cluster.local:21102=3=3",
    ] {
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--ingest" && pair[1] == expected),
            "missing ingest target {expected}: {args:?}"
        );
    }
    let dispatcher = objects
        .iter()
        .find(|object| {
            object["kind"] == "Deployment"
                && object["metadata"]["name"] == "quick-perp-ledger-dispatcher"
        })
        .expect("perp ledger dispatcher Deployment");
    let args = dispatcher["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect::<Vec<_>>();
    for expected in [
        "1=quick-perp-slot-0.match-quickstart.svc.cluster.local:21101=1",
        "3=quick-perp-slot-1.match-quickstart.svc.cluster.local:21102=3",
    ] {
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--engine" && pair[1] == expected),
            "missing dispatch target {expected}: {args:?}"
        );
    }
    let shard = render_shard(&catalog, "quick-perp", &Default::default()).unwrap();
    let config_map = shard
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap" && object["metadata"]["name"] == "quick-perp-shard"
        })
        .expect("quick-perp supervisor ConfigMap");
    let processes: Value =
        serde_json::from_str(config_map["data"]["processes.json"].as_str().unwrap()).unwrap();
    let names = processes["processes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|process| process["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["btcusdt-perp", "ethusdt-perp"]);
    assert_eq!(processes["processes"][0]["httpPort"], 21101);
    assert_eq!(processes["processes"][1]["httpPort"], 21102);
}

#[test]
fn quickstart_delivery_registrations_and_mark_sources_are_projected() {
    let catalog = catalog();
    let expected = [
        ("delivery-btc", "btcusd-261225", 1u32, 0u16, 2001u16, "BTC"),
        ("delivery-btc", "btcusd-270326", 2, 1, 2011, "BTC"),
        ("delivery-eth", "ethusd-261225", 1, 2, 2021, "ETH"),
        ("delivery-eth", "ethusd-270326", 2, 3, 2031, "ETH"),
    ];
    for (service, symbol, contract, slot, stream_base, base) in expected {
        let objects = render_delivery_ledger_service(&catalog, service, None).unwrap();
        let registration = objects
            .iter()
            .find(|object| {
                object["kind"] == "MarketDataRegistration" && object["spec"]["symbol"] == symbol
            })
            .unwrap_or_else(|| panic!("{service} missing registration for {symbol}"));
        assert_eq!(
            registration["metadata"]["name"],
            format!("delivery-{symbol}")
        );
        assert_eq!(registration["spec"]["product"], "delivery");
        assert_eq!(registration["spec"]["target_id"], symbol);
        assert_eq!(registration["spec"]["contract_id"], contract);
        assert_eq!(registration["spec"]["base_asset"], base);
        assert_eq!(registration["spec"]["quote_asset"], "USD");
        assert_eq!(
            registration["spec"]["feed"]["subject_prefix"],
            format!("md.quickstart.quick-delivery.{slot}")
        );
        assert_eq!(registration["spec"]["feed"]["stream_base"], stream_base);
        assert_eq!(registration["spec"]["feed"]["wire_version"], 7);
        assert_eq!(registration["spec"]["feed"]["transport"], "nats");
        assert_eq!(registration["spec"]["contract"]["phase"], "trading");
    }

    let objects = render_market_data_service(&catalog, "quickstart-marketdata", None).unwrap();
    let config_map = objects
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap"
                && object["metadata"]["name"] == "quickstart-marketdata-config"
        })
        .expect("market-data config map");
    let config: Value =
        serde_json::from_str(config_map["data"]["marketdata.json"].as_str().unwrap()).unwrap();
    for group in config["feedGroups"].as_array().unwrap() {
        for symbol in group["symbols"].as_array().unwrap() {
            assert_ne!(
                symbol["name"], "btcusd-261225",
                "delivery feed groups must come from MarketDataRegistration"
            );
        }
    }
    let mut marks: Vec<(String, u64, String)> = config["markSources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mark| {
            (
                mark["symbol"].as_str().unwrap().to_string(),
                mark["instrument"].as_u64().unwrap(),
                mark["url"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    marks.sort();
    for (symbol, instrument, url) in [
        (
            "btcusd-261225",
            1,
            "http://delivery-btc-mark.match-quickstart.svc.cluster.local:7505",
        ),
        (
            "btcusd-270326",
            2,
            "http://delivery-btc-mark.match-quickstart.svc.cluster.local:7505",
        ),
        (
            "ethusd-261225",
            1,
            "http://delivery-eth-mark.match-quickstart.svc.cluster.local:7505",
        ),
        (
            "ethusd-270326",
            2,
            "http://delivery-eth-mark.match-quickstart.svc.cluster.local:7505",
        ),
    ] {
        assert!(
            marks.contains(&(symbol.to_string(), instrument, url.to_string())),
            "missing delivery mark source {symbol} in {marks:?}"
        );
    }
    let deployment = objects
        .iter()
        .find(|object| {
            object["kind"] == "Deployment" && object["metadata"]["name"] == "quickstart-marketdata"
        })
        .expect("market-data deployment");
    let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(
        args.windows(2).any(|pair| {
            pair[0] == "--mark-url"
                && pair[1]
                    == "btcusd-261225:1:http://delivery-btc-mark.match-quickstart.svc.cluster.local:7505"
        }),
        "delivery mark source missing from args: {args:?}"
    );
}

#[test]
fn quickstart_option_registrations_use_expiry_scoped_family() {
    let catalog = catalog();
    let objects = render_option_ledger_service(&catalog, "quick-options-ledger", None).unwrap();
    let registrations: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "MarketDataRegistration")
        .collect();
    assert_eq!(
        registrations.len(),
        catalog
            .option_ledger_services
            .get("quick-options-ledger")
            .expect("options ledger")
            .spec
            .contracts
            .len()
    );
    for registration in registrations {
        assert_eq!(registration["spec"]["product"], "option");
        assert_eq!(
            registration["spec"]["family"], "QQQ-261225",
            "option registrations must group by expiry-scoped family, not underlying code: {registration}"
        );
        assert_eq!(registration["spec"]["contract"]["underlying"], "QQQ");
        assert_eq!(registration["spec"]["price_tick"], "0.01");
        assert_eq!(registration["spec"]["price_decimals"], 2);
        assert_eq!(registration["spec"]["quantity_step"], "1");
        assert_eq!(registration["spec"]["quantity_decimals"], 0);
    }
}

#[test]
fn supervisor_spot_feed_uses_deployment_slot() {
    let mut catalog = catalog();
    let mut symbol = catalog
        .symbols
        .get("gbpusd")
        .expect("gbpusd symbol")
        .clone();
    symbol.name = "supfx".to_string();
    symbol.spec.symbol_id = 29;
    catalog.symbols.insert(symbol.name.clone(), symbol);

    let mut deployment = catalog
        .deployments
        .get("gbpusd-q1")
        .expect("gbpusd deployment")
        .clone();
    deployment.name = "supfx-q1".to_string();
    deployment.spec.symbol_ref = "supfx".to_string();
    deployment.spec.shard_ref = "quick-options-261225".to_string();
    deployment.spec.placement = matchengine_k8s_control_plane::model::Placement {
        slot: 60,
        http_port: 21261,
    };
    catalog
        .deployments
        .insert(deployment.name.clone(), deployment);

    let mut observations = Observations::new();
    observations.insert(
        "supfx-q1".to_string(),
        DeploymentObservation {
            pods: Vec::new(),
            leader_pod: Some(0),
            leader_pod_name: Some("quick-options-0".to_string()),
            leader_addr: Some(
                "quick-options-0.quick-options-headless.match-quickstart.svc.cluster.local:21261"
                    .to_string(),
            ),
            ready: true,
            phase: Phase::Ready,
            applied_index: Some(1),
            lag: Some(0),
            voters: vec![0, 1, 2],
            learners: Vec::new(),
            configured: true,
            config_locked: false,
        },
    );
    let market_data = BTreeMap::from([(
        "quickstart-marketdata".to_string(),
        MarketDataObservation {
            service: "quickstart-marketdata".to_string(),
            cell: "quickstart".to_string(),
            replicas: 1,
            ready_replicas: 1,
            available: true,
            deployment_exists: true,
            feed_ready: true,
            symbols: vec![MarketDataSymbolStatus {
                name: "supfx".to_string(),
                ready: true,
                ..Default::default()
            }],
            ..Default::default()
        },
    )]);
    let updates = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        1_797_038_691_000,
    );
    let spot = updates
        .into_iter()
        .map(|update| update.contract)
        .find(|contract| contract.name == "spot-supfx")
        .expect("spot-supfx live contract");
    assert_eq!(spot.spec.engine.packing, "supervisor");
    assert_eq!(
        spot.spec.feed.subject_prefix,
        "md.quickstart.quickstart-marketdata.60"
    );
    assert_eq!(spot.spec.feed.stream_base, 2001 + 60 * 10);
    assert_eq!(spot.status.phase, LiveContractPhase::Trading);

    // The rendered MarketDataRegistration shares the same slot-specific feed
    // coordinates as the engine publisher and LiveContract feed block.
    let objects = render_shard(&catalog, "quick-options-261225", &Default::default()).unwrap();
    let registration = objects
        .iter()
        .find(|object| {
            object["kind"] == "MarketDataRegistration" && object["metadata"]["name"] == "spot-supfx"
        })
        .expect("spot-supfx registration");
    assert_eq!(
        registration["spec"]["feed"]["subject_prefix"],
        "md.quickstart.quickstart-marketdata.60"
    );
    assert_eq!(registration["spec"]["feed"]["stream_base"], 2001 + 60 * 10);
}

#[test]
fn quickstart_options_workers_share_one_supervisor_pod() {
    let catalog = catalog();
    let objects = render_option_ledger_service(&catalog, "quick-options-ledger", None).unwrap();
    let supervisors: Vec<&Value> = objects
        .iter()
        .filter(|object| {
            object["kind"] == "Deployment"
                && object["metadata"]["labels"]["matching.io/option-worker-mode"] == "supervisor"
        })
        .collect();
    assert_eq!(
        supervisors.len(),
        1,
        "one worker-supervisor pod hosts every stateless options worker"
    );
    let supervisor = supervisors[0];
    assert_eq!(
        supervisor["metadata"]["name"],
        "quick-options-ledger-worker-supervisor"
    );
    let container = &supervisor["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(container["resources"]["requests"]["memory"], "512Mi");
    assert_eq!(container["resources"]["limits"]["memory"], "1Gi");
    let mounts = container["volumeMounts"].as_array().unwrap();
    assert!(
        mounts
            .iter()
            .any(|mount| mount["mountPath"] == "/etc/options-targets"),
        "{mounts:?}"
    );
    let policy = objects
        .iter()
        .find(|object| {
            object["kind"] == "NetworkPolicy"
                && object["metadata"]["name"] == "quick-options-ledger"
        })
        .expect("options ledger NetworkPolicy");
    let roles: Vec<&str> = policy["spec"]["ingress"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|rule| rule["from"].as_array())
        .flatten()
        .filter_map(|from| from["podSelector"]["matchExpressions"].as_array())
        .flatten()
        .filter(|expression| expression["key"] == "matching.io/option-role")
        .filter_map(|expression| expression["values"].as_array())
        .flatten()
        .filter_map(|value| value.as_str())
        .collect();
    assert!(roles.contains(&"workers"), "{roles:?}");
    let spot_objects = render_ledger_service(&catalog, "quick-spot-ledger", None).unwrap();
    let spot_policy = spot_objects
        .iter()
        .find(|object| {
            object["kind"] == "NetworkPolicy" && object["metadata"]["name"] == "quick-spot-ledger"
        })
        .expect("spot ledger NetworkPolicy");
    let bridge_allowed = spot_policy["spec"]["ingress"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|rule| rule["from"].as_array())
        .flatten()
        .any(|from| {
            from["podSelector"]["matchLabels"]["app.kubernetes.io/name"] == "match-options-ledger"
        });
    assert!(
        bridge_allowed,
        "the spot escrow must admit the options bridge"
    );
    let config = objects
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap"
                && object["metadata"]["name"] == "quick-options-ledger-workers"
        })
        .expect("combined workers ConfigMap");
    let workers: Value =
        serde_json::from_str(config["data"]["workers.json"].as_str().unwrap()).unwrap();
    let rows = workers["workers"].as_array().unwrap();
    let contracts = catalog
        .option_ledger_services
        .get("quick-options-ledger")
        .expect("quickstart options ledger")
        .spec
        .contracts
        .len();
    assert_eq!(
        5,
        rows.len(),
        "one dispatcher/ingestor/bridge plus one batched expiry and risk child"
    );
    assert!(
        rows.iter().all(|row| row["binary"]
            .as_str()
            .is_some_and(|value| !value.is_empty())),
        "every child names its binary"
    );
    let args = container["args"].as_array().unwrap();
    assert!(args.iter().any(|arg| arg == "--max-starts-per-tick"));
    assert!(args.iter().any(|arg| arg == "--max-stops-per-tick"));
    let risk = rows
        .iter()
        .find(|row| row["name"] == "risk-0")
        .expect("batched risk child");
    let risk_args = risk["args"].as_array().unwrap();
    assert_eq!(
        contracts,
        risk_args.iter().filter(|arg| *arg == "--contract").count()
    );
    let expiry = rows
        .iter()
        .find(|row| {
            row["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("expiry-0-"))
        })
        .expect("batched expiry child");
    assert!(
        expiry["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "/etc/options/expiry-0.json")
    );
    let expiry_file: Value =
        serde_json::from_str(config["data"]["expiry-0.json"].as_str().unwrap()).unwrap();
    assert_eq!(
        contracts,
        expiry_file["contracts"].as_array().unwrap().len(),
        "one per-contract expiry entry"
    );
    for absent in [
        "quick-options-ledger-expiry-supervisor",
        "quick-options-ledger-risk-supervisor",
        "quick-options-ledger-expiry-workers",
        "quick-options-ledger-risk-workers",
    ] {
        assert!(
            !objects
                .iter()
                .any(|object| object["metadata"]["name"] == absent),
            "unexpected {absent}"
        );
    }
}

#[test]
fn quickstart_option_pricer_uses_the_external_index_feed() {
    let text = include_str!("../deploy/quickstart/platform.yaml");
    assert!(
        text.contains("name: quick-options-index"),
        "the quickstart index feed ConfigMap is missing"
    );
    assert!(
        text.contains("--underlying-file") && text.contains("/tmp/underlying.json"),
        "the pricer must read the external index file"
    );
    assert!(
        text.contains("--quotes-file") && text.contains("/tmp/quotes.json"),
        "the pricer must read the live-generated quote file"
    );
    assert!(
        !text.contains("quotes.json: |"),
        "the static quote file should be gone"
    );
    assert!(
        !text.contains("--underlying-price"),
        "a static --underlying-price would freeze the QQQ index"
    );
    let feed = text
        .split("name: quick-options-index")
        .nth(1)
        .expect("quick-options-index ConfigMap");
    assert!(
        feed.contains("query1.finance.yahoo.com")
            && feed.contains("quote.cnbc.com")
            && feed.contains("api.nasdaq.com"),
        "the index feed should use Yahoo with CNBC and Nasdaq fallbacks"
    );
    assert!(
        feed.contains("includePrePost=true"),
        "the index feed should include pre/post-market prints"
    );
    assert!(
        feed.contains("quotes-output") && feed.contains("black_scholes"),
        "the feed should derive quotes from the live index"
    );
    assert!(
        !feed.contains("math.sin"),
        "the index feed must not simulate a price"
    );
    assert!(
        feed.contains("os.replace"),
        "the index feed should publish atomically"
    );
    assert!(
        feed.contains("feed-heartbeat") && feed.contains("heartbeat_loop"),
        "the index feed must refresh a liveness heartbeat independently of external HTTP"
    );
    assert!(
        feed.contains("timeoutSeconds: 5"),
        "probe timeouts must tolerate a CPU-throttled Python sidecar"
    );
    assert!(
        feed.contains("subprocess.Popen") && feed.contains("--fetch-child"),
        "external HTTP fetches must run in a killable child process"
    );
    assert!(
        feed.contains("--fetch-worker") && feed.contains("class FetchWorker"),
        "the index feed should reuse one persistent killable fetch child"
    );
    assert!(
        feed.contains("write_market(args, contracts, last") && feed.contains("tsMs"),
        "the index feed must seed fallback files before the first network call"
    );
}

#[test]
fn quickstart_spyi_market_price_source_is_wired() {
    let catalog = catalog();
    for service in ["quickstart-marketdata", "quickstart-marketdata-history"] {
        let objects = render_market_data_service(&catalog, service, None).unwrap();
        let config_map = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == format!("{service}-config")
            })
            .unwrap_or_else(|| panic!("{service} config map"));
        let config: Value =
            serde_json::from_str(config_map["data"]["marketdata.json"].as_str().unwrap()).unwrap();
        let source = config["markSources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mark| mark["symbol"] == "spyiusd")
            .unwrap_or_else(|| panic!("{service} has no spyiusd mark source: {config}"));
        assert_eq!(source["instrument"], 25);
        assert_eq!(
            source["url"],
            "http://quick-spyi-index.match-quickstart.svc.cluster.local:24830"
        );
        assert_eq!(source["pollMs"], 1000);
        assert!(source.get("natsSubject").is_none());
    }

    let docs = yaml_documents(include_str!("../deploy/quickstart/platform.yaml"));
    let config_map = docs
        .iter()
        .find(|doc| doc["kind"] == "ConfigMap" && doc["metadata"]["name"] == "quick-spyi-index")
        .expect("quick-spyi-index ConfigMap");
    let feed = config_map["data"]["feed.py"].as_str().unwrap();
    for marker in [
        "query1.finance.yahoo.com",
        "quote.cnbc.com",
        "api.nasdaq.com",
        "includePrePost=true",
        "/v1/mark/",
        "healthy=false",
        "subprocess.Popen",
        "--fetch-worker",
        "/healthz",
        "SPYI_FALLBACK_PRICE",
    ] {
        assert!(feed.contains(marker), "SPYI feed missing {marker}");
    }
    assert!(
        feed.contains("\"mark\": price") && feed.contains("\"index\": price"),
        "the SPYI mark source must emit the mark/index mark-source contract"
    );
    assert!(
        !feed.contains("math.sin") && !feed.contains("random."),
        "the SPYI feed must not synthesize a price"
    );

    let deployment = docs
        .iter()
        .find(|doc| doc["kind"] == "Deployment" && doc["metadata"]["name"] == "quick-spyi-index")
        .expect("quick-spyi-index Deployment");
    let pod = &deployment["spec"]["template"]["spec"];
    let container = &pod["containers"][0];
    assert_eq!(container["image"], "python:3.12-alpine");
    assert_eq!(container["ports"][0]["containerPort"], 24830);
    assert_eq!(container["readinessProbe"]["httpGet"]["path"], "/ready");
    assert_eq!(container["livenessProbe"]["httpGet"]["path"], "/healthz");
    assert!(
        container["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|env| env["name"] == "SPYI_FALLBACK_PRICE" && env["value"] == "51.06"),
        "{container}"
    );
    assert!(
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|volume| volume["configMap"]["name"] == "quick-spyi-index")
    );

    let service = docs
        .iter()
        .find(|doc| doc["kind"] == "Service" && doc["metadata"]["name"] == "quick-spyi-index")
        .expect("quick-spyi-index Service");
    assert_eq!(service["spec"]["ports"][0]["port"], 24830);
    assert_eq!(
        service["spec"]["selector"]["app.kubernetes.io/name"],
        "match-spyi-index"
    );

    let target_objects = render_order_system(&catalog, "quick-orders", None).unwrap();
    let target_config_map = target_objects
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap" && object["metadata"]["name"] == "quick-orders-config"
        })
        .expect("quick-orders targets ConfigMap");
    let target_config: Value =
        serde_json::from_str(target_config_map["data"]["targets.json"].as_str().unwrap()).unwrap();
    let targets = target_config["targets"].as_array().unwrap();
    let spyiusd = targets
        .iter()
        .find(|target| target["id"] == "spyiusd")
        .expect("spyiusd order-system target");
    assert_eq!(spyiusd["marketHours"]["timezone"], "America/New_York");
    assert_eq!(spyiusd["marketHours"]["openTime"], "09:30");
    assert_eq!(spyiusd["marketHours"]["closeTime"], "16:00");
    assert_eq!(
        spyiusd["marketHours"]["weekdays"],
        serde_json::json!(["Mon", "Tue", "Wed", "Thu", "Fri"])
    );
    assert!(
        spyiusd["marketHours"]["holidays"]
            .as_array()
            .unwrap()
            .iter()
            .any(|day| day == "2027-01-01"),
        "SPYI calendar must include New Year's Day: {}",
        spyiusd["marketHours"]
    );
    assert!(
        spyiusd["marketHours"]["earlyCloses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["date"] == "2026-12-24" && row["closeTime"] == "13:00"),
        "SPYI calendar must include the Christmas Eve early close: {}",
        spyiusd["marketHours"]
    );
    let gbpusd = targets
        .iter()
        .find(|target| target["id"] == "gbpusd")
        .expect("gbpusd order-system target");
    assert!(gbpusd.get("marketHours").is_none());
    let xauusd = targets
        .iter()
        .find(|target| target["id"] == "xauusd")
        .expect("xauusd order-system target");
    assert_eq!(xauusd["label"], "XAU/USD");
    assert_eq!(xauusd["product"], "spot");
    assert_eq!(xauusd["ledgerTarget"], 6);
    assert_eq!(
        xauusd["ledgerShards"][0]["addr"],
        "quick-spot-ledger.match-quickstart.svc.cluster.local:7100"
    );
    assert_eq!(
        xauusd["ledgerShards"][3]["addr"],
        "quick-spot-ledger-1.match-quickstart.svc.cluster.local:7110"
    );
    assert!(xauusd.get("marketHours").is_none());
    for name in ["quick-spot-ledger", "quick-spot-ledger-1"] {
        let ledger = catalog
            .ledger_services
            .get(name)
            .unwrap_or_else(|| panic!("ledger service {name}"));
        let target = ledger
            .spec
            .targets
            .iter()
            .find(|target| target.target == 6)
            .unwrap_or_else(|| panic!("{name} missing xauusd target 6"));
        assert_eq!(
            target.engine_addr,
            "quick-spot-slot-2.match-quickstart.svc.cluster.local:21003"
        );
        assert_eq!(target.engine_id, 0);
        assert!(target.start_at_tail);
    }
    let router6 = yaml_documents(include_str!("../deploy/quickstart/platform.yaml"))
        .into_iter()
        .find(|doc| doc["kind"] == "Deployment" && doc["metadata"]["name"] == "quick-spot-router-6")
        .expect("quick-spot-router-6 Deployment");
    let args: Vec<&str> = router6["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(args.contains(&"quick-spot-slot-2.match-quickstart.svc.cluster.local:21003"));
    assert!(args.windows(2).any(|pair| pair == ["--target", "6"]));
    assert!(args.windows(2).any(|pair| pair == ["--engine-id", "0"]));

    let script = include_str!("../../scripts/quickstart-orbstack.sh");
    assert!(
        script.contains("quick-spyi-index"),
        "quickstart rollout must wait for the SPYI mark source"
    );
    let policies = include_str!("../deploy/quickstart/network-policies.yaml");
    assert!(policies.contains("name: quickstart-marketdata-spyi-mark"));
    assert!(policies.contains("app.kubernetes.io/name: match-spyi-index"));
    assert!(policies.contains("port: 24830"));
    let extra = yaml_documents(policies)
        .into_iter()
        .find(|doc| doc["metadata"]["name"] == "quick-spot-ledger-extra-clients")
        .expect("quick-spot-ledger-extra-clients NetworkPolicy");
    let instances = extra["spec"]["podSelector"]["matchExpressions"][0]["values"]
        .as_array()
        .expect("spot ledger instance values");
    for name in ["quick-spot-ledger", "quick-spot-ledger-1"] {
        assert!(instances.iter().any(|value| value == name), "{extra}");
    }
    let ingress = &extra["spec"]["ingress"][0];
    assert!(
        ingress["from"].as_array().unwrap().iter().any(
            |source| source["podSelector"]["matchLabels"]["app.kubernetes.io/name"] == "quick-seed"
        ),
        "{extra}"
    );
    for port in [7100, 7110] {
        assert!(
            ingress["ports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["port"] == port),
            "seed policy missing port {port}: {extra}"
        );
    }
}

#[test]
fn quickstart_xau_market_price_source_is_wired() {
    let catalog = catalog();
    for service in ["quickstart-marketdata", "quickstart-marketdata-history"] {
        let objects = render_market_data_service(&catalog, service, None).unwrap();
        let config_map = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == format!("{service}-config")
            })
            .unwrap_or_else(|| panic!("{service} config map"));
        let config: Value =
            serde_json::from_str(config_map["data"]["marketdata.json"].as_str().unwrap()).unwrap();
        let source = config["markSources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mark| mark["symbol"] == "xauusd")
            .unwrap_or_else(|| panic!("{service} has no xauusd mark source: {config}"));
        assert_eq!(source["instrument"], 26);
        assert_eq!(
            source["url"],
            "http://quick-xau-index.match-quickstart.svc.cluster.local:24831"
        );
        assert_eq!(source["pollMs"], 1000);
        assert!(source.get("natsSubject").is_none());

        let deployment = objects
            .iter()
            .find(|object| object["kind"] == "Deployment" && object["metadata"]["name"] == service)
            .expect("market-data deployment");
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--mark-url"
                    && pair[1]
                        == "xauusd:26:http://quick-xau-index.match-quickstart.svc.cluster.local:24831"
            }),
            "{service} missing XAU mark URL argument: {args:?}"
        );
    }

    let docs = yaml_documents(include_str!("../deploy/quickstart/platform.yaml"));
    let config_map = docs
        .iter()
        .find(|doc| doc["kind"] == "ConfigMap" && doc["metadata"]["name"] == "quick-xau-index")
        .expect("quick-xau-index ConfigMap");
    let feed = config_map["data"]["feed.py"].as_str().unwrap();
    for marker in [
        "api.gold-api.com/price/XAU",
        "quote.cnbc.com",
        "symbols=XAU=",
        "/v1/mark/",
        "healthy=false",
        "subprocess.Popen",
        "--fetch-worker",
        "/healthz",
        "XAU_FALLBACK_PRICE",
    ] {
        assert!(feed.contains(marker), "XAU feed missing {marker}");
    }
    assert!(
        feed.contains("\"mark\": price") && feed.contains("\"index\": price"),
        "the XAU mark source must emit the mark/index mark-source contract"
    );
    assert!(
        !feed.contains("math.sin") && !feed.contains("random."),
        "the XAU feed must not synthesize a price"
    );

    let deployment = docs
        .iter()
        .find(|doc| doc["kind"] == "Deployment" && doc["metadata"]["name"] == "quick-xau-index")
        .expect("quick-xau-index Deployment");
    let pod = &deployment["spec"]["template"]["spec"];
    let container = &pod["containers"][0];
    assert_eq!(container["image"], "python:3.12-alpine");
    assert_eq!(container["ports"][0]["containerPort"], 24831);
    assert_eq!(container["readinessProbe"]["httpGet"]["path"], "/ready");
    assert_eq!(container["livenessProbe"]["httpGet"]["path"], "/healthz");
    assert!(
        container["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|env| env["name"] == "XAU_FALLBACK_PRICE" && env["value"] == "3565"),
        "{container}"
    );
    assert!(
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|volume| volume["configMap"]["name"] == "quick-xau-index")
    );

    let service = docs
        .iter()
        .find(|doc| doc["kind"] == "Service" && doc["metadata"]["name"] == "quick-xau-index")
        .expect("quick-xau-index Service");
    assert_eq!(service["spec"]["ports"][0]["port"], 24831);
    assert_eq!(
        service["spec"]["selector"]["app.kubernetes.io/name"],
        "match-xau-index"
    );

    let script = include_str!("../../scripts/quickstart-orbstack.sh");
    assert!(
        script.contains("quick-xau-index"),
        "quickstart rollout must wait for the XAU mark source"
    );
    let policies = include_str!("../deploy/quickstart/network-policies.yaml");
    assert!(policies.contains("name: quickstart-marketdata-xau-mark"));
    assert!(policies.contains("app.kubernetes.io/name: match-xau-index"));
    assert!(policies.contains("port: 24831"));
}

#[test]
fn quickstart_perp_mark_uses_external_venues() {
    let catalog = catalog();
    let objects = render_perp_ledger_service(&catalog, "quick-perp-ledger", None)
        .expect("render perp ledger");
    let markets = &catalog.perp_ledger_services["quick-perp-ledger"]
        .spec
        .markets;
    assert_eq!(markets.len(), 2);
    for market in markets {
        let mark_name = matchengine_k8s_control_plane::model::perp_mark_service_name(
            "quick-perp-ledger",
            market.target,
        );
        let deployment = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment" && object["metadata"]["name"] == mark_name
            })
            .unwrap_or_else(|| panic!("missing mark Deployment {mark_name}"));
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--live"), "{args:?}");
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--venues", "binance,bybit,gate"]),
            "{args:?}"
        );
        let base = if market.symbol.starts_with("btc") {
            "BTC"
        } else {
            "ETH"
        };
        let expected_hint = format!("{base}USDT");
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--binance-symbol" && pair[1] == expected_hint),
            "{args:?}"
        );
        assert!(!args.contains(&"--source-file") && !args.contains(&"--mock-index"));
        assert!(
            objects.iter().any(|object| {
                object["kind"] == "Service" && object["metadata"]["name"] == mark_name
            }),
            "missing mark Service {mark_name}"
        );
        for role in ["funding", "liquidator"] {
            let name = matchengine_k8s_control_plane::model::perp_worker_name(
                "quick-perp-ledger",
                role,
                market.target,
            );
            assert!(
                objects.iter().any(|object| {
                    object["kind"] == "Deployment" && object["metadata"]["name"] == name
                }),
                "missing {role} Deployment {name}"
            );
        }
    }
}

#[test]
fn quickstart_images_match_the_repository_version() {
    let package: serde_json::Value =
        serde_json::from_str(include_str!("../../trading_terminal/package.json")).unwrap();
    let version = package["version"].as_str().expect("terminal version");
    for text in [
        include_str!("../deploy/quickstart/control-plane.yaml"),
        include_str!("../deploy/quickstart/platform.yaml"),
    ] {
        for line in text.lines() {
            let line = line.trim_start();
            if line.starts_with("image: matchengine-") {
                assert!(
                    line.ends_with(&format!(":{version}")),
                    "stale quickstart image {line}; publish-images.sh builds :{version}"
                );
            }
        }
    }
}

#[test]
fn live_contract_projection_covers_terms_engine_feed_and_revisions() {
    let mut catalog = catalog();
    let now_ms = 1_797_038_691_000_u64;
    let mut observations = Observations::new();
    for deployment in catalog.deployments.values() {
        let Some(shard) = catalog.shards.get(&deployment.spec.shard_ref) else {
            continue;
        };
        let workload = shard.workload_name();
        observations.insert(
            deployment.name.clone(),
            DeploymentObservation {
                pods: Vec::new(),
                leader_pod: Some(0),
                leader_pod_name: Some(format!("{workload}-0")),
                leader_addr: Some(format!(
                    "{workload}-0.{workload}-headless.match-quickstart.svc.cluster.local:{}",
                    deployment.spec.placement.http_port
                )),
                ready: true,
                phase: Phase::Ready,
                applied_index: Some(1),
                lag: Some(0),
                voters: (0..u64::from(shard.spec.replicas)).collect(),
                learners: Vec::new(),
                configured: true,
                config_locked: true,
            },
        );
    }
    let symbols: Vec<MarketDataSymbolStatus> = catalog
        .symbols
        .keys()
        .map(|name| MarketDataSymbolStatus {
            name: name.clone(),
            ready: true,
            ..MarketDataSymbolStatus::default()
        })
        .collect();
    let market_data = BTreeMap::from([(
        "quickstart-marketdata".to_string(),
        MarketDataObservation {
            service: "quickstart-marketdata".to_string(),
            cell: "quickstart".to_string(),
            replicas: 1,
            ready_replicas: 1,
            available: true,
            deployment_exists: true,
            feed_ready: true,
            symbols,
            ..MarketDataObservation::default()
        },
    )]);
    let service = catalog
        .option_ledger_services
        .get("quick-options-ledger")
        .expect("quickstart options ledger");
    let mut ledger = OptionLedgerObservation {
        discovery_ready: true,
        ..OptionLedgerObservation::default()
    };
    for binding in &service.spec.contracts {
        let series = catalog
            .option_series
            .get(&binding.series)
            .expect("option series");
        ledger.symbol_ready.insert(series.spec.symbol.clone(), true);
        ledger
            .ledger_contracts
            .insert(binding.contract, "Trading".to_string());
    }
    let option_ledger = BTreeMap::from([("quick-options-ledger".to_string(), ledger)]);

    catalog
        .option_ledger_services
        .get_mut("quick-options-ledger")
        .expect("quickstart options ledger")
        .status
        .chain = Some(matchengine_k8s_control_plane::model::OptionChainStatus {
        revision: 7,
        ready_contracts: 20,
        total_contracts: 20,
        expiries: vec![OptionChainExpiry {
            expiry: "qqq-261225".to_string(),
            expiry_ts: 1_798_156_800_000,
            contracts: 20,
            ready: 20,
            phase: Phase::Trading,
            revision: 7,
        }],
        ..Default::default()
    });

    let updates = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &option_ledger,
        &BTreeMap::new(),
        &BTreeMap::new(),
        now_ms,
    );
    let contracts: BTreeMap<String, _> = updates
        .into_iter()
        .map(|update| (update.contract.name.clone(), update))
        .collect();
    assert_eq!(29, contracts.len(), "{:?}", contracts.keys());

    let option = contracts
        .get("option-qqq-261225-600-c")
        .expect("600 call")
        .contract
        .clone();
    assert_eq!(option.spec.product, LiveProduct::Option);
    assert_eq!(option.spec.terms.strike.as_deref(), Some("600"));
    assert_eq!(
        option
            .spec
            .terms
            .right
            .as_deref()
            .map(str::to_ascii_lowercase),
        Some("call".to_string())
    );
    assert_eq!(option.spec.engine.packing, "supervisor");
    assert!(
        option
            .spec
            .engine
            .http_addr
            .contains("quick-options-slot-0")
    );
    assert_eq!(
        option.spec.engine.members.len(),
        usize::from(
            catalog
                .shards
                .get("quick-options-261225")
                .expect("static options shard")
                .spec
                .replicas
        )
    );
    assert_eq!(option.spec.feed.registration, "quick-options-ledger-1");
    assert_eq!(
        option.spec.ledger.as_ref().unwrap().service,
        "quick-options-ledger"
    );
    assert_eq!(option.spec.ledger.as_ref().unwrap().contract, 1);
    assert_eq!(option.spec.grouping.group, "QQQ-261225");
    assert_eq!(option.status.phase, LiveContractPhase::Trading);
    assert!(option.status.ready);
    assert_eq!(option.status.revision, 1);
    assert_eq!(option.status.chain_revision, 7);
    let group = option.status.group.as_ref().expect("option family group");
    assert_eq!(group.name, "QQQ-261225");
    assert_eq!(group.underlying, "QQQ");
    assert_eq!(group.chain_revision, 7);
    assert_eq!(group.phase, LiveContractPhase::Trading);
    assert!(!group.close_only);
    assert_eq!(group.contracts, 20);
    assert_eq!(group.ready_contracts, 20);
    assert_eq!(
        option
            .status
            .family_shard
            .as_ref()
            .map(|shard| shard.name.as_str()),
        Some("quick-options-261225")
    );
    assert!(
        option
            .status
            .family_shard
            .as_ref()
            .is_some_and(|shard| shard.children >= 20)
    );
    assert_eq!(
        option
            .spec
            .engine
            .members
            .first()
            .map(|member| member.raft_id),
        Some(option.spec.engine.raft_id)
    );
    assert_eq!(option.spec.engine.members.len(), 3);
    assert!(option.spec.contract_hash.starts_with("blake3:"));

    let spot = contracts
        .get("spot-gbpusd")
        .expect("spot gbpusd")
        .contract
        .clone();
    assert_eq!(spot.spec.product, LiveProduct::Spot);
    assert_eq!(spot.spec.terms.base, "GBP");
    assert_eq!(spot.spec.terms.quote, "USD");
    assert_eq!(spot.spec.feed.registration, "spot-gbpusd");
    assert_eq!(spot.spec.feed.subject_prefix, "md.quickstart.spot");
    assert_eq!(spot.spec.feed.stream_base, 2001);
    assert_eq!(spot.status.phase, LiveContractPhase::Trading);
    assert!(spot.spec.ledger.is_none());

    let xau = contracts
        .get("spot-xauusd")
        .expect("spot xauusd")
        .contract
        .clone();
    assert_eq!(xau.spec.product, LiveProduct::Spot);
    assert_eq!(xau.spec.terms.base, "XAU");
    assert_eq!(xau.spec.terms.quote, "USD");
    assert_eq!(xau.spec.feed.registration, "spot-xauusd");
    assert_eq!(xau.spec.feed.subject_prefix, "md.quickstart.xauusd");
    assert_eq!(xau.spec.feed.stream_base, 2001);
    assert_eq!(xau.status.phase, LiveContractPhase::Trading);
    assert!(xau.spec.ledger.is_none());

    let perp = contracts
        .get("perp-btcusdt-perp")
        .expect("perp btcusdt")
        .contract
        .clone();
    assert_eq!(perp.spec.product, LiveProduct::Perp);
    assert!(perp.spec.terms.max_leverage.is_some());
    assert!(perp.spec.ledger.is_none());
    assert_eq!(perp.spec.feed.registration, "perp-btcusdt-perp");
    assert_eq!(perp.spec.feed.subject_prefix, "md.quickstart.perp");

    let eth_perp = contracts
        .get("perp-ethusdt-perp")
        .expect("perp ethusdt")
        .contract
        .clone();
    assert_eq!(eth_perp.spec.product, LiveProduct::Perp);
    assert_eq!(eth_perp.spec.terms.base, "ETH");
    assert_eq!(eth_perp.spec.terms.quote, "USDT");
    assert_eq!(eth_perp.spec.feed.registration, "perp-ethusdt-perp");
    assert_eq!(eth_perp.spec.feed.subject_prefix, "md.quickstart.perp-eth");
    assert_eq!(eth_perp.spec.feed.stream_base, 2001);
    assert_eq!(eth_perp.status.phase, LiveContractPhase::Trading);

    for (name, service, contract, kind, alias, slot, expiry_ts, settlement_ts, base) in [
        (
            "delivery-btcusd-261225",
            "delivery-btc",
            1,
            "currentQuarter",
            "BTCUSD_QUARTER",
            0,
            1_798_185_600_000u64,
            1_798_185_605_000u64,
            "BTC",
        ),
        (
            "delivery-btcusd-270326",
            "delivery-btc",
            2,
            "nextQuarter",
            "BTCUSD_NEXT_QUARTER",
            1,
            1_806_048_000_000u64,
            1_806_048_005_000u64,
            "BTC",
        ),
        (
            "delivery-ethusd-261225",
            "delivery-eth",
            1,
            "currentQuarter",
            "ETHUSD_QUARTER",
            2,
            1_798_185_600_000u64,
            1_798_185_605_000u64,
            "ETH",
        ),
        (
            "delivery-ethusd-270326",
            "delivery-eth",
            2,
            "nextQuarter",
            "ETHUSD_NEXT_QUARTER",
            3,
            1_806_048_000_000u64,
            1_806_048_005_000u64,
            "ETH",
        ),
    ] {
        let delivery = contracts
            .get(name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .contract
            .clone();
        assert_eq!(delivery.spec.product, LiveProduct::Delivery);
        assert_eq!(delivery.spec.terms.base, base);
        assert_eq!(delivery.spec.terms.quote, "USD");
        assert_eq!(delivery.spec.terms.settlement.as_deref(), Some(base));
        assert_eq!(delivery.spec.terms.multiplier.as_deref(), Some("100"));
        assert_eq!(delivery.spec.terms.contract_type.as_deref(), Some(kind));
        assert_eq!(delivery.spec.terms.display_alias.as_deref(), Some(alias));
        assert_eq!(delivery.spec.terms.expiry_ts, Some(expiry_ts));
        assert_eq!(delivery.spec.terms.settlement_ts, Some(settlement_ts));
        assert_eq!(
            delivery.spec.terms.settlement_fee.as_deref(),
            Some("0.0005")
        );
        assert_eq!(delivery.spec.terms.funding_interval_ms, None);
        assert_eq!(
            delivery.spec.terms.fee_asset_policy.as_deref(),
            Some("base")
        );
        assert_eq!(delivery.spec.engine.packing, "supervisor");
        assert_eq!(delivery.spec.engine.members.len(), 3);
        assert_eq!(
            delivery.spec.feed.registration,
            format!("delivery-{}", name.trim_start_matches("delivery-"))
        );
        assert_eq!(
            delivery.spec.feed.subject_prefix,
            format!("md.quickstart.quick-delivery.{slot}")
        );
        assert_eq!(delivery.spec.feed.wire_version, 7);
        assert_eq!(delivery.spec.feed.stream_base, 2001 + slot * 10);
        let ledger = delivery.spec.ledger.as_ref().expect("delivery ledger");
        assert_eq!(ledger.kind, "delivery");
        assert_eq!(ledger.service, service);
        assert_eq!(ledger.contract, contract);
        assert_eq!(ledger.target, u64::from(contract));
        assert_eq!(
            delivery.spec.grouping.group,
            matchengine_k8s_control_plane::model::delivery_display_symbol(base, "USD", expiry_ts)
        );
        assert_eq!(delivery.status.phase, LiveContractPhase::Trading);
        assert!(delivery.status.ready);
        assert!(delivery.status.engine_ready);
        assert!(delivery.status.feed_ready);
        assert!(delivery.status.contract_applied);
    }

    // An unchanged projection writes nothing.
    let existing: BTreeMap<String, _> = contracts
        .iter()
        .map(|(name, update)| (name.clone(), update.contract.clone()))
        .collect();
    let unchanged = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &option_ledger,
        &BTreeMap::new(),
        &existing,
        now_ms + 1_000,
    );
    assert!(unchanged.is_empty(), "{} updates", unchanged.len());

    // `contract_hash` gates terms changes. A changed term patches the spec
    // with a new hash; a non-term placement change patches despite the same
    // terms hash.
    let mut terms_catalog = catalog.clone();
    terms_catalog
        .option_series
        .get_mut("qqq-261225-600-c")
        .expect("600 call series")
        .spec
        .strike = "601".to_string();
    let terms_changed = billboard::project(
        &terms_catalog,
        &observations,
        &market_data,
        &option_ledger,
        &BTreeMap::new(),
        &existing,
        now_ms + 500,
    );
    assert_eq!(1, terms_changed.len(), "{terms_changed:?}");
    assert_eq!(terms_changed[0].contract.name, "option-qqq-261225-600-c");
    assert!(terms_changed[0].spec_changed);
    assert_ne!(
        terms_changed[0].contract.spec.contract_hash,
        option.spec.contract_hash
    );

    let mut placement_catalog = catalog.clone();
    placement_catalog
        .shards
        .get_mut("quick-options-261225")
        .expect("options shard")
        .spec
        .replicas = 4;
    let placement_changed = billboard::project(
        &placement_catalog,
        &observations,
        &market_data,
        &option_ledger,
        &BTreeMap::new(),
        &existing,
        now_ms + 750,
    );
    let moved = placement_changed
        .iter()
        .find(|update| update.contract.name == "option-qqq-261225-600-c")
        .expect("engine member change patches the spec");
    assert!(moved.spec_changed);
    assert_eq!(
        moved.contract.spec.contract_hash, option.spec.contract_hash,
        "a placement-only change keeps the terms hash"
    );

    // A ledger phase change bumps only that contract's revision.
    let mut moved = option_ledger.clone();
    moved
        .get_mut("quick-options-ledger")
        .unwrap()
        .ledger_contracts
        .insert(1, "Settling".to_string());
    let changed = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &moved,
        &BTreeMap::new(),
        &existing,
        now_ms + 2_000,
    );
    assert_eq!(1, changed.len(), "{changed:?}");
    let change = &changed[0];
    assert_eq!(change.contract.name, "option-qqq-261225-600-c");
    assert_eq!(change.contract.status.phase, LiveContractPhase::Settling);
    assert_eq!(change.contract.status.revision, 2);
    assert!(!change.created);

    // The dynamic target files consume the LiveContract phase/chain revision
    // so BFF/dispatcher/ingestor reloads are revision-aware and hot-add a new
    // contract without a rollout.
    let objects = matchengine_k8s_control_plane::render::render_option_ledger_service_with_live(
        &catalog,
        "quick-options-ledger",
        None,
        &existing,
    )
    .unwrap();
    let targets = objects
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap"
                && object["metadata"]["name"] == "quick-options-ledger-targets"
        })
        .and_then(|object| object["data"]["targets.json"].as_str())
        .expect("options targets");
    let targets: Value = serde_json::from_str(targets).unwrap();
    assert_eq!(targets["catalogRevision"], 7);
    let groups = targets["groups"].as_array().expect("target groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["family"], "QQQ-261225");
    assert_eq!(groups[0]["chainRevision"], 7);
    assert_eq!(groups[0]["contracts"], 20);
    let contract = targets["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["contract"] == 1)
        .expect("contract 1 target");
    assert_eq!(contract["phase"], "trading");
    assert_eq!(contract["chainRevision"], 7);
    assert_eq!(contract["group"], "QQQ-261225");

    // A contract that is in the cell spec but not yet in the LiveContract
    // projection is still emitted with its binding fallback, so a newly
    // materialized strike hot-adds in the same reconcile that adds it.
    let objects = matchengine_k8s_control_plane::render::render_option_ledger_service_with_live(
        &catalog,
        "quick-options-ledger",
        None,
        &BTreeMap::new(),
    )
    .unwrap();
    let targets: Value = serde_json::from_str(
        objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == "quick-options-ledger-targets"
            })
            .and_then(|object| object["data"]["targets.json"].as_str())
            .expect("options targets"),
    )
    .unwrap();
    assert_eq!(targets["catalogRevision"], 7);
    assert_eq!(
        targets["targets"].as_array().unwrap().len(),
        catalog
            .option_ledger_services
            .get("quick-options-ledger")
            .unwrap()
            .spec
            .contracts
            .len()
    );
    let unprojected = targets["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["contract"] == 1)
        .expect("contract 1 target");
    assert!(unprojected.get("phase").is_none());
    assert!(unprojected.get("chainRevision").is_none());
    assert_eq!(unprojected["engineId"], contract["engineId"]);

    let objects = matchengine_k8s_control_plane::render::render_order_system_with_live(
        &catalog,
        "quick-orders",
        None,
        &existing,
    )
    .unwrap();
    let targets = objects
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap"
                && object["metadata"]["name"] == "quick-orders-options-targets"
        })
        .and_then(|object| object["data"]["options-targets.json"].as_str())
        .expect("order-system options targets");
    let targets: Value = serde_json::from_str(targets).unwrap();
    assert_eq!(targets["catalogRevision"], 7);
    let contract = targets["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["optionsContract"] == 1)
        .expect("contract 1 target");
    assert_eq!(contract["phase"], "trading");
    assert_eq!(contract["chainRevision"], 7);
    assert_eq!(contract["optionsExpiryTs"], 1_798_232_400_000u64);
    assert_eq!(contract["optionsStrike"], "600");
    assert_eq!(contract["optionsRight"], "call");

    let summary = matchengine_k8s_control_plane::render::order_system_options_discovery_summary(
        &catalog,
        catalog
            .order_systems
            .get("quick-orders")
            .expect("quick-orders"),
    )
    .expect("options discovery summary");
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0]["ledgerService"], "quick-options-ledger");
    assert_eq!(summary[0]["contractCount"], 20);
    assert_eq!(
        summary[0]["ledgerAddr"],
        "quick-options-ledger.match-quickstart.svc.cluster.local:7400"
    );
    assert_eq!(summary[0]["groups"][0]["underlying"], "QQQ");
    assert_eq!(summary[0]["groups"][0]["count"], 20);

    let members = contract["engineMembers"]
        .as_array()
        .expect("supervisor BFF target engineMembers");
    assert!(!members.is_empty());
    assert_eq!(members.len(), option.spec.engine.members.len());
    for (member, expected) in members.iter().zip(option.spec.engine.members.iter()) {
        assert_eq!(member["nodeId"].as_u64(), Some(expected.raft_id));
        assert_eq!(member["addr"].as_str(), Some(expected.http_addr.as_str()));
    }

    // Settlement is projected from the replicated ledger record, and a later
    // conflicting record never replaces it (#53d).
    let mut settled_ledger = option_ledger.clone();
    let settled_service = settled_ledger.get_mut("quick-options-ledger").unwrap();
    settled_service
        .ledger_contracts
        .insert(1, "Settled".to_string());
    settled_service.settlements.insert(
        1,
        LiveContractSettlement {
            price: "600.5".to_string(),
            ts_ms: 1_798_243_200_000,
            epoch: 1,
            sources: vec!["venue-a".to_string(), "venue-b".to_string()],
            quorum_bps: 50,
            evidence: "accepted=2;quorum_bps=50;ts=1798243200000;sources=venue-a|venue-b"
                .to_string(),
            ledger_seq: 77,
        },
    );
    let settled = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &settled_ledger,
        &BTreeMap::new(),
        &existing,
        now_ms + 3_000,
    );
    let settled = settled
        .into_iter()
        .find(|update| update.contract.name == "option-qqq-261225-600-c")
        .expect("settled contract update")
        .contract;
    let settlement = settled
        .status
        .settlement
        .as_ref()
        .expect("settlement block");
    assert_eq!(settlement.price, "600.5");
    assert_eq!(settlement.epoch, 1);
    assert_eq!(settlement.sources, vec!["venue-a", "venue-b"]);
    assert_eq!(settlement.quorum_bps, 50);
    assert_eq!(settlement.ledger_seq, 77);
    assert_eq!(settled.status.phase, LiveContractPhase::Settled);

    let mut settled_existing = existing.clone();
    settled_existing.insert(settled.name.clone(), settled.clone());
    let mut conflicting = settled_ledger.clone();
    conflicting
        .get_mut("quick-options-ledger")
        .unwrap()
        .settlements
        .get_mut(&1)
        .unwrap()
        .price = "999".to_string();
    let conflict = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &conflicting,
        &BTreeMap::new(),
        &settled_existing,
        now_ms + 4_000,
    );
    let conflict = conflict
        .into_iter()
        .find(|update| update.contract.name == "option-qqq-261225-600-c")
        .expect("conflict update")
        .contract;
    assert_eq!(
        conflict
            .status
            .settlement
            .as_ref()
            .expect("immutable settlement")
            .price,
        "600.5"
    );
    assert!(conflict.status.message.contains("settlement mismatch"));

    // Delisting adds an immutable tombstone with the configured retention.
    let mut delisted_ledger = settled_ledger.clone();
    delisted_ledger
        .get_mut("quick-options-ledger")
        .unwrap()
        .ledger_contracts
        .insert(1, "Delisted".to_string());
    let delisted_contract = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &delisted_ledger,
        &BTreeMap::new(),
        &settled_existing,
        now_ms + 5_000,
    )
    .into_iter()
    .find(|update| update.contract.name == "option-qqq-261225-600-c")
    .expect("delisted update")
    .contract;
    assert_eq!(delisted_contract.status.phase, LiveContractPhase::Delisted);
    let tombstone = delisted_contract
        .status
        .tombstone
        .as_ref()
        .expect("tombstone");
    assert!(tombstone.retention_until_ms > now_ms + 5_000);
    assert_eq!(tombstone.reason, "delisted");
    assert!(
        delisted_contract
            .status
            .settlement
            .as_ref()
            .is_some_and(|settlement| settlement.price == "600.5")
    );

    // A replay after a restart/re-list is stable: the tombstone and settlement
    // are preserved and no write is produced for the unchanged phase.
    let mut delisted_existing = settled_existing.clone();
    delisted_existing.insert(delisted_contract.name.clone(), delisted_contract.clone());
    let replay = billboard::project(
        &catalog,
        &observations,
        &market_data,
        &delisted_ledger,
        &BTreeMap::new(),
        &delisted_existing,
        now_ms + 6_000,
    );
    assert!(
        replay
            .iter()
            .all(|update| update.contract.name != delisted_contract.name),
        "unchanged tombstone/settlement must not rewrite: {replay:?}"
    );

    // #64d: the dynamic BFF options catalog stays ledger-aware. A calendar
    // Delisted date whose ledger contract is still Expired (ledger
    // `ExpiryHalt`) or Settling retains its target so historical positions,
    // orders and settlements resolve metadata; only a ledger `Delisted`
    // phase retires it.
    let dynamic_contracts =
        |cat: &Catalog,
         live: &BTreeMap<String, matchengine_k8s_control_plane::model::LiveContract>|
         -> Vec<Value> {
            render_order_system_with_live(cat, "quick-orders", None, live)
                .unwrap()
                .into_iter()
                .find(|object| {
                    object["kind"] == "ConfigMap"
                        && object["metadata"]["name"] == "quick-orders-options-targets"
                })
                .and_then(|object| {
                    object["data"]["options-targets.json"]
                        .as_str()
                        .map(str::to_owned)
                })
                .map(|body| {
                    let value: Value = serde_json::from_str(&body).unwrap();
                    value["targets"].as_array().unwrap().clone()
                })
                .expect("dynamic options targets")
        };
    for phase in [LiveContractPhase::Expired, LiveContractPhase::Settling] {
        let mut retaining = existing.clone();
        for live in retaining.values_mut() {
            if live.spec.product == LiveProduct::Option {
                live.status.phase = phase;
            }
        }
        let mut calendar_delisted = catalog.clone();
        for expiry in calendar_delisted.option_expiries.values_mut() {
            expiry.spec.open_ts = 1_000;
            expiry.spec.last_trade_ts = 2_000;
            expiry.spec.expiry_ts = 3_000;
            expiry.spec.settlement_ts = 4_000;
        }
        let rows = dynamic_contracts(&calendar_delisted, &retaining);
        let row = rows
            .iter()
            .find(|row| row["optionsContract"] == 1)
            .expect("historical contract target retained until ledger Delisted");
        assert_eq!(row["phase"], phase.as_str());
        assert_eq!(rows.len(), 20);
    }
    let delisted_rows = dynamic_contracts(&catalog, &delisted_existing);
    assert!(
        delisted_rows.iter().all(|row| row["optionsContract"] != 1),
        "ledger Delisted retires the dynamic target: {delisted_rows:?}"
    );
    assert_eq!(delisted_rows.len(), 19);
}

#[test]
fn quickstart_manager_persists_the_audit_log_on_a_pvc() {
    let docs = yaml_documents(include_str!("../deploy/quickstart/control-plane.yaml"));
    let pvc = docs
        .iter()
        .find(|doc| {
            doc["kind"] == "PersistentVolumeClaim"
                && doc["metadata"]["name"] == "quickstart-manager-audit"
        })
        .expect("quickstart-manager-audit PVC");
    assert_eq!(pvc["metadata"]["namespace"], "match-quickstart");
    assert_eq!(pvc["spec"]["storageClassName"], "local-path");
    let manager = docs
        .iter()
        .find(|doc| doc["kind"] == "Deployment" && doc["metadata"]["name"] == "quickstart-manager")
        .expect("quickstart-manager Deployment");
    let pod = &manager["spec"]["template"]["spec"];
    let container = &pod["containers"][0];
    let args: Vec<&str> = container["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let audit_flag = args
        .iter()
        .position(|arg| *arg == "--audit-log")
        .expect("--audit-log manager arg");
    assert_eq!(args.get(audit_flag + 1).copied(), Some("/data/audit.jsonl"));
    assert!(
        pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|volume| volume["name"] == "data"
                && volume["persistentVolumeClaim"]["claimName"] == "quickstart-manager-audit"),
        "{pod}"
    );
    assert!(
        container["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mount| mount["name"] == "data" && mount["mountPath"] == "/data")
    );

    let manager_base = yaml_documents(include_str!("../deploy/manager.yaml"));
    assert!(
        manager_base.iter().any(|doc| {
            doc["kind"] == "PersistentVolumeClaim"
                && doc["metadata"]["name"] == "match-manager-audit"
        }),
        "base manager deployment must persist its audit log"
    );
}
