//! Minimal compare-and-swap key/value facade over NATS JetStream KV.
//!
//! The shared rate limiter and the shared private-socket cap both need a tiny
//! subset of KV operations: read an entry with its revision, create-if-absent,
//! compare-and-swap update and compare-and-swap delete. Keeping that subset
//! behind one enum lets unit tests run the same contract against an in-memory
//! KV without a live NATS server while production uses the JetStream bucket.

use std::time::Duration;

use bytes::Bytes;

#[derive(Debug, Clone)]
pub(crate) enum KvError {
    /// The write lost a compare-and-swap race (wrong last revision or the key
    /// already exists). Callers re-read and retry, or probe the next slot.
    Conflict,
    /// Any transport, timeout or decoding failure. Callers take the documented
    /// degraded fallback path.
    Other(String),
}

impl std::fmt::Display for KvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KvError::Conflict => formatter.write_str("conflict"),
            KvError::Other(message) => formatter.write_str(message),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct KvEntry {
    /// `None` for a delete/purge marker (the key has a revision but no value).
    pub value: Option<Bytes>,
    pub revision: u64,
}

#[derive(Clone)]
pub(crate) enum SharedKv {
    Nats(Box<NatsKv>),
    #[cfg(test)]
    Memory(std::sync::Arc<MemoryKv>),
    /// A shared backend was configured but could not be opened. Every
    /// operation fails so callers exercise the degraded fallback path and
    /// expose the failure through metrics instead of silently using local
    /// state as if it were shared.
    Unavailable,
}

#[derive(Clone)]
pub(crate) struct NatsKv {
    kv: async_nats::jetstream::kv::Store,
    bucket: String,
}

impl std::fmt::Debug for SharedKv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SharedKv::Nats(nats) => formatter
                .debug_tuple("SharedKv::Nats")
                .field(&nats.bucket)
                .finish(),
            #[cfg(test)]
            SharedKv::Memory(_) => formatter.write_str("SharedKv::Memory"),
            SharedKv::Unavailable => formatter.write_str("SharedKv::Unavailable"),
        }
    }
}

impl SharedKv {
    pub(crate) async fn connect_nats(url: &str) -> Result<async_nats::Client, String> {
        async_nats::connect(url)
            .await
            .map_err(|error| format!("connect {url}: {error}"))
    }

    /// Creates (or opens) a JetStream KV bucket with the given max age.
    pub(crate) async fn open_bucket(
        client: &async_nats::Client,
        bucket: &str,
        max_age: Duration,
    ) -> Result<Self, String> {
        let jetstream = async_nats::jetstream::new(client.clone());
        let config = async_nats::jetstream::kv::Config {
            bucket: bucket.to_string(),
            max_age,
            history: 1,
            ..Default::default()
        };
        let kv = jetstream
            .create_key_value(config)
            .await
            .map_err(|error| format!("create bucket {bucket}: {error}"))?;
        Ok(SharedKv::Nats(Box::new(NatsKv {
            kv,
            bucket: bucket.to_string(),
        })))
    }

    pub(crate) async fn entry(&self, key: &str) -> Result<Option<KvEntry>, KvError> {
        match self {
            SharedKv::Nats(nats) => {
                let entry = nats
                    .kv
                    .entry(key.to_string())
                    .await
                    .map_err(|error| KvError::Other(error.to_string()))?;
                Ok(entry.map(|entry| KvEntry {
                    value: (entry.operation == async_nats::jetstream::kv::Operation::Put)
                        .then_some(entry.value),
                    revision: entry.revision,
                }))
            }
            #[cfg(test)]
            SharedKv::Memory(memory) => memory.entry(key),
            SharedKv::Unavailable => Err(KvError::Other("shared KV unavailable".to_string())),
        }
    }

