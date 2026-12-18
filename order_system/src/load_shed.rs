//! In-flight request admission for the BFF HTTP edge.
//!
//! The order system is stateless, so a burst of slow upstream reads or tens
//! of thousands of private sockets must not accumulate unbounded handler
//! work or block kubelet probes. This middleware caps the number of
//! concurrently executing non-probe requests and answers excess requests
//! with a retryable 503 envelope. `/health`, `/ready` and `/metrics` never
//! consume or are rejected by the gate.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use actix_web::body::EitherBody;
use actix_web::body::MessageBody;
use actix_web::dev::ServiceRequest;
use actix_web::dev::ServiceResponse;
use actix_web::http::StatusCode;
use actix_web::middleware::Next;
use actix_web::web;

use crate::error::simple_error_response;
use crate::health::HealthState;

pub(crate) const DEFAULT_MAX_INFLIGHT_REQUESTS: usize = 1_024;

#[derive(Debug, Clone, Copy, Default)]
pub struct LoadShedStats {
    pub limit: usize,
    pub inflight: usize,
    pub peak: usize,
    pub admitted: u64,
    pub rejected: u64,
}

/// Process-wide in-flight request limiter and counters.
pub struct LoadShed {
    limit: usize,
    inflight: AtomicUsize,
    peak: AtomicUsize,
    admitted: AtomicU64,
    rejected: AtomicU64,
}

impl LoadShed {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            inflight: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            admitted: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
        })
    }

    fn try_acquire(self: &Arc<Self>) -> Option<LoadShedGuard> {
        let mut current = self.inflight.load(Ordering::Relaxed);
        loop {
            if self.limit > 0 && current >= self.limit {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            match self.inflight.compare_exchange_weak(
                current,
                current.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    self.peak
                        .fetch_max(current.saturating_add(1), Ordering::Relaxed);
                    self.admitted.fetch_add(1, Ordering::Relaxed);
                    return Some(LoadShedGuard(self.clone()));
                }
                Err(actual) => current = actual,
            }
        }
    }

    pub fn stats(&self) -> LoadShedStats {
        LoadShedStats {
            limit: self.limit,
            inflight: self.inflight.load(Ordering::Relaxed),
            peak: self.peak.load(Ordering::Relaxed),
            admitted: self.admitted.load(Ordering::Relaxed),
            rejected: self.rejected.load(Ordering::Relaxed),
        }
    }
}

struct LoadShedGuard(Arc<LoadShed>);

impl Drop for LoadShedGuard {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

fn exempt_path(path: &str) -> bool {
    matches!(path, "/health" | "/ready" | "/metrics")
}

/// Actix middleware that rejects new non-probe requests once the process is
/// draining. Probe and metrics paths stay exempt so kubelet observes the
/// readiness flip and Prometheus can still scrape the draining pod.
pub(crate) async fn drain_middleware<B>(
    health: web::Data<HealthState>,
    req: ServiceRequest,
    next: Next<B>,
) -> Result<ServiceResponse<EitherBody<B>>, actix_web::Error>
where
    B: MessageBody + 'static,
{
    if exempt_path(req.path()) {
        return next
            .call(req)
            .await
            .map(ServiceResponse::map_into_left_body);
    }
    if health.is_draining() {
        health.record_draining_rejection();
        let response = simple_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            -1001,
            "draining",
            "order BFF is draining; reconnect to another replica",
        );
        return Ok(req.into_response(response).map_into_right_body());
    }
    next.call(req)
        .await
        .map(ServiceResponse::map_into_left_body)
}

/// Actix middleware that sheds excess non-probe requests. Apply with
/// `middleware::from_fn(load_shed::load_shed_middleware)`.
pub(crate) async fn load_shed_middleware<B>(
    shed: web::Data<LoadShed>,
    req: ServiceRequest,
    next: Next<B>,
) -> Result<ServiceResponse<EitherBody<B>>, actix_web::Error>
where
    B: MessageBody + 'static,
{
    if exempt_path(req.path()) {
        return next
            .call(req)
            .await
            .map(ServiceResponse::map_into_left_body);
    }
    let Some(guard) = shed.try_acquire() else {
        let response = simple_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            -1001,
            "overloaded",
            "order BFF is at its in-flight request limit; retry shortly",
        );
        return Ok(req.into_response(response).map_into_right_body());
    };
    let response = next.call(req).await;
    drop(guard);
    response.map(ServiceResponse::map_into_left_body)
}

#[cfg(test)]
mod tests {
    use super::*;

    use actix_web::App;
    use actix_web::HttpResponse;
    use actix_web::middleware::from_fn;
    use serde_json::Value;
    use serde_json::json;
    use tokio::sync::Notify;

