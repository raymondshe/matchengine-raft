use super::*;

pub struct Saved {
    pub(crate) selection: Selection,
    pub instructions: String,
    fields: Fields,
}
impl Saved {
    pub(crate) fn destination(&self) -> (&str, &str, &str) {
        (&self.fields.account, &self.fields.bank, &self.fields.qr)
    }
    pub async fn attach(self, c: &mut SqliteConnection, order: &str) -> Result<()> {
        sqlx::query("INSERT INTO c2c_order_payees(order_id,method,revision) VALUES(?,?,?)")
            .bind(order)
            .bind(self.selection.id)
            .bind(self.selection.revision)
            .execute(c)
            .await?;
        Ok(())
    }
}
pub async fn selected(
    c: &mut SqliteConnection,
    owner: &str,
    channel: &str,
    id: &str,
    expected: Option<i64>,
) -> Result<Saved> {
    let r = current(c, owner, id).await?;
    let revision = r.get::<i64, _>("revision");
    ensure(
        r.get::<&str, _>("channel") == channel,
        "所选收款方式与本单通道不符",
    )?;
    if expected.is_some_and(|old| old != revision) {
        return Err(stale());
    }
    let fields = Fields::from_row(&r);
    Ok(Saved {
        selection: Selection {
            id: id.into(),
            revision,
        },
        instructions: fields.payinfo(channel)?,
        fields,
    })
}
pub async fn for_order(
    c: &mut SqliteConnection,
    seller: &str,
    ad: &str,
    channel: Option<&str>,
    merchant_sells: bool,
    test: bool,
    v: &Value,
) -> Result<Option<Saved>> {
    if let Some(input) = v.get("payee").filter(|selection| !selection.is_null()) {
        ensure(
            !merchant_sells && !test && v["payment"].is_null(),
            "请使用卖方当前所选通道的一种收款资料",
        )?;
        let r = Selection::read(input)?;
        return Ok(Some(
            selected(
                c,
                seller,
                channel.ok_or_else(|| bad("请选择收款通道"))?,
                &r.id,
                Some(r.revision),
            )
            .await?,
        ));
    }
    if merchant_sells
        && !test
        && let Some(rail) = channel
    {
        let id: Option<String> =
            sqlx::query_scalar("SELECT method FROM c2c_ad_payees WHERE ad=? AND channel=?")
                .bind(ad)
                .bind(rail)
                .fetch_optional(&mut *c)
                .await?;
        if let Some(id) = id {
            return Ok(Some(selected(c, seller, rail, &id, None).await?));
        }
    }
    Ok(None)
}
const SNAPSHOT: &str =
    "SELECT p.channel,p.owner,v.* FROM c2c_order_payees s JOIN c2c_payees p ON p.id=s.method
 JOIN c2c_payee_versions v ON v.method=s.method AND v.revision=s.revision WHERE s.order_id=?";
pub async fn report(
    c: &mut SqliteConnection,
    order: &str,
    open_party: bool,
    can_see_mask: bool,
) -> Result<Option<Value>> {
    let Some(r) = sqlx::query(SNAPSHOT).bind(order).fetch_optional(c).await? else {
        return Ok(None);
    };
    let f = Fields::from_row(&r);
    let mut out = json!({"channel":r.get::<&str,_>("channel"),"revision":r.get::<i64,_>("revision"),"hasQr":open_party && !f.qr.is_empty()});
    if can_see_mask {
        out["masked"] = json!(f.masked());
    }
    if open_party {
        out["account"] = json!(f.account);
        out["bank"] = json!(f.bank);
    }
    Ok(Some(out))
}
pub async fn order_qr(
    State(a): State<App>,
    h: HeaderMap,
    Path(order): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let row=sqlx::query("SELECT p.channel,s.revision,v.qr FROM p2p_orders o JOIN c2c_order_payees s ON s.order_id=o.id
        JOIN c2c_payees p ON p.id=s.method AND p.owner=o.seller JOIN c2c_payee_versions v ON v.method=p.id AND v.revision=s.revision
        JOIN c2c_receivable_orders x ON x.id=o.id WHERE o.id=?1 AND (o.buyer=?2 OR o.seller=?2) AND v.qr<>''")
        .bind(&order).bind(&u.id).fetch_optional(&mut *tx).await?.ok_or_else(||Error(StatusCode::NOT_FOUND,"没有可查看的在途订单收款码".into()))?;
    tx.commit().await?;
    let png = qr::picture(row.get("qr")).await?;
    // Image generation can wait behind another request. Check the current device,
    // payment window and order again before delivering the generated instructions.
    let mut delivery = a.db.begin().await?;
    let receiver = auth::user(&mut delivery, &h).await?;
    let eligible: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_receivable_orders WHERE id=?)")
            .bind(&order)
            .fetch_one(&mut *delivery)
            .await?;
    if !eligible || receiver.id != u.id {
        return Err(Error(
            StatusCode::NOT_FOUND,
            "没有可查看的在途订单收款码".into(),
        ));
    }
    delivery.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"order":order,"revision":row.get::<i64,_>("revision"),"channel":row.get::<&str,_>("channel"),"mime":"image/png","base64":png}),
    ))
}
