//! Wire-format microbenchmark: postcard (ledger wire) vs JSON.
//!
//! Run with `cargo bench --bench wire` in `ledger/`.

use std::hint::black_box;
use std::time::Instant;

use prost::Message;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::Outcome;
use matchengine_ledger::Response;
use matchengine_ledger::types::OrderSide;
use matchengine_ledger::wire::BufferPool;
use matchengine_ledger::wire::Bytes;
use matchengine_ledger::wire::decode_command;
use matchengine_ledger::wire::encode_command;
use matchengine_ledger::wire::encode_command_pooled;
use matchengine_ledger::wire::encode_response_pooled;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;

const ITERS: u64 = 2_000_000;

fn main() {
    let command = LedgerCommand::Reserve {
        hold_id: 0x1234_5678_9abc_def0_1122_3344_5566_7788,
        user: 42,
        asset: 7,
        amount: Fixed::from_units(1_250),
    };
    let intent = LedgerCommand::PlaceIntent {
        order_id: 0x1234_5678_9abc_def0_1122_3344_5566_7788,
        client_key: 0x9999_8888_7777_6666_5555_4444_3333_2222,
        user: 42,
        target: 1,
        side: OrderSide::Buy,
        base_asset: 1,
        quote_asset: 7,
        price: Fixed::from_units(1_250),
        volume: Fixed::from_units(3),
        hold_id: 0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111,
        hold_asset: 7,
        hold_amount: Fixed::from_units(3_750),
        engine_order: {
            let mut order = Order::new(
                matchengine_raft::order_book::OrderSide::Buy,
                Fixed::from_units(1_250),
                Fixed::from_units(3),
                0,
            );
            order.symbol_id = 1;
            order
        },
    };
    let fill = LedgerCommand::SettleFill {
        event: (1, 1, 1_000_000, 0),
        taker_order: 0x1234_5678_9abc_def0_1122_3344_5566_7788,
        maker_order: 0x9999_8888_7777_6666_5555_4444_3333_2222,
        price: Fixed::from_units(1_250),
        volume: Fixed::from_units(3),
        notional: Fixed::from_units(3_750),
        taker_fee: Fixed::from_units(1),
        taker_fee_asset: 7,
        maker_fee: Fixed::ZERO,
        maker_fee_asset: 7,
    };
    let response = Response {
        seq: 1_000_000,
        outcome: Outcome::Applied {
            available: Fixed::from_units(8_750),
            held: Fixed::from_units(1_250),
        },
        records: Vec::new(),
        batch: Vec::new(),
    };

    let mut wire = Vec::with_capacity(64);
    encode_command(&command, &mut wire).unwrap();
    let json = serde_json::to_vec(&command).unwrap();

    println!(
        "command bytes: postcard={} json={} (json/postcard={:.2}x)",
        wire.len(),
        json.len(),
        json.len() as f64 / wire.len() as f64
    );
    bench("postcard encode", ITERS, || {
        encode_command(black_box(&command), &mut wire).unwrap();
        black_box(&wire);
    });
    bench("json encode", ITERS, || {
        let bytes = serde_json::to_vec(black_box(&command)).unwrap();
        black_box(&bytes);
    });
    bench("postcard decode", ITERS, || {
        let decoded = decode_command(black_box(&wire)).unwrap();
        black_box(decoded);
    });
    bench("json decode", ITERS, || {
        let decoded: LedgerCommand = serde_json::from_slice(black_box(&json)).unwrap();
        black_box(decoded);
    });

    for (name, command) in [("place-intent", &intent), ("settle-fill", &fill)] {
        let mut bytes = Vec::with_capacity(128);
        encode_command(command, &mut bytes).unwrap();
        let json = serde_json::to_vec(command).unwrap();
        println!(
            "{name} bytes: postcard={} json={} (json/postcard={:.2}x)",
            bytes.len(),
            json.len(),
            json.len() as f64 / bytes.len() as f64
        );
    }

    let mut legacy = Vec::with_capacity(64);
    bench("postcard encode (to_extend)", ITERS, || {
        encode_command_to_extend(black_box(&command), &mut legacy);
        black_box(&legacy);
    });
    bench("postcard encode fresh vec", ITERS, || {
        let mut fresh = Vec::with_capacity(64);
        encode_command(black_box(&command), &mut fresh).unwrap();
        black_box(fresh);
    });
    bench("postcard encode bytes from vec", ITERS, || {
        let mut fresh = Vec::with_capacity(64);
        encode_command(black_box(&command), &mut fresh).unwrap();
        let bytes = matchengine_ledger::wire::Bytes::from(fresh);
        black_box(&bytes);
    });
    let pool = BufferPool::default();
    bench("postcard encode pooled", ITERS, || {
        let bytes = encode_command_pooled(black_box(&command), &pool).unwrap();
        black_box(&bytes);
    });

    let mut wire_response = Vec::with_capacity(64);
    matchengine_ledger::wire::encode_response(&response, &mut wire_response).unwrap();
    let json_response = serde_json::to_vec(&response).unwrap();
    println!(
        "response bytes: postcard={} json={}",
        wire_response.len(),
        json_response.len()
    );
    bench("postcard response encode", ITERS, || {
        matchengine_ledger::wire::encode_response(black_box(&response), &mut wire_response)
            .unwrap();
        black_box(&wire_response);
    });
    let response_pool = BufferPool::default();
    bench("postcard response encode pooled", ITERS, || {
        let bytes = encode_response_pooled(black_box(&response), &response_pool).unwrap();
        black_box(&bytes);
    });
    bench("json response encode", ITERS, || {
        let bytes = serde_json::to_vec(black_box(&response)).unwrap();
        black_box(&bytes);
    });
    bench("postcard response decode", ITERS, || {
        let decoded = matchengine_ledger::wire::decode_response(black_box(&wire_response)).unwrap();
        black_box(decoded);
    });
    bench("json response decode", ITERS, || {
        let decoded: Response = serde_json::from_slice(black_box(&json_response)).unwrap();
        black_box(decoded);
    });

    // Zero-copy protobuf envelope check: the old `bytes = "vec"` generated
    // field copies the payload out of tonic's decode buffer; the current
    // `bytes = "bytes"` field slices the shared `Bytes` buffer.
    let vec_envelope = VecEnvelope {
        payload: wire.clone(),
    };
    let bytes_envelope = BytesEnvelope {
        payload: Bytes::from(wire.clone()),
    };
    let vec_frame = vec_envelope.encode_to_vec();
    let bytes_frame = bytes_envelope.encode_to_vec();
    assert_eq!(vec_frame, bytes_frame);
    let frame_bytes = Bytes::from(bytes_frame);
    println!("proto envelope bytes: {}", frame_bytes.len());
    bench("prost vec envelope encode", ITERS, || {
        let frame = black_box(&vec_envelope).encode_to_vec();
        black_box(frame);
    });
    bench("prost bytes envelope encode", ITERS, || {
        let frame = black_box(&bytes_envelope).encode_to_vec();
        black_box(frame);
    });
    bench("prost vec envelope decode", ITERS, || {
        let frame = black_box(vec_frame.as_slice());
        let mut slice = frame;
        let decoded = VecEnvelope::decode(&mut slice).unwrap();
        black_box(decoded);
    });
    bench("prost bytes envelope decode", ITERS, || {
        let frame = black_box(frame_bytes.clone());
        let decoded = BytesEnvelope::decode(frame).unwrap();
        black_box(decoded);
    });
}

#[derive(Clone, PartialEq, prost::Message)]
struct VecEnvelope {
    #[prost(bytes = "vec", tag = "1")]
    payload: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct BytesEnvelope {
    #[prost(bytes = "bytes", tag = "1")]
    payload: Bytes,
}

/// The pre-#41c encoder shape (`mem::take` + `postcard::to_extend`) kept as an
/// in-process A/B reference; both paths emit the same wire bytes.
fn encode_command_to_extend(command: &LedgerCommand, out: &mut Vec<u8>) {
    out.clear();
    out.push(matchengine_ledger::wire::WIRE_VERSION);
    let buffer = std::mem::take(out);
    let buffer = postcard::to_extend(command, buffer).unwrap();
    *out = buffer;
}

fn bench(name: &str, iters: u64, mut f: impl FnMut()) {
    // Warm up.
    for _ in 0..10_000 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let ns = elapsed.as_nanos() as f64 / iters as f64;
    println!("{name:28} {ns:8.1} ns/op");
}
