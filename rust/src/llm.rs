use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::json::{self, Json};
use crate::model::ProposedWall;

const MAX_LLM_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_LLM_CHUNKS: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_READ_TIMEOUT: Duration = Duration::from_secs(5);
const INFER_READ_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackEndpoint {
    pub display_base: String,
    pub host_header: String,
    pub connect_addr: SocketAddr,
}

/// Strictly validates and normalizes a local OpenAI-compatible LLM server URL.
/// Only `http://` targeting explicit loopback (`127.0.0.1`, `localhost`, `[::1]`)
/// with no credentials, query, fragment, or arbitrary path is permitted.
pub fn parse_loopback_endpoint(raw: &str) -> Result<LoopbackEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err("local LLM endpoint must be a non-empty loopback HTTP URL".into());
    }
    if trimmed
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || b == b'@' || b == b'?' || b == b'#' || b == b'\\')
    {
        return Err("local LLM endpoint contains forbidden characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") {
        return Err("local LLM endpoint must use http:// on loopback (127.0.0.1, localhost, or [::1])".into());
    }
    let rest = &trimmed[7..];
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err("local LLM endpoint missing host".into());
    }

    // Restrict paths to root or OpenAI /v1 endpoints to prevent SSRF against unrelated localhost routes.
    let norm_path = path.trim_end_matches('/');
    if !matches!(
        norm_path,
        "" | "/v1" | "/v1/chat/completions" | "/v1/models"
    ) {
        return Err("local LLM endpoint path must be empty, /v1, or /v1/chat/completions".into());
    }

    let (host, port_str, is_ipv6) = if let Some(after_lb) = authority.strip_prefix('[') {
        let Some(rb) = after_lb.find(']') else {
            return Err("malformed IPv6 host in local LLM endpoint".into());
        };
        let h = &after_lb[..rb];
        let rem = &after_lb[rb + 1..];
        let p = if rem.is_empty() {
            "80"
        } else if let Some(ps) = rem.strip_prefix(':') {
            ps
        } else {
            return Err("invalid port syntax in local LLM endpoint".into());
        };
        (h.to_ascii_lowercase(), p, true)
    } else if let Some(colon) = authority.rfind(':') {
        let h = &authority[..colon];
        let p = &authority[colon + 1..];
        if h.contains(':') {
            return Err("IPv6 addresses must be enclosed in brackets".into());
        }
        (h.to_ascii_lowercase(), p, false)
    } else {
        (authority.to_ascii_lowercase(), "80", false)
    };

    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid port in local LLM endpoint".into());
    }
    let port: u16 = port_str
        .parse()
        .ok()
        .filter(|&p| p >= 1)
        .ok_or_else(|| "port must be between 1 and 65535".to_string())?;

    let (connect_addr, host_display) = match (host.as_str(), is_ipv6) {
        ("127.0.0.1", false) => (
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            "127.0.0.1".to_string(),
        ),
        ("localhost", false) => (
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            "localhost".to_string(),
        ),
        ("::1", true) => (
            SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
            "[::1]".to_string(),
        ),
        _ => {
            return Err(
                "local LLM endpoint must strictly target loopback (127.0.0.1, localhost, or [::1])"
                    .into(),
            );
        }
    };

    let host_header = format!("{host_display}:{port}");
    let display_base = format!("http://{host_display}:{port}");
    Ok(LoopbackEndpoint {
        display_base,
        host_header,
        connect_addr,
    })
}

