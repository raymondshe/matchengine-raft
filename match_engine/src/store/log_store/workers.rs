//! Periodic WAL fsync and async-write workers.

use std::sync::Weak;

use super::*;

/// Periodic fsync task. The actual `sync_data` call stays on the blocking pool.
pub(super) async fn fsync_loop<C: RaftTypeConfig>(
    inner: Weak<Inner<C>>,
    interval: Duration,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first interval tick is immediate; recovered data should get a full
    // interval like the old thread did.
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                if !inner.dirty.swap(false, Ordering::AcqRel) {
                    continue;
                }
                // Clone the file descriptor under a short read lock, then fsync
                // the clone without holding the disk lock. Appends can continue
                // while the filesystem flushes the previous writes.
                let file = {
                    let disk = inner.disk.read().unwrap();
                    disk.writer.try_clone()
                };
                let file = match file {
                    Ok(file) => file,
                    Err(error) => {
                        inner.dirty.store(true, Ordering::Release);
                        tracing::warn!(%error, "periodic WAL fsync clone failed");
                        continue;
                    }
                };
                let latency = inner.latency.clone();
                let result = tokio::task::spawn_blocking(move || {
                    sync_data_measured(&file, latency.as_deref())
                })
                .await;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        inner.dirty.store(true, Ordering::Release);
                        tracing::warn!(%error, "periodic WAL fsync failed");
                    }
                    Err(error) => {
                        inner.dirty.store(true, Ordering::Release);
                        tracing::warn!(%error, "periodic WAL fsync task failed");
                    }
                }
                // `interval` schedules the next tick from when the previous one
                // fired, not from when this handler finishes. A sync longer than
                // the interval would therefore run back-to-back, and on
                // filesystems where an in-flight fsync blocks writes to the same
                // file it starves appends. Treat the interval as a gap between
                // syncs instead: one sync per `interval + sync duration`.
                ticker.reset();
            }
            _ = &mut stop => return,
        }
    }
}

#[cfg(feature = "async-wal")]
pub(super) async fn async_wal_loop<C: RaftTypeConfig>(
    inner: Weak<Inner<C>>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<(u64, IOFlushed<C>)>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    delay: Duration,
) {
    loop {
        let Some((mut max_index, first)) = (tokio::select! {
            item = rx.recv() => item,
            _ = &mut stop => return,
        }) else {
            return;
        };
        let mut callbacks = vec![first];
        while let Ok((index, callback)) = rx.try_recv() {
            max_index = max_index.max(index);
            callbacks.push(callback);
        }

        if !delay.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = &mut stop => return,
            }
        }

        let completed = callbacks.len();
        let Some(inner) = inner.upgrade() else {
            for callback in callbacks {
                callback.io_completed(Err(io::Error::other("async WAL store dropped")));
            }
            return;
        };

        // Appends are serialized and segment rotation fsyncs the previous
        // segment when fsync is enabled, so syncing the current writer covers
        // every queued batch, including one written before a rotation.
        let file = {
            let disk = inner.disk.read().unwrap();
            disk.writer.try_clone()
        };
        let latency = inner.latency.clone();
        let result = match file {
            Ok(file) => match tokio::task::spawn_blocking(move || {
                sync_data_measured(&file, latency.as_deref())
            })
            .await
            {
                Ok(result) => result,
                Err(error) => Err(io::Error::other(format!(
                    "async WAL fsync task failed: {error}"
                ))),
            },
            Err(error) => Err(error),
        };

        match result {
            Ok(()) => {
                inner
                    .pending
                    .write()
                    .unwrap()
                    .retain(|index, _| *index > max_index);
                for callback in callbacks {
                    callback.io_completed(Ok(()));
                }
            }
            Err(error) => {
                // The batch is not durable and its callbacks now carry an error;
                // do not leave it readable in the pending cache.
                inner
                    .pending
                    .write()
                    .unwrap()
                    .retain(|index, _| *index > max_index);
                let kind = error.kind();
                let message = error.to_string();
                for callback in callbacks {
                    callback.io_completed(Err(io::Error::new(kind, message.clone())));
                }
            }
        }

        if inner.async_pending.fetch_sub(completed, Ordering::AcqRel) == completed {
            inner.async_idle.notify_waiters();
            inner.async_idle.notify_one();
        }
    }
}

/// Runs blocking storage work without stalling the async runtime.
pub(super) async fn blocking<F, T>(f: F) -> io::Result<T>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| io::Error::other(format!("storage task panicked: {e}")))?
}
