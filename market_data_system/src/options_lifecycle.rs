//! Public `!optionSymbol` lifecycle projection.
//!
//! Discovery registrations carry an additive time-derived `phase`. This task
//! publishes a Binance-style `optionSymbol` frame when a contract enters or
//! leaves a phase, plus a full refresh every 30 s so a late subscriber sees
//! the current state. No ledger client or new pod is added.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::watch;
use tracing::info;

use crate::discovery::DiscoveryState;
use crate::feed::Registry;
use crate::feed::SymbolMap;
use crate::protocol;

const FULL_REFRESH: Duration = Duration::from_secs(30);

pub async fn run(
    symbols: SymbolMap,
    discovery: Option<Arc<DiscoveryState>>,
    registry: Arc<Mutex<Registry>>,
    mut stop: watch::Receiver<bool>,
) {
    let mut last: HashMap<String, String> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_full = None;
    info!("options lifecycle stream enabled on !optionSymbol");
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    return;
                }
            }
            _ = tick.tick() => {
                let full = last_full.is_none_or(|at: std::time::Instant| at.elapsed() >= FULL_REFRESH);
                let mut frames = Vec::new();
                let mut current = std::collections::HashSet::new();
                {
                    let map = symbols.read().expect("symbol map lock");
                    for (name, runtime) in map.iter() {
                        current.insert(name.clone());
                        // Discovery re-announces mutable phase/revision in the
                        // same generation; the runtime copy is the add-time
                        // snapshot. Prefer the live document so a ledger
                        // close-only/settling transition is published without
                        // a retire or feed restart (#53c).
                        let meta = discovery
                            .as_ref()
                            .and_then(|discovery| discovery.symbol_state(&runtime.spec.symbol))
                            .map(|(_, meta)| meta)
                            .or_else(|| runtime.registration.clone());
                        let Some(contract) = meta
                            .as_ref()
                            .and_then(|meta| meta.contract.as_ref())
                        else {
                            continue;
                        };
                        if contract.phase.trim().is_empty() {
                            continue;
                        }
                        let phase = contract.phase.to_ascii_lowercase();
                        if !full && last.get(name) == Some(&phase) {
                            continue;
                        }
                        last.insert(name.clone(), phase.clone());
                        frames.push((
                            runtime.spec.symbol.clone(),
                            phase,
                        ));
                    }
                }
                // Retired chains disappear from the live map; drop their last
                // published phase so steady-state state tracks live contracts
                // rather than every symbol seen since startup.
                last.retain(|name, _| current.contains(name));
                if frames.is_empty() {
                    continue;
                }
                let mut registry = registry.lock().expect("registry lock");
                for (symbol, phase) in frames {
                    let payload: Bytes = protocol::option_symbol_payload(
                        &symbol,
                        &phase,
                        now_ms(),
                    )
                    .into();
                    registry.publish("!optionSymbol", payload);
                }
                if full {
                    last_full = Some(std::time::Instant::now());
                }
            }
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SymbolSpec;
    use crate::discovery::ContractRegistration;
    use crate::discovery::FeedTransport;
    use crate::discovery::Product;
    use crate::discovery::RegistrationMeta;
    use crate::feed::SharedState;
    use crate::feed::SymbolRuntime;
    use std::collections::HashMap;
    use std::sync::RwLock;

    #[tokio::test]
    async fn publishes_option_symbol_phase_changes() {
        let symbols: SymbolMap = Arc::new(RwLock::new(HashMap::new()));
        let registry = Arc::new(Mutex::new(Registry::default()));
        let mut receiver = registry
            .lock()
            .unwrap()
            .try_subscribe("!optionSymbol", 16, 16)
            .unwrap();
        let (stop_tx, stop_rx) = watch::channel(false);
        symbols.write().unwrap().insert(
            "qqq-261211-630-c".to_string(),
            Arc::new(SymbolRuntime {
                spec: SymbolSpec {
                    symbol: "qqq-261211-630-c".to_string(),
                    symbol_id: 11,
                    base_asset: "QQQ".to_string(),
                    quote_asset: "USD".to_string(),
                },
                shared: Arc::new(Mutex::new(SharedState::default())),
                snapshot_requester: None,
                registration: Some(RegistrationMeta {
                    registration_id: "option-1-11".to_string(),
                    generation: 1,
                    cell: "test".to_string(),
                    family: "QQQ".to_string(),
                    product: Product::Option,
                    transport: FeedTransport::Nats,
                    target_id: Some("qqq-261211-630-c".to_string()),
                    contract_id: Some(11),
                    market_data_symbol: Some("qqq-261211-630-c".to_string()),
                    api_symbol: Some("QQQ-261211-630-C".to_string()),
                    price_decimals: Some(2),
                    price_tick: Some("0.01".to_string()),
                    quantity_decimals: Some(0),
                    quantity_step: Some("1".to_string()),
                    quote_decimals: Some(2),
                    contract: Some(ContractRegistration {
                        underlying: "QQQ".to_string(),
                        expiry_ts: 1_797_022_800_000,
                        strike: Some("630".to_string()),
                        right: Some("call".to_string()),
                        multiplier: Some("100".to_string()),
                        settlement_style: Some("cash".to_string()),
                        phase: "trading".to_string(),
                        chain_revision: 7,
                    }),
                    started_at_ms: 0,
                }),
                synthetic: false,
            }),
        );
        let task = tokio::spawn(run(symbols.clone(), None, registry.clone(), stop_rx));
        let payload = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
            .await
            .expect("lifecycle frame")
            .expect("payload");
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!("optionSymbol", value["e"]);
        assert_eq!("qqq-261211-630-c", value["s"]);
        assert_eq!("TRADING", value["ps"]);
        let _ = stop_tx.send(true);
        let _ = task.await;
    }
}
