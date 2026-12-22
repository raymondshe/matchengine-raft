//! Shared market-data feed coordinates.
//!
//! One derivation feeds three consumers:
//!
//! - the engine publisher args/`processes.json` (where the engine publishes),
//! - the `LiveContract.feed` block (the billboard projection), and
//! - the `MarketDataRegistration` CR (what the market-data service subscribes
//!   to and what dynamic discovery validates).
//!
//! Keeping them in one place is the point of #53b: a registration whose
//! subject prefix or stream base disagrees with the engine publisher is worse
//! than no registration at all.

use crate::model::{
    LiveProduct, MarketDataFeedGroup, MarketDataService, MarketDataTransportMode, SymbolShard,
    dns_label,
};
use crate::store::Catalog;

/// Canonical NATS subject prefix and first stream id for one symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NatsFeed {
    pub prefix: String,
    pub stream_base: u16,
}

/// Effective feed coordinates for one engine publisher/symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolFeed {
    pub mode: MarketDataTransportMode,
    pub nats_url: Option<String>,
    pub subject_prefix: Option<String>,
    pub channel: Option<String>,
    pub stream_base: u16,
}

impl SymbolFeed {
    /// Registration/`LiveContract.feed` transport label (`nats` or `aeron`).
    pub fn transport_label(&self) -> &'static str {
        match self.mode {
            MarketDataTransportMode::Nats => "nats",
            MarketDataTransportMode::Multicast => "aeron",
            MarketDataTransportMode::Bridge => "bridge",
        }
    }
}

/// Per-slot NATS feed coordinates for a supervisor shard.
///
/// A supervisor shard hosts several single-symbol children; sharing one
/// prefix and stream base would make their depth/trade frames collide. The
/// shard prefix and stream base are treated as a base, and the contract slot
/// extends both. Dedicated shards keep the historic value.
pub fn supervisor_feed_prefix(shard: &SymbolShard, slot: u16) -> Option<String> {
    let prefix = shard
        .spec
        .market_data_nats_subject_prefix
        .as_deref()?
        .trim()
        .trim_end_matches('.');
    if shard.spec.packing.mode == crate::model::PackingMode::Supervisor {
        Some(format!("{prefix}.{slot}"))
    } else {
        Some(prefix.to_string())
    }
}

pub fn supervisor_stream_base(shard: &SymbolShard, slot: u16) -> u16 {
    let base = shard.spec.market_data_stream_base.unwrap_or(2001);
    if shard.spec.packing.mode == crate::model::PackingMode::Supervisor {
        base.saturating_add(slot.saturating_mul(10))
    } else {
        base
    }
}

/// Feed coordinates of the smallest active service that declares `symbol` in
/// a feed group. The smallest service wins (the same rank rule the engine
/// egress uses), so a shard-local fast service and a global terminal service
/// share one subject tree even when their local feed-group names differ.
pub fn declared_feed(catalog: &Catalog, cell: &str, symbol: &str) -> Option<SymbolFeed> {
    let mut best: Option<(usize, &MarketDataService, MarketDataFeedGroup)> = None;
    for service in catalog.market_data_services.values() {
        if service.spec.paused
            || service.spec.cell != cell
            || service.spec.transport.mode == MarketDataTransportMode::Bridge
        {
            continue;
        }
        // Only services that actively serve the symbol take part in the
        // canonical ranking; a stopped symbol leaves the feed entirely.
        let active = catalog.market_data_symbols(service);
        if !active.iter().any(|name| name == symbol) {
            continue;
        }
        let Some(group) = service
            .spec
            .effective_feed_groups()
            .into_iter()
            .find(|group| group.symbols.iter().any(|name| name == symbol))
        else {
            continue;
        };
        let replace = best.as_ref().is_none_or(|(rank, current, current_group)| {
            (active.len(), service.name.as_str(), group.name.as_str())
                < (*rank, current.name.as_str(), current_group.name.as_str())
        });
        if replace {
            best = Some((active.len(), service, group));
        }
    }
    let (_, service, group) = best?;
    let stream_base = service.spec.stream_base_for(symbol);
    match service.spec.transport.mode {
        MarketDataTransportMode::Nats => {
            let base = service
                .spec
                .transport
                .subject_prefix
                .trim()
                .trim_end_matches('.');
            let base = if base.is_empty() { "md" } else { base };
            Some(SymbolFeed {
                mode: MarketDataTransportMode::Nats,
                nats_url: service.spec.transport.nats_url.clone(),
                subject_prefix: Some(format!("{base}.{cell}.{}", group.name)),
                channel: None,
                stream_base,
            })
        }
        MarketDataTransportMode::Multicast => {
            let channel = group
                .channel
                .clone()
                .or_else(|| service.spec.transport.channel.clone())?;
            Some(SymbolFeed {
                mode: MarketDataTransportMode::Multicast,
                nats_url: None,
                subject_prefix: None,
                channel: Some(channel),
                stream_base,
            })
        }
        MarketDataTransportMode::Bridge => None,
    }
}

