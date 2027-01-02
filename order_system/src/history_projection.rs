//! PostgreSQL projection-backed reads for the BFF history endpoints.
//!
//! The ledger remains the authority; this store only reads the append-only
//! history tables written by the spot and perp projectors. A BFF without a
//! configured database URL keeps the legacy retained-window fallback.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use actix_web::http::StatusCode;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tokio_postgres::Row;

use matchengine_raft::order_book::Fixed;

use crate::state::ApiError;

/// One projected order row shared by both products.
#[derive(Debug, Clone)]
pub(crate) struct ProjectedOrderRow {
    pub order_id: u128,
    pub side_buy: bool,
    pub price: Fixed,
    pub volume: Fixed,
    pub filled_volume: Fixed,
    pub filled_notional: Option<Fixed>,
    pub state: String,
    pub cancel_pending: bool,
    pub pending_amend: bool,
    pub engine_sequence: Option<u64>,
    pub client_order_id: Option<String>,
    pub engine_timestamp: u64,
    pub order_kind: i16,
    pub post_only: bool,
    pub time_in_force: String,
    pub stop_price: Fixed,
    pub display_volume: Fixed,
    pub volume_unit: i16,
    pub requested_volume: Fixed,
    pub created_seq: u64,
}

/// One projected user fill leg.
#[derive(Debug, Clone)]
pub(crate) struct ProjectedFillRow {
    pub order_id: u128,
    pub order_sequence: u64,
    pub client_order_id: Option<String>,
    pub side_buy: bool,
    pub is_maker: bool,
    pub price: Fixed,
    pub volume: Fixed,
    pub notional: Fixed,
    pub fee: Fixed,
    pub fee_asset: u32,
    pub time_ms: u64,
    pub trade_id: u64,
    /// Ledger-authoritative realized PnL for this fill leg. The trade
    /// endpoint reads it directly instead of replaying the account's whole
    /// fill history on every page.
    pub realized_pnl: Fixed,
}

/// One projected completed perp collateral transfer.
#[derive(Debug, Clone)]
pub(crate) struct ProjectedTransferRow {
    pub transfer_id: u128,
    pub asset_id: u32,
    pub amount: Fixed,
    pub direction: String,
    pub state: String,
    pub reason: String,
    pub created_ms: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct OrderQuery {
    pub stream: String,
    pub perp: bool,
    pub filter_id: u64,
    pub user: u64,
    pub before_seq: Option<u64>,
    pub from_id: Option<u64>,
    pub start_time: Option<u64>,
    pub end_time: Option<u64>,
    pub limit: usize,
}

/// One trade-history position. Mirrors the endpoint's opaque cursor formats so
/// pagination can happen in PostgreSQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FillCursor {
    TradeOnly(u64),
    TiedTrade {
        trade_id: u64,
        order_sequence: u64,
    },
    TimeKey {
        time: u64,
        trade_id: u64,
        order_sequence: u64,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct FillQuery<'a> {
    pub stream: &'a str,
    pub perp: bool,
    pub filter_id: u64,
    pub user: u64,
    pub order_sequence: Option<u64>,
    pub from_trade_id: Option<u64>,
    pub start_time: Option<u64>,
    pub end_time: Option<u64>,
    pub cursor: Option<FillCursor>,
    pub limit: usize,
}

struct FillCursorParams {
    mode: i32,
    trade_id: Option<String>,
    order_sequence: Option<String>,
    time: Option<i64>,
}

const HISTORY_POOL_SIZE: usize = 4;
const HISTORY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HISTORY_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(2);
const HISTORY_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const HISTORY_STATEMENT_TIMEOUT_MS: u64 = 3_000;
const HISTORY_RECONNECT_BACKOFF_MS: u64 = 500;

pub(crate) struct ProjectionHistoryStore {
    url: Option<String>,
    idle: Mutex<Vec<Client>>,
    permits: Semaphore,
    reconnect_after: AtomicU64,
}

impl ProjectionHistoryStore {
    pub fn new(url: Option<String>) -> Self {
        let url = url
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        Self {
            url,
            idle: Mutex::new(Vec::new()),
            permits: Semaphore::new(HISTORY_POOL_SIZE),
            reconnect_after: AtomicU64::new(0),
        }
    }

    pub fn disabled() -> Arc<Self> {
        Arc::new(Self::new(None))
    }

    pub fn is_enabled(&self) -> bool {
        self.url.is_some()
    }

