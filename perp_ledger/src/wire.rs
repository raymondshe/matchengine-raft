//! Versioned postcard wire encoding for the perp-ledger ledger gRPC payloads.
//!
//! The perp ledger is its own schema. Wire v8 is intentionally
//! not interchangeable with the other ledger versions; the services roll
//! independently.

pub use matchengine_ledger_kit::wire::BufferPool;
pub use matchengine_ledger_kit::wire::Bytes;
use matchengine_ledger_kit::wire::WireCodec;

use crate::types::PerpCommand;
use crate::types::PerpResponse;

pub const WIRE_VERSION: u8 = 8;
pub type WireError = matchengine_ledger_kit::wire::WireError;

const CODEC: WireCodec<WIRE_VERSION> = WireCodec::new("perp-ledger");

pub fn encode_command(command: &PerpCommand, out: &mut Vec<u8>) -> Result<(), WireError> {
    CODEC.encode_value(command, out)
}

pub fn decode_command(bytes: &[u8]) -> Result<PerpCommand, WireError> {
    CODEC.decode_value(bytes)
}

pub fn encode_response(response: &PerpResponse, out: &mut Vec<u8>) -> Result<(), WireError> {
    CODEC.encode_value(response, out)
}

pub fn decode_response(bytes: &[u8]) -> Result<PerpResponse, WireError> {
    CODEC.decode_value(bytes)
}

pub fn encode_value<T: serde::Serialize>(value: &T, out: &mut Vec<u8>) -> Result<(), WireError> {
    CODEC.encode_value(value, out)
}

pub fn decode_value<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    CODEC.decode_value(bytes)
}

/// Pooled zero-copy variants used by the gRPC API and clients. The returned
/// `Bytes` recycles its allocation into `pool` when dropped.
pub fn encode_command_pooled(command: &PerpCommand, pool: &BufferPool) -> Result<Bytes, WireError> {
    CODEC.encode_value_bytes(command, pool)
}

pub fn encode_response_pooled(
    response: &PerpResponse,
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
    use crate::types::PerpCommand;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn command_round_trip_is_compact() {
        let command = PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 1,
            amount: Fixed::from_units(400),
        };
        let mut bytes = Vec::new();
        encode_command(&command, &mut bytes).unwrap();
        let decoded = decode_command(&bytes).unwrap();
        assert_eq!(command, decoded);
    }

    #[test]
    fn version_is_checked() {
        let command = PerpCommand::Noop;
        let mut bytes = Vec::new();
        encode_command(&command, &mut bytes).unwrap();
        bytes[0] = 99;
        assert!(matches!(
            decode_command(&bytes),
            Err(WireError::UnsupportedVersion { version: 99, .. })
        ));
    }
}