/// Probes GET <loopback>/v1/models and returns available model IDs.
pub fn probe_local_llm_models(endpoint_url: &str) -> Result<(String, Vec<String>), String> {
    let ep = parse_loopback_endpoint(endpoint_url)?;
    let (status, body) = loopback_http_request(&ep, "GET", "/v1/models", None, PROBE_READ_TIMEOUT)?;
    if !(200..300).contains(&status) {
        return Err(format!("local LLM server returned HTTP {status} on /v1/models"));
    }
    let parsed = json::parse(&body)
        .map_err(|_| "local LLM server returned invalid JSON on /v1/models".to_string())?;
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(arr) = parsed.get("data").and_then(|v| v.as_arr()) {
        for item in arr.iter().take(128) {
            if let Some(raw_id) = item.get_str("id") {
                let id = crate::capture::sanitize_untrusted_text(raw_id, 128);
                if !id.is_empty() && seen.insert(id.clone()) {
                    models.push(id);
                    if models.len() >= 64 {
                        break;
                    }
                }
            }
        }
    }
    if models.is_empty() {
        if let Some(arr) = parsed.get("models").and_then(|v| v.as_arr()) {
            for item in arr.iter().take(128) {
                let raw_id = item
                    .get_str("name")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| item.get_str("id"));
                if let Some(raw_id) = raw_id {
                    let id = crate::capture::sanitize_untrusted_text(raw_id, 128);
                    if !id.is_empty() && seen.insert(id.clone()) {
                        models.push(id);
                        if models.len() >= 64 {
                            break;
                        }
                    }
                }
            }
        }
    }
    Ok((ep.display_base, models))
}

/// Calls POST <loopback>/v1/chat/completions with a compact wall-inference prompt and returns parsed wall proposals.
pub fn refine_walls_via_local_llm(
    endpoint_url: &str,
    requested_model: &str,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<(String, Vec<ProposedWall>, String), String> {
    let ep = parse_loopback_endpoint(endpoint_url)?;
    let mut model_name = crate::capture::sanitize_untrusted_text(requested_model, 128);
    if model_name.is_empty() {
        if let Ok((_, models)) = probe_local_llm_models(&ep.display_base) {
            if let Some(first) = models.into_iter().next() {
                model_name = first;
            }
        }
    }
    if model_name.is_empty() {
        model_name = "local-model".to_string();
    }

    let mut sys_msg = Json::obj();
    sys_msg.insert("role".into(), Json::Str("system".into()));
    sys_msg.insert("content".into(), Json::Str(system_prompt.into()));

    let mut usr_msg = Json::obj();
    usr_msg.insert("role".into(), Json::Str("user".into()));
    usr_msg.insert("content".into(), Json::Str(user_prompt.into()));

    let mut payload = Json::obj();
    payload.insert("model".into(), Json::Str(model_name.clone()));
    payload.insert("temperature".into(), Json::Num(0.1));
    payload.insert("max_tokens".into(), Json::Num(768.0));
    payload.insert("stream".into(), Json::Bool(false));
    payload.insert(
        "messages".into(),
        Json::Arr(vec![Json::Obj(sys_msg), Json::Obj(usr_msg)]),
    );

    let req_body = Json::Obj(payload).to_json_string();
    let (status, resp_body) = loopback_http_request(
        &ep,
        "POST",
        "/v1/chat/completions",
        Some(req_body.as_bytes()),
        INFER_READ_TIMEOUT,
    )?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "local LLM server returned HTTP {status} on /v1/chat/completions"
        ));
    }

    let parsed = json::parse(&resp_body)
        .map_err(|_| "local LLM server returned invalid JSON on /v1/chat/completions".to_string())?;
    let used_model = parsed
        .get_str("model")
        .map(|s| crate::capture::sanitize_untrusted_text(s, 128))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| model_name.clone());

    let content = parsed
        .get("choices")
        .and_then(|c| c.as_arr())
        .and_then(|arr| arr.first())
        .and_then(|ch| ch.get("message"))
        .and_then(|m| m.get_str("content"))
        .ok_or_else(|| "local LLM response missing choices[0].message.content".to_string())?;

    let proposals = extract_proposed_walls_from_text(content)?;
    Ok((used_model, proposals, content.to_string()))
}

