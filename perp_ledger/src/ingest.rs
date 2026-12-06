//! Ordered perp event ingestor.
//!
//! Consumes the engine's replicated `MatchEvent` log over the gRPC
//! `MatchEngineApi.Events` RPC and appends `ApplyPerpEvents` pages to the perp
//! ledger. The ledger's `(target, log_index, ordinal)` dedupe and the
//! persisted engine cursor make a restart/retry safe.
//!
//! One process can run a single target or a [`PerpIngestorSet`] of many
//! targets. Each target keeps its own persisted cursor; the set bounds the
//! number of concurrent long-poll loops. The event page is retried while a
//! just-placed sequence is waiting for the dispatcher's bind, then the page
//! advances only after the ledger accepts it.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use futures::Future;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsResponse;
use matchengine_raft::network::api::EventsStatus;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::pb::Empty;
use matchengine_raft::network::grpc::pb::EventsQuery;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::order_book::OrderSide;
use tokio::time::sleep;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tracing::warn;

use crate::client::ClientError;
use crate::client::PerpLedgerClient;
use crate::types::PerpCommand;
use crate::types::PerpErrorCode;
use crate::types::PerpEvent;
use crate::types::PerpEventKind;
use crate::types::PerpOutcome;
use crate::types::PerpPosting;
use crate::types::PostingRole;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const UNBOUND_RETRY: Duration = Duration::from_millis(10);
const UNBOUND_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum IngestError {
    Config(String),
    Engine(String),
    Ledger(ClientError),
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "config: {message}"),
            Self::Engine(message) => write!(f, "engine: {message}"),
            Self::Ledger(error) => write!(f, "ledger: {error}"),
        }
    }
}

impl std::error::Error for IngestError {}

impl From<ClientError> for IngestError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct IngestStats {
    pub pages: u64,
    pub events: u64,
    pub applied: u64,
    pub skipped: u64,
    pub failures: u64,
    pub unbound_retries: u64,
    pub halted: bool,
}

#[derive(Clone)]
pub struct EngineEvents {
    client: MatchEngineApiClient<Channel>,
}

