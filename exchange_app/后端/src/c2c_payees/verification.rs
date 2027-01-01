use super::*;
use auth::action_mail::{Binding, Issue};
const PURPOSE: &str = "c2c_payee";
pub async fn challenge(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = api::command_nonce(&h)?;
    let terms = Change::parse(&v)?;
    let fingerprint = digest(v.to_string().as_bytes());
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(
        api::committed(&mut tx, &u.id, nonce, &fingerprint)
            .await?
            .is_none(),
        "此操作已有回执，请刷新收款方式",
    )?;
    terms.check(&mut tx, &u).await?;
    let bound = Binding::new(
        &mut tx,
        &h,
        &u,
        nonce,
        &fingerprint,
        PURPOSE,
        "c2c-payee-v1",
    )
    .await?;
    let letter = match bound.issue(&mut tx, &a, &u).await? {
        Issue::Ready(r) => return Ok(r),
        Issue::Send(letter) => letter,
    };
    tx.commit().await?;
    let code = &letter.code;
    let action = match terms.action.as_str() {
        "add" => "添加",
        "edit" => "修改",
        _ => "移除",
    };
    let tail = terms
        .fields
        .as_ref()
        .map(Fields::masked)
        .unwrap_or_default();
    let body = format!(
        "你正在{action} C2C 收款方式。\r\n通道 {} {tail}\r\n收款方式编号 {}\r\n\r\n验证码 {code}\r\n\r\n此码仅用于当前设备本次收款资料变更，10 分钟内有效。",
        sandbox::name(&terms.channel)?,
        terms.id
    );
    bound.deliver(&a, &letter, "C2C 收款方式验证", body).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = auth::user(&mut tx, &h).await?;
    ensure(current.id == u.id, "登录设备已变化")?;
    terms.check(&mut tx, &current).await?;
    let reply = bound.ready(&mut tx, &letter).await?;
    tx.commit().await?;
    Ok(reply)
}
pub async fn confirm(
    c: &mut SqliteConnection,
    a: &App,
    h: &HeaderMap,
    u: &User,
    nonce: &str,
    v: &Value,
    input: Option<&Value>,
) -> Result<Option<Value>> {
    let q = Change::parse(v)?;
    q.check(c, u).await?;
    let Some(login) = input.and_then(|x| serde_json::from_value::<auth::Login>(x.clone()).ok())
    else {
        return Ok(None);
    };
    let bound = Binding::new(
        c,
        h,
        u,
        nonce,
        &digest(v.to_string().as_bytes()),
        PURPOSE,
        "c2c-payee-v1",
    )
    .await?;
    if !bound.verify(c, a, u, &login).await? {
        return Ok(None);
    }
    Ok(Some(q.apply(c, u, nonce).await?))
}
