use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqliteConnection;

pub const MAX_OFFSET: u8 = 100;

pub(crate) fn validate_submitted_band(price: i64, mark: i64) -> Result<()> {
    let (low, high) = super::order_price_band(mark);
    ensure((low..=high).contains(&price), "指定价格超出标记价上下 10%")
}

pub fn requested(v: &Value) -> bool {
    ["pegPriceType", "pegOffsetType", "pegOffsetValue"]
        .iter()
        .any(|k| v.get(k).is_some())
}

pub fn conditional(v: &Value) -> bool {
    ["takeProfit", "stopLoss"].iter().any(|k| requested(&v[k]))
}

// A previous server must reject these instructions even when the caller supplies a nominal price.
pub fn command_kind<'a>(v: &'a Value, raw: &'a str) -> Result<&'a str> {
    ensure(
        v.get("trailingDelta").is_none(),
        "跟踪幅度须填写在止盈或止损侧",
    )?;
    let follow = conditional(&v["followUp"]);
    let direct = conditional(v);
    let direct_trail = crate::spot_conditions::trailing::requested(v);
    let pending_trail = crate::spot_conditions::trailing::requested(&v["followUp"]);
    if direct_trail
        || pending_trail
        || matches!(raw, "spot_trailing_condition" | "spot_trailing_list")
    {
        return match raw {
            "spot_trailing_condition"
                if direct_trail && !requested(v) && v.get("followUp").is_none() =>
            {
                Ok("spot_condition")
            }
            "spot_trailing_list"
                if pending_trail && !direct_trail && !direct && v["venue"] == "spot" =>
            {
                Ok("spot_order_list")
            }
            _ => Err(bad("请选择相应的现货跟踪条件委托入口")),
        };
    }
    match raw {
        "spot_peg_condition" => {
            ensure(
                direct && !requested(v) && v.get("followUp").is_none(),
                "请选择触发腿的盘口方式",
            )?;
            Ok("spot_condition")
        }
        "spot_peg_list" => {
            ensure(
                v["venue"] == "spot" && follow && !direct,
                "请选择组合后续腿的盘口方式",
            )?;
            Ok("spot_order_list")
        }
        "spot_peg_order" | "spot_peg_amend" => {
            ensure(
                v["venue"] == "spot" && requested(v) && !follow && !direct,
                "请选择现货盘口取价方式",
            )?;
            Ok(if raw == "spot_peg_amend" {
                "amend_order"
            } else if v.get("followUp").is_some() {
                "spot_order_list"
            } else {
                "order"
            })
        }
        _ => {
            ensure(
                !requested(v) && !follow && !direct,
                "盘口限价请使用相应的现货盘口委托入口",
            )?;
            Ok(raw)
        }
    }
}

