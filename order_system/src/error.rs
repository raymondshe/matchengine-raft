//! Shared BFF/API error envelope (#63i).
//!
//! Every failure surface emits `{code, msg, kind, retryable, retryAfterMs,
//! data}` with a Binance-compatible numeric code. `/demo/api/*` and
//! `/options/v1/*` keep the legacy `error: {kind, message, leader_id,
//! leader_addr, ...}` compatibility object alongside the shared top-level
//! fields.

use actix_web::HttpResponse;
use actix_web::http::StatusCode;
use actix_web::http::header;
use serde_json::Value;
use serde_json::json;

use crate::state::ApiError;

pub(crate) const RETRY_AFTER_SECS: &str = "1";
pub(crate) const RETRY_AFTER_MS: u64 = 1_000;

pub(crate) fn binance_kind_for_code(code: i64) -> &'static str {
    match code {
        -1000 => "unknown_error",
        -1001 => "unavailable",
        -1003 => "admission",
        -1006 => "unknown_execution",
        -1007 => "timeout",
        -1013 => "invalid_order",
        -1015 => "order_limit",
        -1020 => "unsupported",
        -1021 => "timestamp_outside_window",
        -1022 => "invalid_signature",
        -1100 => "bad_request",
        -1101 => "parameter_empty",
        -1102 => "missing_parameter",
        -1104 => "parameter_not_required",
        -1105 => "unknown_parameter",
        -1115 => "invalid_time_range",
        -1121 => "invalid_symbol",
        -1125 => "invalid_listen_key",
        -1127 => "time_range_too_large",
        -1128 => "invalid_underlying",
        -1130 => "invalid_parameter",
        -1131 => "recv_window_too_large",
        -2010 => "rejected",
        -2011 => "order_not_found",
        -2013 => "order_not_found",
        -2014 => "bad_api_key",
        -2015 => "invalid_api_key",
        -2018 => "insufficient_balance",
        _ => "error",
    }
}

/// Binance numeric code for one BFF `ApiError`, shared by native/legacy and
/// compatibility routes.
pub(crate) fn binance_code_for_api(error: &ApiError) -> i64 {
    let kind = if error.kind == "ledger_rejected" {
        error.message.as_str()
    } else {
        error.kind
    };
    match kind {
        "invalid_symbol"
        | "not_configured"
        | "unknown_target"
        | "ledger_not_enabled"
        | "options_unknown_contract"
        | "options_unknown_target"
        | "options_contract_missing"
        | "options_unknown_underlying"
        | "perp_instrument_missing"
        | "perp_target_mismatch"
        | "unknown_instrument"
        | "delivery_contract_missing"
        | "delivery_target_mismatch"
        | "delivery_unknown_contract"
        | "delivery_unknown_target" => -1121,
        "order_not_found"
        | "hold_not_found"
        | "conditional_not_found"
        | "intent_not_found"
        | "perp_order_not_found"
        | "delivery_order_not_found" => -2011,
        "options_unknown_order" => -2013,
        "insufficient_collateral" | "options_insufficient_collateral" => -2018,
        "options_invalid_order"
        | "perp_price_band"
        | "delivery_price_band"
        | "delivery_invalid_order" => -1013,
        "duplicate_client_key"
        | "order_already_exists"
        | "hold_already_exists"
        | "not_order_owner"
        | "target_closed"
        | "options_duplicate_client_key"
        | "options_contract_not_trading"
        | "options_close_only"
        | "options_stale_risk"
        | "options_risk_invalid"
        | "options_settlement"
        | "options_settlement_price"
        | "options_amend_pending"
        | "options_amend_rejected"
        | "options_cancel_rejected"
        | "options_leverage_above_cap"
        | "options_position_limit"
        | "options_bridge_not_backed"
        | "options_quote_exceeded"
        | "options_margin_top_up"
        | "options_rejected"
        | "options_target_mismatch"
        | "bridge_not_backed"
        | "perp_conflict"
        | "delivery_conflict"
        | "delivery_contract_not_trading"
        | "delivery_amend_pending"
        | "delivery_settlement_conflict"
        | "symbol_locked"
        | "conflict"
        | "insufficient_funds"
        | "insufficient_hold" => -2010,
        "perp_mark_stale"
        | "perp_mark_unhealthy"
        | "perp_mark_unavailable"
        | "delivery_mark_stale"
        | "delivery_mark_unhealthy"
        | "delivery_mark_unavailable"
        | "delivery_ledger_error"
        | "delivery_ledger_unavailable"
        | "market_data_unavailable"
        | "stale_mark"
        | "options_pricer_unavailable"
        | "pricer_unavailable"
        | "perp_ledger_error"
        | "unavailable"
        | "transport"
        | "decode" => -1001,
        "perp_read_budget" | "delivery_read_budget" | "admission" => -1003,
        "timeout" => -1007,
        "bad_request" | "transfer_asset_mismatch" => -1100,
        _ => -1000,
    }
}