impl EngineEvents {
    pub fn connect(http_addr: &str) -> Result<Self, IngestError> {
        let grpc_addr = raft_addr_from_http(http_addr)
            .map_err(|error| IngestError::Config(error.to_string()))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| IngestError::Config(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT)
            .tcp_nodelay(true);
        Ok(Self {
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    pub async fn events(
        &self,
        after: Option<EventId>,
        limit: usize,
        wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        let mut client = self.client.clone();
        let response = tokio::time::timeout(
            RPC_TIMEOUT,
            client.events(EventsQuery {
                after_log_index: after.map(|event| event.log_index),
                after_ordinal: after.map(|event| event.ordinal),
                limit: Some(limit.clamp(1, 1000) as u32),
                wait_ms: Some(wait_ms.min(1000) as u32),
            }),
        )
        .await
        .map_err(|_| IngestError::Engine("engine events timed out".to_string()))?
        .map_err(|status| IngestError::Engine(status.to_string()))?
        .into_inner();
        postcard::from_bytes(&response.payload)
            .map_err(|error| IngestError::Engine(format!("decode event page: {error}")))
    }

    pub async fn status(&self) -> Result<EventsStatus, IngestError> {
        let mut client = self.client.clone();
        let response = tokio::time::timeout(RPC_TIMEOUT, client.events_status(Empty {}))
            .await
            .map_err(|_| IngestError::Engine("engine event status timed out".to_string()))?
            .map_err(|status| IngestError::Engine(status.to_string()))?
            .into_inner();
        postcard::from_bytes(&response.payload)
            .map_err(|error| IngestError::Engine(format!("decode event status: {error}")))
    }
}

pub struct PerpIngestor {
    ledger: PerpLedgerClient,
    engine: EngineEvents,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    cursor: Option<EventId>,
    stats: IngestStats,
}

impl PerpIngestor {
    pub fn new(
        ledger: PerpLedgerClient,
        engine: EngineEvents,
        target: TargetId,
        engine_id: u64,
        page_limit: usize,
        poll: Duration,
    ) -> Self {
        Self {
            ledger,
            engine,
            target,
            engine_id,
            page_limit: page_limit.clamp(1, 1000),
            poll,
            cursor: None,
            stats: IngestStats::default(),
        }
    }

    pub fn stats(&self) -> IngestStats {
        self.stats
    }

    pub fn cursor(&self) -> Option<EventId> {
        self.cursor
    }

    pub fn target(&self) -> TargetId {
        self.target
    }

    /// Starts at the ledger's persisted cursor, or at the engine tail when no
    /// cursor exists. A tail start is the safe default for a new perp target:
    /// old pre-intent engine orders are not applied to the perp ledger.
    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        self.cursor = self.ledger.cursor(self.target, self.engine_id).await?;
        if self.cursor.is_none() && at_tail_if_empty {
            self.cursor = self.engine.status().await?.last_event_id;
        }
        if self
            .ledger
            .target_status(self.target)
            .await?
            .is_some_and(|status| status.close_only)
        {
            self.stats.halted = true;
            warn!(
                target = self.target,
                "perp ingestor starts halted because the target is close-only"
            );
        }
        Ok(())
    }

    /// Sets an explicit first cursor. Useful for tests and a controlled
    /// replay from the oldest retained event.
    pub fn set_cursor(&mut self, cursor: Option<EventId>) {
        self.cursor = cursor;
    }

    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick() => {}
            }
        }
    }

    pub async fn tick(&mut self) {
        if self.stats.halted {
            sleep(self.poll).await;
            return;
        }
        let page = match self
            .engine
            .events(self.cursor, self.page_limit, self.poll.as_millis() as u64)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                self.stats.failures += 1;
                warn!(%error, target = self.target, "perp ingestor could not read events");
                sleep(self.poll).await;
                return;
            }
        };
        if page.events.is_empty() {
            if self.cursor.is_none() {
                self.cursor = page.last_event_id;
            }
            return;
        }
        if let (Some(cursor), Some(oldest)) = (self.cursor, page.oldest_event_id)
            && oldest > cursor
        {
            self.close_only(&format!(
                "ingestor cursor {cursor:?} is older than the retained event window starting at {oldest:?}"
            ))
            .await;
            return;
        }
        self.stats.pages += 1;
        self.stats.events += page.events.len() as u64;
        let events: Vec<PerpEvent> = page.events.iter().map(to_perp_event).collect();
        let mut grace = UNBOUND_GRACE;
        loop {
            match self
                .ledger
                .apply_events(self.target, self.engine_id, events.clone())
                .await
            {
                Ok(response) => match response.outcome {
                    PerpOutcome::Ingested {
                        applied, skipped, ..
                    } => {
                        self.stats.applied += u64::from(applied);
                        self.stats.skipped += u64::from(skipped);
                        self.cursor = page.next_after.or(page.last_event_id).or(self.cursor);
                        return;
                    }
                    PerpOutcome::Rejected {
                        code: PerpErrorCode::UnknownSequence,
                    } if !grace.is_zero() => {
                        self.stats.unbound_retries += 1;
                        sleep(UNBOUND_RETRY).await;
                        grace = grace.saturating_sub(UNBOUND_RETRY);
                    }
                    PerpOutcome::Rejected { code } => {
                        self.close_only(&format!(
                            "perp ingestor page at cursor {:?} was rejected with {code:?}",
                            self.cursor
                        ))
                        .await;
                        return;
                    }
                    other => {
                        self.close_only(&format!(
                            "perp ingestor saw an unexpected response at cursor {:?}: {other:?}",
                            self.cursor
                        ))
                        .await;
                        return;
                    }
                },
                Err(error) => {
                    self.stats.failures += 1;
                    warn!(%error, target = self.target, "perp ingestor ledger apply failed");
                    sleep(self.poll).await;
                    return;
                }
            }
        }
    }

    async fn close_only(&mut self, reason: &str) {
        self.stats.halted = true;
        self.stats.failures += 1;
        warn!(
            target = self.target,
            reason, "perp ingestor moved target close-only"
        );
        if let Err(error) = self
            .ledger
            .set_target_status(self.target, true, reason)
            .await
        {
            warn!(%error, "could not set close-only target status");
        }
    }
}

fn to_perp_event(event: &MatchEvent) -> PerpEvent {
    PerpEvent {
        event_id: event.event_id,
        kind: match event.kind {
            MatchEventKind::Fill => PerpEventKind::Fill,
            MatchEventKind::Rested => PerpEventKind::Rested,
            MatchEventKind::Cancelled => PerpEventKind::Cancelled,
            MatchEventKind::Triggered => PerpEventKind::Triggered,
            MatchEventKind::Expired => PerpEventKind::Expired,
            MatchEventKind::Rejected => PerpEventKind::Rejected,
            MatchEventKind::Amended => PerpEventKind::Amended,
        },
        order_sequence: event.order_sequence,
        counterparty_sequence: event.counterparty_sequence,
        previous_sequence: event.previous_sequence,
        side: match event.side {
            OrderSide::Buy => crate::types::OrderSide::Buy,
            OrderSide::Sell => crate::types::OrderSide::Sell,
        },
        price: event.price,
        volume: event.volume,
        notional: event.quote_volume,
        taker_fee: event.taker_fee,
        maker_fee: event.maker_fee,
    }
}

