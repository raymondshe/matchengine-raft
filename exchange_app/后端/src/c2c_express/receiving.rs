use super::{Request, SCOPE, Terms};
use crate::{
    c2c_payees::Selection,
    c2c_quote_proof::{Signer, payment_tag},
    core::*,
    p2p,
};
use futures_util::TryStreamExt;
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const TABLE: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_express_approvals')";
const EVIDENCE: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_express_approved_command')
    OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.expressReceiving.quoteId')='text')";

pub(super) async fn install(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        ensure(
            !sqlx::query_scalar::<_, bool>(EVIDENCE)
                .fetch_one(&mut *c)
                .await?,
            "原有快捷收款核对凭证缺失",
        )?;
    }
    sqlx::raw_sql(include_str!("../../c2c_express_approvals.sql"))
        .execute(c)
        .await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approved {
    pub listing: String,
    pub edition: i64,
    // Older seller clients choose their own destination after requesting a price.
    // Buyers always bind the merchant destination when the price is issued.
    commitment: Option<String>,
    revision: Option<i64>,
    #[serde(default)]
    previous_price: bool,
}
impl Approved {
    pub(super) fn previous_price(listing: String, edition: i64) -> Self {
        Self {
            listing,
            edition,
            commitment: None,
            revision: None,
            previous_price: true,
        }
    }
    fn description(&self, sandbox: bool, revision: Option<i64>) -> Value {
        json!({"stage":if self.commitment.is_some() {"quote"} else {"confirmation"},
            "kind":if sandbox {"sandbox"} else if revision.is_some() {"saved"} else {"manual"},
            "revision":revision,"listing":self.listing,"edition":self.edition.to_string()})
    }
    pub(super) fn preview(&self, sandbox: bool) -> Value {
        let mut value = self.description(sandbox, self.revision);
        if self.commitment.is_none() {
            value["kind"] = json!("pending");
        }
        value
    }
    fn receipt(&self, id: &str, sandbox: bool, revision: Option<i64>) -> Value {
        let mut value = self.description(sandbox, revision);
        value["quoteId"] = json!(id);
        value
    }
    fn matches(&self, side: &str, sandbox: bool, current: &str, revision: Option<i64>) -> bool {
        match &self.commitment {
            Some(original) => original == current && self.revision == revision,
            None => {
                self.revision.is_none()
                    && ((side == "sell" && !sandbox) || (self.previous_price && revision.is_none()))
            }
        }
    }
}

pub(super) async fn approve(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    ad: &SqliteRow,
    q: &Request,
    id: &str,
) -> Result<Approved> {
    let buying = q.side == "buy";
    let present = q.payee.is_some() || q.payment.is_some();
    ensure(
        !present || (!buying && !app.sandbox),
        "该方向无需指定收款资料",
    )?;
    ensure(
        q.payee.is_none() || q.payment.is_none(),
        "请选择一种本单收款方式",
    )?;
    let mut result = Approved {
        listing: ad.get("listing"),
        edition: ad.get("edition"),
        commitment: None,
        revision: None,
        previous_price: false,
    };
    if buying || app.sandbox || present {
        let details = json!({"payee":q.payee,"payment":q.payment});
        let receive = p2p::receiving(
            c,
            if buying { ad.get("owner") } else { &u.id },
            ad,
            Some(&q.channel),
            app.sandbox,
            &details,
        )
        .await?;
        let method = receive.saved.as_ref().map(|s| &s.selection);
        result.commitment = Some(destination_tag(
            &app.market_cursor_key,
            id,
            &receive.instructions,
            method,
            receive.saved.as_ref().map(|s| s.destination()),
        )?);
        result.revision = method.map(|s| s.revision);
    }
    Ok(result)
}