fn write_all_with_deadline(
    stream: &mut TcpStream,
    mut data: &[u8],
    deadline: Instant,
) -> Result<(), String> {
    while !data.is_empty() {
        let now = Instant::now();
        if now >= deadline {
            return Err("timed out writing request to local LLM server".into());
        }
        let rem = deadline
            .saturating_duration_since(now)
            .max(Duration::from_millis(1));
        let _ = stream.set_write_timeout(Some(rem));
        match stream.write(data) {
            Ok(0) => return Err("local LLM server closed connection while writing request".into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err("timed out writing request to local LLM server".into());
            }
            Err(e) => return Err(format!("failed sending request to local LLM server: {e}")),
        }
    }
    Ok(())
}

fn loopback_http_request(
    ep: &LoopbackEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    read_timeout: Duration,
) -> Result<(u16, String), String> {
    let mut stream = TcpStream::connect_timeout(&ep.connect_addr, CONNECT_TIMEOUT)
        .map_err(|e| format!("unable to reach local LLM server at {}: {e}", ep.display_base))?;
    let _ = stream.set_read_timeout(Some(read_timeout));

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: {}\r\n\
         Accept: application/json\r\n\
         Accept-Encoding: identity\r\n\
         Connection: close\r\n",
        ep.host_header
    );
    if let Some(b) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");

    let write_deadline = Instant::now() + Duration::from_secs(5);
    write_all_with_deadline(&mut stream, req.as_bytes(), write_deadline)?;
    if let Some(b) = body {
        write_all_with_deadline(&mut stream, b, write_deadline)?;
    }
    let _ = stream.flush();

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let max_wire = MAX_LLM_RESPONSE_BYTES + 16 * 1024;
    let deadline = Instant::now() + read_timeout;
    let mut parsed_hdr: Option<(usize, u16, bool, Option<usize>)> = None;

    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("local LLM server timed out".into());
        }
        let rem = deadline
            .saturating_duration_since(now)
            .max(Duration::from_millis(1));
        let _ = stream.set_read_timeout(Some(rem));
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > max_wire {
                    return Err("local LLM server response exceeded 256 KiB cap".into());
                }
                raw.extend_from_slice(&buf[..n]);
                if parsed_hdr.is_none() {
                    if let Some(hdr_end) = find_crlf_crlf(&raw) {
                        if hdr_end > 16 * 1024 {
                            return Err("local LLM server response headers too large".into());
                        }
                        let (status, is_chunked, content_len) =
                            parse_llm_response_headers(&raw[..hdr_end])?;
                        parsed_hdr = Some((hdr_end, status, is_chunked, content_len));
                    } else if raw.len() > 16 * 1024 {
                        return Err("local LLM server response headers too large".into());
                    }
                }
                if let Some((hdr_end, _, is_chunked, content_len)) = parsed_hdr {
                    let body_so_far = &raw[hdr_end + 4..];
                    if let Some(cl) = content_len {
                        if body_so_far.len() >= cl {
                            break;
                        }
                    } else if is_chunked && chunked_stream_complete(body_so_far) {
                        break;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err("local LLM server timed out".into());
            }
            Err(e) => return Err(format!("failed reading local LLM response: {e}")),
        }
    }

    let (hdr_end, status, is_chunked, content_len) = match parsed_hdr {
        Some(h) => h,
        None => {
            let Some(hdr_end) = find_crlf_crlf(&raw) else {
                return Err("malformed HTTP response from local LLM server".into());
            };
            if hdr_end > 16 * 1024 {
                return Err("local LLM server response headers too large".into());
            }
            let (status, is_chunked, content_len) = parse_llm_response_headers(&raw[..hdr_end])?;
            (hdr_end, status, is_chunked, content_len)
        }
    };

    let body_bytes = &raw[hdr_end + 4..];
    let decoded = if is_chunked {
        decode_chunked_body(body_bytes, MAX_LLM_RESPONSE_BYTES)?
    } else if let Some(cl) = content_len {
        if body_bytes.len() < cl {
            return Err("truncated HTTP response body from local LLM server".into());
        }
        body_bytes[..cl].to_vec()
    } else {
        if body_bytes.len() > MAX_LLM_RESPONSE_BYTES {
            return Err("local LLM server response body too large".into());
        }
        body_bytes.to_vec()
    };

    Ok((status, String::from_utf8_lossy(&decoded).to_string()))
}

