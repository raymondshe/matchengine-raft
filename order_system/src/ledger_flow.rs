//! Ledger-backed order enforcement for the spot order desk.
//!
//! When a target has a ledger address, the BFF reserves funds and creates the
//! durable order intent before it calls the engine. The engine call is the
//! idempotent saga step; a fill/lifecycle event page is applied to the ledger
//! immediately after the write response, and the ledger settlement ingestor is
//! the recovery path if the BFF dies between the two calls.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use actix_web::http::StatusCode;
use serde::Serialize;

use matchengine_ledger::client::ClientError as LedgerClientError;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::client::LedgerReadMode;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::LedgerErrorCode;
use matchengine_ledger::types::LedgerOutcome;
use matchengine_ledger::types::OrderIntent;
use matchengine_ledger::types::OrderSide as LedgerSide;
use matchengine_ledger::types::OrderState;
use matchengine_ledger::types::OrderView;
use matchengine_ledger::types::OutboxKind;
use matchengine_ledger::types::OutboxState;
use matchengine_ledger::types::TargetStatus;
use matchengine_ledger::types::WaitOrder;
use matchengine_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::VolumeUnit;
use matchengine_service::Hop;
use matchengine_service::LatencyMetrics;

use crate::freeze::OrderEconomics;
use crate::freeze::Product;
use crate::routing::RoutedClient;
use crate::routing::ShardEndpoint;
use crate::state::ApiError;

/// Reject a base-volume spot order that cannot pass the engine's precision
/// rules before it reserves funds or creates a durable intent.
///
/// The engine rejects a volume that is not an exact multiple of `base_lot`, or
/// a price outside `price_tick`, as `invalid_order`. The BFF used to return a
/// `202` and only discover the rejection after the dispatcher submitted the
/// order, which left the user with a terminal intent and no reason.
pub(crate) fn validate_spot_order_terms(
    symbol: &SymbolConfig,
    price: Fixed,
    volume: Fixed,
) -> Result<(), ApiError> {
    if volume <= Fixed::ZERO {
        return Err(ApiError::bad_request("spot volume must be positive"));
    }
    if volume < symbol.base_lot {
        return Err(ApiError::bad_request(format!(
            "spot volume {} is below the {} minimum quantity step",
            volume, symbol.base_lot
        )));
    }
    if !volume.is_multiple_of(symbol.base_lot) {
        return Err(ApiError::bad_request(format!(
            "spot volume {} must be a multiple of the {} quantity step",
            volume, symbol.base_lot
        )));
    }
    if price > Fixed::ZERO && !price.is_multiple_of(symbol.price_tick) {
        return Err(ApiError::bad_request(format!(
            "spot price {} must be a multiple of the {} price tick",
            price, symbol.price_tick
        )));
    }
    Ok(())
}

pub struct LedgerEnforcement {
    clients: RoutedClient<LedgerClient>,
    target: u64,
    engine_id: u64,
    next_id: AtomicU64,
    id_lock: Mutex<u128>,
    order_shards: Mutex<HashMap<u128, usize>>,
    latency: Option<Arc<LatencyMetrics>>,
}

type SpotSubmitWaitItem = (usize, u128, Instant, Option<OrderView>);
type SpotSubmitWaitGroups = BTreeMap<usize, Vec<SpotSubmitWaitItem>>;

pub struct LedgerIntent {
    pub order_id: u128,
    /// State returned by the idempotent `PlaceIntent`. A retry with the same
    /// client key returns the existing intent instead of creating a second one.
    pub state: OrderState,
}

/// A user's ledger balance for one asset, shaped like Binance's account
/// balance row: `asset`, `free` (ledger available) and `locked` (ledger held).
/// `Fixed` serializes as an exact decimal string, so the terminal never rounds
/// a balance through an `f64`.
#[derive(Clone, Debug, Serialize)]
pub struct AssetBalance {
    pub asset: String,
    pub free: Fixed,
    pub locked: Fixed,
}

impl LedgerEnforcement {
    /// Creates a lazy gRPC client. No connection is opened until the first RPC.
    /// The address is `host:port` (including Kubernetes service DNS) or an
    /// `http://` URI.
    pub fn new(addr: &str, target: u64, engine_id: u64) -> Result<Self, ApiError> {
        let client = crate::grpc_runtime::enter(|| LedgerClient::connect_lazy_uri(addr))
            .map_err(|error| ApiError::decode(format!("ledger client: {error}")))?
            .with_read_mode(LedgerReadMode::PreferFollower);
        Ok(Self::with_clients(
            RoutedClient::single(client),
            target,
            engine_id,
        ))
    }

    pub fn new_routed(
        shards: &[ShardEndpoint],
        target: u64,
        engine_id: u64,
    ) -> Result<Self, ApiError> {
        let clients = RoutedClient::from_endpoints(shards, |addr| {
            Ok(
                crate::grpc_runtime::enter(|| LedgerClient::connect_lazy_uri(addr))
                    .map_err(|error| ApiError::decode(format!("ledger client: {error}")))?
                    .with_read_mode(LedgerReadMode::PreferFollower),
            )
        })?;
        Ok(Self::with_clients(clients, target, engine_id))
    }

    fn with_clients(clients: RoutedClient<LedgerClient>, target: u64, engine_id: u64) -> Self {
        Self {
            clients,
            target,
            engine_id,
            next_id: AtomicU64::new(1),
            id_lock: Mutex::new(0),
            order_shards: Mutex::new(HashMap::new()),
            latency: None,
        }
    }

    /// Records BFF ledger command and outbox-wait latency into shared histograms.
    pub fn with_latency(mut self, latency: Arc<LatencyMetrics>) -> Self {
        self.latency = Some(latency);
        self
    }

    fn remember_order(&self, order_id: u128, index: usize) {
        let mut cache = self
            .order_shards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.len() >= 16_384 {
            cache.clear();
        }
        cache.insert(order_id, index);
    }

