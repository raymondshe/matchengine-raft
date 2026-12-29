//! Shared result/error type and public-REST contract assertions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::client::{Client, Response};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

impl From<String> for Failure {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Failure {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

pub type TestResult<T> = Result<T, Failure>;

pub fn ensure(condition: bool, message: impl Into<String>) -> TestResult<()> {
    if condition {
        Ok(())
    } else {
        Err(Failure::new(message))
    }
}

pub fn response_detail(response: Option<&Response>) -> String {
    match response {
        Some(value) => value.summary(),
        None => "<no response>".to_string(),
    }
}

pub fn require_status(response: &Response, expected: &[u16]) -> TestResult<()> {
    if expected.contains(&response.status) {
        return Ok(());
    }
    Err(Failure::new(format!(
        "expected HTTP status {:?}, got {}; last response: {}",
        expected,
        response.status,
        response.summary()
    )))
}

pub fn require_json_object(
    response: &Response,
    status: Option<u16>,
) -> TestResult<&Map<String, Value>> {
    if let Some(expected) = status {
        require_status(response, &[expected])?;
    }
    if !response.is_json() {
        return Err(Failure::new(format!(
            "expected JSON response content type; last response: {}",
            response.summary()
        )));
    }
    response.body.as_object().ok_or_else(|| {
        Failure::new(format!(
            "expected JSON object body; last response: {}",
            response.summary()
        ))
    })
}

pub fn require_json_array(response: &Response, status: Option<u16>) -> TestResult<&Vec<Value>> {
    if let Some(expected) = status {
        require_status(response, &[expected])?;
    }
    if !response.is_json() {
        return Err(Failure::new(format!(
            "expected JSON response content type; last response: {}",
            response.summary()
        )));
    }
    response.body.as_array().ok_or_else(|| {
        Failure::new(format!(
            "expected JSON array body; last response: {}",
            response.summary()
        ))
    })
}

#[derive(Debug, Clone, Default)]
pub struct ErrorExpectation<'a> {
    pub status: Option<u16>,
    pub code: Option<i64>,
    pub kind: Option<&'a str>,
    pub legacy: bool,
    pub retryable: Option<bool>,
    pub retry_after_ms: Option<Option<u64>>,
    pub msg_contains: Option<&'a str>,
}

const ENVELOPE_KEYS: [&str; 6] = ["code", "msg", "kind", "retryable", "retryAfterMs", "data"];
const LEGACY_ERROR_KEYS: [&str; 7] = [
    "kind",
    "message",
    "code",
    "msg",
    "retryable",
    "retryAfterMs",
    "data",
];

pub fn expect_error_envelope(
    response: &Response,
    expectation: &ErrorExpectation<'_>,
) -> TestResult<()> {
    if let Some(status) = expectation.status {
        require_status(response, &[status])?;
    }
    let body = require_json_object(response, None)?;
    for key in ENVELOPE_KEYS {
        if !body.contains_key(key) {
            return Err(Failure::new(format!(
                "error envelope missing key {key:?}; last response: {}",
                response.summary()
            )));
        }
    }
    let code = body.get("code").and_then(Value::as_i64).ok_or_else(|| {
        Failure::new(format!(
            "error envelope code must be an integer: {}",
            response.summary()
        ))
    })?;
    let msg = body.get("msg").and_then(Value::as_str).unwrap_or("");
    if msg.is_empty() {
        return Err(Failure::new(format!(
            "error envelope msg must be a non-empty string: {}",
            response.summary()
        )));
    }
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind.is_empty() {
        return Err(Failure::new(format!(
            "error envelope kind must be a non-empty string: {}",
            response.summary()
        )));
    }
    let retryable = body
        .get("retryable")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            Failure::new(format!(
                "error envelope retryable must be a boolean: {}",
                response.summary()
            ))
        })?;
    let retry_after = body.get("retryAfterMs");
    if !(retry_after.is_some_and(|value| value.is_null() || value.is_u64())) {
        return Err(Failure::new(format!(
            "error envelope retryAfterMs must be an unsigned integer or null: {}",
            response.summary()
        )));
    }
    if let Some(expected_code) = expectation.code {
        ensure(
            code == expected_code,
            format!(
                "expected error code {expected_code}, got {code}; last response: {}",
                response.summary()
            ),
        )?;
    }
    if let Some(expected_kind) = expectation.kind {
        ensure(
            kind == expected_kind,
            format!(
                "expected error kind {expected_kind:?}, got {kind:?}; last response: {}",
                response.summary()
            ),
        )?;
    }
    if let Some(expected_retryable) = expectation.retryable {
        ensure(
            retryable == expected_retryable,
            format!(
                "expected retryable={expected_retryable}, got {retryable}; last response: {}",
                response.summary()
            ),
        )?;
    }
    if let Some(expected_retry_after) = expectation.retry_after_ms {
        let actual = match retry_after {
            Some(Value::Number(number)) => number.as_u64(),
            Some(Value::Null) | None => None,
            _ => None,
        };
        ensure(
            actual == expected_retry_after,
            format!(
                "expected retryAfterMs={expected_retry_after:?}, got {actual:?}; last response: {}",
                response.summary()
            ),
        )?;
    }
    if let Some(needle) = expectation.msg_contains {
        ensure(
            msg.contains(needle),
            format!(
                "expected msg containing {needle:?}, got {msg:?}; last response: {}",
                response.summary()
            ),
        )?;
    }
    if expectation.legacy {
        let wrapper = body
            .get("error")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                Failure::new(format!(
                    "native/legacy error envelope is missing the error wrapper object: {}",
                    response.summary()
                ))
            })?;
        for key in LEGACY_ERROR_KEYS {
            if !wrapper.contains_key(key) {
                return Err(Failure::new(format!(
                    "legacy error wrapper missing key {key:?}: {}",
                    response.summary()
                )));
            }
        }
        let wrapper_code = wrapper.get("code").and_then(Value::as_i64);
        let wrapper_kind = wrapper.get("kind").and_then(Value::as_str).unwrap_or("");
        let wrapper_message = wrapper.get("message").and_then(Value::as_str).unwrap_or("");
        // Ledger-level rejections surface the ledger reason as the top-level kind
        // while the legacy wrapper keeps kind="ledger_rejected".
        let kind_matches = wrapper_kind == kind || wrapper_kind == "ledger_rejected";
        if wrapper_code != Some(code) || !kind_matches || wrapper_message.is_empty() {
            return Err(Failure::new(format!(
                "legacy error wrapper disagrees with top-level envelope: {}",
                response.summary()
            )));
        }
    }
    Ok(())
}

