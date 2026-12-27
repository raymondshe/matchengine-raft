//! Bounded in-flight admission for write requests.
//!
//! Pre-connected four-node benchmarks put the write throughput plateau at
//! 512-1,024 concurrent requests (~100-119k writes/s, p99 6-9 ms). Beyond that,
//! queueing raises p99 without adding goodput. This gate rejects excess
//! `/write` and `/write_batch` requests at the HTTP edge instead of letting
//! them queue behind Raft and apply work.
//!
//! The request limit counts in-flight requests: one `/write_batch` with 128
//! orders consumes one request slot. A second in-flight-order budget bounds
//! the work queued behind those slots (a 128-order batch costs 128 order
//! units), so a burst of large batches cannot multiply queueing by 128 while
//! still leaving the request path to single writes and modest batches
//! unchanged. Both limits reject excess work at the edge instead of queueing;
//! zero disables the corresponding rejection while still collecting counters.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use serde::Deserialize;
use serde::Serialize;

/// Default concurrent write-request limit.
///
/// The 2026-11-09 pre-connected sweep sustains 512-1,024 concurrent writes at
/// the throughput plateau. 1,024 admits the whole plateau and still caps
/// runaway concurrency; 512 is the tighter-tail alternative.
pub const DEFAULT_MAX_INFLIGHT_WRITES: usize = 1_024;

/// Default concurrent admitted write-order budget.
///
/// One `/write` or `/write_batch` request costs one request slot; every order
/// request inside it costs one order unit. 8,192 admits 100 concurrent
/// 32-order batches (the measured batch shape) and 64 concurrent 128-order
/// batches while capping a 1,024-request storm of 128-order batches at 8,192
/// queued orders instead of 131,072. Zero disables the order budget.
pub const DEFAULT_MAX_INFLIGHT_WRITE_ORDERS: usize = 8_192;

/// Default concurrent `/events` long-poll limit. An idle long-poll holds a
/// watch, not a Raft or apply slot; 1,024 bounds runaway clearing consumers
/// without rejecting a normal fleet of event workers.
pub const DEFAULT_MAX_INFLIGHT_EVENT_WAITS: usize = 1_024;

/// Tracks and optionally bounds concurrent write requests on one node.
#[derive(Debug)]
pub struct AdmissionControl {
    limit: usize,
    order_limit: usize,
    in_flight: AtomicUsize,
    in_flight_orders: AtomicUsize,
    peak: AtomicUsize,
    peak_orders: AtomicUsize,
    admitted: AtomicU64,
    rejected: AtomicU64,
}

impl AdmissionControl {
    /// Creates a request-only gate with `limit` concurrent requests; zero
    /// disables rejection.
    pub const fn new(limit: usize) -> Self {
        Self::new_with_order_limit(limit, 0)
    }

    /// Creates a gate bounded by concurrent requests and in-flight order
    /// units. A zero request limit disables both rejection bounds; a zero
    /// order limit leaves the request bound as the only gate.
    pub const fn new_with_order_limit(limit: usize, order_limit: usize) -> Self {
        Self {
            limit,
            order_limit: if limit == 0 { 0 } else { order_limit },
            in_flight: AtomicUsize::new(0),
            in_flight_orders: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            peak_orders: AtomicUsize::new(0),
            admitted: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
        }
    }

    /// The configured concurrent-request limit; zero means unlimited.
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// The configured concurrent order-unit limit; zero means unlimited.
    pub const fn order_limit(&self) -> usize {
        self.order_limit
    }

    /// Tries to reserve one in-flight request slot (one order unit).
    pub fn try_enter(&self) -> Option<AdmissionGuard<'_>> {
        self.try_enter_orders(1)
    }

    /// Tries to reserve one request slot and `orders` order units.
    ///
    /// Returns `None` when either bound is reached. The returned guard
    /// releases both counts when dropped, including on cancellation or error
    /// paths. A batch of 128 orders reserves 128 order units but one request
    /// slot.
    pub fn try_enter_orders(&self, orders: usize) -> Option<AdmissionGuard<'_>> {
        let orders = orders.max(1);
        let mut current = self.in_flight.load(Ordering::Acquire);
        loop {
            if self.limit != 0 && current >= self.limit {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            match self.in_flight.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }

        let tracked_orders = if self.order_limit == 0 { 0 } else { orders };
        let mut current_orders = self.in_flight_orders.load(Ordering::Acquire);
        if tracked_orders != 0 {
            loop {
                if current_orders.saturating_add(orders) > self.order_limit {
                    self.in_flight.fetch_sub(1, Ordering::AcqRel);
                    self.rejected.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                match self.in_flight_orders.compare_exchange_weak(
                    current_orders,
                    current_orders + orders,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(observed) => current_orders = observed,
                }
            }
        }

        self.peak.fetch_max(current + 1, Ordering::Relaxed);
        if tracked_orders != 0 {
            self.peak_orders
                .fetch_max(current_orders.saturating_add(orders), Ordering::Relaxed);
        }
        self.admitted.fetch_add(1, Ordering::Relaxed);
        Some(AdmissionGuard {
            control: self,
            orders: tracked_orders,
        })
    }

    /// Returns a point-in-time snapshot of the admission counters.
    pub fn status(&self) -> AdmissionStatus {
        AdmissionStatus {
            limit: self.limit,
            order_limit: self.order_limit,
            in_flight: self.in_flight.load(Ordering::Acquire),
            in_flight_orders: self.in_flight_orders.load(Ordering::Acquire),
            peak: self.peak.load(Ordering::Acquire),
            peak_orders: self.peak_orders.load(Ordering::Acquire),
            admitted: self.admitted.load(Ordering::Acquire),
            rejected: self.rejected.load(Ordering::Acquire),
        }
    }
}

