use super::*;
use futures_util::TryStreamExt;

pub(super) async fn evidence(c: &mut SqliteConnection) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.type')='c2cFeedback')",
    )
    .fetch_one(c)
    .await?)
}

pub async fn inspect(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let tables:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_feedback','c2c_feedback_events','c2c_feedback_cases','c2c_feedback_totals','c2c_feedback_files')").fetch_one(&mut *c).await?;
    if tables == 0 && !evidence(c).await? {
        return Ok((0, 0, 0));
    }
    if tables != 5 {
        emit(json!({"checks":["feedback_history_missing"]}));
        return Ok((0, 0, 1));
    }
    let (count,cases):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM c2c_feedback WHERE state='visible'),(SELECT count(*) FROM c2c_feedback_cases)").fetch_one(&mut *c).await?;
    let mut errors = 0;
    let mut diffs = sqlx::query(include_str!("checks.sql")).fetch(&mut *c);
    while let Some(r) = diffs.try_next().await? {
        errors += 1;
        emit(json!({"feedback":r.get::<&str,_>(0),"checks":[r.get::<&str,_>(1)]}));
    }
    drop(diffs);
    let mut rows=sqlx::query("SELECT e.*,cmd.result stored FROM c2c_feedback_events e LEFT JOIN commands cmd ON cmd.uid=e.actor AND cmd.nonce=e.nonce").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let stored = r
            .get::<Option<&str>, _>("stored")
            .and_then(|s| serde_json::from_str(s).ok());
        if stored.is_none() || stored != receipt(&r).ok() {
            errors += 1;
            emit(json!({"feedback":r.get::<&str,_>("feedback"),"checks":["feedback_command"]}));
        }
    }
    drop(rows);
    let mut files=sqlx::query("SELECT a.feedback,i.jpeg,i.digest FROM c2c_feedback_files i JOIN c2c_feedback_cases a ON a.appeal=i.appeal").fetch(&mut *c);
    while let Some(r) = files.try_next().await? {
        if digest(r.get::<&[u8], _>("jpeg")) != r.get::<&str, _>("digest") {
            errors += 1;
            emit(
                json!({"feedback":r.get::<&str,_>("feedback"),"checks":["feedback_evidence_digest"]}),
            );
        }
    }
    Ok((count, cases, errors))
}