pub fn expect_legacy_error(
    response: &Response,
    status: u16,
    code: i64,
    kind: &str,
    msg_contains: Option<&str>,
) -> TestResult<()> {
    expect_error_envelope(
        response,
        &ErrorExpectation {
            status: Some(status),
            code: Some(code),
            kind: Some(kind),
            legacy: true,
            msg_contains,
            ..Default::default()
        },
    )
}

pub fn expect_shared_error(
    response: &Response,
    status: u16,
    code: i64,
    kind: &str,
    msg_contains: Option<&str>,
) -> TestResult<()> {
    expect_error_envelope(
        response,
        &ErrorExpectation {
            status: Some(status),
            code: Some(code),
            kind: Some(kind),
            legacy: false,
            msg_contains,
            ..Default::default()
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateHeaders {
    pub used_weight_1m: u64,
    pub order_count_10s: u64,
    pub order_count_1m: u64,
}

pub fn expect_rate_headers(response: &Response) -> TestResult<RateHeaders> {
    let parse = |name: &str| -> TestResult<u64> {
        let raw = response.header(name).ok_or_else(|| {
            Failure::new(format!(
                "missing rate-limit header {name}; last response: {}",
                response.summary()
            ))
        })?;
        raw.trim().parse::<u64>().map_err(|_| {
            Failure::new(format!(
                "invalid integer rate-limit header {name}={raw:?}; last response: {}",
                response.summary()
            ))
        })
    };
    Ok(RateHeaders {
        used_weight_1m: parse("x-mbx-used-weight-1m")?,
        order_count_10s: parse("x-mbx-order-count-10s")?,
        order_count_1m: parse("x-mbx-order-count-1m")?,
    })
}

pub fn expect_retry_headers(response: &Response, expected: &str) -> TestResult<()> {
    let actual = response.header("retry-after");
    ensure(
        actual == Some(expected),
        format!(
            "expected Retry-After: {expected}, got {actual:?}; last response: {}",
            response.summary()
        ),
    )
}

fn collect_leak_candidates(value: &Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                out.push((format!("{path}.{key}<key>"), key.clone()));
                collect_leak_candidates(child, &format!("{path}.{key}"), out);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                collect_leak_candidates(child, &format!("{path}[{index}]"), out);
            }
        }
        Value::String(text) => out.push((path.to_string(), text.clone())),
        _ => {}
    }
}

