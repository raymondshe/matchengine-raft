use crate::{auth, c2c_reviews, core::*};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::{FromRequest, Multipart, Path, State},
    http::{HeaderMap, Request, StatusCode, header::CONTENT_TYPE},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{GenericImageView, ImageFormat, codecs::jpeg::JpegEncoder, io::Reader};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::{io::Cursor, sync::LazyLock, time::Duration};
use tokio::sync::Semaphore;

const MAX_INPUT: usize = 4 * 1024 * 1024;
pub const MAX_UPLOAD: usize = MAX_INPUT + 8192;
const MAX_STORED: usize = 1024 * 1024;
pub(crate) static UPLOADS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));

pub(crate) fn decode(raw: &[u8]) -> Result<image::DynamicImage> {
    let format = image::guess_format(raw).map_err(|_| bad("请选择 JPEG 或 PNG 图片"))?;
    ensure(
        matches!(format, ImageFormat::Jpeg | ImageFormat::Png),
        "请选择 JPEG 或 PNG 图片",
    )?;
    let dims = Reader::with_format(Cursor::new(raw), format)
        .into_dimensions()
        .map_err(|_| bad("无法读取图片尺寸"))?;
    ensure(
        dims.0 > 0
            && dims.1 > 0
            && dims.0 <= 8192
            && dims.1 <= 8192
            && u64::from(dims.0) * u64::from(dims.1) <= 12_000_000,
        "图片超过 1200 万像素或边长限制",
    )?;
    let mut reader = Reader::with_format(Cursor::new(raw), format);
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|_| bad("图片无法解码"))
}
pub(crate) fn normalize(raw: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let decoded = decode(raw)?;
    let dims = decoded.dimensions();
    let preview = if dims.0.max(dims.1) > 2400 {
        decoded.thumbnail(2400, 2400)
    } else {
        decoded
    };
    // Composite transparent receipts on white before converting to JPEG; retain no file metadata.
    let mut rgb = image::RgbImage::new(preview.width(), preview.height());
    for (x, y, p) in preview.pixels() {
        let a = u16::from(p.0[3]);
        let k = 255 - a;
        rgb.put_pixel(
            x,
            y,
            image::Rgb([0, 1, 2].map(|i| ((u16::from(p.0[i]) * a + 255 * k + 127) / 255) as u8)),
        );
    }
    for quality in [84, 65, 45] {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(&rgb)
            .map_err(|_| bad("图片转码失败"))?;
        if jpeg.len() <= MAX_STORED {
            return Ok((jpeg, rgb.width(), rgb.height()));
        }
    }
    Err(bad("图片内容过大，请裁剪交易凭证后重试"))
}
async fn can_add(c: &mut SqliteConnection, u: &User, seq: i64) -> Result<()> {
    let r = c2c_reviews::accessible(c, u, seq).await?;
    ensure(
        !u.staff() && (u.id == r.get::<&str, _>("buyer") || u.id == r.get::<&str, _>("seller")),
        "请由交易当事人提交凭证",
    )?;
    ensure(r.get::<&str, _>("state") == "open", "复核已结束")?;
    Ok(())
}
pub(crate) async fn image_body(req: Request<Body>) -> Result<Bytes> {
    let multipart = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("multipart/form-data"));
    if !multipart {
        return to_bytes(req.into_body(), MAX_INPUT)
            .await
            .map_err(|_| bad("请选择 4 MB 以内的图片"));
    }
    let mut form = Multipart::from_request(req, &())
        .await
        .map_err(|_| bad("图片上传格式无效"))?;
    let field = form
        .next_field()
        .await
        .map_err(|_| bad("无法读取图片表单"))?
        .ok_or_else(|| bad("请选择凭证图片"))?;
    ensure(field.name() == Some("receipt"), "请选择一张凭证图片")?;
    let bytes = field
        .bytes()
        .await
        .map_err(|_| bad("无法接收图片，请选择 4 MB 以内的图片"))?;
    ensure(bytes.len() <= MAX_INPUT, "请选择 4 MB 以内的图片")?;
    ensure(
        form.next_field()
            .await
            .map_err(|_| bad("图片上传格式无效"))?
            .is_none(),
        "每次仅可提交一张凭证图片",
    )?;
    Ok(bytes)
}
pub async fn upload(
    State(app): State<App>,
    Path(seq): Path<i64>,
    req: Request<Body>,
) -> Result<Json<Value>> {
    let h = req.headers().clone();
    {
        let mut c = app.db.begin().await?;
        let u = auth::user(&mut c, &h).await?;
        can_add(&mut c, &u, seq).await?;
    }
    let permit = UPLOADS.try_acquire().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "凭证上传繁忙，请稍后重试".into(),
        )
    })?;
    let data = tokio::time::timeout(Duration::from_secs(20), image_body(req))
        .await
        .map_err(|_| bad("图片传输超时"))??;
    let original = digest(&data);
    {
        let mut tx = app.db.begin().await?;
        let u = auth::user(&mut tx, &h).await?;
        can_add(&mut tx, &u, seq).await?;
        let cached:Option<(i64,i64,i64)>=sqlx::query_as("SELECT seq,width,height FROM c2c_evidence WHERE review_seq=? AND sender=? AND original_hash=?")
            .bind(seq).bind(&u.id).bind(&original).fetch_optional(&mut *tx).await?;
        if let Some((id, w, h)) = cached {
            return Ok(Json(json!({"id":id.to_string(),"width":w,"height":h})));
        }
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM c2c_evidence WHERE review_seq=? AND sender=?")
                .bind(seq)
                .bind(&u.id)
                .fetch_one(&mut *tx)
                .await?;
        ensure(count < 6, "每方每个案件最多提交 6 张凭证")?;
    }
    let (_permit, (bytes, w, height)) =
        tokio::task::spawn_blocking(move || normalize(&data).map(|image| (permit, image)))
            .await
            .map_err(|_| unavailable("凭证处理暂不可用"))??;
    let signature = digest(&bytes);
    let mut c = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut c, &h).await?;
    can_add(&mut c, &u, seq).await?;
    let prior = sqlx::query_scalar::<_, i64>(
        "SELECT seq FROM c2c_evidence WHERE review_seq=? AND sender=? AND digest=?",
    )
    .bind(seq)
    .bind(&u.id)
    .bind(&signature)
    .fetch_optional(&mut *c)
    .await?;
    let id = if let Some(id) = prior {
        id
    } else {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM c2c_evidence WHERE review_seq=? AND sender=?")
                .bind(seq)
                .bind(&u.id)
                .fetch_one(&mut *c)
                .await?;
        ensure(count < 6, "每方每个案件最多提交 6 张凭证")?;
        sqlx::query("INSERT INTO c2c_evidence(review_seq,sender,digest,created,width,height,jpeg,original_hash) VALUES(?,?,?,?,?,?,?,?)")
            .bind(seq).bind(&u.id).bind(signature).bind(now()).bind(w).bind(height).bind(bytes).bind(original).execute(&mut *c).await?.last_insert_rowid()
    };
    c.commit().await?;
    Ok(Json(json!({"id":id.to_string(),"width":w,"height":height})))
}
pub async fn view(
    State(app): State<App>,
    Path((seq, id)): Path<(i64, i64)>,
    h: HeaderMap,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    c2c_reviews::accessible(&mut c, &u, seq).await?;
    let all = c2c_reviews::can_inspect(&mut c, &u, seq).await?;
    let bytes: Vec<u8> = sqlx::query_scalar(
        "SELECT jpeg FROM c2c_evidence WHERE seq=? AND review_seq=? AND (sender=? OR ? OR EXISTS(SELECT 1 FROM c2c_fast_holds h WHERE h.evidence=c2c_evidence.seq AND h.review=c2c_evidence.review_seq AND h.party=?))",
    )
    .bind(id)
    .bind(seq)
    .bind(&u.id)
    .bind(all)
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    Ok(Json(
        json!({"id":id.to_string(),"mime":"image/jpeg","base64":STANDARD.encode(bytes)}),
    ))
}
