// Admission is local to each Rust process. The ledger transaction remains the
// authority for device access, idempotency, price/time priority and balances.
use crate::core::*;
use axum::{
    Json,
    http::{StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
mod retries;
pub use retries::enter;

#[derive(Clone, Copy, PartialEq)]
pub enum Lane {
    Ordinary,
    Reduce,
}
pub fn lane(v: &Value) -> Option<Lane> {
    Some(match v["kind"].as_str()? {
        "order" | "balance_order"
            if v["venue"] == "perp"
                && v["intent"] == "close"
                && v["contract"].as_str().is_some_and(|id| !id.is_empty()) =>
        {
            Lane::Reduce
        }
        "scaled_cancel" | "grid_stop" => Lane::Reduce,
        "scaled_order" if v["terms"]["spec"]["contract"].is_string() => Lane::Reduce,
        "scaled_order" => Lane::Ordinary,
        "spot_grid" => Lane::Ordinary,
        "twap_control" if v["action"] == "cancel" || v["action"] == "pause" => Lane::Reduce,
        "twap" if v["terms"]["spec"]["contract"].is_string() => Lane::Reduce,
        "twap" | "twap_control" => Lane::Ordinary,
        "margin_exit"
        | "trade_cooling"
        | "cancel_order"
        | "convert_cancel"
        | "cancel_all_orders"
        | "cancel_spot_condition"
        | "cancel_spot_list"
        | "cancel_perp_conditional"
        | "cancel_entry_exit"
        | "cancel_position_exit"
        | "pnl_target"
        | "pnl_target_cancel"
        | "position_reduce"
        | "position_close_all"
        | "stop_close_all" => Lane::Reduce,
        "order"
        | "balance_order"
        | "perp_conditional"
        | "perp_entry_order"
        | "spot_trailing_list"
        | "spot_trailing_condition"
        | "spot_peg_condition"
        | "spot_peg_list"
        | "iceberg_order"
        | "spot_peg_order"
        | "spot_peg_amend"
        | "spot_order_list"
        | "convert_accept"
        | "convert_plan"
        | "convert_resume"
        | "convert_inventory"
        | "amend_order"
        | "spot_condition"
        | "reduce_spot_list"
        | "reduce_spot_condition"
        | "position_exit"
        | "position_reverse"
        | "position_margin"
        | "position_leverage"
        | "leverage_batch"
        | "position_guard" => Lane::Ordinary,
        _ => return None,
    })
}

#[derive(Clone)]
pub struct Queue(Arc<Mutex<State>>);
type Waiting = VecDeque<(u64, oneshot::Sender<()>)>;
struct State {
    instance: String,
    started_ms: i64,
    total_limit: usize,
    account_limit: usize,
    total: usize,
    peak: usize,
    accounts: HashMap<String, usize>,
    ordinary: Waiting,
    reductions: Waiting,
    active: Option<u64>,
    sequence: u64,
    consecutive: u8,
    account_refusals: u64,
    total_refusals: u64,
    replays: u64,
    retries: retries::Registry,
}
impl State {
    fn dispatch(&mut self) {
        // After four preferred grants the oldest ordinary request gets a turn.
        while self.active.is_none() {
            let reduce =
                !self.reductions.is_empty() && (self.ordinary.is_empty() || self.consecutive < 4);
            let list = if reduce {
                &mut self.reductions
            } else {
                &mut self.ordinary
            };
            let Some((id, tx)) = list.pop_front() else {
                return;
            };
            if tx.send(()).is_ok() {
                self.active = Some(id);
                self.consecutive = if reduce {
                    self.consecutive.saturating_add(1)
                } else {
                    0
                };
            }
        }
    }
}
fn limit(key: &str, fallback: usize) -> Result<usize> {
    match std::env::var(key) {
        Ok(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (2..=65536).contains(n))
            .ok_or_else(|| bad(&format!("{key} 须为 2 至 65536 的整数"))),
        Err(std::env::VarError::NotPresent) => Ok(fallback),
        Err(_) => Err(bad(&format!("{key} 无效"))),
    }
}
fn usable(n: usize, lane: Lane) -> usize {
    if lane == Lane::Reduce {
        n
    } else {
        n - (n / 8).max(1)
    }
}
impl Queue {
    pub fn configured() -> Result<Self> {
        let total = limit("EXCHANGE_TRADING_INFLIGHT", 256)?;
        let account = limit("EXCHANGE_ACCOUNT_INFLIGHT", 32.min(total))?;
        ensure(account <= total, "单账户委托并发上限须小于等于本进程总上限")?;
        Ok(Self::new(total, account))
    }
    fn new(total_limit: usize, account_limit: usize) -> Self {
        Self(Arc::new(Mutex::new(State {
            instance: id(),
            started_ms: now_ms(),
            total_limit,
            account_limit,
            total: 0,
            peak: 0,
            accounts: HashMap::new(),
            ordinary: VecDeque::new(),
            reductions: VecDeque::new(),
            active: None,
            sequence: 0,
            consecutive: 0,
            account_refusals: 0,
            total_refusals: 0,
            replays: 0,
            retries: Default::default(),
        })))
    }
    pub(super) fn enter(
        &self,
        owner: String,
        lane: Lane,
        signature: String,
    ) -> std::result::Result<Ticket, Refusal> {
        let mut s = self.0.lock().unwrap();
        self.reserve(&mut s, owner, lane, signature)
    }
    fn reserve(
        &self,
        s: &mut State,
        owner: String,
        lane: Lane,
        signature: String,
    ) -> std::result::Result<Ticket, Refusal> {
        if s.accounts.get(&owner).copied().unwrap_or(0) >= usable(s.account_limit, lane) {
            s.account_refusals += 1;
            return Err(Refusal::Account);
        }
        if s.total >= usable(s.total_limit, lane) {
            s.total_refusals += 1;
            return Err(Refusal::Process);
        }
        *s.accounts.entry(owner.clone()).or_default() += 1;
        s.total += 1;
        s.peak = s.peak.max(s.total);
        Ok(Ticket {
            queue: self.clone(),
            owner,
            lane,
            signature,
            pending: None,
        })
    }
    pub fn stats(&self) -> Value {
        let s = self.0.lock().unwrap();
        let mut stats = json!({"instance":s.instance,"startedMs":s.started_ms,"sampledAtMs":now_ms(),"inFlight":s.total,"peak":s.peak,"accounts":s.accounts.len(),"capacity":s.total_limit,"ordinaryCapacity":usable(s.total_limit,Lane::Ordinary),
            "accountCapacity":s.account_limit,"ordinaryAccountCapacity":usable(s.account_limit,Lane::Ordinary),
            "waitingOrders":s.ordinary.len(),"waitingReductions":s.reductions.len(),"accountBusy":s.account_refusals,"processBusy":s.total_refusals,"replayed":s.replays});
        s.retries.report(&mut stats);
        stats
    }
}
pub enum Refusal {
    Account,
    Process,
}
impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, scope) = match self {
            Self::Account => (StatusCode::TOO_MANY_REQUESTS, "account"),
            Self::Process => (StatusCode::SERVICE_UNAVAILABLE, "process"),
        };
        (
            status,
            [(RETRY_AFTER, "1")],
            Json(
                json!({"code":"TRADE_QUEUE_BUSY","scope":scope,"retryAfterMs":1000,
            "error":"委托请求繁忙，请先查询本次回报，稍后可按原编号重试"}),
            ),
        )
            .into_response()
    }
}
pub struct Ticket {
    queue: Queue,
    pub owner: String,
    lane: Lane,
    pub signature: String,
    pending: Option<retries::Leader>,
}
impl Drop for Ticket {
    fn drop(&mut self) {
        let mut s = self.queue.0.lock().unwrap();
        if let Some(leader) = &self.pending {
            s.retries.remove(leader);
        }
        if let Some(count) = s.accounts.get_mut(&self.owner) {
            *count -= 1;
            if *count == 0 {
                s.accounts.remove(&self.owner);
            }
        }
        s.total -= 1;
    }
}
impl Ticket {
    pub fn ordinary(&self) -> bool {
        self.lane == Lane::Ordinary
    }
    pub fn failed(&self, error: &Error) {
        if let Some(leader) = &self.pending {
            leader.failed(error);
        }
    }
    pub async fn turn(&self) -> Turn {
        let (turn, rx) = {
            let mut s = self.queue.0.lock().unwrap();
            s.sequence += 1;
            let id = s.sequence;
            let turn = Turn {
                queue: self.queue.clone(),
                id,
                lane: self.lane,
            };
            if s.active.is_none() {
                s.active = Some(id);
                s.consecutive = if self.lane == Lane::Reduce {
                    s.consecutive.saturating_add(1)
                } else {
                    0
                };
                return turn;
            }
            let (tx, rx) = oneshot::channel();
            (if self.lane == Lane::Reduce {
                &mut s.reductions
            } else {
                &mut s.ordinary
            })
            .push_back((id, tx));
            (turn, rx)
        };
        // Keeping the turn alive here unlinks both cancelled waiters and an unclaimed grant.
        rx.await
            .expect("live trading queue dropped its writer turn");
        turn
    }
}
pub struct Turn {
    queue: Queue,
    id: u64,
    lane: Lane,
}
impl Drop for Turn {
    fn drop(&mut self) {
        let mut s = self.queue.0.lock().unwrap();
        if s.active == Some(self.id) {
            s.active = None;
            s.dispatch();
        } else {
            let wait = if self.lane == Lane::Reduce {
                &mut s.reductions
            } else {
                &mut s.ordinary
            };
            if let Some(i) = wait.iter().position(|(n, _)| *n == self.id) {
                wait.remove(i);
            }
        }
    }
}
pub enum Entry {
    Granted(Ticket),
    Stored(Value),
    Busy(Refusal),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn dropped_waiter_releases_capacity_and_reductions_do_not_starve_regular_orders() {
        let q = Queue::new(32, 16);
        let ticket = |name: &str, lane| q.enter(name.into(), lane, String::new()).ok().unwrap();
        let first = ticket("owner", Lane::Ordinary);
        let hold = first.turn().await;
        let (log, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut jobs = Vec::new();
        for i in 0..9 {
            let lane = if i < 3 { Lane::Ordinary } else { Lane::Reduce };
            let t = ticket(&i.to_string(), lane);
            let report = log.clone();
            jobs.push(tokio::spawn(async move {
                let _g = t.turn().await;
                report.send(i).unwrap();
            }));
            loop {
                let s = q.stats();
                if s["waitingOrders"].as_u64().unwrap() + s["waitingReductions"].as_u64().unwrap()
                    == i + 1
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        let stopped = jobs.remove(1);
        stopped.abort();
        assert!(stopped.await.is_err());
        drop(hold);
        drop(first);
        drop(log);
        let mut order = Vec::new();
        while let Some(i) = received.recv().await {
            order.push(i);
        }
        for j in jobs {
            j.await.unwrap();
        }
        assert_eq!(order, [3, 4, 5, 6, 0, 7, 8, 2]);
        assert_eq!(q.stats()["inFlight"], 0);
        assert_eq!(q.stats()["accounts"], 0);
    }
}
