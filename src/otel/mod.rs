pub mod setup;

use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::model::Usage;
use crate::source::claude::parser::parse_iso_timestamp;

pub const OTEL_HOST: &str = "127.0.0.1";
pub const OTEL_PORT: u16 = 24318;
pub const OTEL_LOGS_PATH: &str = "/v1/logs";
pub const OTEL_PROTOCOL: &str = "http/json";

const API_REQUEST_EVENT: &str = "claude_code.api_request";
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelApiRequest {
    pub request_id: Option<String>,
    pub session_id: String,
    pub prompt_id: Option<String>,
    pub model: String,
    pub is_subagent: bool,
    pub timestamp_ms: i64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_5m: u64,
    pub cache_creation_1h: u64,
}

#[derive(Debug, Error)]
pub enum OtelParseError {
    #[error("invalid OTLP logs JSON payload")]
    InvalidJson(#[from] serde_json::Error),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OtlpLogsPayload {
    #[serde(default)]
    resource_logs: Vec<ResourceLog>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResourceLog {
    #[serde(default)]
    scope_logs: Vec<ScopeLog>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScopeLog {
    #[serde(default)]
    log_records: Vec<LogRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogRecord {
    #[serde(default)]
    time_unix_nano: Option<Value>,
    #[serde(default)]
    observed_time_unix_nano: Option<Value>,
    #[serde(default)]
    event_name: Option<String>,
    #[serde(default)]
    body: Option<AnyValue>,
    #[serde(default)]
    attributes: Vec<KeyValue>,
}

#[derive(Deserialize)]
struct KeyValue {
    key: String,
    #[serde(default)]
    value: Option<AnyValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnyValue {
    #[serde(default)]
    string_value: Option<String>,
    #[serde(default)]
    int_value: Option<Value>,
}

pub fn parse_otlp_logs_json(body: &[u8]) -> Result<Vec<OtelApiRequest>, OtelParseError> {
    let payload: OtlpLogsPayload = serde_json::from_slice(body)?;
    let mut out = Vec::new();
    for resource in payload.resource_logs {
        for scope in resource.scope_logs {
            for record in scope.log_records {
                if let Some(req) = extract_api_request(&record) {
                    out.push(req);
                }
            }
        }
    }
    Ok(out)
}

fn any_str(val: Option<&AnyValue>) -> Option<&str> {
    val?.string_value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_u64_value(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    if let Some(n) = val.as_i64() {
        return u64::try_from(n).ok();
    }
    if let Some(s) = val.as_str() {
        return s.trim().parse().ok();
    }
    val.as_f64().and_then(|f| {
        if f >= 0.0 && f.is_finite() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(f as u64)
        } else {
            None
        }
    })
}

fn any_u64(val: Option<&AnyValue>) -> Option<u64> {
    let any = val?;
    if let Some(int) = &any.int_value {
        return parse_u64_value(int);
    }
    any.string_value
        .as_deref()
        .and_then(|s| s.trim().parse().ok())
}

fn nano_to_ms(val: Option<&Value>) -> Option<i64> {
    let ns = parse_u64_value(val?)?;
    i64::try_from(ns / 1_000_000).ok().filter(|ms| *ms > 0)
}

fn parse_event_timestamp(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
        .or_else(|| parse_iso_timestamp(s))
}

#[derive(Default)]
struct RawRequestFields<'a> {
    event_name: Option<&'a str>,
    event_timestamp: Option<&'a str>,
    session_id: Option<&'a str>,
    prompt_id: Option<&'a str>,
    request_id: Option<&'a str>,
    model: Option<&'a str>,
    agent_id: Option<&'a str>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_5m: u64,
    cache_creation_1h: u64,
}

fn is_api_request_event(
    body: Option<&str>,
    record_event: Option<&str>,
    attr_event: Option<&str>,
) -> bool {
    let tag = body.or(record_event);
    matches!(
        (tag, attr_event),
        (
            Some(API_REQUEST_EVENT),
            None | Some(API_REQUEST_EVENT | "api_request")
        ) | (None, Some(API_REQUEST_EVENT | "api_request"))
            | (Some(_), Some(API_REQUEST_EVENT))
    )
}

fn extract_api_request(record: &LogRecord) -> Option<OtelApiRequest> {
    let mut raw = RawRequestFields::default();
    for attr in &record.attributes {
        let val = attr.value.as_ref();
        match attr.key.as_str() {
            "event.name" => raw.event_name = any_str(val),
            "event.timestamp" => raw.event_timestamp = any_str(val),
            "session.id" => raw.session_id = any_str(val),
            "prompt.id" => raw.prompt_id = any_str(val),
            "request_id" => raw.request_id = any_str(val),
            "model" => raw.model = any_str(val),
            "agent_id" => raw.agent_id = any_str(val),
            "input_tokens" => raw.input_tokens = any_u64(val).unwrap_or(0),
            "output_tokens" => raw.output_tokens = any_u64(val).unwrap_or(0),
            "cache_read_tokens" => raw.cache_read_tokens = any_u64(val).unwrap_or(0),
            "cache_creation_tokens" => raw.cache_creation_tokens = any_u64(val).unwrap_or(0),
            "cache_creation_5m_tokens" => raw.cache_creation_5m = any_u64(val).unwrap_or(0),
            "cache_creation_1h_tokens" => raw.cache_creation_1h = any_u64(val).unwrap_or(0),
            _ => {}
        }
    }

    if !is_api_request_event(
        any_str(record.body.as_ref()),
        record
            .event_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        raw.event_name,
    ) {
        return None;
    }

    let session_id = raw.session_id?;
    let model = raw.model?;
    if model == "<synthetic>" {
        return None;
    }

    let timestamp_ms = raw
        .event_timestamp
        .and_then(parse_event_timestamp)
        .or_else(|| nano_to_ms(record.time_unix_nano.as_ref()))
        .or_else(|| nano_to_ms(record.observed_time_unix_nano.as_ref()))?;

    let cache_creation_5m = if raw.cache_creation_5m == 0 && raw.cache_creation_1h == 0 {
        raw.cache_creation_tokens
    } else {
        raw.cache_creation_5m
    };

    Some(OtelApiRequest {
        request_id: raw.request_id.map(str::to_string),
        session_id: session_id.to_string(),
        prompt_id: raw.prompt_id.map(str::to_string),
        model: model.to_string(),
        is_subagent: raw.agent_id.is_some(),
        timestamp_ms,
        input_tokens: raw.input_tokens,
        output_tokens: raw.output_tokens,
        cache_read_tokens: raw.cache_read_tokens,
        cache_creation_5m,
        cache_creation_1h: raw.cache_creation_1h,
    })
}

impl OtelApiRequest {
    #[must_use]
    pub const fn usage(&self) -> Usage {
        Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_creation_5m: self.cache_creation_5m,
            cache_creation_1h: self.cache_creation_1h,
        }
    }
}

pub struct OtelHandle {
    addr: SocketAddr,
    stopping: Arc<AtomicBool>,
    wake_tx: Option<PipeWriter>,
    join_handle: Option<JoinHandle<()>>,
}

impl OtelHandle {
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(mut tx) = self.wake_tx.take() {
            let _ = tx.write_all(&[1]);
            let _ = tx.flush();
        }
        #[cfg(not(unix))]
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for OtelHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
fn wait_for_accept_or_wake(listener: &TcpListener, wake_rx: &PipeReader) -> bool {
    use std::os::fd::AsRawFd;

    let mut fds = [
        libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake_rx.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        return (fds[0].revents & libc::POLLIN) != 0;
    }
}

#[cfg(not(unix))]
fn wait_for_accept_or_wake(_listener: &TcpListener, _wake_rx: &PipeReader) -> bool {
    true
}

pub fn spawn_otel<F>(port: u16, on_requests: F) -> io::Result<OtelHandle>
where
    F: Fn(Vec<OtelApiRequest>) + Send + 'static,
{
    let listener = TcpListener::bind((OTEL_HOST, port))?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let (wake_rx, wake_tx) = io::pipe()?;
    let stopping = Arc::new(AtomicBool::new(false));
    let thread_stopping = stopping.clone();
    let join_handle = thread::Builder::new()
        .name("otel".to_string())
        .spawn(move || {
            while !thread_stopping.load(Ordering::SeqCst) {
                if !wait_for_accept_or_wake(&listener, &wake_rx) {
                    thread::sleep(ACCEPT_RETRY);
                    continue;
                }
                if thread_stopping.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _)) => handle_connection(stream, &on_requests),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => thread::sleep(ACCEPT_RETRY),
                }
            }
        })?;
    Ok(OtelHandle {
        addr,
        stopping,
        wake_tx: Some(wake_tx),
        join_handle: Some(join_handle),
    })
}

enum BodyFraming {
    Length(usize),
    Chunked,
    Missing,
}

struct ParsedHeaders {
    method: String,
    path: String,
    framing: BodyFraming,
    is_json: bool,
    unsupported_encoding: bool,
    expect_continue: bool,
}

fn read_headers(reader: &mut BufReader<&mut TcpStream>) -> io::Result<Option<ParsedHeaders>> {
    let mut lines = Vec::new();
    let mut total_bytes = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        total_bytes += read;
        if total_bytes > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        lines.push(trimmed.to_string());
    }
    let Some(request_line) = lines.first() else {
        return Ok(None);
    };
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing HTTP method",
        ));
    };
    let Some(target) = parts.next() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing HTTP target",
        ));
    };
    let path = target.split('?').next().unwrap_or(target).to_string();

    let mut content_length = None;
    let mut chunked = false;
    let mut is_json = true;
    let mut unsupported_encoding = false;
    let mut expect_continue = false;
    for header in lines.iter().skip(1) {
        let Some((name, val)) = header.split_once(':') else {
            continue;
        };
        let val = val.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let parsed = val.parse::<usize>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid content-length")
            })?;
            if parsed > MAX_BODY_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "payload too large",
                ));
            }
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = val
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("chunked"));
        } else if name.eq_ignore_ascii_case("content-type") {
            let media = val.split(';').next().unwrap_or(val).trim();
            is_json = media.eq_ignore_ascii_case("application/json");
        } else if name.eq_ignore_ascii_case("content-encoding") {
            unsupported_encoding = !val.is_empty() && !val.eq_ignore_ascii_case("identity");
        } else if name.eq_ignore_ascii_case("expect") {
            expect_continue = val.eq_ignore_ascii_case("100-continue");
        }
    }

    let framing = if chunked {
        BodyFraming::Chunked
    } else if let Some(len) = content_length {
        BodyFraming::Length(len)
    } else {
        BodyFraming::Missing
    };

    Ok(Some(ParsedHeaders {
        method: method.to_string(),
        path,
        framing,
        is_json,
        unsupported_encoding,
        expect_continue,
    }))
}