/// Parses `target=engine_id=instrument` style ingestor arguments.
pub fn parse_target(value: &str) -> Result<(TargetId, u64, u32), String> {
    let mut parts = value.split('=');
    let target = parts
        .next()
        .ok_or_else(|| "target must be target=engine_id=instrument".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid target: {error}"))?;
    let engine_id = parts
        .next()
        .ok_or_else(|| "target must be target=engine_id=instrument".to_string())?
        .parse::<u64>()
        .map_err(|error| format!("invalid engine id: {error}"))?;
    let instrument = parts
        .next()
        .ok_or_else(|| "target must be target=engine_id=instrument".to_string())?
        .parse::<u32>()
        .map_err(|error| format!("invalid instrument: {error}"))?;
    if parts.next().is_some() {
        return Err("target must be target=engine_id=instrument".to_string());
    }
    Ok((target, engine_id, instrument))
}

/// The ingestor verifies that the configured target matches the replicated
/// instrument before consuming events.
/// Runs many per-target ingestors in one process. Each target keeps its own
/// persisted cursor and engine connection; ticks are bounded so a 1,000-target
/// process does not open 1,000 simultaneous long-poll calls in one burst.
pub struct PerpIngestorSet {
    ingestors: Vec<PerpIngestor>,
    max_inflight: usize,
}

impl PerpIngestorSet {
    pub fn new(ingestors: Vec<PerpIngestor>) -> Self {
        Self {
            ingestors,
            max_inflight: 256,
        }
    }

    pub fn with_max_inflight(mut self, max_inflight: usize) -> Self {
        self.max_inflight = max_inflight.clamp(1, 4096);
        self
    }

    pub fn len(&self) -> usize {
        self.ingestors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ingestors.is_empty()
    }

    pub fn cursors(&self) -> Vec<(TargetId, Option<EventId>)> {
        self.ingestors
            .iter()
            .map(|ingestor| (ingestor.target(), ingestor.cursor()))
            .collect()
    }

    pub fn stats(&self) -> IngestStats {
        let mut total = IngestStats::default();
        for ingestor in &self.ingestors {
            let stats = ingestor.stats();
            total.pages = total.pages.saturating_add(stats.pages);
            total.events = total.events.saturating_add(stats.events);
            total.applied = total.applied.saturating_add(stats.applied);
            total.skipped = total.skipped.saturating_add(stats.skipped);
            total.failures = total.failures.saturating_add(stats.failures);
            total.unbound_retries = total.unbound_retries.saturating_add(stats.unbound_retries);
            total.halted |= stats.halted;
        }
        total
    }

    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        for ingestor in &mut self.ingestors {
            ingestor.start(at_tail_if_empty).await?;
        }
        Ok(())
    }

    pub async fn tick_all(&mut self) {
        let max_inflight = self.max_inflight;
        for chunk in self.ingestors.chunks_mut(max_inflight) {
            futures::future::join_all(chunk.iter_mut().map(|ingestor| ingestor.tick())).await;
        }
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick_all() => {}
            }
        }
    }
}