fn parse_llm_response_headers(hdr_bytes: &[u8]) -> Result<(u16, bool, Option<usize>), String> {
    let hdr_text = String::from_utf8_lossy(hdr_bytes);
    let mut lines = hdr_text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "missing HTTP status line from local LLM server".to_string())?;
    let mut status_parts = status_line.split_whitespace();
    let proto = status_parts
        .next()
        .ok_or_else(|| "missing HTTP version from local LLM server".to_string())?;
    if proto != "HTTP/1.1" && proto != "HTTP/1.0" {
        return Err("invalid HTTP version from local LLM server".into());
    }
    let status_str = status_parts
        .next()
        .ok_or_else(|| "missing HTTP status code from local LLM server".to_string())?;
    if status_str.len() != 3 || !status_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid HTTP status code from local LLM server".into());
    }
    let status: u16 = status_str
        .parse()
        .map_err(|_| "invalid HTTP status code from local LLM server".to_string())?;
    if (300..400).contains(&status) {
        return Err("local LLM server redirects are blocked for security".into());
    }

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        let Some((key, v)) = line.split_once(':') else {
            return Err("malformed response header from local LLM server".into());
        };
        if key.is_empty()
            || !key.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.'
                            | b'^' | b'_' | b'`' | b'|' | b'~'
                    )
            })
        {
            return Err("invalid response header name from local LLM server".into());
        }
        let val = v.trim();
        if key.eq_ignore_ascii_case("transfer-encoding") {
            if is_chunked || !val.eq_ignore_ascii_case("chunked") {
                return Err("unsupported Transfer-Encoding from local LLM server".into());
            }
            is_chunked = true;
        } else if key.eq_ignore_ascii_case("content-length") {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err("invalid Content-Length from local LLM server".into());
            }
            let parsed = val
                .parse::<usize>()
                .map_err(|_| "invalid Content-Length from local LLM server".to_string())?;
            if parsed > MAX_LLM_RESPONSE_BYTES {
                return Err("local LLM server response body too large".into());
            }
            if let Some(prev) = content_length {
                if prev != parsed {
                    return Err("conflicting Content-Length from local LLM server".into());
                }
            }
            content_length = Some(parsed);
        }
    }
    if is_chunked && content_length.is_some() {
        return Err("ambiguous response framing from local LLM server".into());
    }
    Ok((status, is_chunked, content_length))
}

fn chunked_stream_complete(input: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut chunks = 0usize;
    let mut decoded_bytes = 0usize;
    while pos < input.len() {
        let Some(rel_end) = input[pos..].windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let size_line = String::from_utf8_lossy(&input[pos..pos + rel_end]);
        let hex_part = size_line
            .split(';')
            .next()
            .unwrap_or("")
            .trim_end_matches(|c| c == ' ' || c == '\t');
        if hex_part.is_empty()
            || hex_part.len() > 16
            || !hex_part.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return true; // Let decode_chunked_body surface the framing error immediately.
        }
        let Ok(sz) = usize::from_str_radix(hex_part, 16) else {
            return true;
        };
        pos += rel_end + 2;
        if sz == 0 {
            // Require terminating blank line (\r\n) after zero-length chunk / trailers.
            let rest = &input[pos..];
            return rest.starts_with(b"\r\n") || rest.windows(4).any(|w| w == b"\r\n\r\n");
        }
        chunks += 1;
        decoded_bytes = decoded_bytes.saturating_add(sz);
        if chunks > MAX_LLM_CHUNKS || sz > MAX_LLM_RESPONSE_BYTES || decoded_bytes > MAX_LLM_RESPONSE_BYTES {
            return true;
        }
        if pos.saturating_add(sz).saturating_add(2) > input.len() {
            return false;
        }
        pos += sz + 2;
    }
    false
}

fn find_crlf_crlf(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n")
}