pub fn find_internal_leaks(payload: &Value, patterns: &[String]) -> Vec<String> {
    let lowered: Vec<(String, String)> = patterns
        .iter()
        .filter(|pattern| !pattern.is_empty())
        .map(|pattern| (pattern.clone(), pattern.to_ascii_lowercase()))
        .collect();
    let mut candidates = Vec::new();
    collect_leak_candidates(payload, "$", &mut candidates);
    let mut findings = Vec::new();
    for (location, candidate) in candidates {
        let lowered_candidate = candidate.to_ascii_lowercase();
        for (original, pattern) in &lowered {
            if lowered_candidate.contains(pattern) {
                findings.push(format!("{location}: matched {original:?} in {candidate:?}"));
            }
        }
    }
    findings
}

pub fn expect_no_internal_leaks(payload: &Value, patterns: &[String]) -> TestResult<()> {
    let findings = find_internal_leaks(payload, patterns);
    if findings.is_empty() {
        return Ok(());
    }
    Err(Failure::new(format!(
        "public response leaked internal topology metadata: {}",
        findings
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")
    )))
}

pub fn snapshot_diff(expected: &Value, actual: &Value, path: &str) -> Vec<String> {
    match (expected, actual) {
        (Value::Object(left), Value::Object(right)) => {
            let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
            let mut diffs = Vec::new();
            for key in keys {
                let child = format!("{path}.{key}");
                match (left.get(key), right.get(key)) {
                    (Some(l), Some(r)) => diffs.extend(snapshot_diff(l, r, &child)),
                    (Some(l), None) => diffs.push(format!("{child}: missing {l}")),
                    (None, Some(r)) => diffs.push(format!("{child}: unexpected {r}")),
                    (None, None) => {}
                }
            }
            diffs
        }
        (Value::Array(left), Value::Array(right)) => {
            if left.len() != right.len() {
                return vec![format!(
                    "{path}: length expected {} got {}; expected={} actual={}",
                    left.len(),
                    right.len(),
                    Value::Array(left.clone()),
                    Value::Array(right.clone())
                )];
            }
            let mut diffs = Vec::new();
            for (index, (l, r)) in left.iter().zip(right.iter()).enumerate() {
                diffs.extend(snapshot_diff(l, r, &format!("{path}[{index}]")));
            }
            diffs
        }
        (l, r) if l != r => vec![format!("{path}: expected {l}, got {r}")],
        _ => Vec::new(),
    }
}

pub fn expect_snapshot_equal(expected: &Value, actual: &Value, label: &str) -> TestResult<()> {
    let diffs = snapshot_diff(expected, actual, label);
    if diffs.is_empty() {
        Ok(())
    } else {
        Err(Failure::new(format!(
            "state changed:\n  {}",
            diffs
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n  ")
        )))
    }
}

pub fn extract_lifecycle_state(body: &Value) -> Option<String> {
    let object = body.as_object()?;
    if let Some(state) = object.get("state").and_then(Value::as_str) {
        let trimmed = state.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_ascii_lowercase());
        }
    }
    if let Some(status) = object.get("status").and_then(Value::as_str) {
        let trimmed = status.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_ascii_lowercase());
        }
    }
    None
}

