use super::*;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashMap;

// Rebuild each authorization boundary from the original command and the
// application's ordered events, independently of the live position and rule.
pub(super) fn rules(db: &Connection) -> Result<bool> {
    let issues:bool=db.query_row("SELECT
  EXISTS(SELECT 1 FROM earn_roll_rules r
    LEFT JOIN users u ON u.id=r.uid LEFT JOIN earn_products p ON p.id=r.product
    LEFT JOIN earn_events a ON a.seq=r.anchor LEFT JOIN earn_events x ON x.seq=r.latest
    LEFT JOIN commands c ON c.uid=r.uid AND c.nonce=r.nonce
    WHERE u.role IS NOT 'customer' OR p.id IS NULL OR a.product IS NOT r.product OR x.product IS NOT r.product
    OR x.uid IS NOT r.uid OR x.principal<=0 OR r.latest>r.anchor OR r.created<a.created OR r.created>=p.ends
    OR r.ceiling>p.personal OR r.revision<>1+(SELECT count(*) FROM earn_events e WHERE e.product=r.product
       AND e.seq<=r.anchor AND e.op IN ('pause','resume'))
    OR (r.ceiling>0 AND r.revision%2=0)
    OR EXISTS(SELECT 1 FROM earn_events e WHERE e.uid=r.uid AND e.product=r.product AND e.seq>r.latest AND e.seq<=r.anchor)
    OR EXISTS(SELECT 1 FROM earn_events e WHERE e.product=r.product AND e.seq>r.anchor AND e.created<r.created)
    OR r.previous IS NOT (SELECT z.id FROM earn_roll_rules z WHERE z.product=r.product AND z.uid=r.uid AND z.seq<r.seq ORDER BY z.seq DESC LIMIT 1)
    OR EXISTS(SELECT 1 FROM earn_roll_rules z WHERE z.id=r.previous AND (z.created>r.created OR z.anchor>r.anchor))
    OR json_extract(c.result,'$.id') IS NOT r.id OR json_extract(c.result,'$.previous') IS NOT r.previous
    OR json_extract(c.result,'$.product') IS NOT r.product OR json_extract(c.result,'$.owner') IS NOT r.uid
    OR json_extract(c.result,'$.state') IS NOT 'auto' OR json_extract(c.result,'$.revision') IS NOT r.revision
    OR json_extract(c.result,'$.asset') IS NOT p.asset OR json_extract(c.result,'$.ends') IS NOT p.ends
    OR json_extract(c.result,'$.latest') IS NOT cast(r.latest as text) OR json_extract(c.result,'$.seq') IS NOT cast(r.seq as text)
    OR json_extract(c.result,'$.created') IS NOT r.created OR json_extract(c.result,'$.enabled') IS NOT (r.ceiling>0))
  OR EXISTS(SELECT 1 FROM audit a LEFT JOIN earn_roll_rules r ON r.id=a.target WHERE a.action='savings_auto'
     AND (r.id IS NULL OR a.actor<>r.uid OR a.reason<>r.product OR a.created<r.created))
  OR (SELECT count(*) FROM audit WHERE action='savings_auto')<>(SELECT count(*) FROM earn_roll_rules)
  OR (SELECT count(DISTINCT target) FROM audit WHERE action='savings_auto')<>(SELECT count(*) FROM earn_roll_rules)
  OR EXISTS(SELECT 1 FROM earn_roll_postings z LEFT JOIN earn_events e ON e.seq=z.event WHERE e.id IS NULL OR
        e.op<>CASE WHEN z.rule IS NULL THEN 'collect' ELSE 'reward' END)",[],|r|r.get(0))?;
    if issues {
        return Ok(false);
    }
    let mut stmt=db.prepare("SELECT r.ceiling,json_extract(c.result,'$.limit') FROM earn_roll_rules r JOIN commands c ON c.uid=r.uid AND c.nonce=r.nonce")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if r.get::<_, Option<String>>(1)? != Some(fmt(r.get(0)?)) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn posting(
    db: &Connection,
    r: &Row,
    p: &Product,
    x: &Position,
    usage: &mut HashMap<i64, i64>,
    out: &mut Option<Value>,
) -> Result<bool> {
    let event: i64 = r.get("seq")?;
    let uid: String = r.get("uid")?;
    let amount: i64 = r.get("amount")?;
    let reward: i64 = r.get("reward")?;
    let manual = r.get::<_, String>("op")? == "collect";
    let roll: Option<(Option<i64>, String)> = db
        .query_row(
            "SELECT rule,reason FROM earn_roll_postings WHERE event=?",
            [event],
            |q| Ok((q.get(0)?, q.get(1)?)),
        )
        .optional()?;
    let rule: Option<(i64, i64)> = if manual {
        None
    } else {
        db.query_row("SELECT seq,ceiling FROM earn_roll_rules r WHERE product=?1 AND uid=?2 AND anchor<?3
     AND NOT EXISTS(SELECT 1 FROM earn_events e WHERE e.product=?1 AND e.uid=?2 AND e.seq>r.anchor AND e.seq<?3 AND e.principal=0 AND e.op IN ('redeem','mature'))
     ORDER BY seq DESC LIMIT 1",params![p.id,uid,event],|v|Ok((v.get(0)?,v.get(1)?))).optional()?.filter(|(_,n)|*n>0)
    };
    let Some((key, reason)) = roll else {
        return Ok(amount == 0 && rule.is_none());
    };
    if amount > 0
        && (!p.enabled
            || amount > p.cap - p.principal
            || amount > p.personal - x.principal
            || r.get::<_, i64>("debit")? <= r.get::<_, i64>("reward_credit")?
            || r.get::<_, i64>("credit")? <= r.get::<_, i64>("debit")?)
    {
        return Ok(false);
    }
    if manual {
        if key.is_some() || amount == 0 || reason != "manual" {
            return Ok(false);
        }
    } else {
        let Some((seq, limit)) = rule else {
            return Ok(false);
        };
        if Some(seq) != key {
            return Ok(false);
        }
        let used = usage.entry(seq).or_default();
        if *used > limit {
            return Ok(false);
        }
        let remain = limit - *used;
        let expected = if !p.enabled {
            (0, "paused")
        } else if remain == 0 {
            (0, "limit")
        } else if matches!(reason.as_str(), "restricted" | "device" | "asset") {
            (0, reason.as_str())
        } else {
            reinvest::allocation(
                reward,
                p.cap - p.principal,
                p.personal - x.principal,
                remain,
            )
        };
        if expected != (amount, reason.as_str()) {
            return Ok(false);
        }
        *used += amount;
    }
    *out = Some(json!({"amount":fmt(amount),"spot":fmt(reward-amount),"reason":reason}));
    Ok(true)
}
