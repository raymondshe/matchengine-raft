//! User-range routing for sharded ledger clients in the BFF.
//!
//! Each product target can carry an explicit list of shard endpoints with
//! half-open `[fromUser, toUser)` ranges. The BFF resolves user-scoped calls
//! locally and scans shards only for order-id-only lookups.

use std::fmt;

use serde::Deserialize;
use serde::Deserializer;
use serde::de::Visitor;

use crate::state::ApiError;

/// One shard endpoint in a target route list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardEndpoint {
    pub addr: String,
    /// Optional projector stream override for history reads. Empty derives
    /// the stream from the first DNS label of `addr`.
    #[serde(default)]
    pub projection_stream: String,
    #[serde(default)]
    pub from_user: u64,
    #[serde(default, deserialize_with = "deserialize_optional_u64_flexible")]
    pub to_user: Option<u64>,
}

fn deserialize_optional_u64_flexible<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptionalU64Visitor;
    impl<'de> Visitor<'de> for OptionalU64Visitor {
        type Value = Option<u64>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an optional u64, decimal string or max")
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_some<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Option<u64>, D::Error> {
            deserialize_optional_u64_flexible(deserializer)
        }
        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Option<u64>, E> {
            Ok(Some(value))
        }
        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Option<u64>, E> {
            u64::try_from(value)
                .map(Some)
                .map_err(|_| E::custom("shard range bound must be non-negative"))
        }
        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Option<u64>, E> {
            let value = value.trim();
            if value.is_empty() || value.eq_ignore_ascii_case("max") || value == "*" {
                return Ok(None);
            }
            value
                .parse::<u64>()
                .map(Some)
                .map_err(|_| E::custom("shard range bound must be a decimal u64 or max"))
        }
        fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Option<u64>, E> {
            self.visit_str(&value)
        }
    }
    deserializer.deserialize_any(OptionalU64Visitor)
}

/// One connected shard client plus the user range it owns.
pub struct ShardRoute<C> {
    pub from_user: u64,
    pub to_user: Option<u64>,
    pub client: C,
}

impl<C> ShardRoute<C> {
    fn contains(&self, user: u64) -> bool {
        user >= self.from_user && self.to_user.is_none_or(|end| user < end)
    }
}

/// Ordered set of shard clients. The legacy single-shard path is a one-entry
/// route covering `[0, u64::MAX]`.
pub struct RoutedClient<C> {
    routes: Vec<ShardRoute<C>>,
}

impl<C> RoutedClient<C> {
    pub fn single(client: C) -> Self {
        Self {
            routes: vec![ShardRoute {
                from_user: 0,
                to_user: None,
                client,
            }],
        }
    }

    pub fn from_endpoints<F>(endpoints: &[ShardEndpoint], mut connect: F) -> Result<Self, ApiError>
    where
        F: FnMut(&str) -> Result<C, ApiError>,
    {
        if endpoints.is_empty() {
            return Err(ApiError::bad_request(
                "sharded ledger route list must not be empty",
            ));
        }
        let mut routes = Vec::with_capacity(endpoints.len());
        for endpoint in endpoints {
            let addr = endpoint.addr.trim();
            if addr.is_empty() {
                return Err(ApiError::bad_request(
                    "sharded ledger route has an empty address",
                ));
            }
            if endpoint
                .to_user
                .is_some_and(|end| end <= endpoint.from_user)
            {
                return Err(ApiError::bad_request(
                    "sharded ledger route has an empty or reversed range",
                ));
            }
            let client = connect(addr)?;
            routes.push(ShardRoute {
                from_user: endpoint.from_user,
                to_user: endpoint.to_user,
                client,
            });
        }
        Ok(Self { routes })
    }

    pub fn routes(&self) -> &[ShardRoute<C>] {
        &self.routes
    }

    pub fn primary(&self) -> &C {
        &self.routes[0].client
    }

    pub fn index_for_user(&self, user: u64) -> Result<usize, ApiError> {
        self.routes
            .iter()
            .position(|route| route.contains(user))
            .ok_or_else(|| {
                ApiError::bad_request(format!("no ledger shard is configured for user {user}"))
            })
    }

    pub fn for_user(&self, user: u64) -> Result<&C, ApiError> {
        self.index_for_user(user)
            .map(|index| &self.routes[index].client)
    }

    pub fn client_at(&self, index: usize) -> &C {
        &self.routes[index].client
    }
}
