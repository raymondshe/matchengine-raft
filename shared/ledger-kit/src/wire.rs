//! Versioned postcard framing shared by the ledger wire payloads.
//!
//! Every ledger RPC and log payload starts with one protocol-version byte
//! followed by a postcard encoding of the product-specific command, response
//! or envelope. Each ledger keeps its own version constant and command types;
//! this module owns only the framing, error shape and reusable buffer path.

use std::sync::Arc;
use std::sync::Mutex;

use postcard::Error as PostcardError;
use postcard::ser_flavors::Flavor;
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use bytes::Bytes;

#[derive(Debug)]
pub enum WireError {
    UnsupportedVersion {
        product: &'static str,
        version: u8,
    },
    Decode {
        product: &'static str,
        error: PostcardError,
    },
    Encode {
        product: &'static str,
        error: PostcardError,
    },
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion { product, version } => {
                write!(f, "unsupported {product} wire version {version}")
            }
            Self::Decode { product, error } => write!(f, "{product} wire decode: {error}"),
            Self::Encode { product, error } => write!(f, "{product} wire encode: {error}"),
        }
    }
}

impl std::error::Error for WireError {}

impl WireError {
    pub fn decode(product: &'static str, error: PostcardError) -> Self {
        Self::Decode { product, error }
    }

    pub fn encode(product: &'static str, error: PostcardError) -> Self {
        Self::Encode { product, error }
    }
}

/// Default maximum number of idle buffers retained by one [`BufferPool`].
pub const DEFAULT_POOLED_BUFFERS: usize = 64;
/// Default maximum capacity of one buffer retained by a [`BufferPool`]
/// (256 KiB). Larger allocations are released instead of pinned in the pool.
pub const DEFAULT_POOLED_CAPACITY: usize = 256 * 1024;

const INITIAL_BUFFER_CAPACITY: usize = 64;

const POOL_SHARDS: usize = 8;

thread_local! {
    static POOL_SLOT: usize = {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % POOL_SHARDS
    };
}

fn current_pool_slot() -> usize {
    POOL_SLOT.with(|slot| *slot)
}

/// Bounded pool of reusable wire buffers.
///
/// Clones share one pool. [`WireCodec::encode_value_bytes`] writes into a
/// pooled buffer and returns it as [`Bytes`]; the allocated buffer returns to
/// the pool when the last clone of that `Bytes` is dropped. This keeps the
/// versioned postcard body zero-copy into protobuf `bytes` fields without a
/// per-RPC buffer allocation. Idle buffers are sharded by worker thread so
/// concurrent RPCs do not contend on one lock.
#[derive(Clone, Debug)]
pub struct BufferPool {
    inner: Arc<BufferPoolInner>,
}

impl Default for BufferPool {
    fn default() -> Self {
        Self::new(DEFAULT_POOLED_BUFFERS, DEFAULT_POOLED_CAPACITY)
    }
}

#[derive(Debug)]
struct BufferPoolInner {
    shards: Box<[BufferShard]>,
    max_retained_capacity: usize,
}

#[derive(Debug)]
struct BufferShard {
    idle: Mutex<Vec<Vec<u8>>>,
    capacity: usize,
}

impl BufferPool {
    /// Builds a pool that retains at most `max_buffers` idle allocations,
    /// each with capacity at most `max_retained_capacity` bytes.
    pub fn new(max_buffers: usize, max_retained_capacity: usize) -> Self {
        let shard_count = if max_buffers >= POOL_SHARDS {
            POOL_SHARDS
        } else {
            1
        };
        let base = max_buffers / shard_count;
        let remainder = max_buffers % shard_count;
        let shards = (0..shard_count)
            .map(|index| {
                let capacity = base + usize::from(index < remainder);
                BufferShard {
                    idle: Mutex::new(Vec::with_capacity(capacity.min(64))),
                    capacity,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            inner: Arc::new(BufferPoolInner {
                shards,
                max_retained_capacity,
            }),
        }
    }

    fn slot(&self) -> usize {
        current_pool_slot() % self.inner.shards.len()
    }

    fn take(&self, slot: usize) -> Vec<u8> {
        let mut buffer = self.inner.shards[slot]
            .idle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(INITIAL_BUFFER_CAPACITY));
        buffer.clear();
        buffer
    }

    fn recycle(&self, buffer: Vec<u8>, slot: usize) {
        self.inner.recycle(buffer, slot);
    }

    fn freeze(&self, buffer: Vec<u8>, slot: usize) -> Bytes {
        Bytes::from_owner(PooledBuffer {
            buffer,
            pool: Arc::clone(&self.inner),
            slot,
        })
    }
}

impl BufferPoolInner {
    fn recycle(&self, mut buffer: Vec<u8>, slot: usize) {
        let shard = &self.shards[slot];
        if shard.capacity == 0
            || buffer.capacity() == 0
            || buffer.capacity() > self.max_retained_capacity
        {
            return;
        }
        buffer.clear();
        let mut idle = shard
            .idle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if idle.len() < shard.capacity {
            idle.push(buffer);
        }
    }
}

/// Owns a pooled allocation while it is exposed as [`Bytes`].
struct PooledBuffer {
    buffer: Vec<u8>,
    pool: Arc<BufferPoolInner>,
    slot: usize,
}

impl AsRef<[u8]> for PooledBuffer {
    fn as_ref(&self) -> &[u8] {
        &self.buffer
    }
}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        let buffer = std::mem::take(&mut self.buffer);
        self.pool.recycle(buffer, self.slot);
    }
}

