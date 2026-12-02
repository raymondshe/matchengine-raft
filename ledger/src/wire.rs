//! Binary wire encoding for the internal ledger RPC.
//!
//! The Raft log/snapshot and the internal gRPC payload use one compact
//! postcard encoding. The wire payload starts with a version byte so a future
//! format change is explicit; the rest is postcard. This avoids JSON and avoids
//! a second schema conversion on the hot path.

use postcard::Error as PostcardError;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::types::LedgerCommand;
use crate::types::LedgerResponse;

pub const WIRE_VERSION: u8 = 4;

#[derive(Debug)]
pub enum WireError {
    UnsupportedVersion(u8),
    Decode(PostcardError),
    Encode(PostcardError),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported ledger wire version {version}")
            }
            Self::Decode(error) => write!(f, "ledger wire decode: {error}"),
            Self::Encode(error) => write!(f, "ledger wire encode: {error}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Encodes a command into a caller-owned buffer (reuse it across requests).
pub fn encode_command(command: &LedgerCommand, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_with_version(command, out)
}

pub fn decode_command(bytes: &[u8]) -> Result<LedgerCommand, WireError> {
    check_version(bytes)?;
    postcard::from_bytes(&bytes[1..]).map_err(WireError::Decode)
}

pub fn encode_response(response: &LedgerResponse, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_with_version(response, out)
}

pub fn decode_response(bytes: &[u8]) -> Result<LedgerResponse, WireError> {
    check_version(bytes)?;
    postcard::from_bytes(&bytes[1..]).map_err(WireError::Decode)
}

fn check_version(bytes: &[u8]) -> Result<(), WireError> {
    match bytes.first().copied() {
        Some(WIRE_VERSION) => Ok(()),
        Some(version) => Err(WireError::UnsupportedVersion(version)),
        None => Err(WireError::Decode(PostcardError::DeserializeUnexpectedEnd)),
    }
}

/// Generic helpers for the small API envelopes (integers, ids, batches).
pub fn encode_value<T: Serialize>(value: &T, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_with_version(value, out)
}

/// Appends a version byte then postcard-encodes `value` into the caller's
/// buffer. The Vec is moved in and out so its capacity is reused without a
/// per-call allocation.
fn encode_with_version<T: Serialize>(value: &T, out: &mut Vec<u8>) -> Result<(), WireError> {
    out.clear();
    out.push(WIRE_VERSION);
    let buffer = std::mem::take(out);
    let buffer = postcard::to_extend(value, buffer).map_err(WireError::Encode)?;
    *out = buffer;
    Ok(())
}

pub fn decode_value<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    check_version(bytes)?;
    postcard::from_bytes(&bytes[1..]).map_err(WireError::Decode)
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
            Err(WireError::UnsupportedVersion(99))
        ));
    }
}
