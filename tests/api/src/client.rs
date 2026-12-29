//! Minimal std-only HTTP/1.1 client for the public REST API plus HMAC helpers.
//!
//! The test runner talks plaintext HTTP to a local BFF/quickstart origin, so a
//! tiny blocking `TcpStream` client keeps the test binary dependency-light and
//! low-memory. It supports Content-Length and chunked responses, records a
//! redacted request history for failure artifacts, and never panics on HTTP
//! error statuses.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

use crate::assertions::{Failure, TestResult};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EapiCredentials {
    pub api_key: String,
    pub api_secret: String,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub method: String,
    pub path: String,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub content_type: String,
    pub body: Value,
    pub raw: Vec<u8>,
    pub elapsed_ms: u64,
}

impl Response {
    pub fn is_json(&self) -> bool {
        self.content_type.to_ascii_lowercase().contains("json")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn header_int(&self, name: &str) -> Option<u64> {
        self.header(name)
            .and_then(|raw| raw.trim().parse::<u64>().ok())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.raw).to_string()
    }

    pub fn summary(&self) -> String {
        let body_text = if let Value::String(text) = &self.body {
            text.clone()
        } else {
            self.body.to_string()
        };
        let truncated = if body_text.chars().count() > 900 {
            let prefix: String = body_text.chars().take(900).collect();
            format!("{prefix}…")
        } else {
            body_text
        };
        format!(
            "{} {} -> {} ({}) {}",
            self.method,
            self.path,
            self.status,
            if self.content_type.is_empty() {
                "no-content-type"
            } else {
                self.content_type.as_str()
            },
            truncated
        )
    }
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub status: Option<u16>,
    pub elapsed_ms: Option<u64>,
    pub content_type: Option<String>,
    pub body: Option<Value>,
    pub error: Option<String>,
}

impl HistoryEntry {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "method": self.method,
            "path": self.path,
            "headers": self.headers,
            "status": self.status,
            "elapsed_ms": self.elapsed_ms,
            "content_type": self.content_type,
            "body": self.body,
            "error": self.error,
        })
    }
}