/// One product's versioned postcard codec.
///
/// `product` is used in error display text (`ledger`, `perp-ledger`,
/// `options-ledger`), while `VERSION` is the first wire byte.
#[derive(Clone, Copy, Debug)]
pub struct WireCodec<const VERSION: u8> {
    product: &'static str,
}

impl<const VERSION: u8> WireCodec<VERSION> {
    pub const fn new(product: &'static str) -> Self {
        Self { product }
    }

    pub const fn version(&self) -> u8 {
        VERSION
    }

    /// Appends the version byte and postcard-encodes `value` into `out`,
    /// clearing any previous contents first so capacity is reused without a
    /// per-call allocation.
    ///
    /// The postcard `Flavor` writes straight into the destination `Vec`
    /// (`push`/`extend_from_slice`) instead of going through an intermediate
    /// iterator/take, so the wire bytes match `postcard::to_vec` exactly while
    /// keeping the destination allocation intact on both success and error.
    pub fn encode_value<T: Serialize>(
        &self,
        value: &T,
        out: &mut Vec<u8>,
    ) -> Result<(), WireError> {
        out.clear();
        out.push(VERSION);
        let result: postcard::Result<()> =
            postcard::serialize_with_flavor(value, VecFlavor { out });
        if let Err(error) = result {
            out.clear();
            return Err(WireError::encode(self.product, error));
        }
        Ok(())
    }

    /// Encodes into a buffer from `pool` and returns the body as zero-copy
    /// [`Bytes`]. The allocation returns to `pool` when the `Bytes` is last
    /// dropped; encode errors also return the buffer before propagating.
    pub fn encode_value_bytes<T: Serialize>(
        &self,
        value: &T,
        pool: &BufferPool,
    ) -> Result<Bytes, WireError> {
        let slot = pool.slot();
        let mut buffer = pool.take(slot);
        match self.encode_value(value, &mut buffer) {
            Ok(()) => Ok(pool.freeze(buffer, slot)),
            Err(error) => {
                pool.recycle(buffer, slot);
                Err(error)
            }
        }
    }

    pub fn decode_value<T: DeserializeOwned>(&self, bytes: &[u8]) -> Result<T, WireError> {
        self.check_version(bytes)?;
        postcard::from_bytes(&bytes[1..]).map_err(|error| WireError::decode(self.product, error))
    }

    pub fn check_version(&self, bytes: &[u8]) -> Result<(), WireError> {
        match bytes.first().copied() {
            Some(version) if version == VERSION => Ok(()),
            Some(version) => Err(WireError::UnsupportedVersion {
                product: self.product,
                version,
            }),
            None => Err(WireError::decode(
                self.product,
                PostcardError::DeserializeUnexpectedEnd,
            )),
        }
    }
}

/// Writes postcard bytes directly into a reusable destination vector.
struct VecFlavor<'a> {
    out: &'a mut Vec<u8>,
}