    fn forget_order(&self, order_id: u128) {
        self.order_shards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&order_id);
    }

    fn cached_order_shard(&self, order_id: u128) -> Option<usize> {
        self.order_shards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&order_id)
            .copied()
    }

    /// Shard for an event-driven wait. Intents created or resolved on this BFF
    /// are already cached; only an unknown id pays the locate read. The
    /// ledger-side wait validates the intent and its predicate.
    async fn wait_order_shard(&self, order_id: u128) -> Result<usize, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            return Ok(index);
        }
        self.order_shard_or_primary(order_id).await
    }

    async fn locate_order(&self, order_id: u128) -> Result<Option<(usize, OrderView)>, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            let view = self
                .clients
                .client_at(index)
                .order_shared_leader(order_id)
                .await
                .map_err(ledger_client_error)?;
            if let Some(view) = view.filter(|view| view.order.target == self.target) {
                return Ok(Some((index, view)));
            }
            self.forget_order(order_id);
        }
        for (index, route) in self.clients.routes().iter().enumerate() {
            if self.cached_order_shard(order_id) == Some(index) {
                continue;
            }
            if let Some(view) = route
                .client
                .order_shared_leader(order_id)
                .await
                .map_err(ledger_client_error)?
                .filter(|view| view.order.target == self.target)
            {
                self.remember_order(order_id, index);
                return Ok(Some((index, view)));
            }
        }
        Ok(None)
    }

    async fn order_shard_or_primary(&self, order_id: u128) -> Result<usize, ApiError> {
        if let Some(index) = self.cached_order_shard(order_id) {
            return Ok(index);
        }
        Ok(self
            .locate_order(order_id)
            .await?
            .map_or(0, |(index, _)| index))
    }

    async fn submit_on(
        &self,
        index: usize,
        command: LedgerCommand,
    ) -> Result<matchengine_ledger::types::LedgerResponse, ApiError> {
        let started = self.latency.as_ref().map(|_| Instant::now());
        let result = self.clients.client_at(index).submit_shared(&command).await;
        if let (Some(latency), Some(started)) = (&self.latency, started) {
            latency.record(Hop::BffLedger, started.elapsed());
        }
        result.map_err(ledger_client_error)
    }

    /// Replicated close-only gate for this target. Used by the BFF to make
    /// lifecycle phase surfaces reflect the ledger's actual admission gate.
    pub async fn target_status(&self) -> Result<Option<TargetStatus>, LedgerClientError> {
        let mut first = None;
        for route in self.clients.routes() {
            let status = route.client.target_status(self.target).await?;
            if status.as_ref().is_some_and(|status| status.close_only) {
                return Ok(status);
            }
            if first.is_none() {
                first = status;
            }
        }
        Ok(first)
    }

    /// Reads the user's grid strategies and replicated grid policy from the
    /// shard that owns `user`.
    pub async fn grid_list(
        &self,
        user: u64,
    ) -> Result<(matchengine_ledger::grid::GridListView, u64), ApiError> {
        let client = self.clients.for_user(user)?;
        let view = client
            .list_grids_shared(user, client.last_seq())
            .await
            .map_err(ledger_client_error)?;
        Ok((view, client.last_seq()))
    }

    /// Chronological parent/strategy transfer audit rows for one grid.
    pub async fn list_grid_transfers(
        &self,
        user: u64,
        strategy_id: u64,
    ) -> Result<Vec<matchengine_ledger::grid::GridTransferRecord>, ApiError> {
        let client = self.clients.for_user(user)?;
        client
            .list_grid_transfers_shared(user, strategy_id)
            .await
            .map_err(ledger_client_error)
    }

    /// Applies a cell-wide replicated grid policy command to every shard route.
    pub async fn grid_policy_all(&self, command: LedgerCommand) -> Result<(), ApiError> {
        for index in 0..self.clients.routes().len() {
            let response = self.submit_on(index, command.clone()).await?;
            if let LedgerOutcome::Rejected { code } = response.outcome {
                return Err(grid_error(code));
            }
        }
        Ok(())
    }

    /// Submits one grid command on the shard that owns `user` and maps ledger
    /// grid rejections to typed API errors.
    pub async fn grid_submit(
        &self,
        user: u64,
        command: LedgerCommand,
    ) -> Result<matchengine_ledger::types::LedgerResponse, ApiError> {
        let index = self.clients.index_for_user(user)?;
        let response = self.submit_on(index, command).await?;
        if let LedgerOutcome::Rejected { code } = response.outcome {
            return Err(grid_error(code));
        }
        Ok(response)
    }

    /// Reads the user's ledger balances for the symbol's base and quote
    /// assets. The ledger is the authority; the order-system freeze remains a
    /// demo estimate.
    pub async fn assets(
        &self,
        user: u64,
        symbol: &SymbolConfig,
    ) -> Result<Vec<AssetBalance>, ApiError> {
        let client = self.clients.for_user(user)?;
        let (base, quote) = asset_ids(symbol);
        let mut balances = Vec::with_capacity(2);
        for (code, asset_id) in [
            (symbol.base_asset.code.clone(), base),
            (symbol.quote_asset.code.clone(), quote),
        ] {
            let view = client
                .account_shared(user, asset_id)
                .await
                .map_err(ledger_client_error)?;
            balances.push(AssetBalance {
                asset: code,
                free: view.available,
                locked: view.held,
            });
        }
        Ok(balances)
    }

    /// Extra spot-ledger account balances for wallet aggregation. The spot
    /// ledger API is addressed by `(user, asset)`, so the BFF supplies the
    /// asset codes advertised by its other targets (for example USDT for the
    /// perpetual collateral bridge).
    pub async fn asset_balances(
        &self,
        user: u64,
        codes: &[String],
    ) -> Result<Vec<AssetBalance>, ApiError> {
        let client = self.clients.for_user(user)?;
        let mut balances = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for code in codes {
            let code = code.trim();
            if code.is_empty() || !seen.insert(code.to_ascii_uppercase()) {
                continue;
            }
            let view = client
                .account_shared(user, asset_id(code))
                .await
                .map_err(ledger_client_error)?;
            balances.push(AssetBalance {
                asset: code.to_string(),
                free: view.available,
                locked: view.held,
            });
        }
        Ok(balances)
    }

    /// Reserves the worst-case freeze and creates the submit outbox record.
    pub async fn place_intent(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        symbol: &SymbolConfig,
        economics: &OrderEconomics,
        product: Product,
    ) -> Result<LedgerIntent, ApiError> {
        let command =
            self.place_command(user, client_order_id, order, symbol, economics, product)?;
        let index = self.clients.index_for_user(user)?;
        let response = self.submit_on(index, command).await?;
        let intent = Self::intent_from_response(response)?;
        self.remember_order(intent.order_id, index);
        Ok(intent)
    }

    /// Builds the `PlaceIntent` command without submitting it. The caller can
    /// collect several of these and send them in one `SubmitBatch` RPC.
    pub(crate) fn place_command(
        &self,
        user: u64,
        client_order_id: Option<&str>,
        order: &Order,
        symbol: &SymbolConfig,
        economics: &OrderEconomics,
        product: Product,
    ) -> Result<LedgerCommand, ApiError> {
        if product != Product::Spot {
            return Err(ApiError::bad_request(
                "ledger enforcement currently supports spot only",
            ));
        }
        if order.volume_unit != VolumeUnit::Base {
            return Err(ApiError::bad_request(
                "ledger enforcement currently requires base-volume orders",
            ));
        }
        validate_spot_order_terms(symbol, order.price, order.volume)?;
        let (base_asset, quote_asset) = asset_ids(symbol);
        let hold_asset = match economics.freeze.asset.as_str() {
            code if code == symbol.base_asset.code => base_asset,
            code if code == symbol.quote_asset.code => quote_asset,
            _ => {
                return Err(ApiError::bad_request(
                    "freeze asset is not the symbol base or quote asset",
                ));
            }
        };
        let hold_amount = economics.freeze.amount;
        if hold_amount <= Fixed::ZERO {
            return Err(ApiError::bad_request("freeze amount must be positive"));
        }
        let price = if order.price > Fixed::ZERO {
            order.price
        } else if economics.freeze.reference_price > Fixed::ZERO {
            economics.freeze.reference_price
        } else {
            return Err(ApiError::bad_request(
                "ledger enforcement needs a positive limit or protection price",
            ));
        };
        let order_id = self.new_order_id(user, client_order_id);
        let client_key = client_key(user, self.target, client_order_id).unwrap_or(order_id);
        if let Some(raw) = client_order_id.filter(|raw| !raw.is_empty()) {
            return Ok(LedgerCommand::PlaceIntentWithClientOrderId {
                order_id,
                client_key,
                user,
                target: self.target,
                side: ledger_side(order.side),
                base_asset,
                quote_asset,
                price,
                volume: order.volume,
                hold_id: order_id,
                hold_asset,
                hold_amount,
                client_order_id: raw.to_string(),
                engine_order: *order,
            });
        }
        Ok(LedgerCommand::PlaceIntent {
            order_id,
            client_key,
            user,
            target: self.target,
            side: ledger_side(order.side),
            base_asset,
            quote_asset,
            price,
            volume: order.volume,
            hold_id: order_id,
            hold_asset,
            hold_amount,
            engine_order: *order,
        })
    }

    /// Submits several prepared `PlaceIntent` commands in one ledger
    /// `SubmitBatch` entry. Responses stay in command order; a per-command
    /// rejection is returned in place instead of failing the whole call.
    pub async fn place_intents(
        &self,
        commands: &[LedgerCommand],
    ) -> Result<Vec<Result<LedgerIntent, ApiError>>, ApiError> {
        let mut groups: BTreeMap<usize, Vec<(usize, LedgerCommand)>> = BTreeMap::new();
        for (position, command) in commands.iter().enumerate() {
            let user = match command {
                LedgerCommand::PlaceIntent { user, .. }
                | LedgerCommand::PlaceIntentWithClientOrderId { user, .. } => *user,
                _ => {
                    return Err(ApiError::bad_request(
                        "place_intents only accepts PlaceIntent commands",
                    ));
                }
            };
            let index = self.clients.index_for_user(user)?;
            groups
                .entry(index)
                .or_default()
                .push((position, command.clone()));
        }
        let mut results: Vec<Option<Result<LedgerIntent, ApiError>>> =
            (0..commands.len()).map(|_| None).collect();
        for (index, group) in groups {
            let batch: Vec<LedgerCommand> =
                group.iter().map(|(_, command)| command.clone()).collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch_shared(&batch)
                .await
                .map_err(ledger_client_error)?;
            for ((position, _), response) in group.into_iter().zip(responses) {
                let result = Self::intent_from_response(response);
                if let Ok(intent) = &result {
                    self.remember_order(intent.order_id, index);
                }
                results[position] = Some(result);
            }
        }
        Ok(results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| Err(ApiError::decode("missing ledger response")))
            })
            .collect())
    }

    fn intent_from_response(
        response: matchengine_ledger::types::LedgerResponse,
    ) -> Result<LedgerIntent, ApiError> {
        match response.outcome {
            LedgerOutcome::Intent {
                order_id, state, ..
            } => Ok(LedgerIntent { order_id, state }),
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected ledger PlaceIntent response: {other:?}"
            ))),
        }
    }

    pub async fn bind(&self, order_id: u128, sequence: u64) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(
                index,
                LedgerCommand::BindOrder {
                    order_id,
                    engine_id: self.engine_id,
                    engine_sequence: sequence,
                },
            )
            .await?;
        match response.outcome {
            LedgerOutcome::Intent { .. } => Ok(()),
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected ledger BindOrder response: {other:?}"
            ))),
        }
    }

    /// Binds a batch of engine sequences in one ledger Raft entry.
    pub async fn bind_orders(&self, binds: &[(u128, u64)]) -> Result<(), ApiError> {
        if binds.is_empty() {
            return Ok(());
        }
        let mut groups: BTreeMap<usize, Vec<(u128, u64)>> = BTreeMap::new();
        for &(order_id, sequence) in binds {
            let index = self.order_shard_or_primary(order_id).await?;
            groups.entry(index).or_default().push((order_id, sequence));
        }
        for (index, group) in groups {
            let response = self
                .submit_on(
                    index,
                    LedgerCommand::BindOrders {
                        engine_id: self.engine_id,
                        binds: group,
                    },
                )
                .await?;
            match response.outcome {
                LedgerOutcome::Intent { .. } => {}
                LedgerOutcome::Rejected { code } => return Err(ledger_error(code)),
                other => {
                    return Err(ApiError::decode(format!(
                        "unexpected ledger BindOrders response: {other:?}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Records the engine sequence and finishes a no-fill order atomically.
    /// Used instead of `bind` + `cancel_order`, which would be two ledger
    /// entries and still briefly bind a sequence the ingestor may already have
    /// seen as terminal.
    pub async fn bind_and_finish(
        &self,
        order_id: u128,
        sequence: u64,
        state: OrderState,
    ) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(
                index,
                LedgerCommand::BindAndFinish {
                    order_id,
                    engine_id: self.engine_id,
                    engine_sequence: sequence,
                    state,
                },
            )
            .await?;
        match response.outcome {
            LedgerOutcome::Intent { .. } => Ok(()),
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected ledger BindAndFinish response: {other:?}"
            ))),
        }
    }

    pub async fn reject(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(index, LedgerCommand::RejectOrder { order_id })
            .await?;
        match response.outcome {
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            _ => Ok(()),
        }
    }

    /// Rejects several intents in one ledger batch. The batch-placement path
    /// uses this to release every reservation after a partial failure without
    /// issuing one RPC per intent.
    pub async fn reject_intents(
        &self,
        order_ids: &[u128],
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        if order_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut groups: BTreeMap<usize, Vec<(usize, u128)>> = BTreeMap::new();
        for (position, order_id) in order_ids.iter().enumerate() {
            let index = self.order_shard_or_primary(*order_id).await?;
            groups.entry(index).or_default().push((position, *order_id));
        }
        let mut results: Vec<Option<Result<(), ApiError>>> =
            (0..order_ids.len()).map(|_| None).collect();
        for (index, group) in groups {
            let commands: Vec<LedgerCommand> = group
                .iter()
                .map(|(_, order_id)| LedgerCommand::RejectOrder {
                    order_id: *order_id,
                })
                .collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch_shared(&commands)
                .await
                .map_err(ledger_client_error)?;
            for ((position, _), response) in group.into_iter().zip(responses) {
                results[position] = Some(match response.outcome {
                    LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
                    _ => Ok(()),
                });
            }
        }
        Ok(results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| Err(ApiError::decode("missing ledger response")))
            })
            .collect())
    }

    /// Reads the durable intent for a status poll. The ledger is the authority
    /// even when the BFF that submitted the order is gone. An intent from a
    /// different target is reported as absent so a BFF cannot expose another
    /// engine's order through its own status route.
    pub async fn order(&self, order_id: u128) -> Result<Option<OrderView>, ApiError> {
        Ok(self.locate_order(order_id).await?.map(|(_, view)| view))
    }

    /// All retained spot intents (open and terminal) for one user, oldest
    /// first. Uses the reconciliation projection for filtering and fetches the
    /// full views (including durable client ids) in bounded batches.
    pub async fn orders_for_user(&self, user: u64) -> Result<Vec<OrderView>, ApiError> {
        let client = self.clients.for_user(user)?;
        let (compact, _) = client
            .list_orders(self.target, true, 100_000, client.last_seq())
            .await
            .map_err(ledger_client_error)?;
        let ids: Vec<u128> = compact
            .into_iter()
            .filter(|order| order.user == user)
            .map(|order| order.id)
            .collect();
        let mut views = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(256) {
            let batch = client.orders(chunk).await.map_err(ledger_client_error)?;
            views.extend(batch.into_iter().flatten());
        }
        views.sort_by(|left, right| {
            left.order
                .created_seq
                .cmp(&right.order.created_seq)
                .then_with(|| left.order.id.cmp(&right.order.id))
        });
        Ok(views)
    }

    /// Full retained spot intent views for one grid strategy. The compact
    /// reconciliation list is filtered to the strategy's deterministic child
    /// order-id range before full views are fetched, so unrelated orders do
    /// not leave the ledger for a grid detail refresh.
    pub async fn orders_for_strategy(
        &self,
        user: u64,
        strategy_id: u64,
    ) -> Result<Vec<OrderView>, ApiError> {
        let Some((lower, upper)) = crate::grid::grid_order_id_bounds(strategy_id) else {
            return Ok(Vec::new());
        };
        let client = self.clients.for_user(user)?;
        let (compact, _) = client
            .list_orders(self.target, true, 100_000, client.last_seq())
            .await
            .map_err(ledger_client_error)?;
        let ids: Vec<u128> = compact
            .into_iter()
            .filter(|order| order.user == user && (lower..upper).contains(&order.id))
            .map(|order| order.id)
            .collect();
        let mut views = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(256) {
            let batch = client.orders(chunk).await.map_err(ledger_client_error)?;
            views.extend(batch.into_iter().flatten());
        }
        views.sort_by(|left, right| {
            left.order
                .created_seq
                .cmp(&right.order.created_seq)
                .then_with(|| left.order.id.cmp(&right.order.id))
        });
        Ok(views)
    }

    pub async fn order_by_sequence(&self, sequence: u64) -> Result<OrderIntent, ApiError> {
        self.find_by_sequence(sequence).await?.ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "order_not_found",
                format!("no ledger intent for engine sequence {sequence}"),
            )
        })
    }

    /// Full intent view by engine sequence, including the durable client
    /// order id mapping.
    pub async fn view_by_sequence(&self, sequence: u64) -> Result<Option<OrderView>, ApiError> {
        for (index, route) in self.clients.routes().iter().enumerate() {
            if let Some(view) = route
                .client
                .order_by_sequence_shared_leader(self.target, sequence)
                .await
                .map_err(ledger_client_error)?
            {
                self.remember_order(view.order.id, index);
                return Ok(Some(view));
            }
        }
        Ok(None)
    }

    /// Resolves an engine sequence on the caller's ledger shard first, then
    /// falls back to the full route scan (so a cross-user sequence still
    /// resolves to the not-owner conflict rather than not-found).
    pub async fn order_by_sequence_for_user(
        &self,
        sequence: u64,
        user: u64,
    ) -> Result<OrderIntent, ApiError> {
        if let Ok(index) = self.clients.index_for_user(user)
            && let Some(view) = self
                .clients
                .client_at(index)
                .order_by_sequence_shared_leader(self.target, sequence)
                .await
                .map_err(ledger_client_error)?
        {
            self.remember_order(view.order.id, index);
            return Ok(view.order);
        }
        self.order_by_sequence(sequence).await
    }

    /// Non-erroring sequence lookup for the Binance-compatible query.
    pub async fn find_by_sequence(&self, sequence: u64) -> Result<Option<OrderIntent>, ApiError> {
        Ok(self
            .view_by_sequence(sequence)
            .await?
            .map(|view| view.order))
    }

    /// Deterministic ledger order id for a Binance `newClientOrderId`. The BFF
    /// stores the client key as the order id, so a query/cancel by
    /// `origClientOrderId` can find the same intent without a second lookup
    /// table. Zero means the client key could not be derived.
    pub fn intent_id_for(&self, user: u64, client_order_id: &str) -> u128 {
        client_key(user, self.target, Some(client_order_id)).unwrap_or(0)
    }

    /// Waits for the dispatcher to bind the submit outbox record. This is the
    /// BFF's synchronous handoff in ledger-only mode: the dispatcher is the
    /// only engine writer, and the BFF observes the committed outcome through
    /// the replicated ledger state. A timeout returns the last view; the
    /// caller turns a still-pending view into `202`.
    pub async fn wait_for_submit(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        self.wait_for_outbox(order_id, OutboxKind::Submit, timeout)
            .await
    }

    /// Waits for the dispatcher to finish a cancel or for the ingestor to
    /// apply the terminal engine event.
    pub async fn wait_for_cancel(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        self.wait_for_outbox(order_id, OutboxKind::Cancel, timeout)
            .await
    }

    /// Waits for the dispatcher to acknowledge or reject a pending amend. An
    /// accepted reprice stays pending until the ingestor's ordered `Amended`
    /// event confirms the terms and binds the new engine sequence.
    pub async fn wait_for_amend(
        &self,
        order_id: u128,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        self.wait_for_outbox(order_id, OutboxKind::Amend, timeout)
            .await
    }

    /// Bounded wait for several spot submits using one ledger `WaitOrders`
    /// RPC per shard (falling back to coalesced `GetOrders` polling against an
    /// older ledger). Returns one result per requested order.
    pub async fn wait_for_submits(
        &self,
        waits: &[(u128, Duration)],
    ) -> Vec<Result<OrderView, ApiError>> {
        let mut results: Vec<Option<Result<OrderView, ApiError>>> =
            (0..waits.len()).map(|_| None).collect();
        let mut groups: SpotSubmitWaitGroups = BTreeMap::new();
        let started = Instant::now();
        for (position, (order_id, timeout)) in waits.iter().enumerate() {
            let shard = match self.cached_order_shard(*order_id) {
                Some(index) => index,
                None => match self.order_shard_or_primary(*order_id).await {
                    Ok(index) => index,
                    Err(error) => {
                        results[position] = Some(Err(error));
                        continue;
                    }
                },
            };
            groups
                .entry(shard)
                .or_default()
                .push((position, *order_id, started + *timeout, None));
        }
        for (index, mut items) in groups {
            let now = Instant::now();
            let specs: Vec<WaitOrder> = items
                .iter()
                .map(|(_, order_id, deadline, _)| WaitOrder {
                    order_id: *order_id,
                    kind: OutboxKind::Submit,
                    wait_ms: crate::poll::wait_millis(deadline.saturating_duration_since(now)),
                })
                .collect();
            match self.clients.client_at(index).wait_orders(&specs).await {
                Ok(views) if views.len() == items.len() => {
                    for ((position, order_id, _, _), view) in items.into_iter().zip(views) {
                        results[position] = Some(match view {
                            Some(view) => Ok(view),
                            None => Err(ApiError::new(
                                StatusCode::NOT_FOUND,
                                "intent_not_found",
                                format!("ledger intent {order_id} disappeared"),
                            )),
                        });
                    }
                }
                Ok(views) => {
                    let error = ApiError::decode(format!(
                        "ledger WaitOrders returned {} views for {} ids",
                        views.len(),
                        items.len()
                    ));
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(view),
                            None => Err(error.clone()),
                        });
                    }
                }
                Err(LedgerClientError::Status(status))
                    if status.code() == tonic::Code::Unimplemented =>
                {
                    self.wait_for_submits_polling(index, items, &mut results)
                        .await;
                }
                Err(error) => {
                    let error = ledger_client_error(error);
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(view),
                            None => Err(error.clone()),
                        });
                    }
                }
            }
        }
        results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| Err(ApiError::decode("missing submit wait result")))
            })
            .collect()
    }

    async fn wait_for_submits_polling(
        &self,
        index: usize,
        mut items: Vec<SpotSubmitWaitItem>,
        results: &mut [Option<Result<OrderView, ApiError>>],
    ) {
        let mut attempt = 0usize;
        loop {
            let ids: Vec<u128> = items.iter().map(|(_, id, _, _)| *id).collect();
            let views = match self.clients.client_at(index).orders(&ids).await {
                Ok(views) if views.len() == ids.len() => views,
                Ok(views) => {
                    let error = ApiError::decode(format!(
                        "ledger GetOrders returned {} views for {} ids",
                        views.len(),
                        ids.len()
                    ));
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(view),
                            None => Err(error.clone()),
                        });
                    }
                    break;
                }
                Err(error) => {
                    let error = ledger_client_error(error);
                    for (position, _, _, last) in items.drain(..) {
                        results[position] = Some(match last {
                            Some(view) => Ok(view),
                            None => Err(error.clone()),
                        });
                    }
                    break;
                }
            };
            let now = Instant::now();
            let mut remaining = Vec::with_capacity(items.len());
            for ((position, order_id, deadline, mut last), view) in items.into_iter().zip(views) {
                if view.is_some() {
                    last = view;
                }
                let settled = last
                    .as_ref()
                    .is_some_and(|view| !outbox_pending(view, OutboxKind::Submit));
                if settled || now >= deadline {
                    match last {
                        Some(view) => results[position] = Some(Ok(view)),
                        None => {
                            results[position] = Some(Err(ApiError::new(
                                StatusCode::NOT_FOUND,
                                "intent_not_found",
                                format!("ledger intent {order_id} disappeared"),
                            )));
                        }
                    }
                } else {
                    remaining.push((position, order_id, deadline, last));
                }
            }
            if remaining.is_empty() {
                break;
            }
            items = remaining;
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    async fn wait_for_outbox(
        &self,
        order_id: u128,
        kind: OutboxKind,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let started = self.latency.as_ref().map(|_| Instant::now());
        let result = self.wait_for_outbox_inner(order_id, kind, timeout).await;
        if let (Some(latency), Some(started)) = (&self.latency, started) {
            latency.record(Hop::BffOutboxWait, started.elapsed());
        }
        result
    }

    async fn wait_for_outbox_inner(
        &self,
        order_id: u128,
        kind: OutboxKind,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let index = self.wait_order_shard(order_id).await?;
        let wait = WaitOrder {
            order_id,
            kind,
            wait_ms: crate::poll::wait_millis(timeout),
        };
        match self
            .clients
            .client_at(index)
            .wait_orders(std::slice::from_ref(&wait))
            .await
        {
            Ok(views) => match views.into_iter().next().flatten() {
                Some(view) => Ok(view),
                None => Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "intent_not_found",
                    format!("ledger intent {order_id} disappeared"),
                )),
            },
            Err(LedgerClientError::Status(status))
                if status.code() == tonic::Code::Unimplemented =>
            {
                self.wait_for_outbox_polling(order_id, kind, timeout).await
            }
            Err(error) => Err(ledger_client_error(error)),
        }
    }

    async fn wait_for_outbox_polling(
        &self,
        order_id: u128,
        kind: OutboxKind,
        timeout: Duration,
    ) -> Result<OrderView, ApiError> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0usize;
        loop {
            let view = self.order(order_id).await?.ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "intent_not_found",
                    format!("ledger intent {order_id} disappeared"),
                )
            })?;
            let settled = !outbox_pending(&view, kind)
                && (kind != OutboxKind::Amend || view.order.pending_amend.is_none());
            if settled || Instant::now() >= deadline {
                return Ok(view);
            }
            tokio::time::sleep(crate::poll::wait_delay(attempt)).await;
            attempt += 1;
        }
    }

    pub async fn cancel_intent(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(index, LedgerCommand::CancelIntent { order_id })
            .await?;
        match response.outcome {
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            _ => Ok(()),
        }
    }

    /// Records several cancel intents in one ledger batch. The responses stay
    /// in order so a batch-cancel route can report a per-order failure.
    pub async fn cancel_intents(
        &self,
        order_ids: &[u128],
    ) -> Result<Vec<Result<(), ApiError>>, ApiError> {
        if order_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut groups: BTreeMap<usize, Vec<(usize, u128)>> = BTreeMap::new();
        for (position, order_id) in order_ids.iter().enumerate() {
            let index = self.order_shard_or_primary(*order_id).await?;
            groups.entry(index).or_default().push((position, *order_id));
        }
        let mut results: Vec<Option<Result<(), ApiError>>> =
            (0..order_ids.len()).map(|_| None).collect();
        for (index, group) in groups {
            let commands: Vec<LedgerCommand> = group
                .iter()
                .map(|(_, order_id)| LedgerCommand::CancelIntent {
                    order_id: *order_id,
                })
                .collect();
            let responses = self
                .clients
                .client_at(index)
                .submit_batch_shared(&commands)
                .await
                .map_err(ledger_client_error)?;
            for ((position, _), response) in group.into_iter().zip(responses) {
                results[position] = Some(match response.outcome {
                    LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
                    _ => Ok(()),
                });
            }
        }
        Ok(results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| Err(ApiError::decode("missing ledger response")))
            })
            .collect())
    }

    pub async fn amend_intent(
        &self,
        order_id: u128,
        new_price: Fixed,
        new_open_volume: Fixed,
        new_hold_amount: Fixed,
    ) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(
                index,
                LedgerCommand::AmendIntent {
                    order_id,
                    new_price,
                    new_volume: new_open_volume,
                    new_hold_amount,
                },
            )
            .await?;
        match response.outcome {
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            _ => Ok(()),
        }
    }

    pub async fn ack_amend_dispatch(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(index, LedgerCommand::AckAmendDispatch { order_id })
            .await?;
        match response.outcome {
            LedgerOutcome::Intent { .. } => Ok(()),
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            other => Err(ApiError::decode(format!(
                "unexpected ledger AckAmendDispatch response: {other:?}"
            ))),
        }
    }

    #[allow(dead_code)]
    pub async fn confirm_amend(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(index, LedgerCommand::ConfirmAmend { order_id })
            .await?;
        match response.outcome {
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            _ => Ok(()),
        }
    }

    pub async fn reject_amend(&self, order_id: u128) -> Result<(), ApiError> {
        let index = self.order_shard_or_primary(order_id).await?;
        let response = self
            .submit_on(index, LedgerCommand::RejectAmend { order_id })
            .await?;
        match response.outcome {
            LedgerOutcome::Rejected { code } => Err(ledger_error(code)),
            _ => Ok(()),
        }
    }

    fn new_order_id(&self, user: u64, client_order_id: Option<&str>) -> u128 {
        if let Some(client_order_id) = client_order_id
            && let Some(key) = client_key(user, self.target, Some(client_order_id))
        {
            return key;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let counter = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.target.to_le_bytes());
        hasher.update(&self.engine_id.to_le_bytes());
        hasher.update(&now.to_le_bytes());
        hasher.update(&counter.to_le_bytes());
        if let Some(client_order_id) = client_order_id {
            hasher.update(client_order_id.as_bytes());
        }
        let hash = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&hash.as_bytes()[..16]);
        let id = u128::from_le_bytes(bytes).max(1);
        let mut lock = self.id_lock.lock().expect("ledger order id lock");
        if *lock == id {
            *lock = lock.wrapping_add(1).max(1);
            *lock
        } else {
            *lock = id;
            id
        }
    }
}

