use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;

// An inherited slice keeps its place within the original purchase. Splitting
// then moving it repeatedly must not move cost atoms between the fragments.
#[derive(Debug)]
struct Origin {
    seq: i64,
    wallet: String,
    created: i64,
    reason: String,
    qty: i128,
    cost: Option<i128>,
}
#[derive(Debug, Default, Clone)]
pub(super) struct Provenance {
    root: Option<Arc<Origin>>,
    offset: i128,
    hops: usize,
}
impl Provenance {
    pub(super) fn data(&self) -> Value {
        match &self.root {
            None => Value::Null,
            Some(root) => {
                json!({"wallet":root.wallet,"seq":root.seq.to_string(),"reason":root.reason,"created":root.created,
                "quantity":fmt_wide(root.qty),"cost":root.cost.map(fmt_wide),"offset":fmt_wide(self.offset),"hops":self.hops})
            }
        }
    }
    pub(super) fn piece(&self, lot: &Lot, from: &str) -> Self {
        Self {
            root: Some(self.root.clone().unwrap_or_else(|| {
                Arc::new(Origin {
                    seq: lot.seq,
                    wallet: from.to_owned(),
                    created: lot.created,
                    reason: lot.reason.clone(),
                    qty: lot.qty,
                    cost: lot.cost,
                })
            })),
            offset: self.offset + lot.qty - lot.left,
            hops: self.hops,
        }
    }
    pub(super) fn basis(&self, l: &Lot) -> Result<Option<i128>> {
        let (qty, cost) = match &self.root {
            Some(x) => (x.qty, x.cost),
            None => (l.qty, l.cost),
        };
        let end = self.offset + l.qty;
        ensure(
            self.offset >= 0 && end <= qty && l.left >= 0 && l.left <= l.qty,
            GAP,
        )?;
        cost.map(|c| Ok(share(c, end, qty)? - share(c, end - l.left, qty)?))
            .transpose()
    }
}
struct Receipt {
    debit: i64,
    reference: String,
    from: String,
    reason: String,
    amount: i128,
    parts: Vec<Lot>,
}
// A single original atom identifies the exact chain through every split.
// Discover it first and then follow it under the same read transaction.
// Retaining the ancestry of every fragment would require space proportional
// to the number of lots times the number of transfers.
#[derive(Clone, Copy)]
pub(super) struct Needle {
    root: i64,
    offset: i128,
    credit: i64,
    hops: usize,
}
impl Needle {
    fn follows(&self, slice: &Lot) -> bool {
        slice
            .origin
            .root
            .as_ref()
            .is_some_and(|r| r.seq == self.root)
            && slice.origin.offset <= self.offset
            && self.offset < slice.origin.offset + slice.qty
    }
}