/// One perp cell the router can post into. A cell is an independent perp Raft
/// group; `cell = 0` is the one-cell deployment.
#[derive(Clone)]
pub struct RouterCell {
    pub cell: u32,
    pub ledger: PerpLedgerClient,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RouterStats {
    pub pages: u64,
    pub events: u64,
    pub events_applied: u64,
    pub postings: u64,
    pub cross_cell: u64,
    pub skipped: u64,
    pub failures: u64,
    pub unbound_retries: u64,
    pub halted: bool,
}

#[derive(Debug, Clone)]
enum RouterOp {
    /// Same-cell events keep the atomic two-sided fill path.
    Events(Vec<PerpEvent>),
    /// One cell's side of a cross-cell fill or lifecycle event.
    Postings(Vec<PerpPosting>),
}

fn push_event(ops: &mut BTreeMap<u32, Vec<RouterOp>>, cell: u32, event: PerpEvent) {
    let list = ops.entry(cell).or_default();
    if let Some(RouterOp::Events(events)) = list.last_mut() {
        events.push(event);
    } else {
        list.push(RouterOp::Events(vec![event]));
    }
}

fn push_posting(ops: &mut BTreeMap<u32, Vec<RouterOp>>, cell: u32, posting: PerpPosting) {
    let list = ops.entry(cell).or_default();
    if let Some(RouterOp::Postings(postings)) = list.last_mut() {
        postings.push(posting);
    } else {
        list.push(RouterOp::Postings(vec![posting]));
    }
}

fn posting_for(
    event: &PerpEvent,
    sequence: u64,
    fee: matchengine_raft::order_book::Fixed,
    role: PostingRole,
) -> PerpPosting {
    PerpPosting {
        event_id: event.event_id,
        kind: event.kind,
        order_sequence: sequence,
        counterparty_sequence: event.counterparty_sequence,
        previous_sequence: event.previous_sequence,
        side: event.side,
        price: event.price,
        volume: event.volume,
        notional: event.notional,
        fee,
        role,
    }
}

/// Splits one engine page into per-cell work. A fill whose taker and maker
/// belong to the same cell stays an `ApplyPerpEvents` page; a cross-cell fill
/// becomes one posting in each cell. Returns the first unbound sequence so the
/// caller can wait out the dispatcher's bind race.
fn route_page(
    events: &[PerpEvent],
    bindings: &HashMap<u64, u32>,
) -> Result<BTreeMap<u32, Vec<RouterOp>>, u64> {
    let mut ops: BTreeMap<u32, Vec<RouterOp>> = BTreeMap::new();
    for event in events {
        match event.kind {
            PerpEventKind::Fill => {
                let taker = *bindings
                    .get(&event.order_sequence)
                    .ok_or(event.order_sequence)?;
                let maker_sequence = event.counterparty_sequence.ok_or(event.order_sequence)?;
                let maker = *bindings.get(&maker_sequence).ok_or(maker_sequence)?;
                if taker == maker {
                    push_event(&mut ops, taker, *event);
                } else {
                    let mut taker_posting = posting_for(
                        event,
                        event.order_sequence,
                        event.taker_fee,
                        PostingRole::Taker,
                    );
                    taker_posting.counterparty_sequence = Some(maker_sequence);
                    let mut maker_posting =
                        posting_for(event, maker_sequence, event.maker_fee, PostingRole::Maker);
                    maker_posting.counterparty_sequence = Some(event.order_sequence);
                    push_posting(&mut ops, taker, taker_posting);
                    push_posting(&mut ops, maker, maker_posting);
                }
            }
            PerpEventKind::Amended => {
                // The dispatcher binds the re-priced sequence immediately after
                // the engine amend. Prefer that new binding: the old sequence is
                // removed from `sequence_orders` by the same bind, so routing the
                // amendment through the old sequence would be rejected as
                // unknown. Before the bind lands, fall back to the old sequence
                // and retry within the grace window.
                let sequence = if bindings.contains_key(&event.order_sequence) {
                    event.order_sequence
                } else if let Some(previous) = event
                    .previous_sequence
                    .filter(|sequence| bindings.contains_key(sequence))
                {
                    previous
                } else {
                    return Err(event.order_sequence);
                };
                let cell = *bindings.get(&sequence).ok_or(sequence)?;
                let mut posting = posting_for(
                    event,
                    sequence,
                    matchengine_raft::order_book::Fixed::ZERO,
                    PostingRole::Taker,
                );
                posting.previous_sequence = Some(sequence);
                push_posting(&mut ops, cell, posting);
            }
            _ => {
                let cell = *bindings
                    .get(&event.order_sequence)
                    .ok_or(event.order_sequence)?;
                let posting = posting_for(
                    event,
                    event.order_sequence,
                    matchengine_raft::order_book::Fixed::ZERO,
                    PostingRole::Taker,
                );
                push_posting(&mut ops, cell, posting);
            }
        }
    }
    Ok(ops)
}

/// Returns the cell's commands and how many non-empty postings they carry. A
/// cell with no local work still gets one empty `ApplyPerpPostings` so its
/// cursor advances to the page boundary; a cell that already applied a page or
/// posting command advanced its cursor there.
fn router_commands(
    target: TargetId,
    engine_id: u64,
    cursor: EventId,
    ops: Vec<RouterOp>,
) -> (Vec<PerpCommand>, usize) {
    let mut commands = Vec::with_capacity(ops.len() + 1);
    let mut posted = 0;
    let had_ops = !ops.is_empty();
    for op in ops {
        match op {
            RouterOp::Events(events) => commands.push(PerpCommand::ApplyPerpEvents {
                target,
                engine_id,
                events,
            }),
            RouterOp::Postings(postings) => {
                posted += postings.len();
                commands.push(PerpCommand::ApplyPerpPostings {
                    target,
                    engine_id,
                    cursor,
                    postings,
                });
            }
        }
    }
    if !had_ops {
        commands.push(PerpCommand::ApplyPerpPostings {
            target,
            engine_id,
            cursor,
            postings: Vec::new(),
        });
    }
    (commands, posted)
}

fn page_rejection(responses: &[crate::types::PerpResponse]) -> Option<PerpErrorCode> {
    for response in responses {
        match &response.outcome {
            PerpOutcome::Ingested { .. } | PerpOutcome::PostingsIngested { .. } => {}
            PerpOutcome::Rejected { code } => return Some(*code),
            _ => return Some(PerpErrorCode::InvalidOrder),
        }
    }
    None
}

/// D21 sequence→cell router. One router consumes each engine symbol stream
/// once, resolves every order sequence through the replicated binding logs of
/// all cells, and applies same-cell pages atomically or cross-cell fills as two
/// idempotent postings. The anchor cell's engine cursor is the router cursor;
/// every cell advances to the same page boundary.
pub struct PerpRouter {
    engine: EngineEvents,
    cells: Vec<RouterCell>,
    target: TargetId,
    engine_id: u64,
    page_limit: usize,
    poll: Duration,
    unbound_grace: Duration,
    unbound_retry: Duration,
    cursor: Option<EventId>,
    cell_cursors: Vec<Option<EventId>>,
    binding_cursors: Vec<u64>,
    bindings: HashMap<u64, u32>,
    stats: RouterStats,
}

impl PerpRouter {
    pub fn new(
        engine: EngineEvents,
        cells: Vec<RouterCell>,
        target: TargetId,
        engine_id: u64,
        page_limit: usize,
        poll: Duration,
    ) -> Result<Self, IngestError> {
        if cells.is_empty() {
            return Err(IngestError::Config(
                "router needs at least one perp cell".to_string(),
            ));
        }
        let mut seen = HashMap::new();
        for cell in &cells {
            if seen.insert(cell.cell, ()).is_some() {
                return Err(IngestError::Config(format!(
                    "duplicate router cell {}",
                    cell.cell
                )));
            }
        }
        Ok(Self {
            engine,
            page_limit: page_limit.clamp(1, 64),
            cells,
            target,
            engine_id,
            poll,
            unbound_grace: UNBOUND_GRACE,
            unbound_retry: UNBOUND_RETRY,
            cursor: None,
            cell_cursors: vec![None; seen.len()],
            binding_cursors: vec![0; seen.len()],
            bindings: HashMap::new(),
            stats: RouterStats::default(),
        })
    }