fn read_chunked_body(reader: &mut BufReader<&mut TcpStream>) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.read_line(&mut size_line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated chunked size",
            ));
        }
        let hex = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if size == 0 {
            loop {
                let mut trailer = String::new();
                if reader.read_line(&mut trailer)? == 0 {
                    break;
                }
                if trailer.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            break;
        }
        if body.len().saturating_add(size) > MAX_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "payload too large",
            ));
        }
        let prev = body.len();
        body.resize(prev + size, 0);
        reader.read_exact(&mut body[prev..])?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf)?;
    }
    Ok(body)
}

fn write_response(stream: &mut TcpStream, status: &str, body: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn handle_connection<F>(mut stream: TcpStream, on_requests: &F)
where
    F: Fn(Vec<OtelApiRequest>),
{
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    let (status, response_body, parsed_requests) = {
        let mut reader = BufReader::new(&mut stream);
        let headers = match read_headers(&mut reader) {
            Ok(Some(headers)) => headers,
            Ok(None) => return,
            Err(_) => {
                drop(reader);
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "{\"error\":\"bad request\"}",
                );
                return;
            }
        };
        if !headers.method.eq_ignore_ascii_case("POST") {
            drop(reader);
            write_response(
                &mut stream,
                "405 Method Not Allowed",
                "{\"error\":\"method not allowed\"}",
            );
            return;
        }
        if headers.path != OTEL_LOGS_PATH {
            drop(reader);
            write_response(&mut stream, "404 Not Found", "{\"error\":\"not found\"}");
            return;
        }
        if !headers.is_json || headers.unsupported_encoding {
            drop(reader);
            write_response(
                &mut stream,
                "415 Unsupported Media Type",
                "{\"error\":\"http/json logs only\"}",
            );
            return;
        }
        if headers.expect_continue {
            let _ = reader.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            let _ = reader.get_mut().flush();
        }
        let body = match headers.framing {
            BodyFraming::Chunked => read_chunked_body(&mut reader),
            BodyFraming::Length(len) => {
                let mut buf = vec![0u8; len];
                reader.read_exact(&mut buf).map(|()| buf)
            }
            BodyFraming::Missing => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing content-length",
            )),
        };
        match body {
            Ok(bytes) => match parse_otlp_logs_json(&bytes) {
                Ok(requests) => ("200 OK", "{\"partialSuccess\":{}}", Some(requests)),
                Err(_) => ("400 Bad Request", "{\"error\":\"invalid JSON\"}", None),
            },
            Err(_) => ("400 Bad Request", "{\"error\":\"invalid body\"}", None),
        }
    };
    if let Some(requests) = parsed_requests
        && !requests.is_empty()
    {
        on_requests(requests);
    }
    write_response(&mut stream, status, response_body);
}