// Restrict attribution to same-actor ledger pairs with known direction.
// A withdrawal uses the request number as its own queue so a later refund
// never consumes an older request's coins.
fn direction(reason: &str) -> Option<(&'static str, &'static str)> {
    let pairs = [
        ("账户划出", "账户划入"),
        ("活期申购", "活期申购"),
        ("活期赎回", "活期赎回"),
        ("活期奖励复投", "活期奖励复投"),
        ("活期到期转回", "活期到期转回"),
        ("逐仓结算转出", "逐仓结算转入"),
        ("逐仓自动补仓划出", "逐仓自动补仓划入"),
        ("多账户还款划出", "多账户还款划入"),
        ("链上提币申请", "提币待核销"),
        ("解除提币占用", "提币退回资金账户"),
    ];
    pairs
        .into_iter()
        .find(|(a, b)| reason == *a || reason == *b)
}
fn valid_route(out: &str, from: &str, to: &str) -> bool {
    if from == to {
        return false;
    }
    match out {
        "账户划出" => wallet(from) && wallet(to),
        "活期申购" => matches!(from, "spot" | "funding") && to == "earn",
        "活期赎回" => from == "earn" && matches!(to, "spot" | "funding"),
        "活期到期转回" => from == "earn" && to == "spot",
        "活期奖励复投" => from == "spot" && to == "earn",
        "逐仓结算转出" => from.starts_with("margin:") && to == "spot",
        "逐仓自动补仓划出" => from == "spot" && to.starts_with("margin:"),
        "多账户还款划出" => matches!(from, "spot" | "funding") && to.starts_with("margin:"),
        "链上提币申请" => from == "funding" && to == "withdrawal",
        "解除提币占用" => from == "withdrawal" && to == "funding",
        _ => false,
    }
}
#[derive(Default)]
pub(super) struct Replay {
    pub(super) spot: Book,
    other: BTreeMap<String, Book>,
    pending: Option<Receipt>,
    withdrawals: BTreeMap<String, Inventory>,
    pub(super) needle: Option<Needle>,
    last: i64,
}
impl Replay {
    pub(super) fn step(
        &mut self,
        r: &SqliteRow,
        asset: &str,
        view: &str,
        event: Option<i64>,
        page: &mut Page,
    ) -> Result<()> {
        let seq = r.get::<i64, _>("seq");
        ensure(seq > self.last, GAP)?;
        self.last = seq;
        let w = r.get::<&str, _>("wallet");
        let reference = r.get::<&str, _>("ref");
        let spot = w == "spot";
        let book = if spot {
            &mut self.spot
        } else {
            self.other.entry(w.to_owned()).or_default()
        };
        let Some(item) = book.read(r, asset)? else {
            ensure(
                self.pending.is_none() && direction(r.get("reason")).is_none(),
                GAP,
            )?;
            return Ok(());
        };
        let qty = item.quantity;
        let reason = item.reason;
        let chosen = spot && event == Some(seq);
        let Some((out, input)) = direction(reason) else {
            ensure(self.pending.is_none(), GAP)?;
            if w == "withdrawal" {
                ensure(
                    reason == "链上提币最终到账" && qty < 0 && r.get::<i64, _>("free_delta") == 0,
                    GAP,
                )?;
                let inv = self.withdrawals.remove(reference).ok_or_else(|| bad(GAP))?;
                ensure(inv.known + inv.unknown == -qty, GAP)?;
                return Ok(());
            }
            return book.apply(
                item,
                if spot { view } else { "other" },
                if spot && view == "sources" {
                    event
                } else {
                    None
                },
                page,
            );
        };
        ensure(
            !reference.is_empty()
                && qty != 0
                && (if w == "withdrawal" {
                    r.get::<i64, _>("free_delta") == 0
                } else {
                    r.get::<i64, _>("held_delta") == 0
                }),
            GAP,
        )?;
        if qty < 0 {
            ensure(self.pending.is_none() && reason == out, GAP)?;
            let mut release = if w == "withdrawal" {
                Some(self.withdrawals.remove(reference).ok_or_else(|| bad(GAP))?)
            } else {
                None
            };
            let inv = release.as_mut().unwrap_or(&mut book.inventory);
            // The reward debit follows its own spot credit. It is never allowed
            // to draw an older purchased lot, even if both have the same amount.
            let roll = out == "活期奖励复投";
            if roll {
                let latest = inv.lots.back().ok_or_else(|| bad(GAP))?;
                ensure(
                    spot && latest.reason == "活期奖励到账"
                        && latest.cost.is_none()
                        && latest.left >= -qty
                        && r.get::<Option<i64>, _>("rolled_reward") == Some(latest.seq)
                        && r.get::<Option<i64>, _>("rolled_debit") == Some(seq),
                    GAP,
                )?;
            }
            let mut parts = Vec::new();
            let used = inv.split(
                -qty,
                (chosen && view == "sources").then_some(&mut *page),
                Some((w, &mut parts)),
                roll,
            )?;
            if w == "withdrawal" {
                ensure(inv.lots.is_empty(), GAP)?
            }
            if chosen && view == "sources" {
                book.target = Some(item.value(&used, None, None));
            }
            if spot && view == "history" {
                page.push(seq, || item.value(&used, None, None))
            }
            self.pending = Some(Receipt {
                debit: seq,
                reference: reference.to_owned(),
                from: w.to_owned(),
                reason: reason.to_owned(),
                amount: -qty,
                parts,
            });
            return Ok(());
        }
        let packet = self.pending.take().ok_or_else(|| bad(GAP))?;
        ensure(
            reason == input
                && packet.reason == out
                && packet.reference == reference
                && packet.amount == qty
                && valid_route(out, &packet.from, w),
            GAP,
        )?;
        if out == "活期奖励复投" {
            ensure(r.get::<Option<i64>, _>("rolled_credit") == Some(seq), GAP)?
        }
        if view == "trace"
            && let Some(s) = self.needle
            && seq <= s.credit
            && packet.parts.iter().any(|l| s.follows(l))
        {
            page.push(seq,||json!({"seq":seq.to_string(),"created":item.created,"reference":packet.reference,
            "debit":packet.debit.to_string(),"from":packet.from,"to":w,"reason":reason,"quantity":fmt_wide(qty)}));
        }
        let inv = if w == "withdrawal" {
            ensure(!self.withdrawals.contains_key(reference), GAP)?;
            self.withdrawals.entry(reference.to_owned()).or_default()
        } else {
            &mut book.inventory
        };
        let (known, cost) = (inv.known, inv.cost);
        let count = packet.parts.len();
        for mut slice in packet.parts {
            slice.seq = seq;
            slice.created = item.created;
            slice.reason = reason.to_owned();
            slice.origin.hops += 1;
            inv.receive(slice)?;
            let l = inv.lots.back().ok_or_else(|| bad(GAP))?;
            if spot && view == "path" && event == Some(l.rank) {
                book.target = Some(l.part(l.qty, l.cost, 0));
                self.needle = Some(Needle {
                    root: l.origin.root.as_ref().ok_or_else(|| bad(GAP))?.seq,
                    offset: l.origin.offset,
                    credit: l.seq,
                    hops: l.origin.hops,
                });
            }
            if chosen && view == "received" {
                page.push(l.rank, || l.part(l.qty, l.cost, 0));
            }
        }
        if spot && (view == "history" || (view == "received" && chosen)) {
            let priced = inv.known - known;
            let make = || {
                let mut info = item.value(&Allocation::default(), None, None);
                info["carry"] = json!({"from":packet.from,"debit":packet.debit.to_string(),"reference":packet.reference,"lots":count});
                info["known"] = json!(fmt_wide(priced));
                info["cost"] = json!((priced > 0).then(|| fmt_wide(inv.cost - cost)));
                info
            };
            if view == "history" {
                page.push(seq, make)
            } else {
                book.target = Some(make())
            }
        }
        Ok(())
    }
    pub(super) async fn trace(
        c: &mut SqliteConnection,
        owner: &str,
        asset: &str,
        needle: Needle,
        page: &mut Page,
    ) -> Result<()> {
        let mut pass = Replay {
            needle: Some(needle),
            ..Replay::default()
        };
        let mut rows = sqlx::query(include_str!("../basis.sql"))
            .bind(owner)
            .bind(asset)
            .fetch(c);
        while let Some(r) = rows.try_next().await? {
            pass.step(&r, asset, "trace", None, page)?;
            if pass.last == needle.credit {
                break;
            }
        }
        ensure(
            pass.last == needle.credit && page.count == needle.hops && page.count > 0,
            GAP,
        )
    }
    pub(super) async fn finish(
        mut self,
        c: &mut SqliteConnection,
        owner: &str,
        asset: &str,
        through: i64,
    ) -> Result<Book> {
        ensure(self.pending.is_none() && self.spot.through == through, GAP)?;
        self.spot.check(balance(c, owner, "spot", asset).await?)?;
        for (w, book) in &mut self.other {
            if w == "withdrawal" {
                for inv in self.withdrawals.values() {
                    book.inventory.known += inv.known;
                    book.inventory.unknown += inv.unknown;
                }
            }
            book.check(balance(c, owner, w, asset).await?)?;
        }
        Ok(self.spot)
    }
}