    /// Bounds how long a page waits for the dispatcher's bind before the
    /// target is moved close-only. Production keeps the 5 s default; tests
    /// use a short window.
    pub fn with_unbound_grace(mut self, grace: Duration) -> Self {
        self.unbound_grace = grace.clamp(Duration::from_millis(1), Duration::from_secs(300));
        self.unbound_retry = self
            .unbound_retry
            .min(self.unbound_grace)
            .max(Duration::from_millis(1));
        self
    }

    pub fn stats(&self) -> RouterStats {
        self.stats
    }

    pub fn cursor(&self) -> Option<EventId> {
        self.cursor
    }

    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        let mut cursors = Vec::with_capacity(self.cells.len());
        for cell in &self.cells {
            cursors.push(cell.ledger.cursor(self.target, self.engine_id).await?);
        }
        // A crash can leave one cell one page ahead of the others because the
        // router applies cells sequentially. Resume from the minimum cursor
        // and skip pages a cell already applied; its cursor only advances after
        // a fully successful local apply, so skipping is safe. A cell with no
        // cursor while another has one is a new-cell migration, which needs an
        // explicit backfill instead of silent tail-following.
        if cursors.iter().any(Option::is_none) && cursors.iter().any(Option::is_some) {
            return Err(IngestError::Config(format!(
                "router cells have mixed empty/applied cursors for target {}: {:?}",
                self.target, cursors
            )));
        }
        self.cell_cursors = cursors;
        self.cursor = self.cell_cursors.iter().flatten().min().copied();
        if self.cursor.is_none() && at_tail_if_empty {
            self.cursor = self.engine.status().await?.last_event_id;
        }
        for cell in &self.cells {
            if cell
                .ledger
                .target_status(self.target)
                .await?
                .is_some_and(|status| status.close_only)
            {
                self.stats.halted = true;
                warn!(
                    target = self.target,
                    cell = cell.cell,
                    "perp router starts halted because the target is close-only"
                );
            }
        }
        self.refresh_bindings().await?;
        Ok(())
    }