impl Default for AdmissionControl {
    fn default() -> Self {
        Self::new_with_order_limit(
            DEFAULT_MAX_INFLIGHT_WRITES,
            DEFAULT_MAX_INFLIGHT_WRITE_ORDERS,
        )
    }
}

/// Releases one in-flight request slot and its order units on drop.
#[derive(Debug)]
pub struct AdmissionGuard<'a> {
    control: &'a AdmissionControl,
    orders: usize,
}

impl AdmissionGuard<'_> {
    #[cfg(test)]
    fn orders(&self) -> usize {
        self.orders
    }
}

impl Drop for AdmissionGuard<'_> {
    fn drop(&mut self) {
        self.control.in_flight.fetch_sub(1, Ordering::AcqRel);
        if self.orders != 0 {
            self.control
                .in_flight_orders
                .fetch_sub(self.orders, Ordering::AcqRel);
        }
    }
}

/// Serializable admission snapshot served by `GET /admission/status`.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct AdmissionStatus {
    /// Configured request limit; zero means rejection is disabled.
    pub limit: usize,
    /// Configured in-flight order-unit limit; zero means unlimited.
    pub order_limit: usize,
    /// Requests currently holding a slot.
    pub in_flight: usize,
    /// Order units currently holding a slot.
    pub in_flight_orders: usize,
    /// Highest `in_flight` observed since startup.
    pub peak: usize,
    /// Highest `in_flight_orders` observed since startup.
    pub peak_orders: usize,
    /// Requests admitted since startup.
    pub admitted: u64,
    /// Requests rejected because a limit was reached.
    pub rejected: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_rejects_and_guard_releases() {
        let admission = AdmissionControl::new(2);

        let first = admission.try_enter().expect("first slot");
        let second = admission.try_enter().expect("second slot");
        assert!(admission.try_enter().is_none());

        let status = admission.status();
        assert_eq!(2, status.limit);
        assert_eq!(2, status.in_flight);
        assert_eq!(2, status.peak);
        assert_eq!(2, status.admitted);
        assert_eq!(1, status.rejected);

        drop(first);
        assert_eq!(1, admission.status().in_flight);
        let third = admission.try_enter().expect("released slot");
        assert_eq!(2, admission.status().in_flight);
        assert_eq!(3, admission.status().admitted);
        assert_eq!(1, admission.status().rejected);
        drop(second);
        drop(third);
        assert_eq!(0, admission.status().in_flight);
    }

    #[test]
    fn order_budget_rejects_large_batches_and_releases_units() {
        let admission = AdmissionControl::new_with_order_limit(4, 3);
        let single = admission.try_enter().expect("single");
        assert!(admission.try_enter_orders(3).is_none());
        assert_eq!(1, admission.status().rejected);
        let batch = admission
            .try_enter_orders(2)
            .expect("remaining order units");
        let status = admission.status();
        assert_eq!(2, status.in_flight);
        assert_eq!(3, status.in_flight_orders);
        assert_eq!(3, status.peak_orders);
        assert_eq!(2, status.admitted);
        assert_eq!(1, status.rejected);
        assert!(admission.try_enter().is_none(), "order bound still full");
        drop(single);
        assert_eq!(2, admission.status().in_flight_orders);
        let second = admission.try_enter().expect("released unit");
        drop(second);
        drop(batch);
        let status = admission.status();
        assert_eq!(0, status.in_flight);
        assert_eq!(0, status.in_flight_orders);
        assert_eq!(2, status.peak);
        assert_eq!(3, status.peak_orders);
        assert_eq!(2, status.rejected);
    }

    #[test]
    fn zero_request_limit_disables_the_order_budget_too() {
        let admission = AdmissionControl::new_with_order_limit(0, 1);
        let batch = admission.try_enter_orders(128).expect("unbounded");
        assert_eq!(0, admission.status().order_limit);
        let second = admission.try_enter_orders(1).expect("second");
        assert_eq!(0, second.orders());
        assert_eq!(0, admission.status().in_flight_orders);
        assert_eq!(2, admission.status().in_flight);
        drop(batch);
        drop(second);
        assert_eq!(0, admission.status().in_flight);
    }

    #[test]
    fn zero_limit_tracks_without_rejecting() {
        let admission = AdmissionControl::new(0);
        let first = admission.try_enter().expect("unlimited");
        let second = admission.try_enter().expect("unlimited");
        let status = admission.status();
        assert_eq!(0, status.limit);
        assert_eq!(2, status.in_flight);
        assert_eq!(2, status.peak);
        assert_eq!(2, status.admitted);
        assert_eq!(0, status.rejected);
        drop(first);
        drop(second);
        assert_eq!(0, admission.status().in_flight);
    }

    #[test]
    fn status_serializes() {
        let status = AdmissionControl::new(256).status();
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(
            r#"{"limit":256,"order_limit":0,"in_flight":0,"in_flight_orders":0,"peak":0,"peak_orders":0,"admitted":0,"rejected":0}"#,
            json
        );
    }
}
