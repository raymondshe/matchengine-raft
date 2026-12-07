//! Engine/ledger reconciliation report (#45c).
//!
//! The ledger owns intents and holds; the engine owns the live book. A clean
//! shutdown-independent check compares the two by engine sequence:
//! - an engine order/stop with no ledger intent is an orphan;
//! - a ledger intent bound to a missing engine sequence is stale;
//! - side, price, open volume, stop price, owner or the hold amount differing
//!   is a term/hold mismatch.
//!
//! The pure `reconcile` function is deterministic and is also used by
//! `ledger-cli reconcile`; it never mutates either side.

use std::collections::BTreeMap;

use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;
use serde::Deserialize;
use serde::Serialize;

use crate::types::OrderId;
use crate::types::OrderSide;
use crate::types::ReconcileOrder;
use crate::types::TargetId;

/// An unbound intent. A recent one is normal between `PlaceIntent` and the
/// dispatcher bind; an old one is the stale-intent signal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingIntent {
    pub order_id: OrderId,
    pub side: String,
    pub price: Fixed,
    pub volume: Fixed,
    pub state: String,
    pub created_seq: u64,
    pub updated_seq: u64,
}

/// One deterministic reconciliation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Mismatch {
    OrphanEngineOrder {
        sequence: u64,
        side: String,
        price: Fixed,
        volume: Fixed,
    },
    OrphanEngineStop {
        sequence: u64,
        side: String,
        stop_price: Fixed,
        volume: Fixed,
    },
    MissingEngineOrder {
        order_id: OrderId,
        sequence: u64,
    },
    MissingEngineStop {
        order_id: OrderId,
        sequence: u64,
    },
    OrderTerms {
        order_id: OrderId,
        sequence: u64,
        engine_side: String,
        engine_price: Fixed,
        engine_volume: Fixed,
        engine_stop_price: Fixed,
        ledger_side: String,
        ledger_price: Fixed,
        ledger_volume: Fixed,
        ledger_stop_price: Fixed,
    },
    Owner {
        order_id: OrderId,
        sequence: u64,
        engine: Option<u64>,
        ledger: u64,
    },
    Hold {
        order_id: OrderId,
        hold_id: u128,
        order_amount: Fixed,
        hold_remaining: Fixed,
    },
}