    async fn connect(url: &str) -> Result<Client, ApiError> {
        let (client, connection) =
            tokio::time::timeout(HISTORY_CONNECT_TIMEOUT, tokio_postgres::connect(url, NoTls))
                .await
                .map_err(|_| {
                    ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        "history projection connection timed out",
                    )
                })?
                .map_err(Self::unavailable)?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                eprintln!("order system: history projection connection closed: {error}");
            }
        });
        // Bound server-side work as well as the client-side future so a
        // cancelled page cannot keep holding a backend worker.
        let setup = format!(
            "SET statement_timeout = {HISTORY_STATEMENT_TIMEOUT_MS}; \
             SET application_name = 'order-system-history'"
        );
        tokio::time::timeout(HISTORY_CONNECT_TIMEOUT, client.batch_execute(&setup))
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "history projection connection setup timed out",
                )
            })?
            .map_err(Self::unavailable)?;
        Ok(client)
    }

    fn unavailable(error: impl std::fmt::Display) -> ApiError {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            format!("history projection unavailable: {error}"),
        )
    }

    async fn checkout(&self, url: &str) -> Result<Client, ApiError> {
        {
            let mut idle = self.idle.lock().await;
            while let Some(client) = idle.pop() {
                if !client.is_closed() {
                    return Ok(client);
                }
            }
        }
        let now = SystemClock::now_ms();
        if now < self.reconnect_after.load(Ordering::Acquire) {
            return Err(Self::unavailable("reconnect backoff"));
        }
        match Self::connect(url).await {
            Ok(client) => {
                self.reconnect_after.store(0, Ordering::Release);
                Ok(client)
            }
            Err(error) => {
                self.reconnect_after.store(
                    now.saturating_add(HISTORY_RECONNECT_BACKOFF_MS),
                    Ordering::Release,
                );
                Err(error)
            }
        }
    }

    async fn checkin(&self, client: Client) {
        if client.is_closed() {
            return;
        }
        let mut idle = self.idle.lock().await;
        if idle.len() < HISTORY_POOL_SIZE {
            idle.push(client);
        }
    }

    async fn query(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Result<Vec<Row>, ApiError> {
        let url = self.url.as_deref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "history projection is not configured",
            )
        })?;
        let _permit =
            match tokio::time::timeout(HISTORY_ACQUIRE_TIMEOUT, self.permits.acquire()).await {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) => return Err(Self::unavailable("connection pool closed")),
                Err(_) => return Err(Self::unavailable("connection pool wait timed out")),
            };
        let mut last_error = None;
        for attempt in 0..2 {
            let client = self.checkout(url).await?;
            let result =
                tokio::time::timeout(HISTORY_QUERY_TIMEOUT, client.query(sql, params)).await;
            match result {
                Ok(Ok(rows)) => {
                    self.checkin(client).await;
                    return Ok(rows);
                }
                Ok(Err(error)) => {
                    // Drop the broken connection and retry once on a fresh
                    // pool slot; the permit bounds total fan-out.
                    last_error = Some(Self::unavailable(error));
                }
                Err(_) => {
                    return Err(Self::unavailable(format!(
                        "query timed out after {} ms (attempt {})",
                        HISTORY_QUERY_TIMEOUT.as_millis(),
                        attempt + 1
                    )));
                }
            }
        }
        Err(last_error.unwrap_or_else(|| Self::unavailable("query failed")))
    }

    fn order_select(perp: bool) -> String {
        let (from, notional) = if perp {
            ("perp_order_history", "NULL::text AS filled_notional")
        } else {
            (
                "spot_order_history",
                "(SELECT sum(f.notional)::text FROM spot_fills f\n\
                  WHERE f.stream = o.stream AND f.target_id = o.target_id\n\
                    AND f.order_id = o.order_id) AS filled_notional",
            )
        };
        format!(
            "SELECT o.order_id::text, o.side, o.price::text, o.volume::text,\n\
                    o.filled_volume::text, {notional}, o.state, o.cancel_pending,\n\
                    o.pending_amend, o.engine_sequence::text, o.client_order_id,\n\
                    o.engine_timestamp, o.order_kind, o.post_only, o.time_in_force,\n\
                    o.stop_price::text, o.display_volume::text, o.volume_unit,\n\
                    o.requested_volume::text, o.created_seq\n\
             FROM {from} o"
        )
    }

    fn order_row(row: &Row) -> Result<ProjectedOrderRow, ApiError> {
        let filled_notional = match row.get::<_, Option<String>>(5) {
            Some(value) => Some(parse_fixed(value)?),
            None => None,
        };
        Ok(ProjectedOrderRow {
            order_id: parse_u128(row.get::<_, String>(0))?,
            side_buy: row.get::<_, i16>(1) == 0,
            price: parse_fixed(row.get::<_, String>(2))?,
            volume: parse_fixed(row.get::<_, String>(3))?,
            filled_volume: parse_fixed(row.get::<_, String>(4))?,
            filled_notional,
            state: row.get::<_, String>(6),
            cancel_pending: row.get::<_, bool>(7),
            pending_amend: row.get::<_, bool>(8),
            engine_sequence: row.get::<_, Option<String>>(9).map(parse_u64).transpose()?,
            client_order_id: row.get::<_, Option<String>>(10),
            engine_timestamp: parse_u64_i64(row.get::<_, i64>(11))?,
            order_kind: row.get::<_, i16>(12),
            post_only: row.get::<_, bool>(13),
            time_in_force: row.get::<_, String>(14),
            stop_price: parse_fixed(row.get::<_, String>(15))?,
            display_volume: parse_fixed(row.get::<_, String>(16))?,
            volume_unit: row.get::<_, i16>(17),
            requested_volume: parse_fixed(row.get::<_, String>(18))?,
            created_seq: parse_u64_i64(row.get::<_, i64>(19))?,
        })
    }

    pub async fn orders_page(&self, query: OrderQuery) -> Result<Vec<ProjectedOrderRow>, ApiError> {
        let filter_column = if query.perp {
            "instrument_id"
        } else {
            "target_id"
        };
        let sql = format!(
            "{} WHERE o.stream = $1\n\
             AND o.{filter_column} = CAST($2::text AS numeric(39, 0))\n\
             AND o.user_id = CAST($3::text AS numeric(39, 0))\n\
             AND ($4::bigint IS NULL OR o.created_seq < $4)\n\
             AND ($5::bigint IS NULL OR o.created_seq >= $5)\n\
             AND ($6::bigint IS NULL OR o.engine_timestamp >= $6)\n\
             AND ($7::bigint IS NULL OR o.engine_timestamp <= $7)\n\
             ORDER BY o.created_seq DESC, o.order_id DESC\n\
             LIMIT $8",
            Self::order_select(query.perp)
        );
        let stream = query.stream;
        let filter_id = query.filter_id.to_string();
        let user = query.user.to_string();
        let before = query.before_seq.map(u64_to_i64).transpose()?;
        let from = query.from_id.map(u64_to_i64).transpose()?;
        let start = query.start_time.map(u64_to_i64).transpose()?;
        let end = query.end_time.map(u64_to_i64).transpose()?;
        let limit = i64::try_from(query.limit.clamp(1, 1001)).unwrap_or(1001);
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![
            &stream, &filter_id, &user, &before, &from, &start, &end, &limit,
        ];
        let rows = self.query(&sql, &params).await?;
        rows.iter().map(Self::order_row).collect()
    }

    pub async fn order_by_sequence(
        &self,
        stream: &str,
        perp: bool,
        filter_id: u64,
        user: u64,
        engine_sequence: u64,
    ) -> Result<Option<ProjectedOrderRow>, ApiError> {
        let filter_column = if perp { "instrument_id" } else { "target_id" };
        let sql = format!(
            "{} WHERE o.stream = $1\n\
             AND o.{filter_column} = CAST($2::text AS numeric(39, 0))\n\
             AND o.user_id = CAST($3::text AS numeric(39, 0))\n\
             AND o.engine_sequence = CAST($4::text AS numeric(39, 0))\n\
             ORDER BY o.created_seq DESC, o.order_id DESC\n\
             LIMIT 1",
            Self::order_select(perp)
        );
        let filter_id = filter_id.to_string();
        let user = user.to_string();
        let sequence = engine_sequence.to_string();
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            vec![&stream, &filter_id, &user, &sequence];
        let rows = self.query(&sql, &params).await?;
        rows.first().map(Self::order_row).transpose()
    }

    fn fill_select(perp: bool) -> (&'static str, &'static str) {
        if perp {
            ("perp_fills", "instrument_id")
        } else {
            ("spot_fills", "target_id")
        }
    }

    fn fill_row_columns() -> &'static str {
        "order_id::text, order_sequence::text, client_order_id, side, is_maker,\n\
         price::text, volume::text, notional::text, fee::text, fee_asset,\n\
         time_ms, trade_id::text, realized_pnl::text"
    }

    /// Keyset-paginated trade fills. Time/order/cursor filters and the row
    /// limit execute in PostgreSQL so work is proportional to the requested
    /// page rather than a user's lifetime fill count.
    fn fills_page_sql(perp: bool) -> String {
        let (table, filter_column) = Self::fill_select(perp);
        format!(
            "SELECT {columns}\n\
             FROM {table}\n\
             WHERE stream = $1\n\
               AND {filter_column} = CAST($2::text AS numeric(39, 0))\n\
               AND user_id = CAST($3::text AS numeric(39, 0))\n\
               AND ($4::text IS NULL OR order_sequence = CAST($4::text AS numeric(39, 0)))\n\
               AND ($5::text IS NULL OR trade_id >= CAST($5::text AS numeric(39, 0)))\n\
               AND ($6::bigint IS NULL OR time_ms >= $6)\n\
               AND ($7::bigint IS NULL OR time_ms <= $7)\n\
               AND ($8::integer = 0\n\
                    OR ($8 = 1 AND trade_id < CAST($9::text AS numeric(39, 0)))\n\
                    OR ($8 = 2 AND (trade_id, order_sequence) < \
                        (CAST($9::text AS numeric(39, 0)), \
                         CAST($10::text AS numeric(39, 0))))\n\
                    OR ($8 = 3 AND (time_ms, trade_id, order_sequence) < \
                         ($11::bigint, CAST($9::text AS numeric(39, 0)), \
                          CAST($10::text AS numeric(39, 0)))))\n\
             ORDER BY time_ms DESC, trade_id DESC, order_sequence DESC\n\
             LIMIT $12",
            columns = Self::fill_row_columns(),
            table = table,
            filter_column = filter_column,
        )
    }

    pub async fn fills_page(
        &self,
        query: FillQuery<'_>,
    ) -> Result<Vec<ProjectedFillRow>, ApiError> {
        let cursor = Self::fill_cursor_params(query.cursor)?;
        let sql = Self::fills_page_sql(query.perp);
        let stream = query.stream;
        let filter_id = query.filter_id.to_string();
        let user = query.user.to_string();
        let order_sequence = query.order_sequence.map(|value| value.to_string());
        let from_trade_id = query.from_trade_id.map(|value| value.to_string());
        let start = query.start_time.map(u64_to_i64).transpose()?;
        let end = query.end_time.map(u64_to_i64).transpose()?;
        let limit = i64::try_from(query.limit.clamp(1, 1001)).unwrap_or(1001);
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![
            &stream,
            &filter_id,
            &user,
            &order_sequence,
            &from_trade_id,
            &start,
            &end,
            &cursor.mode,
            &cursor.trade_id,
            &cursor.order_sequence,
            &cursor.time,
            &limit,
        ];
        let rows = self.query(&sql, &params).await?;
        rows.iter().map(Self::fill_row).collect()
    }

    fn fill_cursor_params(cursor: Option<FillCursor>) -> Result<FillCursorParams, ApiError> {
        Ok(match cursor {
            None => FillCursorParams {
                mode: 0,
                trade_id: None,
                order_sequence: None,
                time: None,
            },
            Some(FillCursor::TradeOnly(trade_id)) => FillCursorParams {
                mode: 1,
                trade_id: Some(trade_id.to_string()),
                order_sequence: None,
                time: None,
            },
            Some(FillCursor::TiedTrade {
                trade_id,
                order_sequence,
            }) => FillCursorParams {
                mode: 2,
                trade_id: Some(trade_id.to_string()),
                order_sequence: Some(order_sequence.to_string()),
                time: None,
            },
            Some(FillCursor::TimeKey {
                time,
                trade_id,
                order_sequence,
            }) => FillCursorParams {
                mode: 3,
                trade_id: Some(trade_id.to_string()),
                order_sequence: Some(order_sequence.to_string()),
                time: Some(u64_to_i64(time)?),
            },
        })
    }

    fn income_cursor_params(
        cursor: Option<&str>,
    ) -> Result<(Option<i64>, Option<String>), ApiError> {
        Ok(match cursor.and_then(|value| value.split_once(':')) {
            Some((time, trade)) => match (time.parse::<u64>().ok(), trade.parse::<u64>().ok()) {
                (Some(time), Some(trade)) => (Some(u64_to_i64(time)?), Some(trade.to_string())),
                _ => (None, None),
            },
            None => (None, None),
        })
    }

    /// One grid strategy's fills selected by its deterministic child order-id
    /// range. Chronological order matches the grid PnL replay contract.
    fn fills_for_order_range_sql(perp: bool) -> String {
        let (table, filter_column) = Self::fill_select(perp);
        format!(
            "SELECT {}\n\
             FROM {table}\n\
             WHERE stream = $1\n\
               AND {filter_column} = CAST($2::text AS numeric(39, 0))\n\
               AND user_id = CAST($3::text AS numeric(39, 0))\n\
               AND order_id >= CAST($4::text AS numeric(39, 0))\n\
               AND order_id < CAST($5::text AS numeric(39, 0))\n\
               AND ($6::bigint IS NULL OR time_ms >= $6)\n\
               AND ($7::bigint IS NULL OR time_ms <= $7)\n\
             ORDER BY time_ms ASC, trade_id ASC, order_sequence ASC, order_id ASC",
            Self::fill_row_columns()
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fills_for_order_range(
        &self,
        stream: &str,
        perp: bool,
        filter_id: u64,
        user: u64,
        order_min: u128,
        order_max: u128,
        start_time: Option<u64>,
        end_time: Option<u64>,
    ) -> Result<Vec<ProjectedFillRow>, ApiError> {
        let sql = Self::fills_for_order_range_sql(perp);
        let filter_id = filter_id.to_string();
        let user = user.to_string();
        let order_min = order_min.to_string();
        let order_max = order_max.to_string();
        let start = start_time.map(u64_to_i64).transpose()?;
        let end = end_time.map(u64_to_i64).transpose()?;
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![
            &stream, &filter_id, &user, &order_min, &order_max, &start, &end,
        ];
        let rows = self.query(&sql, &params).await?;
        rows.iter().map(Self::fill_row).collect()
    }

    /// Candidate fills for an income page. The SQL applies the income key
    /// cursor (`time:tradeId`), time range, type selection and row limit so
    /// the endpoint never materializes an account's lifetime fills. The
    /// returned rows are newest first; each contributes at least one income
    /// entry for the requested types.
    fn income_fills_page_sql(perp: bool) -> String {
        let (table, filter_column) = Self::fill_select(perp);
        format!(
            "SELECT {}\n\
             FROM {table}\n\
             WHERE stream = $1\n\
               AND {filter_column} = CAST($2::text AS numeric(39, 0))\n\
               AND user_id = CAST($3::text AS numeric(39, 0))\n\
               AND ($4::bigint IS NULL OR time_ms >= $4)\n\
               AND ($5::bigint IS NULL OR time_ms <= $5)\n\
               AND ($6::bigint IS NULL OR time_ms <= $6)\n\
               AND ($6::bigint IS NULL OR time_ms < $6 OR \
                    (time_ms = $6 AND trade_id < CAST($7::text AS numeric(39, 0))))\n\
               AND (($8::boolean AND realized_pnl <> 0) \
                    OR ($9::boolean AND fee <> 0))\n\
             ORDER BY time_ms DESC, trade_id DESC, order_sequence DESC\n\
             LIMIT $10",
            Self::fill_row_columns()
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn income_fills_page(
        &self,
        stream: &str,
        perp: bool,
        filter_id: u64,
        user: u64,
        want_realized: bool,
        want_fee: bool,
        start_time: Option<u64>,
        end_time: Option<u64>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ProjectedFillRow>, ApiError> {
        if !want_realized && !want_fee {
            return Ok(Vec::new());
        }
        let sql = Self::income_fills_page_sql(perp);
        let filter_id = filter_id.to_string();
        let user = user.to_string();
        let start = start_time.map(u64_to_i64).transpose()?;
        let end = end_time.map(u64_to_i64).transpose()?;
        let (cursor_time, cursor_trade_id) = Self::income_cursor_params(cursor)?;
        let limit = i64::try_from(limit.clamp(1, 1001)).unwrap_or(1001);
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![
            &stream,
            &filter_id,
            &user,
            &start,
            &end,
            &cursor_time,
            &cursor_trade_id,
            &want_realized,
            &want_fee,
            &limit,
        ];
        let rows = self.query(&sql, &params).await?;
        rows.iter().map(Self::fill_row).collect()
    }

    fn fill_row(row: &Row) -> Result<ProjectedFillRow, ApiError> {
        Ok(ProjectedFillRow {
            order_id: parse_u128(row.get::<_, String>(0))?,
            order_sequence: parse_u64(row.get::<_, String>(1))?,
            client_order_id: row.get::<_, Option<String>>(2),
            side_buy: row.get::<_, i16>(3) == 0,
            is_maker: row.get::<_, bool>(4),
            price: parse_fixed(row.get::<_, String>(5))?,
            volume: parse_fixed(row.get::<_, String>(6))?,
            notional: parse_fixed(row.get::<_, String>(7))?,
            fee: parse_fixed(row.get::<_, String>(8))?,
            fee_asset: row
                .get::<_, i64>(9)
                .try_into()
                .map_err(|_| decode("fee asset"))?,
            time_ms: parse_u64_i64(row.get::<_, i64>(10))?,
            trade_id: parse_u64(row.get::<_, String>(11))?,
            realized_pnl: parse_fixed(row.get::<_, String>(12))?,
        })
    }

    /// Newest completed collateral transfers for one user in a perp stream.
    pub async fn completed_transfers(
        &self,
        stream: &str,
        user: u64,
        limit: usize,
    ) -> Result<Vec<ProjectedTransferRow>, ApiError> {
        let sql = "SELECT transfer_id::text, asset_id, amount::text, direction, state, reason,\n\
                          created_ms\n\
                   FROM perp_transfers\n\
                   WHERE stream = $1 AND user_id = CAST($2::text AS numeric(39, 0))\n\
                     AND state = 'complete'\n\
                   ORDER BY created_ms DESC, transfer_id DESC\n\
                   LIMIT $3";
        let user = user.to_string();
        let limit = i64::try_from(limit.clamp(1, 4096)).unwrap_or(4096);
        let params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&stream, &user, &limit];
        let rows = self.query(sql, &params).await?;
        rows.iter()
            .map(|row| {
                Ok(ProjectedTransferRow {
                    transfer_id: parse_u128(row.get::<_, String>(0))?,
                    asset_id: row
                        .get::<_, i64>(1)
                        .try_into()
                        .map_err(|_| decode("transfer asset"))?,
                    amount: parse_fixed(row.get::<_, String>(2))?,
                    direction: row.get::<_, String>(3),
                    state: row.get::<_, String>(4),
                    reason: row.get::<_, String>(5),
                    created_ms: parse_u64_i64(row.get::<_, i64>(6))?,
                })
            })
            .collect()
    }
}

fn decode(label: &str) -> ApiError {
    ApiError::decode(format!("history projection {label} decode failed"))
}

fn parse_u64(value: String) -> Result<u64, ApiError> {
    value.trim().parse::<u64>().map_err(|_| decode("u64"))
}

fn parse_u128(value: String) -> Result<u128, ApiError> {
    value.trim().parse::<u128>().map_err(|_| decode("u128"))
}

fn parse_u64_i64(value: i64) -> Result<u64, ApiError> {
    u64::try_from(value).map_err(|_| decode("timestamp"))
}

fn parse_fixed(value: impl AsRef<str>) -> Result<Fixed, ApiError> {
    Fixed::from_str(value.as_ref().trim()).map_err(|_| decode("fixed"))
}

fn u64_to_i64(value: u64) -> Result<i64, ApiError> {
    i64::try_from(value).map_err(|_| ApiError::bad_request("history cursor exceeds bigint"))
}

struct SystemClock;

impl SystemClock {
    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

/// Extract the first DNS label of a ledger endpoint address. Kubernetes
/// Service hostnames match the projector's stream name by default.
pub(crate) fn default_projection_stream(addr: &str) -> String {
    let mut addr = addr.trim();
    for prefix in ["http://", "https://", "tcp://"] {
        if let Some(rest) = addr.strip_prefix(prefix) {
            addr = rest;
        }
    }
    let authority = addr.split('/').next().unwrap_or(addr);
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .unwrap_or(authority)
            .trim_start_matches('[')
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_string();
    }
    host.split('.').next().unwrap_or(host).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use std::time::UNIX_EPOCH;

    #[test]
    fn default_stream_derives_kubernetes_service_name() {
        assert_eq!(
            default_projection_stream("quick-spot-ledger.match-quickstart.svc.cluster.local:7100"),
            "quick-spot-ledger"
        );
        assert_eq!(
            default_projection_stream("http://quick-perp-ledger-1:7210/path"),
            "quick-perp-ledger-1"
        );
        assert_eq!(default_projection_stream("127.0.0.1:7200"), "127.0.0.1");
        assert_eq!(default_projection_stream(" [::1]:7200 "), "::1");
    }

    #[test]
    fn disabled_store_reports_disabled_and_rejects_queries() {
        let store = ProjectionHistoryStore::new(None);
        assert!(!store.is_enabled());
        let store = ProjectionHistoryStore::new(Some("  ".to_string()));
        assert!(!store.is_enabled());
        let store = ProjectionHistoryStore::new(Some("postgres://example".to_string()));
        assert!(store.is_enabled());
    }

    #[test]
    fn parse_helpers_reject_malformed_values() {
        assert!(parse_u64("42".to_string()).is_ok());
        assert!(parse_u64("-1".to_string()).is_err());
        assert!(parse_u128("340282366920938463463374607431768211455".to_string()).is_ok());
        assert!(parse_u64_i64(-1).is_err());
        assert!(parse_fixed("1.25").is_ok());
        assert!(parse_fixed("nope").is_err());
        assert!(u64_to_i64(u64::MAX).is_err());
        assert_ne!(SystemClock::now_ms(), 0);
    }

    #[test]
    fn order_select_uses_the_product_table() {
        let spot = ProjectionHistoryStore::order_select(false);
        assert!(spot.contains("FROM spot_order_history"));
        assert!(spot.contains("spot_fills"));
        assert!(spot.contains("f.target_id = o.target_id"));
        let perp = ProjectionHistoryStore::order_select(true);
        assert!(perp.contains("FROM perp_order_history"));
        assert!(perp.contains("NULL::text AS filled_notional"));
    }

    #[test]
    fn fill_page_sql_uses_the_product_table_and_pushdown_predicates() {
        let spot = ProjectionHistoryStore::fills_page_sql(false);
        assert!(spot.contains("FROM spot_fills"));
        assert!(spot.contains("target_id = CAST($2::text AS numeric(39, 0))"));
        assert!(spot.contains("$4::text IS NULL OR order_sequence"));
        assert!(spot.contains("time_ms >= $6"));
        assert!(spot.contains("time_ms <= $7"));
        assert!(spot.contains("$8 = 1 AND trade_id <"));
        assert!(spot.contains("$8 = 2 AND (trade_id, order_sequence) <"));
        assert!(spot.contains("$8 = 3 AND (time_ms, trade_id, order_sequence) <"));
        assert!(spot.contains("ORDER BY time_ms DESC, trade_id DESC, order_sequence DESC"));
        assert!(spot.contains("LIMIT $12"));
        assert!(spot.contains("realized_pnl::text"));

        let perp = ProjectionHistoryStore::fills_page_sql(true);
        assert!(perp.contains("FROM perp_fills"));
        assert!(perp.contains("instrument_id = CAST($2::text AS numeric(39, 0))"));
    }

    #[test]
    fn grid_and_income_fill_sql_scope_and_order_queries() {
        let range = ProjectionHistoryStore::fills_for_order_range_sql(false);
        assert!(range.contains("order_id >= CAST($4::text AS numeric(39, 0))"));
        assert!(range.contains("order_id < CAST($5::text AS numeric(39, 0))"));
        assert!(range.contains("ORDER BY time_ms ASC, trade_id ASC"));

        let income = ProjectionHistoryStore::income_fills_page_sql(true);
        assert!(income.contains("FROM perp_fills"));
        assert!(!income.contains("time_ms::text"));
        assert!(income.contains("time_ms <= $6"));
        assert!(income.contains("time_ms = $6 AND trade_id < CAST($7::text AS numeric(39, 0))"));
        assert!(income.contains("realized_pnl <> 0"));
        assert!(income.contains("fee <> 0"));
        assert!(income.contains("LIMIT $10"));
    }

    #[test]
    fn income_cursor_parses_time_and_trade_id() {
        assert_eq!(
            ProjectionHistoryStore::income_cursor_params(Some(
                "1700000000500:00000000000000008000"
            ))
            .unwrap(),
            (Some(1_700_000_000_500i64), Some("8000".to_string()))
        );
        assert_eq!(
            ProjectionHistoryStore::income_cursor_params(None).unwrap(),
            (None, None)
        );
        assert_eq!(
            ProjectionHistoryStore::income_cursor_params(Some("bad-cursor")).unwrap(),
            (None, None)
        );
        assert_eq!(
            ProjectionHistoryStore::income_cursor_params(Some("123:not-a-number")).unwrap(),
            (None, None)
        );
    }

    #[test]
    fn fill_cursor_maps_all_opaque_cursor_shapes() {
        for (cursor, expected_mode) in [
            (None, 0),
            (Some(FillCursor::TradeOnly(7)), 1),
            (
                Some(FillCursor::TiedTrade {
                    trade_id: 7,
                    order_sequence: 11,
                }),
                2,
            ),
            (
                Some(FillCursor::TimeKey {
                    time: 1_700_000_000_000,
                    trade_id: 7,
                    order_sequence: 11,
                }),
                3,
            ),
        ] {
            let params = ProjectionHistoryStore::fill_cursor_params(cursor).unwrap();
            assert_eq!(params.mode, expected_mode);
            if params.mode >= 1 {
                assert_eq!(params.trade_id.as_deref(), Some("7"));
            }
            if params.mode >= 2 {
                assert_eq!(params.order_sequence.as_deref(), Some("11"));
            }
            if params.mode == 3 {
                assert_eq!(params.time, Some(1_700_000_000_000_i64));
            }
        }
    }

    fn spot_entry(seq: u64, order_id: u128) -> matchengine_ledger::projection::ProjectionEntry {
        use matchengine_ledger::projection::ProjectedFill;
        use matchengine_ledger::projection::ProjectedOrder;
        use matchengine_ledger::projection::ProjectionDelta;
        use matchengine_ledger::projection::ProjectionEntry;
        use matchengine_ledger::types::OrderIntent;
        use matchengine_ledger::types::OrderSide;
        use matchengine_ledger::types::OrderState;
        use matchengine_raft::order_book::Order;
        use matchengine_raft::order_book::OrderSide as EngineSide;
        use matchengine_raft::order_book::OrderType;
        let mut engine_order = Order::new(
            EngineSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(2),
            0,
        );
        engine_order.symbol_id = 1;
        engine_order.timestamp = 1_700_000_000_000;
        engine_order.tif = matchengine_raft::order_book::TimeInForce::Gtc;
        engine_order.stop_price = Fixed::from_units(90);
        engine_order.display_volume = Fixed::from_units(1);
        engine_order.volume_unit = matchengine_raft::order_book::VolumeUnit::Base;
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id + 1,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: 11,
            quote_asset: 12,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::from_units(1),
            placement_price: Fixed::from_units(100),
            placement_volume: Fixed::from_units(2),
            placement_hold_amount: Fixed::from_units(200),
            hold_id: order_id + 2,
            hold_asset: 12,
            hold_amount: Fixed::from_units(200),
            state: OrderState::PartiallyFilled,
            cancel_pending: false,
            engine_id: Some(1),
            engine_sequence: Some(order_id as u64),
            pending_amend: None,
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        let projected = ProjectedOrder {
            intent,
            client_order_id: Some("spot-buy".to_string()),
        };
        let fill = ProjectedFill {
            target: 1,
            engine_id: 1,
            log_index: 7,
            ordinal: 0,
            order_id,
            order_sequence: order_id as u64,
            user: 7,
            client_order_id: Some("spot-buy".to_string()),
            side: OrderSide::Buy,
            is_maker: false,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            fee: Fixed::from_raw(10_000_000_000_000_000),
            fee_asset: 11,
            realized_pnl: Fixed::ZERO,
            time_ms: 1_700_000_000_000,
        };
        let _ = OrderType::Limit;
        ProjectionEntry {
            seq,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                orders: vec![(order_id, Some(projected.clone()))],
                order_history: vec![(order_id, projected)],
                fills: vec![fill],
                ..ProjectionDelta::default()
            },
        }
    }

    fn perp_entry(
        seq: u64,
        order_id: u128,
    ) -> matchengine_perp_ledger::projection::ProjectionEntry {
        use matchengine_perp_ledger::projection::ProjectedFill;
        use matchengine_perp_ledger::projection::ProjectedOrder;
        use matchengine_perp_ledger::projection::ProjectionDelta;
        use matchengine_perp_ledger::projection::ProjectionEntry;
        use matchengine_perp_ledger::types::BridgeDirection;
        use matchengine_perp_ledger::types::BridgeState;
        use matchengine_perp_ledger::types::BridgeTransfer;
        use matchengine_perp_ledger::types::OrderIntent;
        use matchengine_perp_ledger::types::OrderSide;
        use matchengine_perp_ledger::types::OrderState;
        use matchengine_raft::order_book::Order;
        use matchengine_raft::order_book::OrderSide as EngineSide;
        let mut engine_order = Order::new(
            EngineSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        engine_order.timestamp = 1_700_000_000_500;
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id + 1,
            user: 7,
            instrument: 1,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            filled_volume: Fixed::from_units(1),
            reduce_only: false,
            leverage: 10,
            hold_id: order_id + 2,
            hold_asset: 12,
            hold_amount: Fixed::from_units(10),
            state: OrderState::Filled,
            cancel_pending: false,
            pending_amend: None,
            engine_id: Some(1),
            engine_sequence: Some(20),
            cell: 0,
            decision_id: None,
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        let projected = ProjectedOrder {
            intent,
            client_order_id: Some("perp-buy".to_string()),
            target: 1,
        };
        let fill = ProjectedFill {
            target: 1,
            engine_id: 1,
            log_index: 8,
            ordinal: 0,
            order_id,
            order_sequence: 20,
            user: 7,
            instrument: 1,
            client_order_id: Some("perp-buy".to_string()),
            side: OrderSide::Buy,
            is_maker: false,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            fee: Fixed::from_raw(10_000_000_000_000_000),
            fee_asset: 12,
            realized_pnl: Fixed::from_units(5),
            time_ms: 1_700_000_000_500,
        };
        let transfer = BridgeTransfer {
            transfer_id: 40,
            user: 7,
            asset: 12,
            amount: Fixed::from_units(25),
            direction: BridgeDirection::Deposit,
            state: BridgeState::Complete,
            reason: String::new(),
            created_ms: 1_700_000_000_100,
            updated_ms: 1_700_000_000_200,
            updated_seq: seq,
        };
        ProjectionEntry {
            seq,
            entry_no: 0,
            ok: true,
            command_payload: Vec::new(),
            response_payload: Vec::new(),
            delta: ProjectionDelta {
                orders: vec![(order_id, projected)],
                fills: vec![fill],
                transfers: vec![(40, transfer)],
            },
        }
    }

    #[tokio::test]
    async fn postgres_queries_read_projected_spot_and_perp_history() {
        let Ok(url) = std::env::var("PROJECTOR_TEST_POSTGRES_URL") else {
            eprintln!("PROJECTOR_TEST_POSTGRES_URL not set; skipping history PostgreSQL test");
            return;
        };
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut client = matchengine_ledger::projector::connect(&url).await.unwrap();
        matchengine_ledger::projector::migrate(&mut client)
            .await
            .unwrap();
        matchengine_perp_ledger::projector::migrate(&mut client)
            .await
            .unwrap();

        let spot_stream = format!("bff-spot-{suffix}");
        let spot_entries = vec![spot_entry(1, 10), spot_entry(2, 11)];
        let spot_page = matchengine_ledger::projection::ProjectionFeedPage {
            after_seq: 0,
            head_seq: 2,
            floor_seq: 0,
            entries: spot_entries,
            snapshot: None,
        };
        matchengine_ledger::projector::apply_page(&mut client, &spot_stream, &spot_page)
            .await
            .unwrap();
        let perp_stream = format!("bff-perp-{suffix}");
        let perp_page = matchengine_perp_ledger::projection::ProjectionFeedPage {
            after_seq: 0,
            head_seq: 1,
            floor_seq: 0,
            entries: vec![perp_entry(1, 20)],
            snapshot: None,
        };
        matchengine_perp_ledger::projector::apply_page(&mut client, &perp_stream, &perp_page)
            .await
            .unwrap();
        drop(client);

        let store = ProjectionHistoryStore::new(Some(url));
        let orders = store
            .orders_page(OrderQuery {
                stream: spot_stream.clone(),
                perp: false,
                filter_id: 1,
                user: 7,
                before_seq: None,
                from_id: None,
                start_time: None,
                end_time: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].order_id, 11);
        assert_eq!(orders[0].filled_notional, Some(Fixed::from_units(100)));
        assert_eq!(orders[0].client_order_id.as_deref(), Some("spot-buy"));
        assert_eq!(orders[0].engine_sequence, Some(11));
        let exact = store
            .order_by_sequence(&spot_stream, false, 1, 7, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exact.order_id, 10);
        let spot_fill_query = |cursor, limit| FillQuery {
            stream: &spot_stream,
            perp: false,
            filter_id: 1,
            user: 7,
            order_sequence: None,
            from_trade_id: None,
            start_time: None,
            end_time: None,
            cursor,
            limit,
        };
        let fills = store.fills_page(spot_fill_query(None, 10)).await.unwrap();
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].trade_id, 7_000);
        assert_eq!(fills[0].fee_asset, 11);
        assert_eq!(fills[0].order_sequence, 11);
        assert_eq!(fills[1].order_sequence, 10);
        assert_eq!(fills[0].realized_pnl, Fixed::ZERO);
        // Keyset pagination returns exactly one row per page even though both
        // fills share a trade id.
        let first_page = store.fills_page(spot_fill_query(None, 1)).await.unwrap();
        assert_eq!(first_page.len(), 1);
        assert_eq!(first_page[0].order_sequence, 11);
        let second_page = store
            .fills_page(spot_fill_query(
                Some(FillCursor::TimeKey {
                    time: 1_700_000_000_000,
                    trade_id: 7_000,
                    order_sequence: 11,
                }),
                1,
            ))
            .await
            .unwrap();
        assert_eq!(second_page.len(), 1);
        assert_eq!(second_page[0].order_sequence, 10);
        let filtered = store
            .fills_page(FillQuery {
                order_sequence: Some(10),
                ..spot_fill_query(None, 10)
            })
            .await
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].order_sequence, 10);
        let grid_fills = store
            .fills_for_order_range(&spot_stream, false, 1, 7, 10, 12, None, None)
            .await
            .unwrap();
        assert_eq!(
            grid_fills
                .iter()
                .map(|fill| fill.order_sequence)
                .collect::<Vec<_>>(),
            vec![10, 11]
        );
        // The bounded pool serves concurrent pages without serializing them
        // behind one client.
        let concurrent =
            futures::future::join_all((0..6).map(|_| store.fills_page(spot_fill_query(None, 10))))
                .await;
        assert!(
            concurrent
                .iter()
                .all(|page| page.as_ref().is_ok_and(|rows| rows.len() == 2))
        );
        assert!(store.idle.lock().await.len() <= HISTORY_POOL_SIZE);

        let porders = store
            .orders_page(OrderQuery {
                stream: perp_stream.clone(),
                perp: true,
                filter_id: 1,
                user: 7,
                before_seq: None,
                from_id: None,
                start_time: None,
                end_time: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(porders.len(), 1);
        assert_eq!(porders[0].client_order_id.as_deref(), Some("perp-buy"));
        assert_eq!(porders[0].filled_notional, None);
        let pfills = store
            .fills_page(FillQuery {
                stream: &perp_stream,
                perp: true,
                filter_id: 1,
                user: 7,
                order_sequence: None,
                from_trade_id: None,
                start_time: None,
                end_time: None,
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(pfills.len(), 1);
        assert_eq!(pfills[0].trade_id, 8_000);
        assert_eq!(pfills[0].fee_asset, 12);
        assert_eq!(pfills[0].realized_pnl, Fixed::from_units(5));
        let income = store
            .income_fills_page(&perp_stream, true, 1, 7, true, true, None, None, None, 10)
            .await
            .unwrap();
        assert_eq!(income.len(), 1);
        assert_eq!(income[0].realized_pnl, Fixed::from_units(5));
        let income_cursor = format!("{}:{:020}", 1_700_000_000_500u64, 8_000u64);
        let after_income = store
            .income_fills_page(
                &perp_stream,
                true,
                1,
                7,
                true,
                true,
                None,
                None,
                Some(&income_cursor),
                10,
            )
            .await
            .unwrap();
        assert!(after_income.is_empty());
        // A request with no fill income types never queries the table.
        let no_types = store
            .income_fills_page(&perp_stream, true, 1, 7, false, false, None, None, None, 10)
            .await
            .unwrap();
        assert!(no_types.is_empty());
        let transfers = store
            .completed_transfers(&perp_stream, 7, 10)
            .await
            .unwrap();
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers[0].transfer_id, 40);
        assert_eq!(transfers[0].amount, Fixed::from_units(25));
        assert_eq!(transfers[0].direction, "deposit");
    }
}