#[derive(Debug, Clone)]
pub enum RequestBody {
    Json(Value),
    Form(Vec<(String, String)>),
    Raw {
        bytes: Vec<u8>,
        content_type: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct Client {
    base_url: String,
    host: String,
    port: u16,
    timeout: Duration,
    default_headers: Vec<(String, String)>,
    history: Vec<HistoryEntry>,
    max_history: usize,
}

pub fn parse_base_url(base_url: &str) -> TestResult<(String, String, u16)> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let rest = trimmed.strip_prefix("http://").ok_or_else(|| {
        Failure::new(format!(
            "only plaintext http:// URLs are supported: {base_url:?}"
        ))
    })?;
    if rest.is_empty() || rest.contains('/') {
        return Err(Failure::new(format!(
            "base URL must be http://host[:port] without a path: {base_url:?}"
        )));
    }
    let (host, port) = if let Some((host, port_text)) = rest.rsplit_once(':') {
        if host.is_empty() {
            return Err(Failure::new(format!(
                "missing host in base URL {base_url:?}"
            )));
        }
        let port = port_text
            .parse::<u16>()
            .map_err(|_| Failure::new(format!("invalid port in base URL {base_url:?}")))?;
        (host.to_string(), port)
    } else {
        (rest.to_string(), 80)
    };
    Ok((trimmed.to_string(), host, port))
}

fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

pub fn encode_pairs_parts<'a, I>(pairs: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    pairs
        .into_iter()
        .map(|(key, value)| format!("{}={}", encode_component(key), encode_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn encode_pairs(pairs: &[(String, String)]) -> String {
    encode_pairs_parts(
        pairs
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    )
}

pub fn encode_query(query: &[(&str, String)]) -> String {
    encode_pairs_parts(query.iter().map(|(key, value)| (*key, value.as_str())))
}

pub fn encode_form(form: &[(&str, String)]) -> String {
    encode_query(form)
}

pub fn redact_path(path: &str) -> String {
    let Some((base, query)) = path.split_once('?') else {
        return path.to_string();
    };
    let cleaned: Vec<String> = query
        .split('&')
        .map(|part| {
            if part.starts_with("signature=") {
                "signature=<redacted-signature>".to_string()
            } else {
                part.to_string()
            }
        })
        .collect();
    format!("{base}?{}", cleaned.join("&"))
}

fn redact_headers(headers: &[(String, String)]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (key, value) in headers {
        let lower = key.to_ascii_lowercase();
        let redacted = match lower.as_str() {
            "x-mbx-apikey" => "<redacted-api-key>".to_string(),
            "authorization" => "<redacted-authorization>".to_string(),
            _ => value.clone(),
        };
        out.insert(key.clone(), redacted);
    }
    out
}

pub fn preview_body(value: &Value, limit: usize) -> Value {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.chars().count() <= limit {
        value.clone()
    } else {
        let prefix: String = text.chars().take(limit).collect();
        Value::String(format!("{prefix}…<truncated>"))
    }
}

pub fn eapi_sign_params(
    params: &[(&str, String)],
    secret: &str,
    timestamp_ms: u64,
    recv_window: u64,
) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = params
        .iter()
        .filter(|(key, _)| *key != "signature")
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect();
    pairs.push(("timestamp".to_string(), timestamp_ms.to_string()));
    pairs.push(("recvWindow".to_string(), recv_window.to_string()));
    let raw = encode_pairs(&pairs);
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(raw.as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    pairs.push(("signature".to_string(), signature));
    pairs
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

fn find_crlf(buffer: &[u8], start: usize) -> Option<usize> {
    buffer
        .windows(2)
        .enumerate()
        .skip(start)
        .find(|(_, window)| *window == b"\r\n")
        .map(|(position, _)| position)
}

fn read_more(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> io::Result<usize> {
    let mut chunk = [0u8; 8192];
    let read = stream.read(&mut chunk)?;
    if read > 0 {
        buffer.extend_from_slice(&chunk[..read]);
    }
    Ok(read)
}

fn decode_chunked(stream: &mut TcpStream, initial: &[u8]) -> io::Result<Vec<u8>> {
    let mut buffer = initial.to_vec();
    let mut output = Vec::new();
    let mut cursor = 0usize;
    loop {
        let line_end = loop {
            if let Some(position) = find_crlf(&buffer, cursor) {
                break position;
            }
            if read_more(stream, &mut buffer)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated chunk header",
                ));
            }
        };
        let size_text = String::from_utf8_lossy(&buffer[cursor..line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad chunk size {size_text:?}"),
            )
        })?;
        cursor = line_end + 2;
        if size == 0 {
            return Ok(output);
        }
        loop {
            if buffer.len() >= cursor + size + 2 {
                break;
            }
            if read_more(stream, &mut buffer)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated chunk body",
                ));
            }
        }
        output.extend_from_slice(&buffer[cursor..cursor + size]);
        cursor += size + 2;
    }
}

impl Client {
    pub fn new(base_url: &str, timeout: Duration) -> TestResult<Self> {
        let (base_url, host, port) = parse_base_url(base_url)?;
        Ok(Self {
            base_url,
            host,
            port,
            timeout,
            default_headers: Vec::new(),
            history: Vec::new(),
            max_history: 80,
        })
    }