    pub(crate) async fn create(&self, key: &str, value: Bytes) -> Result<u64, KvError> {
        match self {
            SharedKv::Nats(nats) => nats
                .kv
                .create(key.to_string(), value)
                .await
                .map_err(|error| {
                    if error.kind() == async_nats::jetstream::kv::CreateErrorKind::AlreadyExists {
                        KvError::Conflict
                    } else {
                        KvError::Other(error.to_string())
                    }
                }),
            #[cfg(test)]
            SharedKv::Memory(memory) => memory.create(key, value),
            SharedKv::Unavailable => Err(KvError::Other("shared KV unavailable".to_string())),
        }
    }

    pub(crate) async fn update(
        &self,
        key: &str,
        value: Bytes,
        revision: u64,
    ) -> Result<u64, KvError> {
        match self {
            SharedKv::Nats(nats) => nats
                .kv
                .update(key.to_string(), value, revision)
                .await
                .map_err(|error| {
                    if error.kind() == async_nats::jetstream::kv::UpdateErrorKind::WrongLastRevision
                    {
                        KvError::Conflict
                    } else {
                        KvError::Other(error.to_string())
                    }
                }),
            #[cfg(test)]
            SharedKv::Memory(memory) => memory.update(key, value, revision),
            SharedKv::Unavailable => Err(KvError::Other("shared KV unavailable".to_string())),
        }
    }
}

#[cfg(test)]
pub(crate) use memory::MemoryKv;

#[cfg(test)]
mod memory {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use std::time::Instant;

    use bytes::Bytes;

    use super::KvEntry;
    use super::KvError;
    use super::SharedKv;

    struct MemoryEntry {
        value: Bytes,
        revision: u64,
        expires_at: Option<Instant>,
    }

    #[derive(Default)]
    struct MemoryInner {
        entries: HashMap<String, MemoryEntry>,
    }

    /// In-memory KV with the same create/CAS/TTL contract as a JetStream
    /// bucket, used by unit tests to exercise shared-store behavior without a
    /// live NATS server.
    pub(crate) struct MemoryKv {
        inner: Mutex<MemoryInner>,
        max_age: Option<Duration>,
        next_revision: AtomicU64,
        ops: Arc<AtomicU64>,
    }

    impl MemoryKv {
        pub(crate) fn shared(max_age: Option<Duration>) -> SharedKv {
            Self::shared_counted(max_age).0
        }

        /// Same as [`Self::shared`], returning a counter of KV entry/create/
        /// update operations so tests can assert batching.
        pub(crate) fn shared_counted(max_age: Option<Duration>) -> (SharedKv, Arc<AtomicU64>) {
            let ops = Arc::new(AtomicU64::new(0));
            (
                SharedKv::Memory(Arc::new(Self {
                    inner: Mutex::new(MemoryInner::default()),
                    max_age,
                    next_revision: AtomicU64::new(1),
                    ops: ops.clone(),
                })),
                ops,
            )
        }

        fn next_revision(&self) -> u64 {
            self.next_revision.fetch_add(1, Ordering::Relaxed)
        }

        fn expiry(&self) -> Option<Instant> {
            self.max_age.map(|age| Instant::now() + age)
        }

        fn purge_expired(inner: &mut MemoryInner, key: &str) {
            let expired = inner
                .entries
                .get(key)
                .and_then(|entry| entry.expires_at)
                .is_some_and(|expires_at| Instant::now() >= expires_at);
            if expired {
                inner.entries.remove(key);
            }
        }

        pub(crate) fn entry(&self, key: &str) -> Result<Option<KvEntry>, KvError> {
            self.ops.fetch_add(1, Ordering::Relaxed);
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            Self::purge_expired(&mut inner, key);
            Ok(inner.entries.get(key).map(|entry| KvEntry {
                value: Some(entry.value.clone()),
                revision: entry.revision,
            }))
        }

        pub(crate) fn create(&self, key: &str, value: Bytes) -> Result<u64, KvError> {
            self.ops.fetch_add(1, Ordering::Relaxed);
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            Self::purge_expired(&mut inner, key);
            if inner.entries.contains_key(key) {
                return Err(KvError::Conflict);
            }
            let revision = self.next_revision();
            inner.entries.insert(
                key.to_string(),
                MemoryEntry {
                    value,
                    revision,
                    expires_at: self.expiry(),
                },
            );
            Ok(revision)
        }