pub fn expect_lifecycle(
    body: &Value,
    state: Option<&str>,
    status: Option<&str>,
    label: &str,
) -> TestResult<()> {
    if let Some(expected) = state {
        let expected_lower = expected.to_ascii_lowercase();
        let actual = extract_lifecycle_state(body);
        ensure(
            actual.as_deref() == Some(expected_lower.as_str()),
            format!("{label}: expected state {expected:?}, got {actual:?} in {body}"),
        )?;
    }
    if let Some(expected) = status {
        let actual = body.get("status").and_then(Value::as_str).unwrap_or("");
        ensure(
            actual.eq_ignore_ascii_case(expected),
            format!("{label}: expected status {expected:?}, got {actual:?} in {body}"),
        )?;
    }
    Ok(())
}

#[allow(unused_assignments)]
pub fn poll_until<T, F>(
    description: &str,
    timeout: Duration,
    interval: Duration,
    mut check: F,
) -> TestResult<T>
where
    F: FnMut() -> TestResult<Option<T>>,
{
    let started = Instant::now();
    let mut last = "check returned None".to_string();
    loop {
        match check() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => last = "check returned None".to_string(),
            Err(error) => last = error.to_string(),
        }
        if started.elapsed() >= timeout {
            break;
        }
        thread::sleep(interval);
    }
    Err(Failure::new(format!(
        "{description} timed out after {} ms; last={last}",
        timeout.as_millis()
    )))
}

#[allow(unused_assignments)]
pub fn poll_until_state(
    client: &mut Client,
    path: &str,
    wanted_states: &[&str],
    timeout: Duration,
    interval: Duration,
    description: &str,
) -> TestResult<Value> {
    let wanted: BTreeSet<String> = wanted_states
        .iter()
        .map(|state| state.trim().to_ascii_lowercase())
        .collect();
    let started = Instant::now();
    let mut last_response: Option<Response> = None;
    let mut last_transport: Option<String> = None;
    loop {
        match client.get(path, &[]) {
            Ok(response) => {
                last_transport = None;
                if response.status == 404 {
                    // A fresh 202 intent can briefly miss another replica's
                    // ledger read; keep polling until the bounded deadline.
                    last_response = Some(response);
                    last_transport = None;
                } else if (response.status == 200 || response.status == 202) && response.is_json() {
                    if let Some(state) = extract_lifecycle_state(&response.body) {
                        if wanted.contains(&state) {
                            return Ok(response.body.clone());
                        }
                        if state == "rejected" {
                            return Err(Failure::new(format!(
                                "{description}: order reached REJECTED; {}",
                                response.summary()
                            )));
                        }
                    }
                    last_response = Some(response);
                } else if (500..=504).contains(&response.status) {
                    last_response = Some(response);
                } else if response.status != 200 && response.status != 202 {
                    return Err(Failure::new(format!(
                        "{description}: unexpected polling status {}; {}",
                        response.status,
                        response.summary()
                    )));
                } else {
                    last_response = Some(response);
                }
            }
            Err(error) => {
                last_transport = Some(error.to_string());
                last_response = None;
            }
        }
        if started.elapsed() >= timeout {
            break;
        }
        thread::sleep(interval);
    }
    let detail = last_transport.unwrap_or_else(|| response_detail(last_response.as_ref()));
    Err(Failure::new(format!(
        "{description} did not reach {:?} within {} ms; last={detail}",
        wanted_states,
        timeout.as_millis()
    )))
}