fn selection(r: &SqliteRow) -> Option<Selection> {
    r.get::<Option<String>, _>("payee").map(|id| Selection {
        id,
        revision: r.get("revision"),
    })
}
fn destination(r: &SqliteRow) -> Option<(&str, &str, &str)> {
    Some((
        r.get::<Option<&str>, _>("saved_account")?,
        r.get::<Option<&str>, _>("saved_bank")?,
        r.get::<Option<&str>, _>("saved_qr")?,
    ))
}
fn destination_tag(
    key: &hmac::Key,
    quote: &str,
    instructions: &str,
    method: Option<&Selection>,
    fields: Option<(&str, &str, &str)>,
) -> Result<String> {
    let tag = payment_tag(key, quote, instructions, method)?;
    let bytes = serde_json::to_vec(&("c2c-express-destination-v2", tag, fields))
        .map_err(|_| bad("无法核对快捷报价收款资料"))?;
    Ok(hex::encode(hmac::sign(key, &bytes).as_ref()))
}
fn booked_tag(
    key: &hmac::Key,
    order: &str,
    taker: &str,
    nonce: &str,
    accepted: i64,
    receiving: &str,
) -> Result<String> {
    let bytes = serde_json::to_vec(&(
        "c2c-express-accepted-v2",
        order,
        taker,
        nonce,
        accepted,
        receiving,
    ))
    .map_err(|_| bad("无法核对快捷成交收款资料"))?;
    Ok(hex::encode(hmac::sign(key, &bytes).as_ref()))
}
pub(super) async fn record(
    c: &mut SqliteConnection,
    app: &App,
    t: &Terms,
    order: &str,
    taker: &str,
    nonce: &str,
    binding: &str,
    proof: &str,
    accepted: i64,
) -> Result<Value> {
    let row=sqlx::query("SELECT o.payinfo,p.method payee,p.revision,v.account saved_account,v.bank saved_bank,v.qr saved_qr
        FROM p2p_orders o LEFT JOIN c2c_order_payees p ON p.order_id=o.id
        LEFT JOIN c2c_payee_versions v ON v.method=p.method AND v.revision=p.revision WHERE o.id=?")
        .bind(order).fetch_one(&mut *c).await?;
    let method = selection(&row);
    let revision = method.as_ref().map(|s| s.revision);
    let received = destination_tag(
        &app.market_cursor_key,
        &t.id,
        row.get("payinfo"),
        method.as_ref(),
        destination(&row),
    )?;
    if !t
        .receiving
        .matches(&t.side, app.sandbox, &received, revision)
    {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "报价时的收款资料已变化，请重新获取快捷报价".into(),
        ));
    }
    let tag = booked_tag(
        &app.market_cursor_key,
        order,
        taker,
        nonce,
        accepted,
        &received,
    )?;
    sqlx::query("INSERT INTO c2c_express_approvals(order_id,quote_id,taker,nonce,session_binding,proof,booked_tag) VALUES(?,?,?,?,?,?,?)")
        .bind(order).bind(&t.id).bind(taker).bind(nonce).bind(binding).bind(proof).bind(tag).execute(c).await?;
    Ok(t.receiving.receipt(&t.id, app.sandbox, revision))
}

const ROWS:&str="SELECT p.*,x.taker recorded_taker,x.quote_id recorded_quote,x.price,x.channel,x.unit,x.requested,x.bond,x.issued_ms,x.expires_ms,x.accepted_ms,
    o.ad,o.buyer,o.seller,o.method,o.quantity,o.fiat,o.payinfo,a.side,e.listing,e.edition,e.minutes,
    s.method payee,s.revision,v.account saved_account,v.bank saved_bank,v.qr saved_qr,j.result,op.action,op.target,op.order_id original_order
    FROM c2c_express_approvals p LEFT JOIN c2c_express_orders x ON x.order_id=p.order_id
    LEFT JOIN p2p_orders o ON o.id=p.order_id LEFT JOIN ads a ON a.id=o.ad LEFT JOIN c2c_ad_editions e ON e.ad=a.id
    LEFT JOIN c2c_order_payees s ON s.order_id=o.id LEFT JOIN c2c_payee_versions v ON v.method=s.method AND v.revision=s.revision
    LEFT JOIN commands j ON j.uid=p.taker AND j.nonce=p.nonce
    LEFT JOIN c2c_operations op ON op.uid=p.taker AND op.nonce=p.nonce";