        pub(crate) fn update(
            &self,
            key: &str,
            value: Bytes,
            revision: u64,
        ) -> Result<u64, KvError> {
            self.ops.fetch_add(1, Ordering::Relaxed);
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            Self::purge_expired(&mut inner, key);
            let Some(entry) = inner.entries.get_mut(key) else {
                return Err(KvError::Conflict);
            };
            if entry.revision != revision {
                return Err(KvError::Conflict);
            }
            let next = self.next_revision();
            entry.value = value;
            entry.revision = next;
            entry.expires_at = self.expiry();
            Ok(next)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SharedKv;
    use crate::private_limits::LimitReject;
    use crate::private_limits::PrivateSocketLimiter;
    use crate::rate_limit::RateLimiter;

    /// Manual NATS acceptance: two pods sharing real JetStream KV buckets hit
    /// one rate limit and one per-user socket cap.
    ///
    /// `NATS_URL=nats://127.0.0.1:4222 cargo test --locked nats_shared_limiters_aggregate_two_pods -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "requires a NATS JetStream server via NATS_URL"]
    async fn nats_shared_limiters_aggregate_two_pods() {
        let url = std::env::var("NATS_URL").expect("NATS_URL must point at a JetStream server");
        let client = SharedKv::connect_nats(&url).await.expect("connect NATS");
        let suffix = format!(
            "order-hpa-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_nanos())
        );
        let rate_kv = SharedKv::open_bucket(
            &client,
            &format!("{suffix}-ratelimit"),
            crate::rate_limit::SHARED_RATE_BUCKET_MAX_AGE,
        )
        .await
        .expect("open rate bucket");
        let pod_a = RateLimiter::shared_with_kv(rate_kv.clone(), 5, 2, 4);
        let pod_b = RateLimiter::shared_with_kv(rate_kv, 5, 2, 4);
        let first = pod_a.charge("user:7", 3, 1).await.unwrap();
        assert_eq!(3, first.weight_used);
        let second = pod_b.charge("user:7", 2, 1).await.unwrap();
        assert_eq!(5, second.weight_used);
        assert_eq!(2, second.orders_10s);
        let rate = pod_a.charge("user:7", 1, 0).await.unwrap_err();
        assert_eq!(429, rate.status.as_u16());
        let teapot = pod_b.charge("user:7", 1, 0).await.unwrap_err();
        assert_eq!(418, teapot.status.as_u16());
        assert_eq!(0, pod_a.degraded_count());
        assert_eq!(0, pod_b.degraded_count());

        let socket_kv = SharedKv::open_bucket(
            &client,
            &format!("{suffix}-sockets"),
            crate::private_limits::SHARED_SOCKET_BUCKET_MAX_AGE,
        )
        .await
        .expect("open socket bucket");
        let socket_a = PrivateSocketLimiter::with_shared_for_test(
            10,
            2,
            socket_kv.clone(),
            "pod-a",
            5_000,
            std::time::Duration::from_secs(60),
        );
        let socket_b = PrivateSocketLimiter::with_shared_for_test(
            10,
            2,
            socket_kv,
            "pod-b",
            5_000,
            std::time::Duration::from_secs(60),
        );
        let a1 = socket_a.acquire(7).await.unwrap();
        let b1 = socket_b.acquire(7).await.unwrap();
        assert_eq!(LimitReject::PerUser, socket_a.acquire(7).await.unwrap_err());
        assert_eq!(LimitReject::PerUser, socket_b.acquire(7).await.unwrap_err());
        drop(b1);
        socket_b.wait_releases_idle().await;
        let b2 = socket_b.acquire(7).await.unwrap();
        drop((a1, b2));
        socket_a.wait_releases_idle().await;
        socket_b.wait_releases_idle().await;
        assert_eq!(0, socket_a.degraded_count());
        assert_eq!(0, socket_b.degraded_count());
    }
}