    #[test]
    fn limiter_tracks_admission_peak_release_and_rejection() {
        let shed = LoadShed::new(2);
        let first = shed.try_acquire().expect("first slot");
        let second = shed.try_acquire().expect("second slot");
        assert!(shed.try_acquire().is_none());
        let stats = shed.stats();
        assert_eq!(2, stats.inflight);
        assert_eq!(2, stats.peak);
        assert_eq!(2, stats.admitted);
        assert_eq!(1, stats.rejected);
        drop(first);
        assert_eq!(1, shed.stats().inflight);
        let third = shed.try_acquire().expect("released slot");
        drop((second, third));
        assert_eq!(0, shed.stats().inflight);
        assert_eq!(3, shed.stats().admitted);
    }

    #[actix_web::test]
    async fn middleware_sheds_excess_work_but_never_probe_paths() {
        struct Gate {
            entered: Notify,
            release: Notify,
        }
        let gate = Arc::new(Gate {
            entered: Notify::new(),
            release: Notify::new(),
        });
        let handler_gate = gate.clone();
        let handler = move || {
            let gate = handler_gate.clone();
            async move {
                gate.entered.notify_one();
                gate.release.notified().await;
                HttpResponse::Ok().json(json!({"ok": true}))
            }
        };
        let shed = LoadShed::new(1);
        let app = actix_web::test::init_service(
            App::new()
                .app_data(web::Data::from(shed.clone()))
                .wrap(from_fn(load_shed_middleware))
                .route(
                    "/health",
                    web::get().to(|| async { HttpResponse::Ok().finish() }),
                )
                .route("/work", web::get().to(handler)),
        )
        .await;
        let app_ref = &app;
        let first = actix_web::test::call_service(
            app_ref,
            actix_web::test::TestRequest::get()
                .uri("/work")
                .to_request(),
        );
        let second_gate = gate.clone();
        let second = async move {
            second_gate.entered.notified().await;
            let response = actix_web::test::call_service(
                app_ref,
                actix_web::test::TestRequest::get()
                    .uri("/work")
                    .to_request(),
            )
            .await;
            assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
            assert!(response.headers().contains_key("retry-after"));
            let body: Value = actix_web::test::read_body_json(response).await;
            assert_eq!(-1001, body["code"]);
            assert_eq!("overloaded", body["kind"]);
            assert_eq!(true, body["retryable"]);
            // Probe paths bypass admission while the worker is saturated.
            let probe = actix_web::test::call_service(
                app_ref,
                actix_web::test::TestRequest::get()
                    .uri("/health")
                    .to_request(),
            )
            .await;
            assert_eq!(StatusCode::OK, probe.status());
            second_gate.release.notify_one();
        };
        let (first_response, ()) = tokio::join!(first, second);
        assert_eq!(StatusCode::OK, first_response.status());
        let stats = shed.stats();
        assert_eq!(0, stats.inflight);
        assert_eq!(1, stats.peak);
        assert_eq!(1, stats.admitted);
        assert_eq!(1, stats.rejected);
    }

    #[actix_web::test]
    async fn drain_middleware_rejects_non_probe_requests_and_keeps_probes() {
        let health = HealthState::new(1);
        let app = actix_web::test::init_service(
            App::new()
                .app_data(web::Data::from(health.clone()))
                .wrap(from_fn(drain_middleware))
                .route(
                    "/health",
                    web::get().to(|| async { HttpResponse::Ok().finish() }),
                )
                .route(
                    "/ready",
                    web::get().to(|| async { HttpResponse::Ok().finish() }),
                )
                .route(
                    "/metrics",
                    web::get().to(|| async { HttpResponse::Ok().finish() }),
                )
                .route(
                    "/work",
                    web::get().to(|| async { HttpResponse::Ok().json(json!({"ok": true})) }),
                ),
        )
        .await;
        let app_ref = &app;
        for path in ["/health", "/ready", "/metrics"] {
            let response = actix_web::test::call_service(
                app_ref,
                actix_web::test::TestRequest::get().uri(path).to_request(),
            )
            .await;
            assert_eq!(StatusCode::OK, response.status(), "{path}");
        }
        health.begin_drain();
        let response = actix_web::test::call_service(
            app_ref,
            actix_web::test::TestRequest::get()
                .uri("/work")
                .to_request(),
        )
        .await;
        assert_eq!(StatusCode::SERVICE_UNAVAILABLE, response.status());
        assert!(response.headers().contains_key("retry-after"));
        let body: Value = actix_web::test::read_body_json(response).await;
        assert_eq!(-1001, body["code"]);
        assert_eq!("draining", body["kind"]);
        assert_eq!(true, body["retryable"]);
        assert_eq!(1, health.draining_rejections());
        for path in ["/health", "/ready", "/metrics"] {
            let response = actix_web::test::call_service(
                app_ref,
                actix_web::test::TestRequest::get().uri(path).to_request(),
            )
            .await;
            assert_eq!(StatusCode::OK, response.status(), "{path}");
        }
    }
}