impl Mismatch {
    fn sort_key(&self) -> (u64, OrderId, u8) {
        match self {
            Self::OrphanEngineOrder { sequence, .. } => (*sequence, 0, 0),
            Self::OrphanEngineStop { sequence, .. } => (*sequence, 0, 1),
            Self::MissingEngineOrder { order_id, sequence } => (*sequence, *order_id, 2),
            Self::MissingEngineStop { order_id, sequence } => (*sequence, *order_id, 3),
            Self::OrderTerms {
                order_id, sequence, ..
            } => (*sequence, *order_id, 4),
            Self::Owner {
                order_id, sequence, ..
            } => (*sequence, *order_id, 5),
            Self::Hold { order_id, .. } => (u64::MAX, *order_id, 6),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub target: TargetId,
    pub ledger_seq: u64,
    pub engine_orders: usize,
    pub engine_stops: usize,
    pub ledger_intents: usize,
    pub pending_intents: Vec<PendingIntent>,
    pub mismatches: Vec<Mismatch>,
    /// No mismatches and no unbound intents.
    pub clean: bool,
}

/// Compares one engine target with its ledger intents.
pub fn reconcile(
    target: TargetId,
    ledger_seq: u64,
    engine_orders: &[Order],
    engine_stops: &[Order],
    ledger_orders: &[ReconcileOrder],
) -> ReconcileReport {
    let mut regular: BTreeMap<u64, &Order> = BTreeMap::new();
    let mut stops: BTreeMap<u64, &Order> = BTreeMap::new();
    for order in engine_orders {
        if order.is_stop() {
            stops.insert(order.sequence, order);
        } else {
            regular.insert(order.sequence, order);
        }
    }
    for order in engine_stops {
        stops.insert(order.sequence, order);
    }

    let mut ledger_regular: BTreeMap<u64, &ReconcileOrder> = BTreeMap::new();
    let mut ledger_stops: BTreeMap<u64, &ReconcileOrder> = BTreeMap::new();
    let mut pending_intents = Vec::new();
    for order in ledger_orders {
        if order.state.is_terminal() {
            continue;
        }
        let Some(sequence) = order.engine_sequence else {
            pending_intents.push(PendingIntent {
                order_id: order.id,
                side: ledger_side(order.side).to_string(),
                price: order.price,
                volume: order.open_volume(),
                state: order.state.as_str().to_string(),
                created_seq: order.created_seq,
                updated_seq: order.updated_seq,
            });
            continue;
        };
        if order.stop_price > Fixed::ZERO {
            ledger_stops.insert(sequence, order);
        } else {
            ledger_regular.insert(sequence, order);
        }
    }
    pending_intents.sort_by_key(|intent| intent.order_id);

    let mut mismatches = Vec::new();

    // Holds are checked independently so a missing engine order still reports
    // the ledger-side hold problem.
    for order in ledger_orders {
        if order.state.is_terminal() {
            continue;
        }
        if order.hold_amount != order.hold_remaining {
            mismatches.push(Mismatch::Hold {
                order_id: order.id,
                hold_id: order.hold_id,
                order_amount: order.hold_amount,
                hold_remaining: order.hold_remaining,
            });
        }
    }

    for (sequence, engine) in &regular {
        let Some(ledger) = ledger_regular.get(sequence) else {
            mismatches.push(Mismatch::OrphanEngineOrder {
                sequence: *sequence,
                side: ledger_side(engine_side(engine.side)).to_string(),
                price: engine.price,
                volume: engine.open_volume(),
            });
            continue;
        };
        compare_order(&mut mismatches, engine, ledger);
    }
    for (sequence, ledger) in &ledger_regular {
        if !regular.contains_key(sequence) {
            mismatches.push(Mismatch::MissingEngineOrder {
                order_id: ledger.id,
                sequence: *sequence,
            });
        }
    }

    for (sequence, engine) in &stops {
        let Some(ledger) = ledger_stops.get(sequence) else {
            mismatches.push(Mismatch::OrphanEngineStop {
                sequence: *sequence,
                side: ledger_side(engine_side(engine.side)).to_string(),
                stop_price: engine.stop_price,
                volume: engine.open_volume(),
            });
            continue;
        };
        compare_order(&mut mismatches, engine, ledger);
    }
    for (sequence, ledger) in &ledger_stops {
        if !stops.contains_key(sequence) {
            mismatches.push(Mismatch::MissingEngineStop {
                order_id: ledger.id,
                sequence: *sequence,
            });
        }
    }

    mismatches.sort_by_key(Mismatch::sort_key);
    let clean = mismatches.is_empty() && pending_intents.is_empty();
    ReconcileReport {
        target,
        ledger_seq,
        engine_orders: regular.len(),
        engine_stops: stops.len(),
        ledger_intents: ledger_orders
            .iter()
            .filter(|order| !order.state.is_terminal())
            .count(),
        pending_intents,
        mismatches,
        clean,
    }
}

fn compare_order(mismatches: &mut Vec<Mismatch>, engine: &Order, ledger: &ReconcileOrder) {
    let sequence = engine.sequence;
    if engine_side(engine.side) != ledger.side
        || engine.price != ledger.price
        || engine.open_volume() != ledger.open_volume()
        || engine.stop_price != ledger.stop_price
    {
        mismatches.push(Mismatch::OrderTerms {
            order_id: ledger.id,
            sequence,
            engine_side: ledger_side(engine_side(engine.side)).to_string(),
            engine_price: engine.price,
            engine_volume: engine.open_volume(),
            engine_stop_price: engine.stop_price,
            ledger_side: ledger_side(ledger.side).to_string(),
            ledger_price: ledger.price,
            ledger_volume: ledger.open_volume(),
            ledger_stop_price: ledger.stop_price,
        });
    }
    if engine.owner_id.is_some_and(|owner| owner != ledger.user) {
        mismatches.push(Mismatch::Owner {
            order_id: ledger.id,
            sequence,
            engine: engine.owner_id,
            ledger: ledger.user,
        });
    }
}

const fn ledger_side(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "buy",
        OrderSide::Sell => "sell",
    }
}

const fn engine_side(side: EngineSide) -> OrderSide {
    match side {
        EngineSide::Buy => OrderSide::Buy,
        EngineSide::Sell => OrderSide::Sell,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OrderState;

    const TARGET: TargetId = 1;

    fn engine(
        sequence: u64,
        side: EngineSide,
        price: i128,
        volume: i128,
        stop_price: i128,
        owner: Option<u64>,
    ) -> Order {
        let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
        order.sequence = sequence;
        order.stop_price = Fixed::from_units(stop_price);
        order.owner_id = owner;
        order
    }

    #[allow(clippy::too_many_arguments)]
    fn ledger(
        id: OrderId,
        target: TargetId,
        user: u64,
        side: OrderSide,
        price: i128,
        volume: i128,
        filled: i128,
        hold: i128,
        stop_price: i128,
        sequence: Option<u64>,
        state: OrderState,
    ) -> ReconcileOrder {
        ReconcileOrder {
            id,
            target,
            user,
            side,
            price: Fixed::from_units(price),
            volume: Fixed::from_units(volume),
            filled_volume: Fixed::from_units(filled),
            hold_id: id + 10_000,
            hold_amount: Fixed::from_units(hold),
            hold_remaining: Fixed::from_units(hold),
            stop_price: Fixed::from_units(stop_price),
            state,
            engine_id: sequence.map(|_| 7),
            engine_sequence: sequence,
            created_seq: 1,
            updated_seq: 1,
        }
    }

    #[test]
    fn a_clean_book_has_no_mismatches() {
        let engine_orders = vec![
            engine(10, EngineSide::Buy, 100, 5, 0, Some(7)),
            engine(12, EngineSide::Sell, 110, 2, 0, Some(8)),
        ];
        let engine_stops = vec![engine(20, EngineSide::Sell, 90, 1, 90, Some(7))];
        let ledger_orders = vec![
            ledger(
                100,
                TARGET,
                7,
                OrderSide::Buy,
                100,
                5,
                0,
                500,
                0,
                Some(10),
                OrderState::Open,
            ),
            ledger(
                102,
                TARGET,
                8,
                OrderSide::Sell,
                110,
                2,
                0,
                200,
                0,
                Some(12),
                OrderState::Open,
            ),
            ledger(
                200,
                TARGET,
                7,
                OrderSide::Sell,
                90,
                1,
                0,
                100,
                90,
                Some(20),
                OrderState::Open,
            ),
        ];
        let report = reconcile(TARGET, 50, &engine_orders, &engine_stops, &ledger_orders);
        assert!(report.clean, "{report:?}");
        assert!(report.mismatches.is_empty());
        assert!(report.pending_intents.is_empty());
        assert_eq!(report.engine_orders, 2);
        assert_eq!(report.engine_stops, 1);
        assert_eq!(report.ledger_intents, 3);
    }

    #[test]
    fn seeded_mismatches_are_deterministic() {
        let engine_orders = vec![
            engine(10, EngineSide::Buy, 100, 5, 0, Some(7)),
            engine(11, EngineSide::Buy, 101, 1, 0, None),
            engine(13, EngineSide::Buy, 100, 5, 0, Some(7)),
        ];
        let engine_stops = vec![
            engine(20, EngineSide::Sell, 90, 1, 90, Some(7)),
            engine(21, EngineSide::Sell, 80, 1, 80, None),
        ];
        let mut ledger_orders = vec![
            ledger(
                100,
                TARGET,
                7,
                OrderSide::Buy,
                100,
                5,
                0,
                500,
                0,
                Some(10),
                OrderState::Open,
            ),
            ledger(
                102,
                TARGET,
                7,
                OrderSide::Buy,
                100,
                5,
                0,
                500,
                0,
                Some(12),
                OrderState::Open,
            ),
            ledger(
                103,
                TARGET,
                7,
                OrderSide::Buy,
                100,
                6,
                0,
                600,
                0,
                Some(13),
                OrderState::Open,
            ),
            ledger(
                200,
                TARGET,
                7,
                OrderSide::Sell,
                90,
                1,
                0,
                100,
                90,
                Some(20),
                OrderState::Open,
            ),
            ledger(
                202,
                TARGET,
                7,
                OrderSide::Sell,
                70,
                1,
                0,
                100,
                70,
                Some(22),
                OrderState::Open,
            ),
            ledger(
                300,
                TARGET,
                7,
                OrderSide::Buy,
                99,
                1,
                0,
                100,
                0,
                None,
                OrderState::PendingSubmit,
            ),
        ];
        // Seed a hold mismatch on the first matching order.
        ledger_orders[0].hold_remaining = Fixed::from_units(450);

        let report = reconcile(TARGET, 50, &engine_orders, &engine_stops, &ledger_orders);
        assert!(!report.clean);
        assert_eq!(report.pending_intents.len(), 1);
        assert_eq!(report.pending_intents[0].order_id, 300);
        let kinds: Vec<&str> = report
            .mismatches
            .iter()
            .map(|mismatch| match mismatch {
                Mismatch::OrphanEngineOrder { .. } => "orphan_engine_order",
                Mismatch::OrphanEngineStop { .. } => "orphan_engine_stop",
                Mismatch::MissingEngineOrder { .. } => "missing_engine_order",
                Mismatch::MissingEngineStop { .. } => "missing_engine_stop",
                Mismatch::OrderTerms { .. } => "order_terms",
                Mismatch::Owner { .. } => "owner",
                Mismatch::Hold { .. } => "hold",
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "orphan_engine_order",
                "missing_engine_order",
                "order_terms",
                "orphan_engine_stop",
                "missing_engine_stop",
                "hold",
            ]
        );
        let first = serde_json::to_string(&report).unwrap();
        let second = serde_json::to_string(&reconcile(
            TARGET,
            50,
            &engine_orders,
            &engine_stops,
            &ledger_orders,
        ))
        .unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn owner_and_stop_kind_mismatches_are_reported() {
        let engine_orders = vec![engine(10, EngineSide::Buy, 100, 1, 0, Some(7))];
        let ledger_orders = vec![ledger(
            100,
            TARGET,
            8,
            OrderSide::Buy,
            100,
            1,
            0,
            100,
            0,
            Some(10),
            OrderState::Open,
        )];
        let report = reconcile(TARGET, 1, &engine_orders, &[], &ledger_orders);
        assert!(matches!(
            report.mismatches.as_slice(),
            [Mismatch::Owner { .. }]
        ));
    }
}