fn checked(key: &hmac::Key, environment: &str, r: &SqliteRow) -> Result<Option<Value>> {
    let owner = r.get::<&str, _>("taker");
    let order = r.get::<&str, _>("order_id");
    let signer = Signer {
        key,
        environment,
        scope: SCOPE,
        owner,
        session: r.get("session_binding"),
    };
    let Ok(t) = signer.open::<Terms>(r.get("proof")) else {
        return Ok(None);
    };
    let column = |name: &str| r.get::<Option<&str>, _>(name);
    let integer = |name: &str| r.get::<Option<i64>, _>(name);
    let sandbox = environment == "c2c-sandbox";
    let method = selection(r);
    let revision = method.as_ref().map(|s| s.revision);
    let actual = destination_tag(
        key,
        &t.id,
        column("payinfo").unwrap_or(""),
        method.as_ref(),
        destination(r),
    )?;
    let Some(accepted) = integer("accepted_ms") else {
        return Ok(None);
    };
    let receipt = t.receiving.receipt(&t.id, sandbox, revision);
    let ack = column("result").and_then(|s| serde_json::from_str::<Value>(s).ok());
    let buying = t.side == "buy";
    let ok = column("recorded_quote") == Some(&t.id)
        && r.get::<&str, _>("quote_id") == t.id
        && column("recorded_taker") == Some(owner)
        && column("ad") == Some(&t.ad)
        && column("side") == Some(if buying { "sell" } else { "buy" })
        && column(if buying { "seller" } else { "buyer" }) == Some(&t.merchant)
        && column(if buying { "buyer" } else { "seller" }) == Some(owner)
        && column("listing") == Some(&t.receiving.listing)
        && integer("edition") == Some(t.receiving.edition)
        && integer("minutes") == Some(t.minutes)
        && integer("price") == Some(t.price)
        && integer("quantity") == Some(t.quantity)
        && integer("fiat") == Some(t.fiat)
        && integer("bond") == Some(t.bond)
        && column("channel") == Some(&t.channel)
        && column("method") == Some(crate::sandbox::name(&t.channel)?)
        && column("unit") == Some(&t.unit)
        && integer("requested") == Some(t.requested)
        && integer("issued_ms") == Some(t.issued)
        && integer("expires_ms") == Some(t.expires)
        && (t.issued..t.expires).contains(&accepted)
        && t.receiving.matches(&t.side, sandbox, &actual, revision)
        && r.get::<&str, _>("booked_tag")
            == booked_tag(key, order, owner, r.get("nonce"), accepted, &actual)?
        && column("action") == Some("create")
        && column("target") == Some(&t.ad)
        && column("original_order") == Some(order)
        && ack.is_some_and(|v| {
            v["remarks"] == json!(t.remarks)
                && v["floatingPrice"] == json!(t.floating)
                && v["id"] == order
                && v["fiat"] == fmt(t.fiat)
                && v["expressReceiving"] == receipt
        });
    Ok(ok.then_some(receipt))
}

pub async fn inspect(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    if !sqlx::query_scalar::<_, bool>(TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        let missing = sqlx::query_scalar::<_, bool>(EVIDENCE).fetch_one(c).await?;
        if missing {
            emit(json!({"checks":["express_receiving_schema"]}));
        }
        return Ok((0, 0, i64::from(missing)));
    }
    let secret: Vec<u8> =
        sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
            .fetch_one(&mut *c)
            .await?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
    let environment = crate::ledger::environment_name(
        sqlx::query_scalar("PRAGMA application_id")
            .fetch_one(&mut *c)
            .await?,
    )?;
    let (mut at_quote, mut at_confirmation, mut differences) = (0, 0, 0);
    let mut rows = sqlx::query(ROWS).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        match checked(&key, environment, &r)? {
            Some(v) if v["stage"] == "quote" => at_quote += 1,
            Some(_) => at_confirmation += 1,
            None => {
                differences += 1;
                emit(
                    json!({"order":r.get::<&str,_>("order_id"),"checks":["express_receiving_terms"]}),
                );
            }
        }
    }
    drop(rows);
    let mut lost=sqlx::query("SELECT json_extract(k.result,'$.id') oid FROM commands k
        WHERE json_type(k.result,'$.expressReceiving.quoteId')='text' AND NOT EXISTS(SELECT 1 FROM c2c_express_approvals p
        WHERE p.quote_id=json_extract(k.result,'$.expressReceiving.quoteId') AND p.taker=k.uid AND p.nonce=k.nonce)").fetch(c);
    while let Some(r) = lost.try_next().await? {
        differences += 1;
        emit(
            json!({"order":r.get::<Option<String>,_>("oid"),"checks":["express_receiving_missing"]}),
        );
    }
    Ok((at_quote, at_confirmation, differences))
}

pub async fn receipt(
    c: &mut SqliteConnection,
    app: &App,
    order: &str,
    quote: &str,
) -> Result<Option<Value>> {
    let sql = format!("{ROWS} WHERE p.order_id=?");
    if let Some(r) = sqlx::query(&sql)
        .bind(order)
        .fetch_optional(&mut *c)
        .await?
    {
        return checked(&app.market_cursor_key, app.environment(), &r)?
            .map(Some)
            .ok_or_else(|| unavailable("快捷订单收款凭证与原报价不一致"));
    }
    let missing=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.expressReceiving.quoteId')='text'
        AND json_extract(result,'$.expressReceiving.quoteId')=?)").bind(quote).fetch_one(c).await?;
    if missing {
        return Err(unavailable("原快捷订单的收款核对凭证缺失"));
    }
    Ok(None)
}
