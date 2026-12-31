//! Binary wire encoding for the internal ledger RPC.
//!
//! The Raft log/snapshot and the internal gRPC payload use one compact
//! postcard encoding. The wire payload starts with a version byte so a future
//! format change is explicit; the rest is postcard. This avoids JSON and avoids
//! a second schema conversion on the hot path.

pub use matchengine_ledger_kit::wire::BufferPool;
pub use matchengine_ledger_kit::wire::Bytes;
use matchengine_ledger_kit::wire::WireCodec;

use crate::types::LedgerCommand;
use crate::types::LedgerResponse;

pub const WIRE_VERSION: u8 = 10;
pub type WireError = matchengine_ledger_kit::wire::WireError;

const CODEC: WireCodec<WIRE_VERSION> = WireCodec::new("ledger");

/// Encodes a command into a caller-owned buffer (reuse it across requests).
pub fn encode_command(command: &LedgerCommand, out: &mut Vec<u8>) -> Result<(), WireError> {
    CODEC.encode_value(command, out)
}

pub fn decode_command(bytes: &[u8]) -> Result<LedgerCommand, WireError> {
    CODEC.decode_value(bytes)
}

pub fn encode_response(response: &LedgerResponse, out: &mut Vec<u8>) -> Result<(), WireError> {
    CODEC.encode_value(response, out)
}

pub fn decode_response(bytes: &[u8]) -> Result<LedgerResponse, WireError> {
    CODEC.decode_value(bytes)
}

/// Generic helpers for the small API envelopes (integers, ids, batches).
pub fn encode_value<T: serde::Serialize>(value: &T, out: &mut Vec<u8>) -> Result<(), WireError> {
    CODEC.encode_value(value, out)
}

pub fn decode_value<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    CODEC.decode_value(bytes)
}

/// Pooled zero-copy variants used by the gRPC API and clients. The returned
/// `Bytes` recycles its allocation into `pool` when dropped.
pub fn encode_command_pooled(
    command: &LedgerCommand,
    pool: &BufferPool,
) -> Result<Bytes, WireError> {
    CODEC.encode_value_bytes(command, pool)
}

pub fn encode_response_pooled(
    response: &LedgerResponse,
    pool: &BufferPool,
) -> Result<Bytes, WireError> {
    CODEC.encode_value_bytes(response, pool)
}

pub fn encode_value_pooled<T: serde::Serialize>(
    value: &T,
    pool: &BufferPool,
) -> Result<Bytes, WireError> {
    CODEC.encode_value_bytes(value, pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LedgerCommand;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn command_round_trip_is_compact() {
        let command = LedgerCommand::Reserve {
            hold_id: 1,
            user: 7,
            asset: 1,
            amount: Fixed::from_units(400),
        };
        let mut bytes = Vec::new();
        encode_command(&command, &mut bytes).unwrap();
        // version + enum tag + u128 + u64 + u32 + i128
        assert!(bytes.len() <= 40, "encoded {} bytes", bytes.len());
        let decoded = decode_command(&bytes).unwrap();
        assert_eq!(command, decoded);
    }

    #[test]
    fn version_is_checked() {
        let command = LedgerCommand::Noop;
        let mut bytes = Vec::new();
        encode_command(&command, &mut bytes).unwrap();
        bytes[0] = 99;
        assert!(matches!(
            decode_command(&bytes),
            Err(WireError::UnsupportedVersion { version: 99, .. })
        ));
    }
}
