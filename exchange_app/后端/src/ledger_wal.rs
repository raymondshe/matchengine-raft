use crate::core::{Result, ledger_pool, unavailable};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

const MIB: u64 = 1024 * 1024;

#[derive(Clone)]
pub struct Wal(Arc<State>);

struct State {
    path: PathBuf,
    audit_limit: u64,
    order_limit: u64,
    bytes: AtomicU64,
    peak: AtomicU64,
    completed: AtomicU64,
    busy: AtomicU64,
    deferred: AtomicU64,
}

impl Wal {
    pub fn start(db: &SqlitePool) -> Self {
        Self::monitor(db, 32 * MIB, 256 * MIB, Duration::from_millis(250))
    }

    fn monitor(db: &SqlitePool, audit_limit: u64, order_limit: u64, interval: Duration) -> Self {
        let options = (*db.connect_options())
            .clone()
            .create_if_missing(false)
            .busy_timeout(Duration::from_millis(400));
        let mut name = options.get_filename().as_os_str().to_os_string();
        name.push("-wal");
        let path = PathBuf::from(name);
        let admin = ledger_pool(1).connect_lazy_with(options);
        let state = Arc::new(State {
            path,
            audit_limit,
            order_limit,
            bytes: 0.into(),
            peak: 0.into(),
            completed: 0.into(),
            busy: 0.into(),
            deferred: 0.into(),
        });
        let owner = Arc::downgrade(&state);
        tokio::spawn(async move {
            let mut reported_error = false;
            while let Some(state) = owner.upgrade() {
                let length = match tokio::fs::metadata(&state.path).await {
                    Ok(file) => Some(file.len()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
                    Err(_) => None,
                };
                if let Some(bytes) = length {
                    state.bytes.store(bytes, Relaxed);
                    state.peak.fetch_max(bytes, Relaxed);
                    if bytes >= state.audit_limit {
                        // SQLite coordinates all processes. Only its checkpoint operation
                        // may truncate the log, after existing snapshots have finished.
                        match sqlx::query_as::<_, (i64, i64, i64)>(
                            "PRAGMA main.wal_checkpoint(TRUNCATE)",
                        )
                        .fetch_one(&admin)
                        .await
                        {
                            Ok((0, 0, 0)) => {
                                state.completed.fetch_add(1, Relaxed);
                                state.bytes.store(0, Relaxed);
                                reported_error = false;
                            }
                            Ok(_) => {
                                state.busy.fetch_add(1, Relaxed);
                            }
                            Err(error) if !reported_error => {
                                eprintln!("ledger checkpoint: {error}");
                                reported_error = true;
                            }
                            Err(_) => {}
                        }
                    }
                }
                drop(state);
                tokio::time::sleep(interval).await;
            }
        });
        Self(state)
    }

    pub async fn bulk_write_should_wait(&self) -> bool {
        // Background batches can fill the WAL between monitor ticks. Give the
        // checkpoint room before reaching the higher customer order threshold.
        match tokio::fs::metadata(&self.0.path).await {
            Ok(file) => file.len() >= self.0.audit_limit,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => self.0.bytes.load(Relaxed) >= self.0.audit_limit,
        }
    }

    pub fn defer_audit(&self) -> bool {
        let defer = self.0.bytes.load(Relaxed) >= self.0.audit_limit;
        if defer {
            self.0.deferred.fetch_add(1, Relaxed);
        }
        defer
    }

    pub fn admit_order(&self) -> Result<()> {
        if self.0.bytes.load(Relaxed) >= self.0.order_limit {
            Err(unavailable(
                "账本正在回收写前日志，请先查询原委托回执，再按原编号重试",
            ))
        } else {
            Ok(())
        }
    }

    pub fn stats(&self) -> Value {
        let s = &self.0;
        json!({"bytes": s.bytes.load(Relaxed), "peakBytes": s.peak.load(Relaxed),
            "auditThreshold": s.audit_limit, "orderThreshold": s.order_limit,
            "checkpoints": s.completed.load(Relaxed), "checkpointBusy": s.busy.load(Relaxed),
            "deferredAudits": s.deferred.load(Relaxed)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};

    #[tokio::test]
    async fn pinned_snapshot_defers_long_reads_until_durable_rows_are_checkpointed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("orders.db");
        let db = ledger_pool(3)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&file)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
                    .pragma("wal_autocheckpoint", "0"),
            )
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE orders(id INTEGER PRIMARY KEY, data BLOB);
            INSERT INTO orders(data) VALUES(X'01');",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("PRAGMA main.wal_checkpoint(TRUNCATE)")
            .execute(&db)
            .await
            .unwrap();
        let mut snapshot = db.begin().await.unwrap();
        let count = "SELECT COUNT(*) FROM orders";
        assert_eq!(
            sqlx::query_scalar::<_, i64>(count)
                .fetch_one(&mut *snapshot)
                .await
                .unwrap(),
            1
        );
        let wal = Wal::monitor(&db, 16 * 1024, 128 * 1024, Duration::from_millis(20));
        sqlx::query("INSERT INTO orders(data) VALUES(zeroblob(262144))")
            .execute(&db)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while wal.admit_order().is_ok() || wal.stats()["checkpointBusy"] == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(wal.defer_audit());
        assert!(wal.bulk_write_should_wait().await);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(count)
                .fetch_one(&mut *snapshot)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(count)
                .fetch_one(&db)
                .await
                .unwrap(),
            2
        );
        snapshot.commit().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while wal.stats()["checkpoints"] == 0 || wal.defer_audit() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(wal.admit_order().is_ok());
        assert!(!wal.bulk_write_should_wait().await);
        assert_eq!(
            std::fs::metadata(dir.path().join("orders.db-wal"))
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT length(data) FROM orders WHERE id=2")
                .fetch_one(&db)
                .await
                .unwrap(),
            262144
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
                .fetch_one(&db)
                .await
                .unwrap(),
            "ok"
        );
    }
}