pub fn map_headers(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| (key.to_ascii_lowercase(), (*value).to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_response(status: u16, content_type: &str, body: Value) -> Response {
        let raw = body.to_string().into_bytes();
        Response {
            method: "GET".to_string(),
            path: "/test".to_string(),
            status,
            headers: BTreeMap::new(),
            content_type: content_type.to_string(),
            body,
            raw,
            elapsed_ms: 1,
        }
    }

    #[test]
    fn failure_and_ensure_format_messages() {
        assert_eq!(Failure::new("x").to_string(), "x");
        assert!(ensure(true, "ok").is_ok());
        assert_eq!(ensure(false, "bad").unwrap_err().to_string(), "bad");
        let converted: Failure = "from-str".into();
        assert_eq!(converted.message, "from-str");
        let owned: Failure = String::from("owned").into();
        assert_eq!(owned.message, "owned");
    }

    #[test]
    fn error_envelope_checks_shared_fields_and_legacy_wrapper() {
        let body = json!({
            "code": -1100,
            "msg": "bad request",
            "kind": "bad_request",
            "retryable": false,
            "retryAfterMs": null,
            "data": null,
            "error": {
                "code": -1100,
                "msg": "bad request",
                "kind": "bad_request",
                "message": "bad request",
                "retryable": false,
                "retryAfterMs": null,
                "data": null,
                "leader_id": null,
                "leader_addr": null
            }
        });
        let response = test_response(400, "application/json", body);
        expect_error_envelope(
            &response,
            &ErrorExpectation {
                status: Some(400),
                code: Some(-1100),
                kind: Some("bad_request"),
                legacy: true,
                retryable: Some(false),
                retry_after_ms: Some(None),
                msg_contains: Some("bad"),
            },
        )
        .unwrap();

        let bad = test_response(400, "application/json", json!({"code": -1100}));
        assert!(expect_error_envelope(&bad, &ErrorExpectation::default()).is_err());
        let legacy_missing = test_response(
            400,
            "application/json",
            json!({"code": -1, "msg": "x", "kind": "y", "retryable": false, "retryAfterMs": null, "data": null}),
        );
        assert!(
            expect_error_envelope(
                &legacy_missing,
                &ErrorExpectation {
                    legacy: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        let plain = test_response(
            400,
            "text/plain",
            Value::String("Json deserialize error".into()),
        );
        assert!(expect_error_envelope(&plain, &ErrorExpectation::default()).is_err());
        assert!(require_json_object(&plain, None).is_err());
        assert!(require_json_array(&plain, None).is_err());
    }

    #[test]
    fn error_envelope_validates_each_expectation() {
        let mut body = json!({
            "code": -1003, "msg": "Too many requests.", "kind": "admission",
            "retryable": true, "retryAfterMs": 1000, "data": null
        });
        let response = test_response(429, "application/json", body.clone());
        expect_error_envelope(
            &response,
            &ErrorExpectation {
                status: Some(429),
                code: Some(-1003),
                kind: Some("admission"),
                retryable: Some(true),
                retry_after_ms: Some(Some(1000)),
                msg_contains: Some("requests"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            expect_error_envelope(
                &response,
                &ErrorExpectation {
                    status: Some(400),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            expect_error_envelope(
                &response,
                &ErrorExpectation {
                    code: Some(-1),
                    ..Default::default()
                }
            )
            .is_err()
        );
        body["retryable"] = json!("yes");
        let bad = test_response(429, "application/json", body);
        assert!(expect_error_envelope(&bad, &ErrorExpectation::default()).is_err());
    }

    #[test]
    fn convenience_error_helpers_cover_legacy_and_shared() {
        let body = json!({
            "code": -1100, "msg": "bad request", "kind": "bad_request",
            "retryable": false, "retryAfterMs": null, "data": null,
            "error": {
                "code": -1100, "msg": "bad request", "kind": "bad_request",
                "message": "bad request", "retryable": false, "retryAfterMs": null, "data": null
            }
        });
        let resp = test_response(400, "application/json", body.clone());
        expect_legacy_error(&resp, 400, -1100, "bad_request", Some("bad")).unwrap();
        assert!(expect_legacy_error(&resp, 400, -1, "bad_request", None).is_err());
        let shared = test_response(
            400,
            "application/json",
            json!({"code": -1100, "msg": "bad request", "kind": "bad_request", "retryable": false, "retryAfterMs": null, "data": null}),
        );
        expect_shared_error(&shared, 400, -1100, "bad_request", None).unwrap();
        assert!(expect_shared_error(&shared, 400, -1, "bad_request", None).is_err());
    }

    #[test]
    fn rate_and_retry_headers_are_checked() {
        let mut response = test_response(200, "application/json", json!({}));
        response
            .headers
            .insert("x-mbx-used-weight-1m".into(), "12".into());
        response
            .headers
            .insert("x-mbx-order-count-10s".into(), "3".into());
        response
            .headers
            .insert("x-mbx-order-count-1m".into(), "9".into());
        response.headers.insert("retry-after".into(), "1".into());
        let parsed = expect_rate_headers(&response).unwrap();
        assert_eq!(parsed.used_weight_1m, 12);
        assert_eq!(parsed.order_count_10s, 3);
        assert_eq!(parsed.order_count_1m, 9);
        expect_retry_headers(&response, "1").unwrap();
        assert!(expect_retry_headers(&response, "2").is_err());
        response
            .headers
            .insert("x-mbx-order-count-1m".into(), "bad".into());
        assert!(expect_rate_headers(&response).is_err());
        response.headers.remove("x-mbx-used-weight-1m");
        assert!(expect_rate_headers(&response).is_err());
    }

    #[test]
    fn leak_scan_finds_keys_and_string_values() {
        let payload = json!({
            "symbol": "GBPUSD",
            "targets": [{"engineMembers": [{"addr": "quick-spot-slot-0.match-quickstart.svc.cluster.local:21001"}]}]
        });
        let patterns = vec!["svc.cluster.local".to_string(), "engineMembers".to_string()];
        let findings = find_internal_leaks(&payload, &patterns);
        assert!(findings.len() >= 2);
        assert!(expect_no_internal_leaks(&payload, &patterns).is_err());
        let clean = json!({"symbol": "GBPUSD", "priceTick": "0.00001"});
        assert!(expect_no_internal_leaks(&clean, &patterns).is_ok());
        assert!(find_internal_leaks(&clean, &[]).is_empty());
    }

    #[test]
    fn snapshot_diff_reports_nested_changes() {
        let left = json!({"a": 1, "b": {"c": [1, 2]}, "d": "x"});
        let right = json!({"a": 1, "b": {"c": [1, 3]}, "e": "y"});
        let diffs = snapshot_diff(&left, &right, "$");
        assert!(diffs.iter().any(|line| line.contains("b.c[1]")));
        assert!(diffs.iter().any(|line| line.contains("missing")));
        assert!(diffs.iter().any(|line| line.contains("unexpected")));
        assert!(snapshot_diff(&left, &left, "$").is_empty());
        assert!(expect_snapshot_equal(&left, &left, "state").is_ok());
        assert!(expect_snapshot_equal(&left, &right, "state").is_err());
        let arr_diff = snapshot_diff(&json!([1]), &json!([1, 2]), "$");
        assert!(arr_diff[0].contains("length expected 1 got 2"));
    }

    #[test]
    fn lifecycle_extract_and_expect_helpers() {
        assert_eq!(
            extract_lifecycle_state(&json!({"state": "Pending_Submit", "status": "NEW"})),
            Some("pending_submit".to_string())
        );
        assert_eq!(
            extract_lifecycle_state(&json!({"status": "FILLED"})),
            Some("filled".to_string())
        );
        assert_eq!(extract_lifecycle_state(&json!({})), None);
        expect_lifecycle(
            &json!({"state": "open", "status": "NEW"}),
            Some("open"),
            Some("NEW"),
            "order",
        )
        .unwrap();
        assert!(
            expect_lifecycle(&json!({"state": "open"}), Some("filled"), None, "order").is_err()
        );
        assert!(
            expect_lifecycle(&json!({"status": "NEW"}), None, Some("FILLED"), "order").is_err()
        );
        assert_eq!(response_detail(None), "<no response>");
    }

    #[test]
    fn poll_until_returns_value_or_times_out() {
        let mut count = 0;
        let value = poll_until(
            "ready",
            Duration::from_millis(50),
            Duration::from_millis(1),
            || {
                count += 1;
                if count >= 2 { Ok(Some(42)) } else { Ok(None) }
            },
        )
        .unwrap();
        assert_eq!(value, 42);
        let error = poll_until::<(), _>(
            "never",
            Duration::from_millis(0),
            Duration::from_millis(0),
            || Ok(None),
        )
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        let error = poll_until::<(), _>(
            "transport",
            Duration::from_millis(0),
            Duration::from_millis(0),
            || Err(Failure::new("connection refused")),
        )
        .unwrap_err();
        assert!(error.to_string().contains("connection refused"));
    }

    #[test]
    fn map_headers_lowercases_names() {
        let headers = map_headers(&[("Content-Type", "application/json"), ("X-Test", "1")]);
        assert_eq!(
            headers.get("content-type").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(headers.get("x-test").map(String::as_str), Some("1"));
    }
}