    async fn refresh_bindings(&mut self) -> Result<(), IngestError> {
        for index in 0..self.cells.len() {
            loop {
                let page = self.cells[index]
                    .ledger
                    .bindings_since(self.binding_cursors[index], 8192)
                    .await?;
                if page.is_empty() {
                    break;
                }
                for binding in &page {
                    self.binding_cursors[index] = self.binding_cursors[index].max(binding.seq);
                    if binding.target == self.target {
                        self.bindings.insert(binding.engine_sequence, binding.cell);
                    }
                }
                if page.len() < 8192 {
                    break;
                }
            }
        }
        Ok(())
    }

    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick() => {}
            }
        }
    }

    pub async fn tick(&mut self) {
        if self.stats.halted {
            sleep(self.poll).await;
            return;
        }
        if let Err(error) = self.refresh_bindings().await {
            self.stats.failures += 1;
            warn!(%error, target = self.target, "perp router could not read cell bindings");
            sleep(self.poll).await;
            return;
        }
        let page = match self
            .engine
            .events(self.cursor, self.page_limit, self.poll.as_millis() as u64)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                self.stats.failures += 1;
                warn!(%error, target = self.target, "perp router could not read events");
                sleep(self.poll).await;
                return;
            }
        };
        if page.events.is_empty() {
            if self.cursor.is_none() {
                self.cursor = page.last_event_id;
            }
            return;
        }
        if let (Some(cursor), Some(oldest)) = (self.cursor, page.oldest_event_id)
            && oldest > cursor
        {
            self.close_only(&format!(
                "router cursor {cursor:?} is older than the retained event window starting at {oldest:?}"
            ))
            .await;
            return;
        }
        self.stats.pages += 1;
        self.stats.events += page.events.len() as u64;
        let Some(page_cursor) = page.next_after.or(page.last_event_id).or(self.cursor) else {
            return;
        };
        let events: Vec<PerpEvent> = page.events.iter().map(to_perp_event).collect();
        let mut grace = self.unbound_grace;
        loop {
            let ops = if self.cells.len() == 1 {
                let mut ops = BTreeMap::new();
                for event in &events {
                    push_event(&mut ops, self.cells[0].cell, *event);
                }
                Ok(ops)
            } else {
                route_page(&events, &self.bindings)
            };
            let ops = match ops {
                Ok(ops) => ops,
                Err(sequence) if !grace.is_zero() => {
                    self.stats.unbound_retries += 1;
                    sleep(self.unbound_retry).await;
                    grace = grace.saturating_sub(self.unbound_retry);
                    if let Err(error) = self.refresh_bindings().await {
                        self.stats.failures += 1;
                        warn!(%error, target = self.target, "perp router refresh failed");
                    }
                    continue;
                }
                Err(sequence) => {
                    self.close_only(&format!(
                        "router could not bind engine sequence {sequence} within the grace window"
                    ))
                    .await;
                    return;
                }
            };

            let mut rejection = None;
            let mut transport_failure = None;
            for (index, cell) in self.cells.iter().enumerate() {
                if self.cell_cursors[index].is_some_and(|cursor| cursor > page_cursor) {
                    // This cell applied the page before a crash and is now
                    // ahead of the router's replay cursor.
                    continue;
                }
                let (commands, posted) = router_commands(
                    self.target,
                    self.engine_id,
                    page_cursor,
                    ops.get(&cell.cell).cloned().unwrap_or_default(),
                );
                match cell.ledger.submit_batch(&commands).await {
                    Ok(responses) => {
                        self.stats.postings += posted as u64;
                        for response in &responses {
                            if let PerpOutcome::Ingested { skipped, .. }
                            | PerpOutcome::PostingsIngested { skipped, .. } = &response.outcome
                            {
                                self.stats.skipped += u64::from(*skipped);
                            }
                        }
                        if let Some(code) = page_rejection(&responses) {
                            rejection = Some((cell.cell, code));
                            break;
                        }
                        self.cell_cursors[index] = Some(page_cursor);
                    }
                    Err(error) => {
                        transport_failure = Some((cell.cell, error));
                        break;
                    }
                }
            }
            if let Some((cell, error)) = transport_failure {
                self.stats.failures += 1;
                warn!(cell, %error, target = self.target, "perp router cell apply failed");
                sleep(self.poll).await;
                return;
            }
            if let Some((cell, code)) = rejection {
                if code == PerpErrorCode::UnknownSequence && !grace.is_zero() {
                    self.stats.unbound_retries += 1;
                    sleep(self.unbound_retry).await;
                    grace = grace.saturating_sub(self.unbound_retry);
                    if let Err(error) = self.refresh_bindings().await {
                        self.stats.failures += 1;
                        warn!(%error, target = self.target, "perp router refresh failed");
                    }
                    continue;
                }
                self.close_only(&format!(
                    "router cell {cell} rejected the page with {code:?}"
                ))
                .await;
                return;
            }
            if self.cells.len() > 1 {
                self.stats.cross_cell += events
                    .iter()
                    .filter(|event| event.kind == PerpEventKind::Fill)
                    .filter(|event| {
                        event.counterparty_sequence.is_some_and(|maker| {
                            self.bindings.get(&event.order_sequence) != self.bindings.get(&maker)
                        })
                    })
                    .count() as u64;
            }
            self.stats.events_applied += events.len() as u64;
            self.cursor = Some(page_cursor);
            return;
        }
    }

    async fn close_only(&mut self, reason: &str) {
        self.stats.halted = true;
        self.stats.failures += 1;
        warn!(
            target = self.target,
            reason, "perp router moved target close-only"
        );
        for cell in &self.cells {
            if let Err(error) = cell
                .ledger
                .set_target_status(self.target, true, reason)
                .await
            {
                warn!(cell = cell.cell, %error, "could not set close-only target status");
            }
        }
    }
}