#[derive(Clone, Copy)]
pub struct Instruction {
    primary: bool,
    offset: u8,
}
impl Instruction {
    fn new(kind: &str, offset: Option<u8>, unit: Option<&str>) -> Result<Self> {
        ensure(
            matches!(kind, "PRIMARY_PEG" | "MARKET_PEG"),
            "请选择排队价或对手价",
        )?;
        ensure(
            matches!(
                (offset, unit),
                (None, None) | (Some(0..=MAX_OFFSET), Some("PRICE_LEVEL"))
            ),
            "档位偏移须同时指定 PRICE_LEVEL 和 0 至 100 的整数",
        )?;
        Ok(Self {
            primary: kind == "PRIMARY_PEG",
            offset: offset.unwrap_or(0),
        })
    }
    pub(crate) fn read(v: &Value) -> Result<Self> {
        let offset = v
            .get("pegOffsetValue")
            .map(|x| {
                x.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| bad("档位偏移须为整数"))
            })
            .transpose()?;
        let unit = v
            .get("pegOffsetType")
            .map(|_| text(v, "pegOffsetType", 20))
            .transpose()?;
        Self::new(text(v, "pegPriceType", 16)?, offset, unit)
    }
    pub(crate) fn terms(self, v: &Value) -> Result<Value> {
        let mut out = json!({"pegPriceType":if self.primary {"PRIMARY_PEG"}else{"MARKET_PEG"},"pegOffsetType":"PRICE_LEVEL","pegOffsetValue":self.offset});
        if v.get("price").is_some() {
            out["price"] = json!(fmt(number(v, "price")?));
        }
        Ok(out)
    }
    pub(crate) fn policy(self, policy: &str) -> Result<()> {
        ensure(
            if self.primary {
                matches!(policy, "GTC" | "POST_ONLY")
            } else {
                matches!(policy, "GTC" | "IOC" | "FOK")
            },
            "此取价方式与委托有效方式不匹配",
        )
    }
    fn book_side(self, side: &str) -> &str {
        if self.primary {
            side
        } else if side == "buy" {
            "sell"
        } else {
            "buy"
        }
    }
    async fn quote(
        self,
        c: &mut SqliteConnection,
        symbol: &str,
        side: &str,
        replacing: Option<(&str, i64)>,
    ) -> Result<Quote> {
        let book_side = self.book_side(side);
        let level = usize::from(self.offset) + 1;
        let (prices, revision, at) =
            super::price_match::book_prices(c, "spot", symbol, book_side, level, replacing).await?;
        let price = prices[level - 1];
        let snapshot = json!({"source":"venue-spot","symbol":symbol,"side":side,"bookSide":book_side,
            "pegPriceType":if self.primary {"PRIMARY_PEG"} else {"MARKET_PEG"},"pegOffsetType":"PRICE_LEVEL",
            "pegOffsetValue":self.offset,"level":level,"peggedPrice":fmt(price),"atMs":at,
            "bookRevision":revision.to_string(),"levels":prices.into_iter().map(fmt).collect::<Vec<_>>()});
        Ok(Quote {
            price,
            snapshot,
            submitted: None,
        })
    }
}
pub struct Quote {
    pub price: i64,
    pub snapshot: Value,
    submitted: Option<i64>,
}
impl Quote {
    pub(crate) fn captured(snapshot: Value) -> Result<Self> {
        let price = number(&snapshot, "peggedPrice")?;
        let submitted = snapshot
            .get("submittedPrice")
            .map(|_| number(&snapshot, "submittedPrice"))
            .transpose()?;
        Ok(Self {
            price,
            snapshot,
            submitted,
        })
    }
    pub fn validate_price(&self, symbol: &str, qty: i64, mark: Option<i64>) -> Result<()> {
        if let Some(price) = self.submitted {
            super::order_steps("spot", symbol, price, qty)?;
            ensure(
                notional(qty, price)? >= 5 * SCALE,
                "指定价格对应委托金额须至少 5 USDT",
            )?;
            if let Some(m) = mark {
                validate_submitted_band(price, m)?;
            }
        }
        Ok(())
    }
    pub async fn save(
        &self,
        c: &mut SqliteConnection,
        id: &str,
        amendment: Option<i64>,
    ) -> Result<()> {
        sqlx::query("INSERT INTO spot_peg_orders(order_id,amendment,snapshot) VALUES(?,?,?)")
            .bind(id)
            .bind(amendment)
            .bind(self.snapshot.to_string())
            .execute(c)
            .await?;
        Ok(())
    }
}
pub async fn resolve(
    c: &mut SqliteConnection,
    v: &Value,
    venue: &str,
    kind: &str,
    policy: &str,
    symbol: &str,
    side: &str,
    replacing: Option<(&str, i64)>,
) -> Result<Option<Quote>> {
    if !requested(v) {
        return Ok(None);
    }
    ensure(
        venue == "spot"
            && matches!(kind, "limit" | "limit_maker")
            && v.get("chartPrice").is_none()
            && v.get("priceMatch").is_none(),
        "盘口取价只适用于现货或逐仓限价委托",
    )?;
    let instruction = Instruction::read(v)?;
    instruction.policy(policy)?;
    let mut quote = instruction
        .quote(c, symbol, side, replacing.filter(|_| instruction.primary))
        .await?;
    if v.get("price").is_some() {
        let price = number(v, "price")?;
        quote.submitted = Some(price);
        quote.snapshot["submittedPrice"] = json!(fmt(price));
    }
    Ok(Some(quote))
}
pub(crate) async fn condition_quote(
    c: &mut SqliteConnection,
    terms: &Value,
    symbol: &str,
    side: &str,
    inflight: Option<&str>,
) -> Result<Quote> {
    let instruction = Instruction::read(terms)?;
    let excluded = if let Some(id) = inflight {
        let price: Option<i64> =
            sqlx::query_scalar("SELECT price FROM orders WHERE id=? AND state='open' AND side=?")
                .bind(id)
                .bind(instruction.book_side(side))
                .fetch_optional(&mut *c)
                .await?;
        price.map(|p| (id, p))
    } else {
        None
    };
    let mut q = instruction.quote(c, symbol, side, excluded).await?;
    if let Some(raw) = terms.get("price") {
        q.submitted = Some(number(terms, "price")?);
        q.snapshot["submittedPrice"] = raw.clone();
    }
    Ok(q)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Preview {
    symbol: String,
    side: String,
    peg_price_type: String,
    peg_offset_type: Option<String>,
    peg_offset_value: Option<u8>,
    order: Option<String>,
}
pub async fn preview(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Preview>,
) -> Result<Json<Value>> {
    ensure(
        BASES.contains(&q.symbol.as_str()) && matches!(q.side.as_str(), "buy" | "sell"),
        "现货市场或委托方向无效",
    )?;
    let instruction = Instruction::new(
        &q.peg_price_type,
        q.peg_offset_value,
        q.peg_offset_type.as_deref(),
    )?;
    let mut tx = a.db.begin().await?;
    let replacing = if let Some(id) = q.order.as_deref() {
        let u = auth::user(&mut tx, &h).await?;
        let price=sqlx::query_scalar("SELECT price FROM orders WHERE id=? AND uid=? AND venue='spot' AND symbol=? AND side=? AND state='open' AND kind='limit'")
            .bind(id).bind(&u.id).bind(&q.symbol).bind(&q.side).fetch_optional(&mut *tx).await?.ok_or_else(||bad("该现货委托已结束或不存在"))?;
        Some((id, price))
    } else {
        None
    };
    let quote = instruction
        .quote(
            &mut tx,
            &q.symbol,
            &q.side,
            replacing.filter(|_| instruction.primary),
        )
        .await?;
    tx.commit().await?;
    Ok(Json(quote.snapshot))
}
mod audit;
pub use audit::{audit, cli};
