//! Validates the checked-in quickstart catalog without a cluster.
//!
//! The quickstart is a hand-written YAML profile; this test keeps it in sync
//! with the CRD model and the renderer. It catches a missing field, an
//! inconsistent port/target and an invalid ledger/worker combination before a
//! user ever runs `kubectl apply`.

use matchengine_k8s_control_plane::model::{
    Cell, LedgerService, MarketDataService, OptionExpiry, OptionLedgerService, OptionSeries,
    OptionUnderlying, OptionsRiskPolicy, OrderSystem, PerpLedgerService, SymbolDeployment,
    SymbolRoute, SymbolShard, TradingSymbol,
};
use matchengine_k8s_control_plane::render::{
    render_ledger_service, render_market_data_service, render_option_ledger_service,
    render_order_system, render_perp_ledger_service, render_shard,
};
use matchengine_k8s_control_plane::store::Catalog;
use matchengine_k8s_control_plane::validate::validate_catalog;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn catalog() -> Catalog {
    let text = include_str!("../deploy/quickstart/platform.yaml");
    let mut catalog = Catalog::default();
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
            "OptionUnderlying" => insert(&mut catalog.option_underlyings, model(&value)),
            "OptionExpiry" => insert(&mut catalog.option_expiries, model(&value)),
            "OptionSeries" => insert(&mut catalog.option_series, model(&value)),
            "OptionsRiskPolicy" => insert(&mut catalog.options_risk_policies, model(&value)),
            "OptionLedgerService" => insert(&mut catalog.option_ledger_services, model(&value)),
            "OrderSystem" => insert(&mut catalog.order_systems, model(&value)),
            _ => {}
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
    OptionUnderlying,
    OptionExpiry,
    OptionSeries,
    OptionsRiskPolicy,
    OptionLedgerService,
    OrderSystem,
);

#[test]
fn quickstart_catalog_is_valid_and_renders() {
    let catalog = catalog();
    let report = validate_catalog(&catalog);
    assert!(report.is_ok(), "catalog validation failed: {report:?}");

    let labels = catalog.symbol_labels();
    assert_eq!(labels.get("gbpusd"), Some(&"GBP-USD".to_string()));
    assert_eq!(
        labels.get("btcusdt-perp"),
        Some(&"BTC-USDT-PERP".to_string())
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

    let market_data = catalog
        .market_data_services
        .get("quickstart-marketdata")
        .expect("quickstart market data");
    let history = market_data.spec.history.as_ref().expect("history");
    assert!(!history.read_only);
    assert_eq!(history.database, "market_bars");
    assert_eq!(history.replica, 1);

    for name in ["quick-spot", "quick-perp", "quick-options-qqq-261225"] {
        let objects = render_shard(&catalog, name, &Default::default())
            .unwrap_or_else(|error| panic!("render {name}: {error:?}"));
        assert!(objects.iter().any(|object| object["kind"] == "StatefulSet"));
    }

    // The static chain keeps the workload names created before the shard was
    // renamed; recreating `quick-options-*` would reset every engine's log.
    let options = catalog
        .shards
        .get("quick-options-qqq-261225")
        .expect("static option shard");
    assert_eq!(options.workload_name(), "quick-options");
    let objects = render_shard(&catalog, "quick-options-qqq-261225", &Default::default()).unwrap();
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
            "quick-spot-ledger",
            render_ledger_service(&catalog, "quick-spot-ledger", None),
        ),
        (
            "quick-perp-ledger",
            render_perp_ledger_service(&catalog, "quick-perp-ledger", None),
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
        feed.contains("query1.finance.yahoo.com") && feed.contains("api.nasdaq.com"),
        "the index feed should use Yahoo with a Nasdaq fallback"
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
}

#[test]
fn quickstart_perp_mark_uses_external_venues() {
    let text = include_str!("../deploy/quickstart/platform.yaml");
    assert!(
        !text.contains("name: quick-perp-index"),
        "the simulated perp mark feed should be gone"
    );
    assert!(
        text.contains("--live") && text.contains("binance,bybit,gate"),
        "perp-mark must read live external venues"
    );
    assert!(
        !text.contains("--source-file") && !text.contains("--mock-index"),
        "a static or file-backed source would freeze the perpetual mark"
    );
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
