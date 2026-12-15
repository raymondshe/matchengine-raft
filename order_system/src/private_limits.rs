//! Connection admission and slow-consumer signaling for private WebSockets.
//!
//! The options private stream already had a per-replica connection cap. Desk
//! private sockets now share one limiter across every private route so a
//! single user cannot multiply fan-out with an unbounded number of tabs, while
//! the global per-replica ceiling remains in place. Slow consumers are closed
//! with `1013` instead of silently accumulating queued frames.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::mpsc;
use tokio::sync::watch;

pub const DEFAULT_PRIVATE_MAX_CONNECTIONS: usize = 8_192;
pub const DEFAULT_PRIVATE_MAX_CONNECTIONS_PER_USER: usize = 16;
pub const OVERFLOW_CLOSE_CODE: u16 = 1013;
pub const OVERFLOW_REASON: &str = "slow consumer";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitReject {
    Global,
    PerUser,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrivateSocketStats {
    pub active: usize,
    pub users: usize,
    pub max_connections: usize,
    pub max_per_user: usize,
    pub rejected_global: u64,
    pub rejected_per_user: u64,
}

#[derive(Default)]
struct LimitInner {
    active: usize,
    per_user: HashMap<u64, usize>,
    rejected_global: u64,
    rejected_per_user: u64,
}

/// Shared per-replica admission limiter for private WebSocket connections.
pub struct PrivateSocketLimiter {
    max_connections: usize,
    max_per_user: usize,
    inner: Mutex<LimitInner>,
}

impl PrivateSocketLimiter {
    pub fn new(max_connections: usize, max_per_user: usize) -> Arc<Self> {
        Arc::new(Self {
            max_connections: max_connections.max(1),
            max_per_user: max_per_user.max(1),
            inner: Mutex::new(LimitInner::default()),
        })
    }

    pub fn acquire(self: &Arc<Self>, user: u64) -> Result<PrivateSocketLease, LimitReject> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.active >= self.max_connections {
            inner.rejected_global = inner.rejected_global.saturating_add(1);
            return Err(LimitReject::Global);
        }
        let user_count = inner.per_user.get(&user).copied().unwrap_or(0);
        if user_count >= self.max_per_user {
            inner.rejected_per_user = inner.rejected_per_user.saturating_add(1);
            return Err(LimitReject::PerUser);
        }
        inner.active += 1;
        inner.per_user.insert(user, user_count + 1);
        Ok(PrivateSocketLease {
            limiter: self.clone(),
            user,
        })
    }

    pub fn stats(&self) -> PrivateSocketStats {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        PrivateSocketStats {
            active: inner.active,
            users: inner.per_user.len(),
            max_connections: self.max_connections,
            max_per_user: self.max_per_user,
            rejected_global: inner.rejected_global,
            rejected_per_user: inner.rejected_per_user,
        }
    }

    #[cfg(test)]
    pub fn user_connections(&self, user: u64) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .per_user
            .get(&user)
            .copied()
            .unwrap_or(0)
    }

    fn release(&self, user: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.active = inner.active.saturating_sub(1);
        let remove = if let Some(count) = inner.per_user.get_mut(&user) {
            *count = count.saturating_sub(1);
            *count == 0
        } else {
            false
        };
        if remove {
            inner.per_user.remove(&user);
        }
    }
}

pub struct PrivateSocketLease {
    limiter: Arc<PrivateSocketLimiter>,
    user: u64,
}

impl std::fmt::Debug for PrivateSocketLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrivateSocketLease")
            .field("user", &self.user)
            .finish()
    }
}

impl Drop for PrivateSocketLease {
    fn drop(&mut self) {
        self.limiter.release(self.user);
    }
}

/// Bounded outbound queue plus an out-of-band close signal for one private
/// desk socket. The close signal is separate from the frame queue so a full
/// queue can still trigger an immediate `1013` close.
#[derive(Clone)]
pub struct DeskSocketTx {
    tx: mpsc::Sender<String>,
    close: watch::Sender<Option<(u16, String)>>,
}

pub struct DeskSocketInbox {
    pub frames: mpsc::Receiver<String>,
    pub close: watch::Receiver<Option<(u16, String)>>,
}

impl DeskSocketTx {
    pub fn channel(capacity: usize) -> (Self, DeskSocketInbox) {
        let (tx, frames) = mpsc::channel(capacity.max(1));
        let (close_tx, close_rx) = watch::channel(None);
        (
            Self {
                tx,
                close: close_tx,
            },
            DeskSocketInbox {
                frames,
                close: close_rx,
            },
        )
    }

    /// Enqueue one frame without blocking the fan-out task.
    pub fn send(&self, frame: String) -> bool {
        self.tx.try_send(frame).is_ok()
    }

    /// Ask the socket task to close with the supplied WebSocket close code.
    pub fn close(&self, code: u16, reason: &str) {
        let _ = self.close.send(Some((code, reason.to_string())));
    }

    pub fn overload(&self) {
        self.close(OVERFLOW_CLOSE_CODE, OVERFLOW_REASON);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_enforces_per_user_and_global_caps_and_releases_on_drop() {
        let limiter = PrivateSocketLimiter::new(3, 2);
        let first = limiter.acquire(7).unwrap();
        let second = limiter.acquire(7).unwrap();
        assert_eq!(limiter.acquire(7).unwrap_err(), LimitReject::PerUser);
        let third = limiter.acquire(8).unwrap();
        assert_eq!(limiter.acquire(9).unwrap_err(), LimitReject::Global);
        assert_eq!(limiter.user_connections(7), 2);
        let stats = limiter.stats();
        assert_eq!(stats.active, 3);
        assert_eq!(stats.users, 2);
        assert_eq!(stats.rejected_per_user, 1);
        assert_eq!(stats.rejected_global, 1);

        drop(second);
        assert_eq!(limiter.user_connections(7), 1);
        let fourth = limiter.acquire(7).unwrap();
        assert_eq!(limiter.stats().active, 3);
        drop((first, third, fourth));
        assert_eq!(limiter.stats().active, 0);
    }

    #[test]
    fn desk_socket_channel_signals_overflow_separately_from_a_full_queue() {
        let (tx, mut inbox) = DeskSocketTx::channel(1);
        assert!(tx.send("one".to_string()));
        assert!(!tx.send("two".to_string()));
        tx.overload();
        assert!(inbox.close.has_changed().unwrap());
        assert_eq!(
            *inbox.close.borrow(),
            Some((OVERFLOW_CLOSE_CODE, OVERFLOW_REASON.to_string()))
        );
        assert_eq!(inbox.frames.try_recv().unwrap(), "one");
    }
}
