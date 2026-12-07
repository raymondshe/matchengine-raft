//! Versioned postcard wire encoding for the perp-ledger gRPC payloads.
//!
//! The perp ledger is its own schema. Perp wire/snapshot v8 is intentionally
//! not interchangeable with the spot ledger's versions; the two services roll
//! independently.

use postcard::Error as PostcardError;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::types::PerpCommand;
use crate::types::PerpResponse;

pub const WIRE_VERSION: u8 = 8;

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
                write!(f, "unsupported perp-ledger wire version {version}")
            }
            Self::Decode(error) => write!(f, "perp-ledger wire decode: {error}"),
            Self::Encode(error) => write!(f, "perp-ledger wire encode: {error}"),
        }
    }
}

impl std::error::Error for WireError {}

pub fn encode_command(command: &PerpCommand, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_with_version(command, out)
}

pub fn decode_command(bytes: &[u8]) -> Result<PerpCommand, WireError> {
    check_version(bytes)?;
    postcard::from_bytes(&bytes[1..]).map_err(WireError::Decode)
}

pub fn encode_response(response: &PerpResponse, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_with_version(response, out)
}

pub fn decode_response(bytes: &[u8]) -> Result<PerpResponse, WireError> {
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

pub fn encode_value<T: Serialize>(value: &T, out: &mut Vec<u8>) -> Result<(), WireError> {
    encode_with_version(value, out)
}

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
            Err(WireError::UnsupportedVersion(99))
        ));
    }
}