fn decode_chunked_body(input: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut chunk_count = 0usize;
    let mut saw_terminator = false;
    while pos < input.len() {
        let Some(rel_end) = input[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("truncated chunk size line from local LLM server".into());
        };
        let size_line = String::from_utf8_lossy(&input[pos..pos + rel_end]);
        let hex_part = size_line
            .split(';')
            .next()
            .unwrap_or("")
            .trim_end_matches(|c| c == ' ' || c == '\t');
        if hex_part.is_empty()
            || hex_part.len() > 16
            || !hex_part.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid chunk size from local LLM server".into());
        }
        let sz = usize::from_str_radix(hex_part, 16)
            .map_err(|_| "invalid chunk size from local LLM server".to_string())?;
        pos += rel_end + 2;
        if sz == 0 {
            let rest = &input[pos..];
            if !(rest.starts_with(b"\r\n") || rest.windows(4).any(|w| w == b"\r\n\r\n")) {
                return Err("unterminated final chunk from local LLM server".into());
            }
            saw_terminator = true;
            break;
        }
        chunk_count += 1;
        if chunk_count > MAX_LLM_CHUNKS {
            return Err("chunked response from local LLM server exceeded chunk limit".into());
        }
        if out.len().saturating_add(sz) > max_bytes {
            return Err("chunked response from local LLM server exceeded cap".into());
        }
        if pos + sz + 2 > input.len() {
            return Err("truncated chunked response from local LLM server".into());
        }
        out.extend_from_slice(&input[pos..pos + sz]);
        pos += sz;
        if input.get(pos..pos + 2) != Some(b"\r\n") {
            return Err("missing CRLF after chunk payload from local LLM server".into());
        }
        pos += 2;
    }
    if !saw_terminator {
        return Err("truncated chunked response missing terminating zero chunk".into());
    }
    Ok(out)
}

/// Extracts proposed wall segments from raw LLM output (handling <think> tags, markdown fences, or raw JSON).
pub fn extract_proposed_walls_from_text(raw: &str) -> Result<Vec<ProposedWall>, String> {
    let cleaned = strip_think_blocks(raw);
    let candidate = extract_code_fence(&cleaned).unwrap_or_else(|| cleaned.trim().to_string());

    let parsed = json::parse(&candidate)
        .or_else(|_| {
            if let (Some(a), Some(b)) = (candidate.find('{'), candidate.rfind('}')) {
                if a < b {
                    if let Ok(v) = json::parse(&candidate[a..=b]) {
                        return Ok(v);
                    }
                }
            }
            if let (Some(a), Some(b)) = (candidate.find('['), candidate.rfind(']')) {
                if a < b {
                    return json::parse(&candidate[a..=b]);
                }
            }
            Err("no JSON payload found".to_string())
        })
        .map_err(|_| "LLM output did not contain valid JSON wall segments".to_string())?;

    parse_proposed_walls_json(&parsed)
}

/// Parses proposed wall segments from either `{"walls": [...]}` or `[...]`.
pub fn parse_proposed_walls_json(j: &Json) -> Result<Vec<ProposedWall>, String> {
    let arr = if let Some(a) = j.as_arr() {
        a
    } else if let Some(a) = j.get("walls").and_then(|v| v.as_arr()) {
        a
    } else {
        return Err("expected JSON array or object with \"walls\" array".into());
    };

    let mut out = Vec::new();
    for item in arr.iter().take(64) {
        let Some(x1) = item.get_f64("x1") else {
            continue;
        };
        let Some(y1) = item.get_f64("y1") else {
            continue;
        };
        let Some(x2) = item.get_f64("x2") else {
            continue;
        };
        let Some(y2) = item.get_f64("y2") else {
            continue;
        };
        if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
            continue;
        }
        let kind = item
            .get_str("kind")
            .unwrap_or("partition")
            .trim()
            .to_ascii_lowercase();
        let material = item
            .get_str("material")
            .unwrap_or("drywall")
            .trim()
            .to_ascii_lowercase();
        let confidence = item.get_f64("confidence").filter(|c| c.is_finite()).unwrap_or(0.78);
        out.push(ProposedWall {
            x1,
            y1,
            x2,
            y2,
            kind,
            material,
            confidence,
        });
    }
    Ok(out)
}

