//! Spot-ledger adapter for the shared collateral-bridge worker.
//!
//! The bridge worker itself lives in `matchengine-ledger-kit`; this module
//! supplies the spot ledger's `Deposit`/`BridgeWithdraw` mapping so the perpetual
//! and options bridge workers share one implementation.

use anyhow::Context;
use async_trait::async_trait;
use matchengine_ledger_kit::bridge::BridgeAmount;
use matchengine_ledger_kit::bridge::BridgeSpotAccount;
use matchengine_ledger_kit::bridge::SpotBridgeClient;
use matchengine_ledger_kit::bridge::SpotMoveOutcome;
use matchengine_raft::order_book::Fixed;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;

#[async_trait]
impl SpotBridgeClient<Fixed> for LedgerClient {
    type Error = ClientError;

    async fn connect_spot(addr: &str) -> anyhow::Result<Self> {
        // Build the channel lazily: a ledger rollout can temporarily make the
        // spot ledger unreachable at process startup. The bridge loop retries
        // reads/writes with backoff once the service is back.
        LedgerClient::connect_lazy_uri(addr).with_context(|| format!("connect spot ledger {addr}"))
    }

    async fn spot_account(
        &mut self,
        user: u64,
        asset: u32,
    ) -> Result<BridgeSpotAccount<Fixed>, ClientError> {
        let account = LedgerClient::account(self, user, asset).await?;
        Ok(BridgeSpotAccount {
            available: account.available,
            held: account.held,
        })
    }

    async fn spot_move(
        &mut self,
        user: u64,
        asset: u32,
        amount: Fixed,
        deposit: bool,
        external_ref: u128,
    ) -> Result<SpotMoveOutcome, ClientError> {
        submit_spot_move(self, user, asset, amount, deposit, external_ref).await
    }
}

async fn submit_spot_move(
    client: &mut LedgerClient,
    user: u64,
    asset: u32,
    amount: Fixed,
    deposit: bool,
    external_ref: u128,
) -> Result<SpotMoveOutcome, ClientError> {
    let command = if deposit {
        LedgerCommand::Deposit {
            user,
            asset,
            amount,
            external_ref,
        }
    } else {
        LedgerCommand::BridgeWithdraw {
            user,
            asset,
            amount,
            external_ref,
        }
    };
    let response = LedgerClient::submit(client, &command).await?;
    Ok(match response.outcome {
        LedgerOutcome::Applied { .. } => SpotMoveOutcome::Applied,
        LedgerOutcome::Rejected {
            code: LedgerErrorCode::DuplicateExternalRef,
        } if deposit => SpotMoveOutcome::Duplicate,
        LedgerOutcome::Rejected {
            code: LedgerErrorCode::DuplicateExternalRef,
        } => SpotMoveOutcome::UnresolvedDebit,
        LedgerOutcome::Rejected { code } => SpotMoveOutcome::Rejected {
            code: code.as_str().to_string(),
        },
        other => SpotMoveOutcome::Unexpected {
            debug: format!("{other:?}"),
        },
    })
}

/// Spot-ledger bridge client routed across user-range shards.
///
/// The route specification is `from:to=addr` entries joined by `;`; an empty
/// or `max` `to` is unbounded. A plain address (no `;`/`=`) keeps the legacy
/// single-shard route `[0, max)`.
pub struct RoutedLedgerClient {
    routes: Vec<(u64, Option<u64>, LedgerClient)>,
}

impl RoutedLedgerClient {
    pub fn parse_routes(spec: &str) -> anyhow::Result<Vec<(u64, Option<u64>, String)>> {
        let spec = spec.trim();
        if spec.is_empty() {
            anyhow::bail!("spot route list is empty");
        }
        if !spec.contains(';') && !spec.contains('=') {
            return Ok(vec![(0, None, spec.to_string())]);
        }
        let mut routes = Vec::new();
        for entry in spec
            .split(';')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
        {
            let (range, addr) = entry
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("spot route {entry:?} must be from:to=addr"))?;
            let addr = addr.trim();
            if addr.is_empty() {
                anyhow::bail!("spot route {entry:?} has an empty address");
            }
            let (from, to) = range
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("spot route {entry:?} must be from:to=addr"))?;
            let from = from
                .trim()
                .parse::<u64>()
                .map_err(|error| anyhow::anyhow!("invalid route start in {entry:?}: {error}"))?;
            let to = to.trim();
            let to =
                if to.is_empty() || to.eq_ignore_ascii_case("max") || to == "*" {
                    None
                } else {
                    Some(to.parse::<u64>().map_err(|error| {
                        anyhow::anyhow!("invalid route end in {entry:?}: {error}")
                    })?)
                };
            if to.is_some_and(|end| end <= from) {
                anyhow::bail!("spot route {entry:?} is empty or reversed");
            }
            routes.push((from, to, addr.to_string()));
        }
        if routes.is_empty() {
            anyhow::bail!("spot route list is empty");
        }
        Ok(routes)
    }

    pub async fn connect_routes(routes: &[(u64, Option<u64>, String)]) -> anyhow::Result<Self> {
        let mut connected = Vec::with_capacity(routes.len());
        for (from, to, addr) in routes {
            let client = LedgerClient::connect_lazy_uri(addr)
                .with_context(|| format!("connect spot ledger {addr} for range {from}:{to:?}"))?;
            connected.push((*from, *to, client));
        }
        Ok(Self { routes: connected })
    }

    fn route_index(&self, user: u64) -> Result<usize, ClientError> {
        self.routes
            .iter()
            .position(|(from, to, _)| user >= *from && to.is_none_or(|end| user < end))
            .ok_or_else(|| ClientError::Transport(format!("no spot ledger route owns user {user}")))
    }
}

#[async_trait]
impl SpotBridgeClient<Fixed> for RoutedLedgerClient {
    type Error = ClientError;

    async fn connect_spot(addr: &str) -> anyhow::Result<Self> {
        let routes = Self::parse_routes(addr)?;
        Self::connect_routes(&routes).await
    }

    async fn spot_account(
        &mut self,
        user: u64,
        asset: u32,
    ) -> Result<BridgeSpotAccount<Fixed>, ClientError> {
        let index = self.route_index(user)?;
        let account = LedgerClient::account(&mut self.routes[index].2, user, asset).await?;
        Ok(BridgeSpotAccount {
            available: account.available,
            held: account.held,
        })
    }

    async fn spot_move(
        &mut self,
        user: u64,
        asset: u32,
        amount: Fixed,
        deposit: bool,
        external_ref: u128,
    ) -> Result<SpotMoveOutcome, ClientError> {
        let index = self.route_index(user)?;
        submit_spot_move(
            &mut self.routes[index].2,
            user,
            asset,
            amount,
            deposit,
            external_ref,
        )
        .await
    }
}

// Keep the trait bound checked even if the blanket `BridgeAmount` impl changes.
const _: fn() = || {
    fn assert_bridge_amount<T: BridgeAmount>() {}
    assert_bridge_amount::<Fixed>();
};
