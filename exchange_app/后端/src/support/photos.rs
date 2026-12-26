use super::{Room, access, insert};
use crate::{api::command_nonce, auth, c2c_evidence as media, core::*};
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::TryStreamExt;
use image::codecs::jpeg::JpegEncoder;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::time::Duration;

const TTL: i64 = 30 * 86400;
const SCHEMA:&str="SELECT COUNT(*) FROM sqlite_schema WHERE (type='table' AND name IN ('support_photos','support_photo_ops'))
 OR (type='trigger' AND name IN ('support_photo_source','support_photo_operation','support_photo_fixed','support_photo_keep','support_photo_message','support_photo_ops_fixed','support_photo_ops_keep'))";
const PRIOR: &str =
    "SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('support_photo','support_photo_cancel'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 9
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(PRIOR)
                    .fetch_one(&mut *c)
                    .await?),
        "客服图片记录不完整，请核对备份",
    )?;
    sqlx::raw_sql(include_str!("../../support_photos.sql"))
        .execute(c)
        .await?;
    Ok(())
}
async fn permission(c: &mut SqliteConnection, h: &HeaderMap, t: &str) -> Result<(User, Room)> {
    let u = auth::user(c, h).await?;
    let room = access(c, &u, t).await?;
    if !room.visible(&u) {
        return Err(denied("请先接入会话"));
    }
    let restricted: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_protection_help WHERE ticket=?)")
            .bind(t)
            .fetch_one(c)
            .await?;
    ensure(!restricted, "紧急停用专属会话只支持文字")?;
    Ok((u, room))
}
async fn quota(c: &mut SqliteConnection, u: &User, r: &Room, t: &str) -> Result<()> {
    ensure(r.state == "open", "会话已结束")?;
    let staff = u.id != r.owner;
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM support_photos p JOIN tickets t ON t.id=p.ticket WHERE ticket=? AND (p.sender<>t.uid)=?")
 .bind(t).bind(staff).fetch_one(&mut *c).await?;
    ensure(count < 12, "每个会话每方最多发送 12 张图片")?;
    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM support_photos WHERE sender=? AND created>?")
            .bind(&u.id)
            .bind(now() - 86400)
            .fetch_one(&mut *c)
            .await?;
    ensure(
        n < if staff { 240 } else { 36 },
        "过去 24 小时的图片发送数量已达上限",
    )
}
fn conflict(s: &str) -> Error {
    Error(StatusCode::CONFLICT, s.into())
}
fn receipt(uid: &str, t: &str, k: &str, n: Option<i64>) -> Value {
    json!({"owner":uid,"ticket":t,"operation":k,"status":if n.is_some(){"posted"}else{"abandoned"},"id":n.map(|i|i.to_string())})
}
async fn prior(
    c: &mut SqliteConnection,
    uid: &str,
    t: &str,
    k: &str,
    raw: Option<&str>,
) -> Result<Option<Value>> {
    let row=sqlx::query("SELECT o.ticket,o.seq,p.original_hash FROM support_photo_ops o LEFT JOIN support_photos p ON p.seq=o.seq WHERE o.sender=? AND o.nonce=?")
 .bind(uid).bind(k).fetch_optional(c).await?;
    let Some(row) = row else { return Ok(None) };
    if row.get::<&str, _>("ticket") != t {
        return Err(conflict("图片请求编号已用于其他会话"));
    }
    let n = row.get::<Option<i64>, _>("seq");
    if let Some(raw) = raw {
        if n.is_none() {
            return Err(conflict("原图片请求已作废"));
        }
        if row.get::<Option<&str>, _>("original_hash") != Some(raw) {
            return Err(conflict("图片内容与原请求不符"));
        }
    }
    Ok(Some(receipt(uid, t, k, n)))
}
async fn record(
    c: &mut SqliteConnection,
    uid: &str,
    t: &str,
    k: &str,
    n: Option<i64>,
    at: i64,
) -> Result<Json<Value>> {
    sqlx::query("INSERT INTO support_photo_ops(sender,nonce,ticket,seq,created) VALUES(?,?,?,?,?)")
        .bind(uid)
        .bind(k)
        .bind(t)
        .bind(n)
        .bind(at)
        .execute(&mut *c)
        .await?;
    // Keep the immutable request reference, never the image or local file name, in operator logs.
    audit(
        c,
        uid,
        if n.is_some() {
            "support_photo"
        } else {
            "support_photo_cancel"
        },
        t,
        &digest(k.as_bytes()),
    )
    .await?;
    Ok(Json(receipt(uid, t, k, n)))
}
pub async fn resolve(
    State(a): State<App>,
    Path(t): Path<String>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let k = command_nonce(&h)?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let (u, _) = permission(&mut tx, &h, &t).await?;
    if let Some(v) = prior(&mut tx, &u.id, &t, k, None).await? {
        return Ok(Json(v));
    }
    auth::rate(&a, format!("support-photo-resolve:{}", u.id), 24)?;
    let reply = record(&mut tx, &u.id, &t, k, None, now()).await?;
    tx.commit().await?;
    Ok(reply)
}
struct Picture {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    preview: Vec<u8>,
    sha: String,
    preview_hash: String,
}
fn normalize(input: &[u8]) -> Result<Picture> {
    let (bytes, width, height) = media::normalize(input)?;
    let picture = media::decode(&bytes)?;
    for size in [224u32, 144, 96] {
        let thumb = picture.thumbnail(width.min(size), height.min(size));
        let mut preview = Vec::new();
        JpegEncoder::new_with_quality(&mut preview, 76)
            .encode_image(&thumb)
            .map_err(|_| bad("无法生成缩略图"))?;
        if preview.len() <= 24576 {
            return Ok(Picture {
                width,
                height,
                sha: digest(&bytes),
                preview_hash: digest(&preview),
                preview,
                bytes,
            });
        }
    }
    Err(bad("请裁剪图片后重试"))
}
pub async fn upload(
    State(a): State<App>,
    Path(t): Path<String>,
    req: Request<Body>,
) -> Result<Json<Value>> {
    let h = req.headers().clone();
    let k = command_nonce(&h)?;
    let actor = {
        let mut c = a.db.begin().await?;
        let (u, _) = permission(&mut c, &h, &t).await?;
        auth::rate(
            &a,
            format!("support-photo:{}", u.id),
            if u.staff() { 90 } else { 30 },
        )?;
        u.id
    };
    let permit = media::UPLOADS.try_acquire().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "图片处理繁忙，请稍后重试".into(),
        )
    })?;
    let data = tokio::time::timeout(Duration::from_secs(20), media::image_body(req))
        .await
        .map_err(|_| bad("图片传输超时"))??;
    let original = digest(&data);
    {
        let mut c = a.db.begin().await?;
        let (u, r) = permission(&mut c, &h, &t).await?;
        if let Some(v) = prior(&mut c, &u.id, &t, k, Some(&original)).await? {
            return Ok(Json(v));
        }
        quota(&mut c, &u, &r, &t).await?;
    }
    let (_permit, p) = tokio::task::spawn_blocking(move || normalize(&data).map(|p| (permit, p)))
        .await
        .map_err(|_| bad("图片处理失败"))??;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let (u, r) = permission(&mut tx, &h, &t).await?;
    ensure(u.id == actor, "会话已变化，请重新选择图片")?;
    if let Some(v) = prior(&mut tx, &u.id, &t, k, Some(&original)).await? {
        return Ok(Json(v));
    }
    quota(&mut tx, &u, &r, &t).await?;
    let n = insert(&mut tx, &t, &u.id, "[图片]").await?;
    let at: i64 = sqlx::query_scalar("SELECT created FROM messages WHERE seq=?")
        .bind(n)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO support_photos(seq,ticket,sender,created,expires,width,height,bytes,sha,preview_hash,original_hash,preview,jpeg)
 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
 .bind(n).bind(&t).bind(&u.id).bind(at).bind(at+TTL).bind(p.width).bind(p.height).bind(p.bytes.len() as i64)
 .bind(p.sha).bind(p.preview_hash).bind(original).bind(p.preview).bind(p.bytes).execute(&mut *tx).await?;
    let reply = record(&mut tx, &u.id, &t, k, Some(n), at).await?;
    tx.commit().await?;
    Ok(reply)
}
fn checked<'a>(r: &'a SqliteRow, field: &str, hash: &str) -> Result<&'a [u8]> {
    let p = r
        .get::<Option<&[u8]>, _>(field)
        .ok_or_else(|| bad("图片已过期"))?;
    ensure(
        digest(p) == r.get::<&str, _>(hash),
        "图片校验失败，请联系平台核对",
    )?;
    Ok(p)
}
pub async fn view(
    State(a): State<App>,
    Path((t, n)): Path<(String, i64)>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let (u, _) = permission(&mut tx, &h, &t).await?;
    auth::rate(&a, format!("support-photo-read:{}", u.id), 180)?;
    let row=sqlx::query("SELECT width,height,expires,sha,jpeg FROM support_photos WHERE ticket=? AND seq=? AND purged IS NULL AND expires>?")
 .bind(&t).bind(n).bind(now()).fetch_optional(&mut *tx).await?.ok_or_else(||bad("图片已过期或不属于此会话"))?;
    let jpg = checked(&row, "jpeg", "sha")?;
    Ok(Json(
        json!({"owner":u.id,"ticket":t,"id":n.to_string(),"mime":"image/jpeg","base64":STANDARD.encode(jpg),
 "expires":row.get::<i64,_>("expires"),"width":row.get::<i64,_>("width"),"height":row.get::<i64,_>("height")}),
    ))
}
// The caller has already verified the current room assignment in this read transaction.
pub async fn attach(c: &mut SqliteConnection, t: &str, rows: &mut [Value]) -> Result<()> {
    let cursor = |v: &Value| {
        v["cursor"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
    };
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Ok(());
    };
    let mut data=sqlx::query("SELECT seq,sender,width,height,expires,preview_hash,preview FROM support_photos WHERE ticket=? AND seq BETWEEN ? AND ? ORDER BY seq")
 .bind(t).bind(cursor(first)).bind(cursor(last)).fetch(c);
    let at = now();
    while let Some(row) = data.try_next().await? {
        let n = row.get::<i64, _>("seq");
        let Some(m) = rows.iter_mut().find(|x| cursor(x) == n) else {
            continue;
        };
        ensure(
            m["sender"] == row.get::<&str, _>("sender") && m["body"] == "[图片]",
            "客服图片来源不符",
        )?;
        let end = row.get::<i64, _>("expires");
        let mut photo = json!({"id":n.to_string(),"expires":end,"width":row.get::<i64,_>("width"),"height":row.get::<i64,_>("height")});
        if end > at {
            match checked(&row, "preview", "preview_hash") {
                Ok(thumb) => {
                    photo["preview"] = json!(STANDARD.encode(thumb));
                    photo["state"] = json!("available");
                }
                Err(_) => photo["state"] = json!("unavailable"),
            }
        } else {
            photo["state"] = json!("expired")
        }
        m["image"] = photo;
    }
    Ok(())
}
async fn prune(a: &App) -> Result<bool> {
    let at = now();
    let due: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM support_photos WHERE purged IS NULL AND expires<=?)",
    )
    .bind(at)
    .fetch_one(&a.db)
    .await?;
    if !due {
        return Ok(false);
    }
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let n=sqlx::query("UPDATE support_photos SET jpeg=NULL,preview=NULL,purged=? WHERE seq IN (SELECT seq FROM support_photos WHERE purged IS NULL AND expires<=? ORDER BY expires LIMIT 8)")
 .bind(at).bind(at).execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(n >= 8)
}
pub async fn worker(a: App) {
    loop {
        let delay = match prune(&a).await {
            Ok(true) => 1,
            Ok(false) => 60,
            Err(e) => {
                eprintln!("清理过期客服图片失败 {}", e.1);
                30
            }
        };
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}
pub async fn differences(c: &mut SqliteConnection) -> Result<i64> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n == 0 {
        return sqlx::query_scalar(PRIOR)
            .fetch_one(c)
            .await
            .map_err(Into::into);
    }
    if n != 9 {
        return Ok(1);
    }
    let mut diff:i64=sqlx::query_scalar("SELECT
 (SELECT count(*) FROM support_photos p LEFT JOIN messages m ON m.seq=p.seq LEFT JOIN support_photo_ops o ON o.seq=p.seq
  WHERE (m.ticket,m.sender,m.created,m.body) IS NOT (p.ticket,p.sender,p.created,'[图片]')
  OR (o.ticket,o.sender,o.created) IS NOT (p.ticket,p.sender,p.created)
  OR p.expires<>p.created+2592000 OR (p.purged IS NOT NULL AND (p.purged<p.expires OR p.purged>unixepoch() OR p.preview IS NOT NULL OR p.jpeg IS NOT NULL))
  OR EXISTS(SELECT 1 FROM account_protection_help WHERE ticket=p.ticket))
 +(SELECT count(*) FROM pragma_foreign_key_check('support_photos'))
 +(SELECT count(*) FROM pragma_foreign_key_check('support_photo_ops'))
 +abs((SELECT count(*) FROM support_photo_ops)-(SELECT count(*) FROM audit WHERE action IN ('support_photo','support_photo_cancel')))").fetch_one(&mut *c).await?;
    {
        let mut ops =
            sqlx::query("SELECT sender,nonce,ticket,seq FROM support_photo_ops").fetch(&mut *c);
        let mut actual = std::collections::BTreeSet::new();
        while let Some(r) = ops.try_next().await? {
            let expected = if r.get::<Option<i64>, _>("seq").is_none() {
                "support_photo_cancel"
            } else {
                "support_photo"
            };
            actual.insert((
                r.get::<String, _>("sender"),
                r.get::<String, _>("ticket"),
                expected.to_owned(),
                digest(r.get::<&str, _>("nonce").as_bytes()),
            ));
        }
        drop(ops);
        let mut logs=sqlx::query_as::<_,(String,String,String,String)>("SELECT actor,target,action,reason FROM audit WHERE action IN ('support_photo','support_photo_cancel')").fetch(&mut *c);
        while let Some(r) = logs.try_next().await? {
            if !actual.remove(&r) {
                diff += 1
            }
        }
        diff += actual.len() as i64;
    }
    let mut data=sqlx::query("SELECT width,height,bytes,preview,preview_hash,jpeg,sha FROM support_photos WHERE purged IS NULL").fetch(c);
    while let Some(r) = data.try_next().await? {
        let valid = checked(&r, "jpeg", "sha").is_ok_and(|jpg| {
            jpg.len() as i64 == r.get::<i64, _>("bytes")
                && image::io::Reader::with_format(
                    std::io::Cursor::new(jpg),
                    image::ImageFormat::Jpeg,
                )
                .into_dimensions()
                .ok()
                    == Some((r.get::<u32, _>("width"), r.get::<u32, _>("height")))
        }) && checked(&r, "preview", "preview_hash").is_ok();
        if !valid {
            diff += 1
        }
    }
    Ok(diff)
}
