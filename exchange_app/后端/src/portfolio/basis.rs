//! Read-only FIFO cost statement of a single spot pocket. No origin is assigned
//! to an unpriced deposit. Removing it must never create fictitious profit.
use super::*;
use num_bigint::BigInt;
use ring::hmac;
use sqlx::sqlite::SqliteRow;
use std::collections::VecDeque;

mod carry;
use carry::Provenance;
const GAP: &str = "现货成本与交割流水不符，请联系平台核对";
const STALE: &str = "流水或查询条件已变化，请刷新现货成本";
const PAGE: usize = 20;
const SCALE128: i128 = SCALE as i128;
fn share(n: i128, part: i128, total: i128) -> Result<i128> {
    ensure(total > 0 && part >= 0 && part <= total, GAP)?;
    if part == total {
        return Ok(n);
    }
    match n.checked_mul(part) {
        Some(v) => Ok(v / total),
        None => (BigInt::from(n) * part / total)
            .try_into()
            .map_err(|_| bad(GAP)),
    }
}
fn average(n: i128, q: i128) -> Result<Option<String>> {
    if q == 0 {
        return Ok(None);
    }
    let price: i128 = (BigInt::from(n) * SCALE128 / q)
        .try_into()
        .map_err(|_| bad(GAP))?;
    Ok(Some(fmt_wide(price)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryBasis {
    scope: Option<String>,
    uid: Option<String>,
    asset: String,
    view: Option<String>,
    event: Option<String>,
    cursor: Option<String>,
}
fn positive(s: &str) -> Result<i64> {
    s.parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == s)
        .ok_or_else(|| bad(STALE))
}
#[derive(Default)]
struct Page {
    before: Option<i64>,
    rows: VecDeque<(i64, Value)>,
    count: usize,
    more: bool,
}
impl Page {
    fn push(&mut self, seq: i64, make: impl FnOnce() -> Value) {
        self.count += 1;
        if self.before.is_some_and(|v| seq >= v) {
            return;
        }
        if self.rows.len() == PAGE {
            self.rows.pop_front();
            self.more = true;
        }
        self.rows.push_back((seq, make()));
    }
}

#[derive(Debug)]
struct Lot {
    seq: i64,
    created: i64,
    reason: String,
    qty: i128,
    cost: Option<i128>,
    left: i128,
    origin: Provenance,
    rank: i64,
}
impl Lot {
    fn basis(&self) -> Result<Option<i128>> {
        self.origin.basis(self)
    }
    fn part(&self, qty: i128, cost: Option<i128>, used: i128) -> Value {
        json!({"seq":self.seq.to_string(),"rank":self.rank.to_string(),"usedBefore":fmt_wide(used),"origin":self.origin.data(),"created":self.created,"reason":self.reason,"quantity":fmt_wide(qty),
        "cost":cost.map(fmt_wide),"initial":fmt_wide(self.qty),"initialCost":self.cost.map(fmt_wide)})
    }
}
#[derive(Default)]
struct Allocation {
    known: i128,
    cost: i128,
    legs: usize,
}
#[derive(Default)]
struct Inventory {
    lots: VecDeque<Lot>,
    serial: i64,
    known: i128,
    unknown: i128,
    cost: i128,
}
impl Inventory {
    fn receive(&mut self, mut lot: Lot) -> Result<()> {
        self.serial = self.serial.checked_add(1).ok_or_else(|| bad(GAP))?;
        lot.rank = self.serial;
        ensure(lot.basis()? == lot.cost, GAP)?;
        ensure(lot.qty > 0 && lot.left == lot.qty, GAP)?;
        if let Some(n) = lot.cost {
            ensure(n >= 0, GAP)?;
            self.known += lot.qty;
            self.cost = self.cost.checked_add(n).ok_or_else(|| bad(GAP))?;
        } else {
            self.unknown += lot.qty
        }
        self.lots.push_back(lot);
        Ok(())
    }
    fn take(&mut self, qty: i128, page: Option<&mut Page>) -> Result<Allocation> {
        self.split(qty, page, None, false)
    }
    fn split(
        &mut self,
        mut qty: i128,
        mut page: Option<&mut Page>,
        mut transfer: Option<(&str, &mut Vec<Lot>)>,
        reward: bool,
    ) -> Result<Allocation> {
        let mut a = Allocation::default();
        while qty > 0 {
            let l = if reward {
                self.lots.back_mut()
            } else {
                self.lots.front_mut()
            }
            .ok_or_else(|| bad(GAP))?;
            let n = qty.min(l.left);
            let prior = l.basis()?;
            let slice = transfer.as_ref().map(|(from, _)| l.origin.piece(l, from));
            l.left -= n;
            qty -= n;
            a.legs += 1;
            // Cumulative allocation leaves every rounding atom on the unsold lot.
            let spent = prior.zip(l.basis()?).map(|(x, y)| x - y);
            if let Some(cost) = spent {
                a.known += n;
                a.cost += cost;
                self.known -= n;
                self.cost -= cost;
            } else {
                self.unknown -= n
            }
            if let Some(p) = page.as_deref_mut() {
                p.push(l.rank, || l.part(n, spent, l.qty - l.left - n));
            }
            if let (Some(origin), Some((_, target))) = (slice, transfer.as_mut()) {
                target.push(Lot {
                    origin,
                    seq: 0,
                    created: 0,
                    reason: String::new(),
                    qty: n,
                    cost: spent,
                    left: n,
                    rank: 0,
                });
            }
            if l.left == 0 {
                if reward {
                    self.lots.pop_back();
                } else {
                    self.lots.pop_front();
                }
            }
        }
        Ok(a)
    }
}
struct Record<'a> {
    seq: i64,
    created: i64,
    reason: &'a str,
    kind: &'static str,
    quantity: i128,
    cash: Option<i128>,
    fee: i64,
    bnb: i64,
    extra: i128,
    order: Option<&'a str>,
    fill: Option<i64>,
    swap: Option<&'a str>,
}
impl Record<'_> {
    fn value(&self, allocation: &Allocation, net: Option<i128>, proceeds: Option<i128>) -> Value {
        let incoming = self.quantity > 0;
        let known = if incoming {
            if net.is_some() { self.quantity } else { 0 }
        } else {
            allocation.known
        };
        let cost = if incoming {
            net
        } else {
            (known > 0).then_some(allocation.cost)
        };
        json!({"seq":self.seq.to_string(),"created":self.created,"reason":self.reason,"kind":self.kind,
        "quantity":fmt_wide(self.quantity.abs()),"known":fmt_wide(known),"cost":cost.map(fmt_wide),
        "cash":self.cash.map(fmt_wide),"fee":fmt(self.fee),"bnb":fmt(self.bnb),"bnbValue":fmt_wide(self.extra),
        "net":net.map(fmt_wide),"proceeds":proceeds.map(fmt_wide),"realized":if self.kind=="expense"{net.map(|n|fmt_wide(-n))}else{proceeds.map(|p|fmt_wide(p-allocation.cost))},
        "sources":allocation.legs,"order":self.order,"fill":self.fill.map(|n|n.to_string()),"swap":self.swap})
    }
}
#[derive(Default)]
struct Book {
    inventory: Inventory,
    free: i64,
    held: i64,
    through: i64,
    sales: usize,
    sold: i128,
    priced: i128,
    cost: i128,
    proceeds: i128,
    unpriced: i128,
    expense: i128,
    fee_expected: Option<(i64, i64)>,
    target: Option<Value>,
}
impl Book {
    fn read<'a>(&mut self, r: &'a SqliteRow, asset: &str) -> Result<Option<Record<'a>>> {
        let get = |k: &str| r.get::<i64, _>(k);
        let opt = |k: &str| r.get::<Option<i64>, _>(k);
        let text = |k: &str| r.get::<Option<&'a str>, _>(k);
        let seq = get("seq");
        let (df, dh) = (get("free_delta"), get("held_delta"));
        let total = df as i128 + dh as i128;
        let (free, held) = (get("free_after"), get("held_after"));
        ensure(
            seq > self.through
                && self.free.checked_add(df) == Some(free)
                && self.held.checked_add(dh) == Some(held)
                && free >= 0
                && held >= 0,
            GAP,
        )?;
        self.through = seq;
        self.free = free;
        self.held = held;
        let reason = r.get::<&str, _>("reason");
        if let Some((id, n)) = self.fee_expected {
            ensure(seq <= id, GAP)?;
            if seq == id {
                ensure(reason == "成交手续费" && df == -n && dh == 0, GAP)?;
                self.fee_expected = None;
                return Ok(None);
            }
        }
        if total == 0 {
            return Ok(None);
        }
        let account = r.get::<&str, _>("wallet");
        ensure(reason != "成交手续费" || account != "spot", GAP)?;
        let mut row = Record {
            seq,
            created: get("created"),
            reason,
            kind: if total > 0 { "in" } else { "out" },
            quantity: total,
            cash: None,
            fee: 0,
            bnb: 0,
            extra: 0,
            order: None,
            fill: None,
            swap: None,
        };
        if account != "spot" && !matches!(reason, "闪兑到账" | "闪兑支付") {
            return Ok(Some(row));
        }
        match reason {
            "买入成交交割" | "卖出成交交割" => {
                let buy = reason == "买入成交交割";
                let cash = opt("cash_free")
                    .zip(opt("cash_held"))
                    .map(|(a, b)| a as i128 + b as i128)
                    .ok_or_else(|| bad(GAP))?;
                ensure(
                    (if buy {
                        total > 0 && cash < 0
                    } else {
                        total < 0 && cash > 0
                    }) && opt("cash_move").is_some_and(|id| if buy { id < seq } else { id > seq }),
                    GAP,
                )?;
                row.kind = if buy { "buy" } else { "sell" };
                row.cash = Some(cash.abs());
                row.fill = opt("fill_no");
                row.order = text("order_no");
                if opt("delivery").is_some() {
                    ensure(
                        opt("coin_move") == Some(seq) && row.fill == opt("delivery"),
                        GAP,
                    )?;
                }
                if row.fill.is_some() {
                    ensure(
                        row.order.is_some()
                            && get("qty") as i128 == total.abs()
                            && notional(get("qty"), get("price"))? as i128 == cash.abs(),
                        GAP,
                    )?;
                }
                if let Some(order) = text("charged") {
                    ensure(row.order == Some(order) && row.fill == opt("fee_fill"), GAP)?;
                    row.fee = get("paid");
                    if row.fee > 0 {
                        let id = opt("fee_move").ok_or_else(|| bad(GAP))?;
                        ensure(
                            id > seq
                                && opt("fee_paid") == Some(-row.fee)
                                && opt("fee_held") == Some(0),
                            GAP,
                        )?;
                        if buy {
                            ensure(self.fee_expected.is_none() && total >= row.fee as i128, GAP)?;
                            self.fee_expected = Some((id, row.fee));
                            row.quantity -= row.fee as i128;
                            if row.quantity == 0 {
                                row.kind = "expense"
                            }
                        } else {
                            ensure(cash >= row.fee as i128, GAP)?;
                        }
                    } else {
                        ensure(opt("fee_move").is_none(), GAP)?;
                    }
                    if let Some(bnb) = opt("bnb") {
                        if buy && asset == "BNB" {
                            ensure(
                                bnb == row.fee && opt("payment_move") == opt("fee_move"),
                                GAP,
                            )?;
                        } else {
                            ensure(
                                row.fee == 0
                                    && bnb > 0
                                    && opt("bnb_paid") == Some(-bnb)
                                    && opt("bnb_held") == Some(0)
                                    && get("bnb_rate") > 0,
                                GAP,
                            )?;
                            row.bnb = bnb;
                            row.extra = bnb as i128 * get("bnb_rate") as i128 / SCALE128;
                        }
                    }
                }
            }
            "闪兑到账" | "闪兑支付" => {
                let buy = reason == "闪兑到账";
                row.swap = text("swap");
                ensure(row.swap.is_some(), GAP)?;
                if buy {
                    ensure(
                        text("receive_wallet") == Some(account)
                            && text("target") == Some(asset)
                            && total == get("receive") as i128,
                        GAP,
                    )?;
                    if text("source") == Some("USDT") {
                        row.kind = "convertIn";
                        row.cash = Some(get("pay") as i128);
                    }
                } else {
                    ensure(
                        text("pay_wallet") == Some(account)
                            && text("source") == Some(asset)
                            && -total == get("pay") as i128,
                        GAP,
                    )?;
                    if text("target") == Some("USDT") {
                        row.kind = "convertOut";
                        row.cash = Some(get("receive") as i128);
                    }
                }
            }
            _ => {}
        }
        Ok(Some(row))
    }

    fn apply(
        &mut self,
        r: Record<'_>,
        view: &str,
        event: Option<i64>,
        page: &mut Page,
    ) -> Result<()> {
        let incoming = r.quantity >= 0;
        let net = r.cash.map(|n| {
            if incoming {
                n + r.extra
            } else {
                n - r.fee as i128 - r.extra
            }
        });
        let chosen = event == Some(r.seq);
        let mut used = Allocation::default();
        let mut proceeds = None;
        if r.quantity == 0 {
            // A fee schedule may consume the entire purchased quantity. There is
            // no lot and therefore no later sale on which to recognize this cost.
            ensure(r.kind == "expense", GAP)?;
            self.expense = self
                .expense
                .checked_add(net.ok_or_else(|| bad(GAP))?)
                .ok_or_else(|| bad(GAP))?;
        } else if incoming {
            self.inventory.receive(Lot {
                seq: r.seq,
                created: r.created,
                reason: r.reason.to_owned(),
                qty: r.quantity,
                cost: net,
                left: r.quantity,
                rank: 0,
                origin: Provenance::default(),
            })?;
        } else {
            used = self
                .inventory
                .take(-r.quantity, chosen.then_some(&mut *page))?;
            if let Some(paid) = net {
                let part = share(paid, used.known, -r.quantity)?;
                if used.known > 0 {
                    proceeds = Some(part)
                }
                self.sales += 1;
                self.sold -= r.quantity;
                self.priced += used.known;
                self.cost = self.cost.checked_add(used.cost).ok_or_else(|| bad(GAP))?;
                self.proceeds = self.proceeds.checked_add(part).ok_or_else(|| bad(GAP))?;
                self.unpriced = self
                    .unpriced
                    .checked_add(paid - part)
                    .ok_or_else(|| bad(GAP))?;
            }
            if chosen {
                self.target = Some(r.value(&used, net, proceeds));
            }
        }
        if view == "history" || (view == "sales" && !incoming && net.is_some()) {
            page.push(r.seq, || r.value(&used, net, proceeds));
        }
        Ok(())
    }
    fn check(&self, pocket: (i64, i64)) -> Result<()> {
        ensure(
            self.fee_expected.is_none()
                && pocket == (self.free, self.held)
                && self.inventory.known + self.inventory.unknown
                    == self.free as i128 + self.held as i128
                && self.inventory.cost >= 0
                && self.inventory.known >= 0
                && self.inventory.unknown >= 0,
            GAP,
        )
    }
    fn summary(&self, quote: Option<Quote>, checked: i64) -> Result<Value> {
        let i = &self.inventory;
        let price = quote.filter(|q| q.usable(checked));
        let market = price
            .filter(|_| i.known > 0)
            .map(|q| i.known * q.price as i128 / SCALE128);
        let realized = self
            .proceeds
            .checked_sub(self.cost)
            .and_then(|v| v.checked_sub(self.expense))
            .ok_or_else(|| bad(GAP))?;
        Ok(json!({
           "free":fmt(self.free),"held":fmt(self.held),"total":fmt_wide(i.known+i.unknown),
           "known":fmt_wide(i.known),"unknown":fmt_wide(i.unknown),"lots":i.lots.len(),
           "cost":fmt_wide(i.cost),"average":average(i.cost,i.known)?,
           "price":price.map(|q|fmt(q.price)),"priceAt":price.map(|q|q.at),
           "value":market.map(fmt_wide),"floating":market.map(|v|fmt_wide(v-i.cost)),
           "sold":fmt_wide(self.sold),"priced":fmt_wide(self.priced),"sales":self.sales,
           "saleCost":fmt_wide(self.cost),"proceeds":fmt_wide(self.proceeds),
           "expense":fmt_wide(self.expense),"realized":(self.priced>0||self.expense>0).then(||fmt_wide(realized)),
           "unpriced":fmt_wide(self.sold-self.priced),"unpricedProceeds":fmt_wide(self.unpriced)
        }))
    }
}
pub async fn report(State(a): State<App>, h: HeaderMap, Query(q): Query<QueryBasis>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let (actor, owner, scope) =
        authorized(&mut c, &a, &h, q.scope.as_deref(), q.uid.as_deref()).await?;
    let asset = q.asset.as_str();
    let view = q.view.as_deref().unwrap_or("history");
    let event = q.event.as_deref().map(positive).transpose()?;
    ensure(
        BASES.contains(&asset)
            && matches!(
                view,
                "lots" | "history" | "sales" | "sources" | "received" | "path"
            )
            && matches!(view, "sources" | "received" | "path") == event.is_some(),
        "请选择现货币种和明细范围",
    )?;
    auth::rate(&a, format!("spot-basis:{actor}"), 100)?;
    let through: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(seq),0) FROM movements WHERE uid=? AND wallet='spot' AND asset=?",
    )
    .bind(&owner)
    .bind(asset)
    .fetch_one(&mut *c)
    .await?;
    let binding = |n: i64| {
        json!([
            "spot-fifo-v2",
            actor,
            owner,
            scope,
            asset,
            view,
            event,
            through,
            n
        ])
        .to_string()
    };
    let mut page = Page::default();
    if let Some(v) = &q.cursor {
        ensure(v.len() <= 84, STALE)?;
        let (num, tag) = v.split_once('.').ok_or_else(|| bad(STALE))?;
        let n = positive(num)?;
        hmac::verify(
            &a.market_cursor_key,
            binding(n).as_bytes(),
            &hex::decode(tag).map_err(|_| bad(STALE))?,
        )
        .map_err(|_| bad(STALE))?;
        page.before = Some(n);
    }
    let mut replay = carry::Replay::default();
    {
        let mut rows = sqlx::query(include_str!("basis.sql"))
            .bind(&owner)
            .bind(asset)
            .fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            replay.step(&r, asset, view, event, &mut page)?;
        }
    }
    let needle = replay.needle;
    let book = replay.finish(&mut c, &owner, asset, through).await?;
    if let Some(needle) = needle {
        carry::Replay::trace(&mut c, &owner, asset, needle, &mut page).await?;
    }
    let quote = Quote::read(trade::references::spot(&mut c, asset).await?);
    c.commit().await?;
    if view == "lots" {
        for l in &book.inventory.lots {
            let cost = l.basis()?;
            page.push(l.rank, || l.part(l.left, cost, l.qty - l.left));
        }
    } else if event.is_some() {
        ensure(book.target.is_some(), "没有本账户对应的成本记录")?;
    }
    let checked = now_ms();
    let summary = book.summary(quote, checked)?;
    let next = page.rows.front().filter(|_| page.more).map(|(n, _)| {
        format!(
            "{n}.{}",
            hex::encode(hmac::sign(&a.market_cursor_key, binding(*n).as_bytes()).as_ref())
        )
    });
    let items = page
        .rows
        .into_iter()
        .rev()
        .map(|(_, r)| r)
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"method":"fifo-carry-v2","owner":owner,"actor":actor,"scope":scope,"asset":asset,"view":view,"event":q.event,
      "through":through.to_string(),"asOfMs":checked,"summary":summary,"target":book.target,
      "count":page.count,"items":items,"next":next}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lot(seq: i64, q: i128, c: Option<i128>) -> Lot {
        Lot {
            seq,
            created: 1,
            qty: q,
            left: q,
            rank: 0,
            origin: Provenance::default(),
            cost: c,
            reason: "test".into(),
        }
    }
    #[test]
    fn split_cost_conserves_atoms_and_unpriced_inputs() {
        let mut i = Inventory::default();
        i.receive(lot(1, 3, Some(10))).unwrap();
        i.receive(lot(2, 2, None)).unwrap();
        i.receive(lot(3, 9, Some(38))).unwrap();
        assert_eq!(i.take(1, None).unwrap().cost, 3);
        let mut p = Page::default();
        let a = i.take(6, Some(&mut p)).unwrap();
        assert_eq!((a.known, a.cost, a.legs, p.count), (4, 15, 3, 3));
        assert_eq!((i.known, i.unknown, i.cost), (7, 0, 30));
        assert_eq!(i.take(7, None).unwrap().cost, 30);
        assert!(i.take(1, None).is_err());
    }
    #[test]
    fn allocation_handles_balances_wider_than_a_single_entry() {
        let n = i64::MAX as i128;
        assert_eq!(share(n * 8, n, 2 * n).unwrap(), 4 * n);
        assert_eq!(share(-11, 3, 5).unwrap(), -6);
        assert_eq!(average(n * 2, n).unwrap().as_deref(), Some("2"));
        assert!(share(1, 3, 0).is_err());
    }
}