    pub fn with_default_headers(mut self, headers: &[(&str, String)]) -> Self {
        self.default_headers = headers
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect();
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    fn record(&mut self, entry: HistoryEntry) {
        self.history.push(entry);
        if self.history.len() > self.max_history {
            let excess = self.history.len() - self.max_history;
            self.history.drain(..excess);
        }
    }

    fn request(
        &mut self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        headers: &[(&str, String)],
        body: Option<RequestBody>,
    ) -> TestResult<Response> {
        let method = method.to_ascii_uppercase();
        let query_string = encode_query(query);
        let full_path = if query_string.is_empty() {
            path.to_string()
        } else if path.contains('?') {
            format!("{path}&{query_string}")
        } else {
            format!("{path}?{query_string}")
        };

        let mut request_headers: Vec<(String, String)> = self.default_headers.clone();
        for (key, value) in headers {
            request_headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key));
            request_headers.push(((*key).to_string(), value.clone()));
        }
        let has_header = |headers: &Vec<(String, String)>, name: &str| {
            headers
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case(name))
        };

        let has_body = body.is_some();
        let body_bytes: Vec<u8> = match body {
            Some(RequestBody::Json(value)) => {
                if !has_header(&request_headers, "content-type") {
                    request_headers
                        .push(("Content-Type".to_string(), "application/json".to_string()));
                }
                serde_json::to_vec(&value)
                    .map_err(|error| Failure::new(format!("serialize JSON: {error}")))?
            }
            Some(RequestBody::Form(pairs)) => {
                if !has_header(&request_headers, "content-type") {
                    request_headers.push((
                        "Content-Type".to_string(),
                        "application/x-www-form-urlencoded".to_string(),
                    ));
                }
                encode_pairs(&pairs).into_bytes()
            }
            Some(RequestBody::Raw {
                bytes,
                content_type,
            }) => {
                if let Some(content_type) = content_type
                    && !has_header(&request_headers, "content-type")
                {
                    request_headers.push(("Content-Type".to_string(), content_type));
                }
                bytes
            }
            None => Vec::new(),
        };

        let host_header = if self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        let mut head = format!(
            "{method} {full_path} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nAccept: application/json\r\n"
        );
        for (key, value) in &request_headers {
            head.push_str(&format!("{key}: {value}\r\n"));
        }
        if has_body || !body_bytes.is_empty() {
            head.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
        }
        head.push_str("\r\n");

        let redacted_headers = redact_headers(&request_headers);
        let started = Instant::now();
        let address = format!("{}:{}", self.host, self.port);
        let mut last_error: Option<String> = None;
        let mut stream_result: Option<TcpStream> = None;
        for socket in address
            .to_socket_addrs()
            .map_err(|error| Failure::new(format!("resolve {address}: {error}")))?
        {
            match TcpStream::connect_timeout(&socket, self.timeout) {
                Ok(stream) => {
                    stream_result = Some(stream);
                    break;
                }
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        let Some(mut stream) = stream_result else {
            let message = format!(
                "{method} {full_path} transport error: {}",
                last_error.unwrap_or_else(|| "no socket address".to_string())
            );
            self.record(HistoryEntry {
                method: method.clone(),
                path: redact_path(&full_path),
                headers: redacted_headers.clone(),
                status: None,
                elapsed_ms: None,
                content_type: None,
                body: None,
                error: Some(message.clone()),
            });
            return Err(Failure::new(message));
        };
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));

        let io_result: io::Result<Vec<u8>> = (|| {
            stream.write_all(head.as_bytes())?;
            if !body_bytes.is_empty() {
                stream.write_all(&body_bytes)?;
            }
            stream.flush()?;

            let mut buffer = Vec::new();
            let header_end = loop {
                if let Some(position) = find_header_end(&buffer) {
                    break position;
                }
                if buffer.len() > 256 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "response headers exceeded 256 KiB",
                    ));
                }
                if read_more(&mut stream, &mut buffer)? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "connection closed before response headers",
                    ));
                }
            };
            let head_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
            let mut lines = head_text.split("\r\n");
            let status_line = lines.next().unwrap_or("");
            let status = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|value| value.parse::<u16>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("bad status line {status_line:?}"),
                    )
                })?;
            let mut response_headers = BTreeMap::new();
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    response_headers
                        .insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
                }
            }
            let extra = buffer[header_end..].to_vec();
            let chunked = response_headers
                .get("transfer-encoding")
                .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
            let body_bytes = if chunked {
                decode_chunked(&mut stream, &extra)?
            } else if let Some(length) = response_headers
                .get("content-length")
                .and_then(|value| value.trim().parse::<usize>().ok())
            {
                let mut bytes = extra;
                while bytes.len() < length {
                    if read_more(&mut stream, &mut bytes)? == 0 {
                        break;
                    }
                }
                bytes.truncate(length);
                bytes
            } else {
                let mut bytes = extra;
                while read_more(&mut stream, &mut bytes)? > 0 {}
                bytes
            };
            // Return the body bytes via a marker; rebuilt below for clarity.
            Ok({
                let mut out = Vec::new();
                out.extend_from_slice(&(status as u64).to_be_bytes());
                out.extend_from_slice(&(body_bytes.len() as u64).to_be_bytes());
                let header_json = serde_json::to_vec(
                    &response_headers
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect::<serde_json::Map<String, Value>>(),
                )
                .unwrap_or_default();
                out.extend_from_slice(&(header_json.len() as u64).to_be_bytes());
                out.extend_from_slice(&header_json);
                out.extend_from_slice(&body_bytes);
                out
            })
        })();

        let elapsed_ms = started.elapsed().as_millis() as u64;
        match io_result {
            Ok(packed) => {
                let mut cursor = 0usize;
                let status =
                    u64::from_be_bytes(packed[cursor..cursor + 8].try_into().unwrap()) as u16;
                cursor += 8;
                let body_len =
                    u64::from_be_bytes(packed[cursor..cursor + 8].try_into().unwrap()) as usize;
                cursor += 8;
                let header_len =
                    u64::from_be_bytes(packed[cursor..cursor + 8].try_into().unwrap()) as usize;
                cursor += 8;
                let header_value: Value =
                    serde_json::from_slice(&packed[cursor..cursor + header_len])
                        .unwrap_or(Value::Object(Default::default()));
                cursor += header_len;
                let raw_body = packed[cursor..cursor + body_len].to_vec();
                let mut headers_map = BTreeMap::new();
                if let Some(object) = header_value.as_object() {
                    for (key, value) in object {
                        if let Some(text) = value.as_str() {
                            headers_map.insert(key.clone(), text.to_string());
                        }
                    }
                }
                let content_type = headers_map.get("content-type").cloned().unwrap_or_default();
                let text = String::from_utf8_lossy(&raw_body).to_string();
                let body_value = if raw_body.is_empty() {
                    Value::Null
                } else if content_type.to_ascii_lowercase().contains("json") {
                    serde_json::from_slice::<Value>(&raw_body).unwrap_or(Value::String(text))
                } else {
                    Value::String(text)
                };
                let response = Response {
                    method: method.clone(),
                    path: full_path.clone(),
                    status,
                    headers: headers_map,
                    content_type: content_type.clone(),
                    body: body_value.clone(),
                    raw: raw_body,
                    elapsed_ms,
                };
                self.record(HistoryEntry {
                    method,
                    path: redact_path(&full_path),
                    headers: redacted_headers,
                    status: Some(status),
                    elapsed_ms: Some(elapsed_ms),
                    content_type: Some(content_type),
                    body: Some(preview_body(&body_value, 1600)),
                    error: None,
                });
                Ok(response)
            }
            Err(error) => {
                let message = format!("{method} {full_path} transport error: {error}");
                self.record(HistoryEntry {
                    method,
                    path: redact_path(&full_path),
                    headers: redacted_headers,
                    status: None,
                    elapsed_ms: Some(elapsed_ms),
                    content_type: None,
                    body: None,
                    error: Some(message.clone()),
                });
                Err(Failure::new(message))
            }
        }
    }

    pub fn get(&mut self, path: &str, query: &[(&str, String)]) -> TestResult<Response> {
        self.request("GET", path, query, &[], None)
    }

    pub fn get_headers(
        &mut self,
        path: &str,
        query: &[(&str, String)],
        headers: &[(&str, String)],
    ) -> TestResult<Response> {
        self.request("GET", path, query, headers, None)
    }

    pub fn delete(&mut self, path: &str, query: &[(&str, String)]) -> TestResult<Response> {
        self.request("DELETE", path, query, &[], None)
    }

    pub fn post_json(&mut self, path: &str, body: &Value, action: bool) -> TestResult<Response> {
        let mut headers: Vec<(String, String)> = Vec::new();
        if action {
            headers.push(("X-Demo-Action".to_string(), "submit".to_string()));
        }
        let header_refs: Vec<(&str, String)> = headers
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect();
        self.request(
            "POST",
            path,
            &[],
            &header_refs,
            Some(RequestBody::Json(body.clone())),
        )
    }

    pub fn post_json_headers(
        &mut self,
        path: &str,
        body: &Value,
        headers: &[(&str, String)],
    ) -> TestResult<Response> {
        self.request(
            "POST",
            path,
            &[],
            headers,
            Some(RequestBody::Json(body.clone())),
        )
    }

    pub fn post_form(&mut self, path: &str, form: &[(&str, String)]) -> TestResult<Response> {
        let pairs: Vec<(String, String)> = form
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect();
        self.request("POST", path, &[], &[], Some(RequestBody::Form(pairs)))
    }

    pub fn post_form_headers(
        &mut self,
        path: &str,
        form: &[(&str, String)],
        headers: &[(&str, String)],
    ) -> TestResult<Response> {
        let pairs: Vec<(String, String)> = form
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect();
        self.request("POST", path, &[], headers, Some(RequestBody::Form(pairs)))
    }

    pub fn put_form(&mut self, path: &str, form: &[(&str, String)]) -> TestResult<Response> {
        let pairs: Vec<(String, String)> = form
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect();
        self.request("PUT", path, &[], &[], Some(RequestBody::Form(pairs)))
    }

    pub fn request_raw(
        &mut self,
        method: &str,
        path: &str,
        raw: &[u8],
        content_type: Option<&str>,
        headers: &[(&str, String)],
    ) -> TestResult<Response> {
        self.request(
            method,
            path,
            &[],
            headers,
            Some(RequestBody::Raw {
                bytes: raw.to_vec(),
                content_type: content_type.map(str::to_string),
            }),
        )
    }

    pub fn eapi_signed_get(
        &mut self,
        path: &str,
        params: &[(&str, String)],
        credentials: &EapiCredentials,
        timestamp_ms: u64,
        recv_window: u64,
    ) -> TestResult<Response> {
        let signed = eapi_sign_params(params, &credentials.api_secret, timestamp_ms, recv_window);
        let query = encode_pairs(&signed);
        let full_path = if path.contains('?') {
            format!("{path}&{query}")
        } else {
            format!("{path}?{query}")
        };
        let headers = vec![("X-MBX-APIKEY", credentials.api_key.clone())];
        self.request("GET", &full_path, &[], &headers, None)
    }

    pub fn eapi_signed_post(
        &mut self,
        path: &str,
        params: &[(&str, String)],
        credentials: &EapiCredentials,
        timestamp_ms: u64,
        recv_window: u64,
    ) -> TestResult<Response> {
        let signed = eapi_sign_params(params, &credentials.api_secret, timestamp_ms, recv_window);
        let pairs: Vec<(String, String)> = signed;
        let headers = vec![("X-MBX-APIKEY", credentials.api_key.clone())];
        self.request("POST", path, &[], &headers, Some(RequestBody::Form(pairs)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn serve_once(response: &[u8]) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let response = response.to_vec();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                if let Some(position) = find_header_end(&request) {
                    let head = String::from_utf8_lossy(&request[..position]).to_string();
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            if key.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if request.len() >= position + length {
                        break;
                    }
                }
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(&response).unwrap();
            stream.flush().unwrap();
            String::from_utf8_lossy(&request).to_string()
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn base_url_parser_accepts_plain_http_and_rejects_bad_shapes() {
        assert_eq!(
            parse_base_url("http://127.0.0.1:18081/").unwrap(),
            (
                "http://127.0.0.1:18081".to_string(),
                "127.0.0.1".to_string(),
                18081
            )
        );
        assert_eq!(
            parse_base_url("http://localhost").unwrap(),
            ("http://localhost".to_string(), "localhost".to_string(), 80)
        );
        assert!(parse_base_url("https://127.0.0.1:18081").is_err());
        assert!(parse_base_url("http://127.0.0.1:18081/path").is_err());
        assert!(parse_base_url("http://:18081").is_err());
        assert!(parse_base_url("http://127.0.0.1:bad").is_err());
    }

    #[test]
    fn query_and_form_encoding_matches_urlencoded_contract() {
        assert_eq!(encode_query(&[]), "");
        assert_eq!(
            encode_query(&[
                ("symbol", "QQQ-270212-650-C".to_string()),
                ("underlying", "QQQ USD".to_string()),
            ]),
            "symbol=QQQ-270212-650-C&underlying=QQQ%20USD"
        );
        assert_eq!(
            encode_form(&[("side", "BUY".to_string()), ("price", "1.20".to_string())]),
            "side=BUY&price=1.20"
        );
        assert_eq!(encode_pairs(&[("a".into(), "b/c".into())]), "a=b%2Fc");
    }

    #[test]
    fn path_and_header_redaction_hides_secrets() {
        assert_eq!(redact_path("/api/v1/assets?x=1"), "/api/v1/assets?x=1");
        assert_eq!(
            redact_path("/eapi/v1/order?symbol=X&signature=abcdef&x=1"),
            "/eapi/v1/order?symbol=X&signature=<redacted-signature>&x=1"
        );
        let headers = redact_headers(&[
            ("X-MBX-APIKEY".into(), "secret".into()),
            ("Authorization".into(), "Bearer x".into()),
            ("X-Test".into(), "ok".into()),
        ]);
        assert_eq!(headers.get("X-MBX-APIKEY").unwrap(), "<redacted-api-key>");
        assert_eq!(
            headers.get("Authorization").unwrap(),
            "<redacted-authorization>"
        );
        assert_eq!(headers.get("X-Test").unwrap(), "ok");
        let long = Value::String("x".repeat(20));
        let preview = preview_body(&long, 5);
        assert!(preview.as_str().unwrap().starts_with("xxxxx…"));
        assert_eq!(
            preview_body(&Value::String("short".into()), 10),
            Value::String("short".into())
        );
    }

    #[test]
    fn eapi_signature_matches_known_hmac_vector() {
        // HMAC-SHA256("secret", "symbol=QQQ-270212-650-C&timestamp=1700000000000&recvWindow=5000")
        let pairs = eapi_sign_params(
            &[("symbol", "QQQ-270212-650-C".to_string())],
            "secret",
            1_700_000_000_000,
            5000,
        );
        assert_eq!(pairs.len(), 4);
        assert_eq!(
            pairs[1],
            ("timestamp".to_string(), "1700000000000".to_string())
        );
        assert_eq!(pairs[2], ("recvWindow".to_string(), "5000".to_string()));
        assert_eq!(pairs[3].0, "signature");
        assert_eq!(pairs[3].1.len(), 64);
        // Recomputing over the emitted unsigned fields matches the appended signature.
        let unsigned = encode_pairs(&pairs[..3]);
        let mut mac = HmacSha256::new_from_slice(b"secret").unwrap();
        mac.update(unsigned.as_bytes());
        assert_eq!(hex::encode(mac.finalize().into_bytes()), pairs[3].1);
        let filtered = eapi_sign_params(
            &[("a", "1".to_string()), ("signature", "old".to_string())],
            "k",
            10,
            20,
        );
        assert_eq!(filtered[0], ("a".to_string(), "1".to_string()));
    }

    #[test]
    fn client_get_json_records_history_and_redacts_headers() {
        let body = r#"{"ok":true}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        let result = client
            .get_headers(
                "/eapi/v1/test",
                &[("symbol", "QQQ-270212-650-C".to_string())],
                &[("X-MBX-APIKEY", "secret".to_string())],
            )
            .unwrap();
        assert_eq!(result.status, 200);
        assert_eq!(result.header("content-type"), Some("application/json"));
        assert_eq!(result.header_int("content-length"), Some(body.len() as u64));
        assert!(result.is_json());
        assert_eq!(result.body, serde_json::json!({"ok": true}));
        assert_eq!(result.text(), body);
        assert!(result.summary().contains("200"));
        let request_text = handle.join().unwrap();
        assert!(request_text.starts_with("GET /eapi/v1/test?symbol=QQQ-270212-650-C HTTP/1.1"));
        assert!(request_text.contains("X-MBX-APIKEY: secret"));
        assert_eq!(client.history().len(), 1);
        let entry = &client.history()[0];
        assert_eq!(entry.status, Some(200));
        assert_eq!(
            entry.headers.get("X-MBX-APIKEY").unwrap(),
            "<redacted-api-key>"
        );
        assert_eq!(entry.path, "/eapi/v1/test?symbol=QQQ-270212-650-C");
        client.clear_history();
        assert!(client.history().is_empty());
    }

    #[test]
    fn client_supports_json_form_raw_put_delete_and_chunked() {
        // POST JSON
        let response =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        let result = client
            .post_json("/api/v1/orders", &serde_json::json!({"x": 1}), true)
            .unwrap();
        assert_eq!(result.status, 200);
        let request_text = handle.join().unwrap();
        assert!(request_text.starts_with("POST /api/v1/orders HTTP/1.1"));
        assert!(request_text.contains("X-Demo-Action: submit"));
        assert!(request_text.contains("Content-Type: application/json"));
        assert!(request_text.contains("\r\n\r\n{\"x\":1}"));

        // POST form
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        client
            .post_form("/api/v3/order", &[("symbol", "GBPUSD".to_string())])
            .unwrap();
        let request_text = handle.join().unwrap();
        assert!(request_text.contains("Content-Type: application/x-www-form-urlencoded"));
        assert!(request_text.contains("\r\n\r\nsymbol=GBPUSD"));

        // POST form with explicit headers
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        client
            .post_form_headers(
                "/api/v3/order",
                &[("symbol", "GBPUSD".to_string())],
                &[("X-MBX-APIKEY", "rate-key".to_string())],
            )
            .unwrap();
        let request_text = handle.join().unwrap();
        assert!(request_text.contains("X-MBX-APIKEY: rate-key"));
        assert!(request_text.contains("\r\n\r\nsymbol=GBPUSD"));

        // PUT form
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        client
            .put_form("/api/v3/userDataStream", &[("listenKey", "k".to_string())])
            .unwrap();
        assert!(
            handle
                .join()
                .unwrap()
                .starts_with("PUT /api/v3/userDataStream")
        );

        // DELETE
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        client
            .delete("/api/v3/order", &[("symbol", "GBPUSD".to_string())])
            .unwrap();
        assert!(
            handle
                .join()
                .unwrap()
                .starts_with("DELETE /api/v3/order?symbol=GBPUSD")
        );

        // raw request
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        client
            .request_raw(
                "POST",
                "/api/v1/orders",
                b"{bad",
                Some("application/json"),
                &[],
            )
            .unwrap();
        let request_text = handle.join().unwrap();
        assert!(request_text.contains("Content-Type: application/json"));
        assert!(request_text.contains("{bad"));

        // chunked response
        let chunked = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n6\r\n{\"a\":1\r\n1\r\n}\r\n0\r\n\r\n";
        let (base, _handle) = serve_once(chunked.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        let result = client.get("/chunked", &[]).unwrap();
        assert_eq!(result.body, serde_json::json!({"a": 1}));
    }

    #[test]
    fn client_handles_plain_text_and_transport_errors() {
        let body = "Json deserialize error";
        let response = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let (base, _handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        let result = client.get("/bad", &[]).unwrap();
        assert_eq!(result.status, 400);
        assert!(!result.is_json());
        assert_eq!(result.body, Value::String(body.to_string()));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let mut client =
            Client::new(&format!("http://{address}"), Duration::from_millis(200)).unwrap();
        let error = client.get("/down", &[]).unwrap_err();
        assert!(error.to_string().contains("transport error"));
        assert_eq!(client.history().len(), 1);
        assert_eq!(client.history()[0].status, None);
    }

    #[test]
    fn signed_helpers_attach_api_key_and_signature() {
        let response =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        let credentials = EapiCredentials {
            api_key: "key".into(),
            api_secret: "secret".into(),
        };
        client
            .eapi_signed_get(
                "/eapi/v1/marginAccount",
                &[("symbol", "QQQ-270212-650-C".to_string())],
                &credentials,
                1000,
                5000,
            )
            .unwrap();
        let request_text = handle.join().unwrap();
        assert!(request_text.starts_with("GET /eapi/v1/marginAccount?symbol=QQQ-270212-650-C&timestamp=1000&recvWindow=5000&signature="));
        assert!(request_text.contains("X-MBX-APIKEY: key"));

        let (base, handle) = serve_once(response.as_bytes());
        let mut client = Client::new(&base, Duration::from_secs(2)).unwrap();
        client
            .eapi_signed_post(
                "/eapi/v1/order",
                &[("symbol", "QQQ-270212-650-C".to_string())],
                &credentials,
                1000,
                5000,
            )
            .unwrap();
        let request_text = handle.join().unwrap();
        assert!(request_text.starts_with("POST /eapi/v1/order HTTP/1.1"));
        assert!(request_text.contains("X-MBX-APIKEY: key"));
        assert!(request_text.contains("signature="));
        assert_eq!(
            client.history()[0].headers.get("X-MBX-APIKEY").unwrap(),
            "<redacted-api-key>"
        );
    }
}