pub(crate) fn api_error_envelope_kind(error: &ApiError) -> String {
    if error.kind == "ledger_rejected" {
        error.message.clone()
    } else {
        error.kind.to_string()
    }
}

fn retryable_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::IM_A_TEAPOT
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    ) || status.is_server_error()
}

fn retry_after_ms_for(status: StatusCode, kind: &str) -> Option<u64> {
    if matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::IM_A_TEAPOT
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    ) || kind == "timeout"
    {
        Some(RETRY_AFTER_MS)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ErrorEnvelope {
    pub status: StatusCode,
    pub code: i64,
    pub msg: String,
    pub kind: String,
    pub retryable: bool,
    pub retry_after_ms: Option<u64>,
    pub data: Option<Value>,
}

impl ErrorEnvelope {
    pub fn new(
        status: StatusCode,
        code: i64,
        msg: impl Into<String>,
        kind: impl Into<String>,
    ) -> Self {
        let kind = kind.into();
        let retryable = retryable_status(status)
            || matches!(
                kind.as_str(),
                "admission"
                    | "order_limit"
                    | "unavailable"
                    | "timeout"
                    | "perp_read_budget"
                    | "delivery_read_budget"
            );
        let retry_after_ms = retry_after_ms_for(status, &kind);
        Self {
            status,
            code,
            msg: msg.into(),
            kind,
            retryable,
            retry_after_ms,
            data: None,
        }
    }

    pub fn from_api(error: &ApiError) -> Self {
        Self::new(
            error.status,
            binance_code_for_api(error),
            error.message.clone(),
            api_error_envelope_kind(error),
        )
    }

    pub fn json(&self) -> Value {
        json!({
            "code": self.code,
            "msg": self.msg,
            "kind": self.kind,
            "retryable": self.retryable,
            "retryAfterMs": self.retry_after_ms,
            "data": self.data,
        })
    }

    pub fn legacy_error_json(
        &self,
        legacy_kind: &str,
        message: &str,
        leader_id: Option<u64>,
        leader_addr: Option<&str>,
    ) -> Value {
        json!({
            "kind": legacy_kind,
            "message": message,
            "leader_id": leader_id,
            "leader_addr": leader_addr,
            "code": self.code,
            "msg": self.msg,
            "retryable": self.retryable,
            "retryAfterMs": self.retry_after_ms,
            "data": self.data,
        })
    }

    pub fn response(&self) -> HttpResponse {
        let mut response = HttpResponse::build(self.status).json(self.json());
        apply_retry_headers(&mut response, self.status);
        response
    }
}

/// Simple handshake/parameter error envelope that keeps the legacy `error`
/// string field used by the private WebSocket routes.
pub(crate) fn simple_error_response(
    status: StatusCode,
    code: i64,
    kind: &str,
    msg: &str,
) -> HttpResponse {
    let envelope = ErrorEnvelope::new(status, code, msg, kind);
    let mut body = envelope.json();
    if let Some(object) = body.as_object_mut() {
        object.insert("error".to_string(), Value::String(msg.to_string()));
    }
    let mut response = HttpResponse::build(status).json(body);
    apply_retry_headers(&mut response, status);
    response
}

/// Adds `Retry-After` on 429 and 503 responses.
pub(crate) fn apply_retry_headers(response: &mut HttpResponse, status: StatusCode) {
    if matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::IM_A_TEAPOT | StatusCode::SERVICE_UNAVAILABLE
    ) {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            header::HeaderValue::from_static(RETRY_AFTER_SECS),
        );
    }
}