impl Flavor for VecFlavor<'_> {
    type Output = ();

    #[inline]
    fn try_push(&mut self, data: u8) -> postcard::Result<()> {
        self.out.push(data);
        Ok(())
    }

    #[inline]
    fn try_extend(&mut self, data: &[u8]) -> postcard::Result<()> {
        self.out.extend_from_slice(data);
        Ok(())
    }

    #[inline]
    fn finalize(self) -> postcard::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Envelope {
        id: u64,
        flag: bool,
        data: Vec<u8>,
    }

    fn idle_count(pool: &BufferPool) -> usize {
        pool.inner
            .shards
            .iter()
            .map(|shard| shard.idle.lock().unwrap().len())
            .sum()
    }

    fn sample() -> Envelope {
        Envelope {
            id: 42,
            flag: true,
            data: vec![1, 2, 3, 4],
        }
    }

    #[test]
    fn round_trips_values_and_reuses_buffer() {
        const CODEC: WireCodec<7> = WireCodec::new("test-ledger");
        assert_eq!(CODEC.version(), 7);
        let value = sample();
        let mut buffer = vec![0xff; 128];
        CODEC.encode_value(&value, &mut buffer).unwrap();
        assert_eq!(buffer[0], 7);
        assert!(buffer.len() < 128);
        let decoded: Envelope = CODEC.decode_value(&buffer).unwrap();
        assert_eq!(decoded, value);
        let capacity = buffer.capacity();
        assert!(capacity >= 128);

        // Encoding again clears the old payload before writing the new one.
        let second = Envelope {
            id: 1,
            flag: false,
            data: Vec::new(),
        };
        CODEC.encode_value(&second, &mut buffer).unwrap();
        assert_eq!(buffer.capacity(), capacity);
        let decoded: Envelope = CODEC.decode_value(&buffer).unwrap();
        assert_eq!(decoded, second);
    }

    #[test]
    fn wire_bytes_match_postcard_to_vec_format() {
        const CODEC: WireCodec<3> = WireCodec::new("test-ledger");
        let value = sample();
        let mut buffer = Vec::new();
        CODEC.encode_value(&value, &mut buffer).unwrap();
        let mut expected = vec![3];
        expected.extend_from_slice(&postcard::to_stdvec(&value).unwrap());
        assert_eq!(buffer, expected);
    }

    #[test]
    fn pooled_bytes_round_trip_and_recycle_buffer() {
        const CODEC: WireCodec<7> = WireCodec::new("test-ledger");
        let pool = BufferPool::new(2, 1024);
        let value = sample();
        let bytes = CODEC.encode_value_bytes(&value, &pool).unwrap();
        assert_eq!(bytes[0], 7);
        let decoded: Envelope = CODEC.decode_value(&bytes).unwrap();
        assert_eq!(decoded, value);
        assert_eq!(idle_count(&pool), 0);

        let pointer = bytes.as_ptr();
        drop(bytes);
        assert_eq!(idle_count(&pool), 1);
        let again = CODEC.encode_value_bytes(&value, &pool).unwrap();
        assert_eq!(idle_count(&pool), 0);
        assert_eq!(again.as_ptr(), pointer);
        assert_eq!(
            again.as_ref(),
            CODEC.encode_value_bytes(&value, &pool).unwrap().as_ref()
        );
    }

    #[test]
    fn pool_is_bounded_and_drops_oversized_buffers() {
        let pool = BufferPool::new(2, 128);
        let slot = pool.slot();
        for _ in 0..4 {
            pool.recycle(Vec::with_capacity(64), slot);
        }
        assert_eq!(idle_count(&pool), 2);
        pool.recycle(Vec::with_capacity(129), slot);
        assert_eq!(idle_count(&pool), 2);
        let _ = pool.take(slot);
        let _ = pool.take(slot);
        assert_eq!(idle_count(&pool), 0);
        assert!(pool.take(slot).is_empty());
    }

    #[test]
    fn sharded_pool_keeps_the_total_idle_bound() {
        let pool = BufferPool::new(16, 128);
        assert_eq!(pool.inner.shards.len(), POOL_SHARDS);
        assert_eq!(
            pool.inner
                .shards
                .iter()
                .map(|shard| shard.capacity)
                .sum::<usize>(),
            16
        );
        for slot in 0..POOL_SHARDS {
            for _ in 0..4 {
                pool.recycle(Vec::with_capacity(64), slot);
            }
        }
        assert_eq!(idle_count(&pool), 16);
    }

    #[test]
    fn version_mismatch_and_empty_input_are_rejected() {
        const CODEC: WireCodec<7> = WireCodec::new("test-ledger");
        let mut buffer = Vec::new();
        CODEC.encode_value(&9u32, &mut buffer).unwrap();
        buffer[0] = 99;
        let error = CODEC.decode_value::<u32>(&buffer).unwrap_err();
        assert!(matches!(
            error,
            WireError::UnsupportedVersion {
                product: "test-ledger",
                version: 99
            }
        ));
        assert_eq!(error.to_string(), "unsupported test-ledger wire version 99");

        let error = CODEC.decode_value::<u32>(&[]).unwrap_err();
        assert!(matches!(
            error,
            WireError::Decode {
                product: "test-ledger",
                ..
            }
        ));
        assert!(error.to_string().starts_with("test-ledger wire decode:"));
    }

    #[test]
    fn malformed_payload_is_a_decode_error() {
        const CODEC: WireCodec<2> = WireCodec::new("test-ledger");
        let mut bytes = vec![2];
        bytes.extend_from_slice(&[0xff]);
        let error = CODEC.decode_value::<u32>(&bytes).unwrap_err();
        assert!(matches!(error, WireError::Decode { .. }));
    }
}