fn strip_think_blocks(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut pos = 0usize;
    while let Some(rel_start) = lower[pos..].find("<think>") {
        let start = pos + rel_start;
        out.push_str(&s[pos..start]);
        if let Some(rel_end) = lower[start..].find("</think>") {
            pos = start + rel_end + "</think>".len();
        } else {
            pos = s.len();
            break;
        }
    }
    if pos < s.len() {
        out.push_str(&s[pos..]);
    }
    out
}

fn extract_code_fence(s: &str) -> Option<String> {
    let start = s.find("```")?;
    let after = &s[start + 3..];
    let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
    let body = &after[body_start..];
    let end = body.find("```")?;
    Some(body[..end].trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_loopback_endpoint_ssrf_guard() {
        let ep = parse_loopback_endpoint("http://127.0.0.1:1234").expect("127.0.0.1 valid");
        assert_eq!(ep.display_base, "http://127.0.0.1:1234");

        let ep2 = parse_loopback_endpoint("http://localhost:11434/v1/chat/completions")
            .expect("localhost /v1/chat/completions valid");
        assert_eq!(ep2.display_base, "http://localhost:11434");

        let ep3 = parse_loopback_endpoint("http://[::1]:1234/v1").expect("ipv6 loopback valid");
        assert_eq!(ep3.display_base, "http://[::1]:1234");

        for bad in [
            "https://127.0.0.1:1234",
            "http://192.168.1.50:1234",
            "http://169.254.169.254/latest/meta-data",
            "http://evil.example:1234",
            "http://0.0.0.0:1234",
            "http://user:pass@127.0.0.1:1234",
            "http://127.0.0.1:8080/api/floorplan",
            "http://127.0.0.1:1234/?evil=1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
        ] {
            assert!(
                parse_loopback_endpoint(bad).is_err(),
                "expected SSRF guard to reject {bad}"
            );
        }
    }

    #[test]
    fn test_extract_proposed_walls_fences_and_think() {
        let raw = "<think>analyzing walls</think>\n```json\n{\"walls\":[{\"x1\":1.0,\"y1\":2.0,\"x2\":5.0,\"y2\":2.0,\"kind\":\"boundary\",\"material\":\"concrete\",\"confidence\":0.9}]}\n```";
        let walls = extract_proposed_walls_from_text(raw).expect("parse fenced JSON");
        assert_eq!(walls.len(), 1);
        assert_eq!(walls[0].kind, "boundary");
        assert_eq!(walls[0].material, "concrete");
        assert!((walls[0].x2 - 5.0).abs() < 1e-6);
    }

    #[test]
    fn test_decode_chunked_body_strict_hex_and_cap() {
        let ok = decode_chunked_body(b"4\r\ntest\r\n0\r\n\r\n", 1024).expect("valid chunk");
        assert_eq!(ok, b"test");
        assert!(decode_chunked_body(b"+4\r\ntest\r\n0\r\n\r\n", 1024).is_err(), "signed + hex must fail");
        assert!(decode_chunked_body(b"-4\r\ntest\r\n0\r\n\r\n", 1024).is_err(), "signed - hex must fail");
        assert!(decode_chunked_body(b"zzzz\r\ntest\r\n0\r\n\r\n", 1024).is_err(), "non-hex must fail");
        assert!(decode_chunked_body(b"10\r\n0123456789abcdef\r\n0\r\n\r\n", 8).is_err(), "cap exceeded must fail");
        assert!(decode_chunked_body(b" 4\r\ntest\r\n0\r\n\r\n", 1024).is_err(), "leading space on chunk size must fail");

        // Single-pass O(N) strip_think_blocks stress test (no quadratic blowup).
        let repeated = "<think>x</think>".repeat(10_000) + r#"{"walls":[]}"#;
        let stripped = strip_think_blocks(&repeated);
        assert_eq!(stripped, r#"{"walls":[]}"#);
    }
}
