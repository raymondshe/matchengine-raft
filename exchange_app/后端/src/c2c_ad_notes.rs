use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_ad_notes','c2c_remarks_approvals','c2c_opening_messages')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_ad_notes_touched') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.adNotesHash')='text' OR json_type(result,'$.remarks')='text')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(
        n == 3
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "商家广告条款与开场消息数据不完整，请核对备份",
    )?;
    sqlx::raw_sql(include_str!("../c2c_ad_notes.sql"))
        .execute(c)
        .await?;
    Ok(())
}

#[derive(Clone, Default, PartialEq)]
pub struct Notes {
    pub remarks: String,
    pub auto_reply: String,
}
impl Notes {
    pub fn supplied(input: &Value) -> bool {
        input.get("remarks").is_some() || input.get("autoReply").is_some()
    }

    pub fn read(v: &Value, old: Option<&Self>) -> Result<Self> {
        fn field(v: &Value, key: &str, previous: Option<&String>) -> Result<String> {
            let Some(value) = v.get(key) else {
                return Ok(previous.cloned().unwrap_or_default());
            };
            let raw = value
                .as_str()
                .ok_or_else(|| bad("商家条款与自动回复须为文字"))?;
            let raw = raw.replace("\r\n", "\n");
            ensure(
                !raw.chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
                "文字含有不支持的控制字符",
            )?;
            let text = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            ensure(
                text.chars().count() <= 1200,
                "商家条款与自动回复各限 1200 字",
            )?;
            Ok(text.into())
        }
        Ok(Self {
            remarks: field(v, "remarks", old.map(|x| &x.remarks))?,
            auto_reply: field(v, "autoReply", old.map(|x| &x.auto_reply))?,
        })
    }
    pub fn from_row(r: &SqliteRow) -> Self {
        Self {
            remarks: r.get::<Option<String>, _>("remarks").unwrap_or_default(),
            auto_reply: r.get::<Option<String>, _>("auto_reply").unwrap_or_default(),
        }
    }
    pub fn attach(&self, v: &mut Value, owner: bool) {
        if !self.remarks.is_empty() {
            v["remarks"] = json!(self.remarks);
        }
        if owner && !self.auto_reply.is_empty() {
            v["autoReply"] = json!(self.auto_reply);
        }
    }
    pub fn hash(&self) -> String {
        digest(
            json!([self.remarks, self.auto_reply])
                .to_string()
                .as_bytes(),
        )
    }
}

pub async fn approve(
    c: &mut SqliteConnection,
    order: &str,
    ad: &str,
    taker: &str,
    current: Option<&str>,
    reviewed: Option<(&str, &str)>,
) -> Result<()> {
    ensure(
        current == reviewed.map(|(_, value)| value),
        "请重新核对该版本的商家交易条款并确认报价",
    )?;
    if let Some((quote, _)) = reviewed {
        sqlx::query(
            "INSERT INTO c2c_remarks_approvals(order_id,ad,quote_id,taker) VALUES(?,?,?,?)",
        )
        .bind(order)
        .bind(ad)
        .bind(quote)
        .bind(taker)
        .execute(c)
        .await?;
    }
    Ok(())
}

pub async fn audit(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let tables: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if tables != 3 {
        let missing = tables != 0 || sqlx::query_scalar::<_, bool>(USED).fetch_one(c).await?;
        if missing {
            emit(json!({"checks":["merchant_ad_notes_schema"]}));
        }
        return Ok((0, 0, i64::from(missing)));
    }
    let (approved,greetings):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM c2c_remarks_approvals),(SELECT count(*) FROM c2c_opening_messages)").fetch_one(&mut *c).await?;
    let mut differences = 0;
    let mut rows=sqlx::query("SELECT o.id,a.owner FROM p2p_orders o JOIN ads a ON a.id=o.ad LEFT JOIN c2c_ad_notes n ON n.ad=o.ad
        LEFT JOIN c2c_remarks_approvals p ON p.order_id=o.id LEFT JOIN c2c_offer_receipts z ON z.order_id=o.id
        LEFT JOIN c2c_express_approvals x ON x.order_id=o.id LEFT JOIN c2c_opening_messages g ON g.order_id=o.id
        LEFT JOIN c2c_messages m ON m.seq=g.message LEFT JOIN commands k ON k.uid=p.taker AND k.nonce=coalesce(z.nonce,x.nonce)
        WHERE (COALESCE(n.remarks,'')<>'')<>(p.order_id IS NOT NULL)
        OR (p.order_id IS NOT NULL AND (p.ad IS NOT o.ad OR p.taker IS NOT CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END OR p.quote_id IS NOT COALESCE(z.quote_id,x.quote_id) OR json_extract(k.result,'$.remarks') IS NOT n.remarks))
        OR (COALESCE(n.auto_reply,'')<>'')<>(g.message IS NOT NULL)
        OR (g.message IS NOT NULL AND (m.order_id IS NOT o.id OR m.sender IS NOT a.owner OR m.body IS NOT n.auto_reply
        OR m.seq IS NOT (SELECT min(seq) FROM c2c_messages WHERE order_id=o.id)
        OR m.at_ms IS NOT (SELECT at_ms FROM c2c_order_events WHERE order_id=o.id AND action='create')))").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        differences += 1;
        emit(
            json!({"order":r.get::<&str,_>("id"),"user":r.get::<&str,_>("owner"),"checks":["merchant_order_notes"]}),
        );
    }
    drop(rows);
    let mut rows=sqlx::query("SELECT k.uid,json_extract(k.result,'$.id') ad,json_extract(k.result,'$.adNotesHash') hash,n.remarks,n.auto_reply FROM commands k
      LEFT JOIN c2c_ad_notes n ON n.ad=json_extract(k.result,'$.id') WHERE json_type(k.result,'$.adNotesHash')='text'").fetch(c);
    while let Some(r) = rows.try_next().await? {
        if r.get::<Option<&str>, _>("remarks").is_none()
            || Notes::from_row(&r).hash() != r.get::<&str, _>("hash")
        {
            differences += 1;
            emit(
                json!({"ad":r.get::<&str,_>("ad"),"user":r.get::<&str,_>("uid"),"checks":["merchant_ad_notes"]}),
            );
        }
    }
    Ok((approved, greetings, differences))
}