/// Canonical NATS prefix/stream base for a declared symbol (static service
/// compatibility path).
pub fn nats_feed(catalog: &Catalog, cell: &str, symbol: &str) -> Option<NatsFeed> {
    let feed = declared_feed(catalog, cell, symbol)?;
    (feed.mode == MarketDataTransportMode::Nats).then(|| NatsFeed {
        prefix: feed.subject_prefix.unwrap_or_default(),
        stream_base: feed.stream_base,
    })
}

/// The complete publisher derivation used by the engine renderer and the
/// billboard/registration projection.
///
/// 1. a declared feed group (smallest covering service),
/// 2. a shard-pinned NATS prefix (supervisor family shards),
/// 3. a discovery-only market-data service: one unique subject prefix per
///    symbol so two discovered spot/perp symbols never collide.
pub fn symbol_feed(
    catalog: &Catalog,
    shard: &SymbolShard,
    symbol: &str,
    slot: u16,
) -> Option<SymbolFeed> {
    if let Some(feed) = declared_feed(catalog, &shard.spec.cell, symbol) {
        return Some(feed);
    }
    if let (Some(url), Some(prefix)) = (
        shard.spec.market_data_nats_url.as_deref(),
        shard.spec.market_data_nats_subject_prefix.as_deref(),
    ) {
        let prefix = supervisor_feed_prefix(shard, slot)
            .unwrap_or_else(|| prefix.trim().trim_end_matches('.').to_string());
        if !prefix.is_empty() {
            return Some(SymbolFeed {
                mode: MarketDataTransportMode::Nats,
                nats_url: Some(url.to_string()),
                subject_prefix: Some(prefix),
                channel: None,
                stream_base: supervisor_stream_base(shard, slot),
            });
        }
    }
    let service = catalog
        .market_data_services
        .values()
        .filter(|service| {
            !service.spec.paused
                && service.spec.cell == shard.spec.cell
                && service.spec.discovery.k8s
                && service.spec.transport.mode == MarketDataTransportMode::Nats
                && service.spec.transport.nats_url.is_some()
        })
        .min_by_key(|service| service.name.as_str())?;
    Some(SymbolFeed {
        mode: MarketDataTransportMode::Nats,
        nats_url: service.spec.transport.nats_url.clone(),
        subject_prefix: Some(format!(
            "md.{}.{}.{}",
            shard.spec.cell,
            dns_label(&service.name),
            dns_label(symbol)
        )),
        channel: None,
        stream_base: service.spec.stream_base_for(symbol),
    })
}

/// Product classification shared by the billboard and registration renderers.
pub fn product_for_symbol(catalog: &Catalog, symbol: &str) -> LiveProduct {
    if catalog
        .option_series
        .values()
        .any(|series| series.spec.symbol == symbol)
    {
        return LiveProduct::Option;
    }
    if catalog
        .delivery_ledger_services
        .values()
        .flat_map(|service| service.spec.contracts.iter())
        .any(|contract| contract.symbol == symbol)
    {
        return LiveProduct::Delivery;
    }
    if catalog
        .perp_ledger_services
        .values()
        .flat_map(|service| service.spec.markets.iter())
        .any(|market| market.symbol == symbol)
    {
        return LiveProduct::Perp;
    }
    LiveProduct::Spot
}

/// Stable `MarketDataRegistration`/`LiveContract.feed.registration` name.
pub fn registration_name(product: LiveProduct, symbol: &str) -> String {
    dns_label(&format!("{}-{}", product.as_str(), symbol))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MarketDataService;
    use crate::store::demo_catalog;

    #[test]
    fn discovery_only_feed_is_unique_per_symbol() {
        let mut catalog = demo_catalog();
        let service: MarketDataService = serde_json::from_value(serde_json::json!({
            "name": "md",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-marketdata:test",
                "transport": { "mode": "nats", "natsUrl": "nats://nats:4222" },
                "discovery": { "k8s": true }
            }
        }))
        .unwrap();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let shard = catalog.shards.values().next().expect("demo shard");
        let spot = symbol_feed(&catalog, shard, "newspot", 0).expect("spot feed");
        let perp = symbol_feed(&catalog, shard, "newperp", 0).expect("perp feed");
        assert_eq!(spot.mode, MarketDataTransportMode::Nats);
        assert_eq!(spot.subject_prefix.as_deref(), Some("md.eu-1.md.newspot"));
        assert_eq!(perp.subject_prefix.as_deref(), Some("md.eu-1.md.newperp"));
        assert_ne!(spot.subject_prefix, perp.subject_prefix);
        assert_eq!(spot.stream_base, 2001);
    }

    #[test]
    fn registration_names_are_product_scoped() {
        assert_eq!(
            registration_name(LiveProduct::Spot, "gbpusd"),
            "spot-gbpusd"
        );
        assert_eq!(
            registration_name(LiveProduct::Perp, "btcusdt-perp"),
            "perp-btcusdt-perp"
        );
        assert_eq!(
            registration_name(LiveProduct::Delivery, "btcusd-261225"),
            "delivery-btcusd-261225"
        );
    }
}