fn asset_ids(symbol: &SymbolConfig) -> (u32, u32) {
    let base = asset_id(&symbol.base_asset.code);
    let mut quote = asset_id(&symbol.quote_asset.code);
    if quote == base {
        quote = quote.wrapping_add(1).max(1);
    }
    (base, quote)
}

fn client_key(user: u64, target: u64, client_order_id: Option<&str>) -> Option<u128> {
    let client_order_id = client_order_id?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&user.to_le_bytes());
    hasher.update(&target.to_le_bytes());
    hasher.update(client_order_id.as_bytes());
    let hash = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    Some(u128::from_le_bytes(bytes).max(1))
}

fn ledger_side(side: OrderSide) -> LedgerSide {
    match side {
        OrderSide::Buy => LedgerSide::Buy,
        OrderSide::Sell => LedgerSide::Sell,
    }
}

/// Whether the BFF should keep waiting for this outbox kind. The ledger state
/// is authoritative: a terminal order or a completed outbox record is done
/// even if a lease or an old `pending` flag is still visible.
fn outbox_pending(view: &OrderView, kind: OutboxKind) -> bool {
    if view.order.state.is_terminal() {
        return false;
    }
    match kind {
        OutboxKind::Submit => {
            view.submit == OutboxState::Pending && view.order.state == OrderState::PendingSubmit
        }
        OutboxKind::Cancel => {
            view.cancel == Some(OutboxState::Pending) && view.order.cancel_pending
        }
        OutboxKind::Amend => view.order.pending_amend.is_some(),
    }
}