/// Runs many per-target routers with bounded concurrency.
pub struct RouterSet {
    routers: Vec<PerpRouter>,
    max_inflight: usize,
}

impl RouterSet {
    pub fn new(routers: Vec<PerpRouter>) -> Self {
        Self {
            routers,
            max_inflight: 64,
        }
    }

    pub fn with_max_inflight(mut self, max_inflight: usize) -> Self {
        self.max_inflight = max_inflight.clamp(1, 1024);
        self
    }

    pub fn len(&self) -> usize {
        self.routers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routers.is_empty()
    }

    pub fn cursors(&self) -> Vec<(TargetId, Option<EventId>)> {
        self.routers
            .iter()
            .map(|router| (router.target, router.cursor()))
            .collect()
    }

    pub fn stats(&self) -> RouterStats {
        let mut total = RouterStats::default();
        for router in &self.routers {
            let stats = router.stats();
            total.pages = total.pages.saturating_add(stats.pages);
            total.events = total.events.saturating_add(stats.events);
            total.events_applied = total.events_applied.saturating_add(stats.events_applied);
            total.postings = total.postings.saturating_add(stats.postings);
            total.cross_cell = total.cross_cell.saturating_add(stats.cross_cell);
            total.skipped = total.skipped.saturating_add(stats.skipped);
            total.failures = total.failures.saturating_add(stats.failures);
            total.unbound_retries = total.unbound_retries.saturating_add(stats.unbound_retries);
            total.halted |= stats.halted;
        }
        total
    }

    pub async fn start(&mut self, at_tail_if_empty: bool) -> Result<(), IngestError> {
        for router in &mut self.routers {
            router.start(at_tail_if_empty).await?;
        }
        Ok(())
    }

    pub async fn tick_all(&mut self) {
        let max_inflight = self.max_inflight;
        for chunk in self.routers.chunks_mut(max_inflight) {
            futures::future::join_all(chunk.iter_mut().map(|router| router.tick())).await;
        }
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: Future<Output = ()>,
    {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick_all() => {}
            }
        }
    }
}

