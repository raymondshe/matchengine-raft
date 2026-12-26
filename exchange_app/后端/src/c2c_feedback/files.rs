use super::*;
use crate::c2c_evidence::{UPLOADS, image_body, normalize};
use axum::{body::Body, http::Request};
use base64::{Engine, engine::general_purpose::STANDARD};

async fn access(c: &mut SqliteConnection, u: &User, appeal: i64, writing: bool) -> Result<()> {
    let found=sqlx::query("SELECT a.subject,a.state,t.agent FROM c2c_feedback_cases a JOIN tickets t ON t.id=a.ticket WHERE appeal=?")
        .bind(appeal).fetch_optional(c).await?;
    let visible = found.as_ref().is_some_and(|r| {
        r.get::<&str, _>("subject") == u.id
            || !writing
                && u.staff()
                && (u.role == "admin" || r.get::<Option<&str>, _>("agent") == Some(&u.id))
    });
    if !visible {
        return Err(Error(StatusCode::NOT_FOUND, "没有可访问的评价凭证".into()));
    }
    if writing {
        ensure(
            found.unwrap().get::<&str, _>("state") == "open",
            "本版评价复核已结束",
        )?;
    }
    Ok(())
}
pub async fn upload(
    State(app): State<App>,
    Path(appeal): Path<i64>,
    req: Request<Body>,
) -> Result<Json<Value>> {
    let h = req.headers().clone();
    {
        let mut c = app.db.begin().await?;
        let u = auth::user(&mut c, &h).await?;
        access(&mut c, &u, appeal, true).await?;
    }
    let permit = UPLOADS.try_acquire().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "凭证上传繁忙，请稍后重试".into(),
        )
    })?;
    let raw = tokio::time::timeout(std::time::Duration::from_secs(20), image_body(req))
        .await
        .map_err(|_| bad("凭证上传超时"))??;
    let (_permit, (jpeg, _, _)) =
        tokio::task::spawn_blocking(move || normalize(&raw).map(|image| (permit, image)))
            .await
            .map_err(|_| unavailable("凭证处理暂不可用"))??;
    let hash = digest(&jpeg);
    let mut c = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut c, &h).await?;
    access(&mut c, &u, appeal, true).await?;
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT seq FROM c2c_feedback_files WHERE appeal=? AND digest=?")
            .bind(appeal)
            .bind(&hash)
            .fetch_optional(&mut *c)
            .await?;
    let file = if let Some(file) = existing {
        file
    } else {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM c2c_feedback_files WHERE appeal=?")
                .bind(appeal)
                .fetch_one(&mut *c)
                .await?;
        ensure(count < 6, "每次评价复核最多提交 6 张凭证")?;
        sqlx::query_scalar("INSERT INTO c2c_feedback_files(appeal,sender,at,digest,jpeg) VALUES(?,?,?,?,?) RETURNING seq")
            .bind(appeal).bind(&u.id).bind(now_ms()).bind(hash).bind(jpeg).fetch_one(&mut *c).await?
    };
    c.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"appeal":appeal.to_string(),"id":file.to_string()}),
    ))
}
pub async fn view(
    State(app): State<App>,
    h: HeaderMap,
    Path((appeal, file)): Path<(i64, i64)>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    access(&mut c, &u, appeal, false).await?;
    let bytes: Vec<u8> =
        sqlx::query_scalar("SELECT jpeg FROM c2c_feedback_files WHERE appeal=? AND seq=?")
            .bind(appeal)
            .bind(file)
            .fetch_one(&mut *c)
            .await?;
    Ok(Json(
        json!({"owner":u.id,"appeal":appeal.to_string(),"id":file.to_string(),"mime":"image/jpeg","base64":STANDARD.encode(bytes)}),
    ))
}