fn ledger_client_error(error: LedgerClientError) -> ApiError {
    match error {
        LedgerClientError::Status(status) => {
            let http = match status.code() {
                tonic::Code::InvalidArgument => StatusCode::BAD_REQUEST,
                tonic::Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
                tonic::Code::FailedPrecondition | tonic::Code::Unavailable => {
                    StatusCode::SERVICE_UNAVAILABLE
                }
                _ => StatusCode::BAD_GATEWAY,
            };
            let kind = match http {
                StatusCode::BAD_REQUEST => "bad_request",
                StatusCode::TOO_MANY_REQUESTS => "admission",
                StatusCode::SERVICE_UNAVAILABLE => "unavailable",
                _ => "transport",
            };
            let mut api = ApiError::new(http, kind, status.message());
            if let Some(id) = status
                .metadata()
                .get("leader-id")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())
            {
                api.leader_id = Some(id);
            }
            if let Some(addr) = status
                .metadata()
                .get("leader-addr")
                .and_then(|value| value.to_str().ok())
            {
                api.leader_addr = Some(addr.to_string());
            }
            api
        }
        LedgerClientError::Transport(message) => ApiError::unavailable(message),
        other => ApiError::decode(other.to_string()),
    }
}

/// Maps ledger grid rejections to the BFF error contract.
fn grid_error(code: LedgerErrorCode) -> ApiError {
    match code {
        LedgerErrorCode::GridDisabled => ApiError::conflict(
            "grid_disabled",
            "grid trading is disabled on this ledger cell",
        ),
        LedgerErrorCode::GridLimit => ApiError::conflict("grid_limit", "grid limit reached"),
        LedgerErrorCode::GridInvalid => {
            ApiError::bad_request("grid_invalid: invalid grid parameters or unknown strategy")
        }
        LedgerErrorCode::GridState => ApiError::conflict(
            "grid_state_conflict",
            "command conflicts with the current grid state",
        ),
        LedgerErrorCode::GridCrowding => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "grid_crowding_limit",
            "grid concentration or traffic admission limit reached",
        ),
        LedgerErrorCode::GridManagedOrder => ApiError::conflict(
            "grid_managed_order",
            "grid child orders are managed through the grid pause/stop/close endpoints",
        ),
        LedgerErrorCode::InsufficientFunds => ApiError::conflict(
            "grid_insufficient_funds",
            "insufficient funds for this grid operation",
        ),
        LedgerErrorCode::TargetClosed => {
            ApiError::conflict("grid_lifecycle_blocked", "trading target is close-only")
        }
        other => ledger_error(other),
    }
}