pub async fn verify_instrument(
    ledger: &PerpLedgerClient,
    instrument: u32,
    target: TargetId,
) -> Result<(), IngestError> {
    let Some(spec) = ledger
        .instrument(instrument)
        .await
        .map_err(IngestError::Ledger)?
    else {
        return Err(IngestError::Config(format!(
            "instrument {instrument} is not configured"
        )));
    };
    if spec.target != target {
        return Err(IngestError::Config(format!(
            "instrument {instrument} targets {} but the ingestor is configured for {target}",
            spec.target
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OrderSide as PerpSide;

    fn event(
        kind: PerpEventKind,
        order_sequence: u64,
        counterparty_sequence: Option<u64>,
        side: PerpSide,
        taker_fee: i128,
        maker_fee: i128,
    ) -> PerpEvent {
        PerpEvent {
            event_id: EventId {
                log_index: 7,
                ordinal: 0,
            },
            kind,
            order_sequence,
            counterparty_sequence,
            previous_sequence: None,
            side,
            price: matchengine_raft::order_book::Fixed::from_units(100),
            volume: matchengine_raft::order_book::Fixed::from_units(1),
            notional: matchengine_raft::order_book::Fixed::from_units(100),
            taker_fee: matchengine_raft::order_book::Fixed::from_units(taker_fee),
            maker_fee: matchengine_raft::order_book::Fixed::from_units(maker_fee),
        }
    }

    #[test]
    fn same_cell_fill_stays_an_atomic_event_page() {
        let bindings = HashMap::from([(1, 10), (2, 10)]);
        let ops = route_page(
            &[event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 1, 2)],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[&10][0] {
            RouterOp::Events(events) => assert_eq!(events.len(), 1),
            other => panic!("expected same-cell events, got {other:?}"),
        }
    }

    #[test]
    fn cross_cell_fill_becomes_one_posting_per_cell() {
        let bindings = HashMap::from([(1, 10), (2, 20)]);
        let ops = route_page(
            &[event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 1, 2)],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 2);
        let taker = match &ops[&10][0] {
            RouterOp::Postings(postings) => &postings[0],
            other => panic!("expected taker posting, got {other:?}"),
        };
        assert_eq!(taker.role, PostingRole::Taker);
        assert_eq!(
            taker.fee,
            matchengine_raft::order_book::Fixed::from_units(1)
        );
        assert_eq!(taker.order_sequence, 1);
        assert_eq!(taker.side, PerpSide::Buy);
        let maker = match &ops[&20][0] {
            RouterOp::Postings(postings) => &postings[0],
            other => panic!("expected maker posting, got {other:?}"),
        };
        assert_eq!(maker.role, PostingRole::Maker);
        assert_eq!(
            maker.fee,
            matchengine_raft::order_book::Fixed::from_units(2)
        );
        assert_eq!(maker.order_sequence, 2);
        assert_eq!(maker.side, PerpSide::Buy);
    }

    #[test]
    fn amend_prefers_the_new_bound_sequence() {
        // The dispatcher records the re-priced sequence after the engine write
        // and `bind_order` removes the old mapping. The router must use the new
        // sequence once it is visible, otherwise the cell rejects the posting as
        // an unknown sequence.
        let bindings = HashMap::from([(1, 10), (2, 10)]);
        let mut amended = event(PerpEventKind::Amended, 2, None, PerpSide::Buy, 0, 0);
        amended.previous_sequence = Some(1);
        let ops = route_page(&[amended], &bindings).unwrap();
        match &ops[&10][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings[0].order_sequence, 2);
                assert_eq!(postings[0].previous_sequence, Some(2));
            }
            other => panic!("expected amend posting, got {other:?}"),
        }
    }

    #[test]
    fn amend_falls_back_to_the_old_sequence_before_the_rebind() {
        let bindings = HashMap::from([(1, 10)]);
        let mut amended = event(PerpEventKind::Amended, 2, None, PerpSide::Buy, 0, 0);
        amended.previous_sequence = Some(1);
        let ops = route_page(&[amended], &bindings).unwrap();
        match &ops[&10][0] {
            RouterOp::Postings(postings) => assert_eq!(postings[0].order_sequence, 1),
            other => panic!("expected amend posting, got {other:?}"),
        }
    }

    #[test]
    fn unbound_fill_reports_the_missing_sequence() {
        let bindings = HashMap::from([(1, 10)]);
        let error = route_page(
            &[event(PerpEventKind::Fill, 1, Some(2), PerpSide::Buy, 0, 0)],
            &bindings,
        )
        .unwrap_err();
        assert_eq!(error, 2);
    }

    #[test]
    fn lifecycle_event_routes_to_the_owning_cell() {
        let bindings = HashMap::from([(9, 20)]);
        let ops = route_page(
            &[event(
                PerpEventKind::Cancelled,
                9,
                None,
                PerpSide::Sell,
                0,
                0,
            )],
            &bindings,
        )
        .unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[&20][0] {
            RouterOp::Postings(postings) => {
                assert_eq!(postings[0].kind, PerpEventKind::Cancelled);
                assert_eq!(postings[0].role, PostingRole::Taker);
            }
            other => panic!("expected lifecycle posting, got {other:?}"),
        }
    }
}