fn ledger_error(code: LedgerErrorCode) -> ApiError {
    let http = match code {
        LedgerErrorCode::InsufficientFunds
        | LedgerErrorCode::InsufficientHold
        | LedgerErrorCode::InvalidAmount => StatusCode::UNPROCESSABLE_ENTITY,
        LedgerErrorCode::DuplicateClientKey
        | LedgerErrorCode::OrderAlreadyExists
        | LedgerErrorCode::HoldAlreadyExists
        | LedgerErrorCode::DuplicateExternalRef => StatusCode::CONFLICT,
        LedgerErrorCode::OrderNotFound | LedgerErrorCode::HoldNotFound => StatusCode::NOT_FOUND,
        LedgerErrorCode::OrderTerminal
        | LedgerErrorCode::AmendPending
        | LedgerErrorCode::NoPendingAmend
        | LedgerErrorCode::InvalidState
        | LedgerErrorCode::TargetClosed => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    ApiError::new(http, "ledger_rejected", code.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use matchengine_ledger::LedgerLogStore;
    use matchengine_ledger::LedgerRaft;
    use matchengine_ledger::LedgerStateMachine;
    use matchengine_ledger::network::NoopNetworkFactory;
    use openraft::async_runtime::WatchReceiver;

    use crate::freeze::estimate_order_economics;

    fn unique_dir() -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "matchengine-order-ledger-{}-{nanos}",
            std::process::id()
        ))
    }

    async fn wait_leader(raft: &LedgerRaft) {
        for _ in 0..200 {
            if raft.metrics().borrow_watched().current_leader == Some(1) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("ledger did not elect itself");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reserve_bind_and_cancel_use_the_ledger_grpc_api() {
        let dir = unique_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let log = LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true)
            .unwrap();
        let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
        let config = openraft::Config {
            cluster_name: "order-ledger-test".to_string(),
            election_timeout_min: 100,
            election_timeout_max: 200,
            heartbeat_interval: 50,
            ..Default::default()
        };
        let raft = openraft::Raft::new(
            1,
            Arc::new(config.validate().unwrap()),
            NoopNetworkFactory,
            log,
            state_machine.clone(),
        )
        .await
        .unwrap();
        raft.initialize(std::collections::BTreeMap::from([(
            1,
            openraft::BasicNode::new("ledger-test"),
        )]))
        .await
        .unwrap();
        wait_leader(&raft).await;
        let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
            .await
            .unwrap();

        let mut client = LedgerClient::connect(api.addr).await.unwrap();
        assert!(
            client
                .submit(&LedgerCommand::Deposit {
                    user: 7,
                    asset: asset_id(&SymbolConfig::new(1, 2, 4).unwrap().quote_asset.code),
                    amount: Fixed::from_units(1_000),
                    external_ref: 1,
                })
                .await
                .unwrap()
                .is_ok()
        );

        let symbol = SymbolConfig::new(1, 2, 4).unwrap();
        let order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        let economics = estimate_order_economics(&order, &symbol, Product::Spot, 1).unwrap();
        let enforcement = LedgerEnforcement::new(&api.addr.to_string(), 1, 1).unwrap();
        let intent = enforcement
            .place_intent(
                7,
                Some("flow-1"),
                &order,
                &symbol,
                &economics,
                Product::Spot,
            )
            .await
            .unwrap();
        let duplicate = enforcement
            .place_intent(
                7,
                Some("flow-1"),
                &order,
                &symbol,
                &economics,
                Product::Spot,
            )
            .await
            .unwrap();
        assert_eq!(intent.order_id, duplicate.order_id);

        enforcement.bind(intent.order_id, 5).await.unwrap();
        let bound = enforcement.order_by_sequence(5).await.unwrap();
        assert_eq!(bound.id, intent.order_id);
        assert_eq!(bound.state, OrderState::Open);

        // Batch binding uses one ledger command; an already-bound entry is
        // idempotent and a new entry lands in the same Raft entry.
        let second = enforcement
            .place_intent(
                7,
                Some("flow-2"),
                &order,
                &symbol,
                &economics,
                Product::Spot,
            )
            .await
            .unwrap();
        enforcement
            .bind_orders(&[(intent.order_id, 5), (second.order_id, 6)])
            .await
            .unwrap();
        assert_eq!(
            enforcement.order_by_sequence(6).await.unwrap().id,
            second.order_id
        );

        // A batch placement submits every reservation in one `SubmitBatch`
        // entry; batch cancel and batch reject use the same client path.
        let commands: Vec<LedgerCommand> = (0..3)
            .map(|index| {
                enforcement
                    .place_command(
                        7,
                        Some(&format!("batch-{index}")),
                        &order,
                        &symbol,
                        &economics,
                        Product::Spot,
                    )
                    .unwrap()
            })
            .collect();
        let batch = enforcement.place_intents(&commands).await.unwrap();
        let batch_ids: Vec<u128> = batch
            .into_iter()
            .map(|result| result.unwrap().order_id)
            .collect();
        assert_eq!(batch_ids.len(), 3);

        let cancelled = enforcement.cancel_intents(&batch_ids[..2]).await.unwrap();
        assert!(cancelled.iter().all(|result| result.is_ok()));
        for order_id in &batch_ids[..2] {
            let view = enforcement.order(*order_id).await.unwrap().unwrap();
            assert!(view.order.cancel_pending);
            assert_eq!(view.cancel, Some(OutboxState::Pending));
        }
        let rejected = enforcement.reject_intents(&batch_ids[2..]).await.unwrap();
        assert!(rejected.iter().all(|result| result.is_ok()));
        let view = enforcement.order(batch_ids[2]).await.unwrap().unwrap();
        assert_eq!(view.order.state, OrderState::Rejected);

        // The status route reads the durable intent, and an intent belonging
        // to another target is not visible through this BFF.
        let status = enforcement.order(intent.order_id).await.unwrap().unwrap();
        assert_eq!(status.order.state, OrderState::Open);
        let other_target = LedgerEnforcement::new(&api.addr.to_string(), 2, 1).unwrap();
        assert!(other_target.order(intent.order_id).await.unwrap().is_none());

        enforcement.cancel_intent(intent.order_id).await.unwrap();
        // The ingestor, not the BFF, applies the ordered terminal event.
        let cancelled_event = matchengine_ledger::types::EngineEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index: 3,
                ordinal: 0,
            },
            kind: matchengine_ledger::types::EngineEventKind::Cancelled,
            order_sequence: 5,
            counterparty_sequence: None,
            previous_sequence: None,
            side: matchengine_ledger::types::OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            taker_fee_leg: matchengine_ledger::types::FeeLeg::Quote,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: matchengine_ledger::types::FeeLeg::Quote,
        };
        assert!(
            client
                .submit(&LedgerCommand::ApplyEngineEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![cancelled_event],
                })
                .await
                .unwrap()
                .is_ok()
        );
        let cancelled = enforcement.order_by_sequence(5).await.unwrap();
        assert_eq!(cancelled.state, OrderState::Cancelled);
        let status = enforcement.order(intent.order_id).await.unwrap().unwrap();
        assert_eq!(status.order.state, OrderState::Cancelled);

        // An idempotent retry must surface the stored terminal state; the BFF
        // uses this to skip a second engine write.
        let retried = enforcement
            .place_intent(
                7,
                Some("flow-1"),
                &order,
                &symbol,
                &economics,
                Product::Spot,
            )
            .await
            .unwrap();
        assert_eq!(retried.order_id, intent.order_id);
        assert_eq!(retried.state, OrderState::Cancelled);

        api.shutdown().await;
        raft.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn fractional_symbol() -> SymbolConfig {
        let mut symbol = SymbolConfig::new(1, 2, 4).unwrap();
        symbol.price_tick = Fixed::from_units(1) / Fixed::from_units(100_000);
        symbol.base_lot = Fixed::from_units(1) / Fixed::from_units(100);
        symbol
    }

    #[test]
    fn base_volume_below_the_lot_is_rejected_before_the_ledger() {
        let error = validate_spot_order_terms(
            &fractional_symbol(),
            Fixed::from_units(1_309_100) / Fixed::from_units(1_000_000),
            Fixed::from_units(1) / Fixed::from_units(100_000),
        )
        .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(error.message.contains("0.01"), "{error}");
        assert!(error.message.contains("minimum quantity step"), "{error}");
    }

    #[test]
    fn base_volume_between_steps_is_rejected() {
        let error = validate_spot_order_terms(
            &fractional_symbol(),
            Fixed::from_units(1_309_100) / Fixed::from_units(1_000_000),
            Fixed::from_units(15) / Fixed::from_units(1_000),
        )
        .unwrap_err();
        assert!(error.message.contains("multiple"), "{error}");
    }

    #[test]
    fn a_price_off_the_tick_is_rejected() {
        let error = validate_spot_order_terms(
            &fractional_symbol(),
            Fixed::from_units(1_309_105) / Fixed::from_units(1_000_000),
            Fixed::from_units(1),
        )
        .unwrap_err();
        assert!(error.message.contains("price tick"), "{error}");
    }

    #[test]
    fn a_valid_spot_shape_passes() {
        validate_spot_order_terms(
            &fractional_symbol(),
            Fixed::from_units(1_309_100) / Fixed::from_units(1_000_000),
            Fixed::from_units(169) / Fixed::from_units(100),
        )
        .unwrap();
    }
}
