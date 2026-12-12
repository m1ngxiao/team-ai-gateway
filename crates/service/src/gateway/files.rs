use codexmanager_core::storage::{now_ts, Account, ApiKey, OpenaiFileBinding, Storage, Token};
use rand::RngCore;
use reqwest::header::{HeaderName, HeaderValue, ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response};

const DEFAULT_FILES_MAX_UPLOAD_BYTES: usize = 256 * 1024 * 1024;
const MAX_JSON_FILES_BODY_BYTES: usize = 2 * 1024 * 1024;
const ENV_FILES_MAX_UPLOAD_BYTES: &str = "CODEXMANAGER_FILES_MAX_UPLOAD_BYTES";
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const FINALIZE_RETRY_DELAY: Duration = Duration::from_millis(250);
const MAX_BLOB_UPLOAD_ATTEMPTS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
enum FilesRoute {
    Collection,
    Item(String),
    Uploaded(String),
}

fn is_valid_file_id(file_id: &str) -> bool {
    let trimmed = file_id.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 128
        && !trimmed.contains("..")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn normalize_files_path(raw_url: &str) -> String {
    let path_only = raw_url.split('?').next().unwrap_or(raw_url);
    let path_only = path_only.strip_prefix("/v1/v1/").map(|rest| format!("/v1/{rest}")).unwrap_or_else(|| path_only.to_string());
    if path_only == "/files" {
        return "/v1/files".to_string();
    }
    if let Some(rest) = path_only.strip_prefix("/files/") {
        return format!("/v1/files/{rest}");
    }
    path_only
}

fn parse_files_route(raw_url: &str) -> Option<FilesRoute> {
    let normalized = normalize_files_path(raw_url);
    if normalized == "/v1/files" {
        return Some(FilesRoute::Collection);
    }
    let rest = normalized.strip_prefix("/v1/files/")?;
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        None => is_valid_file_id(rest).then(|| FilesRoute::Item(rest.to_string())),
        Some((file_id, "uploaded")) if is_valid_file_id(file_id) => {
            Some(FilesRoute::Uploaded(file_id.to_string()))
        }
        _ => None,
    }
}

pub(crate) fn resolve_chatgpt_files_base(upstream_base: &str) -> String {
    let trimmed = upstream_base.trim().trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/backend-api/codex") {
        return format!("{prefix}/backend-api");
    }
    trimmed.to_string()
}

fn max_files_upload_bytes() -> usize {
    std::env::var(ENV_FILES_MAX_UPLOAD_BYTES)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_FILES_MAX_UPLOAD_BYTES)
}

fn generate_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn header_value(request: &Request, name: &'static str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str().trim().to_string())
        .filter(|v| !v.is_empty())
}

fn read_bounded_body(request: &mut Request, max_bytes: usize) -> Result<Vec<u8>, (u16, String)> {
    let mut out = Vec::new();
    let mut limited = request.as_reader().take((max_bytes as u64).saturating_add(1));
    limited
        .read_to_end(&mut out)
        .map_err(|err| (400, format!("read request body failed: {err}")))?;
    if out.len() > max_bytes {
        return Err((
            413,
            super::bilingual_error(
                format!("上传文件超出大小上限（{} 字节）", max_bytes),
                format!("file upload exceeds maximum size ({max_bytes} bytes)"),
            ),
        ));
    }
    Ok(out)
}

fn respond_json_bytes(request: Request, status: u16, body: Vec<u8>) -> Result<(), String> {
    let mut response = Response::from_data(body).with_status_code(status);
    if let Ok(header) = Header::from_bytes(b"Content-Type", b"application/json; charset=utf-8") {
        response.add_header(header);
    }
    let _ = request.respond(response);
    Ok(())
}

fn respond_json_value(request: Request, status: u16, value: Value) -> Result<(), String> {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    respond_json_bytes(request, status, body)
}

fn respond_json_error(request: Request, status: u16, message: &str) -> Result<(), String> {
    respond_json_value(
        request,
        status,
        json!({
            "error": {
                "message": message,
                "type": if status >= 500 { "server_error" } else { "invalid_request_error" }
            }
        }),
    )
}

fn file_object_json(binding: &OpenaiFileBinding) -> Value {
    json!({
        "id": binding.file_id,
        "file_id": binding.file_id,
        "uri": format!("sediment://{}", binding.file_id),
        "object": "file",
        "bytes": binding.byte_size.unwrap_or(0),
        "created_at": binding.created_at,
        "filename": binding.file_name.as_deref().unwrap_or("file"),
        "purpose": binding.purpose.as_deref().unwrap_or("user_data"),
        "status": binding.status,
    })
}

fn resolve_account_bearer(
    storage: &Storage,
    account: &Account,
    token: &mut Token,
) -> Result<String, String> {
    let trimmed = token.access_token.trim();
    if !trimmed.is_empty()
        && codexmanager_core::auth::extract_token_exp(trimmed)
            .map_or(true, |exp| exp > now_ts() + 60)
    {
        return Ok(trimmed.to_string());
    }
    super::gateway_resolve_openai_bearer_token(storage, account, token)
}

fn official_chatgpt_account_id<'a>(account: &'a Account, upstream_base: &str) -> Option<&'a str> {
    if !super::gateway_should_send_chatgpt_account_header(upstream_base) {
        return None;
    }
    account
        .chatgpt_account_id
        .as_deref()
        .or(account.workspace_id.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}


fn build_tiny_probe_wav_data_url() -> String {
    use base64::Engine as _;
    // 100ms 16kHz 16-bit mono PCM silence WAV (44-byte RIFF header + 3200 bytes PCM)
    let sample_rate: u32 = 16_000;
    let num_samples: usize = 1_600;
    let data_bytes: u32 = (num_samples * 2) as u32;
    let riff_size: u32 = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.resize(44 + data_bytes as usize, 0u8);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&wav);
    format!("data:audio/wav;base64,{encoded}")
}

fn probe_chatgpt_account_media_capability(
    upstream_base: &str,
    account: &Account,
    bearer: &str,
    cap: super::account_capabilities::AccountCapability,
) -> super::account_capabilities::CapabilityStatus {
    use super::account_capabilities::{
        capability_status, detect_unsupported_capability_from_error,
        mark_account_capability_supported, mark_account_capability_unsupported,
        AccountCapability, CapabilityStatus,
    };

    if cap != AccountCapability::NativeAudioInput
        || !super::upstream::config::is_chatgpt_backend_base(upstream_base)
    {
        return capability_status(account.id.as_str(), cap);
    }

    let client = match super::upstream_client_for_account(account.id.as_str()) {
        Ok(c) => c,
        Err(_) => return CapabilityStatus::Unknown,
    };
    let url = format!("{}/responses", upstream_base.trim().trim_end_matches('/'));
    let payload = json!({
        "model": "gpt-6.3-astra",
        "instructions": "Reply OK.",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [
                { "type": "input_text", "text": "OK" },
                { "type": "input_audio", "audio_url": build_tiny_probe_wav_data_url() }
            ]
        }],
        "tools": [],
        "tool_choice": "auto",
        "parallel_tool_calls": false,
        "reasoning": { "effort": "low" },
        "store": false,
        "stream": true,
        "include": []
    });

    let mut req = client
        .post(&url)
        .timeout(Duration::from_secs(10))
        .header(
            AUTHORIZATION,
            crate::agent_identity::format_upstream_authorization(bearer),
        )
        .header(ACCEPT, "text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, super::current_gateway_user_agent())
        .header("originator", super::current_wire_originator());
    if let Some(cgpt_id) = official_chatgpt_account_id(account, upstream_base) {
        req = req.header("ChatGPT-Account-ID", cgpt_id);
    }

    match req.json(&payload).send() {
        Ok(resp) if resp.status().is_success() => {
            drop(resp);
            mark_account_capability_supported(account.id.as_str(), cap);
            log::info!(
                "event=gateway_files_capability_probe account_id={} capability={} status=supported",
                account.id,
                cap.as_str()
            );
            CapabilityStatus::Supported
        }
        Ok(resp) if matches!(resp.status().as_u16(), 400 | 422) => {
            let status = resp.status().as_u16();
            let mut buf = Vec::new();
            let _ = resp.take(2048).read_to_end(&mut buf);
            let err_text = String::from_utf8_lossy(&buf);
            if detect_unsupported_capability_from_error(status, err_text.as_ref()) == Some(cap) {
                mark_account_capability_unsupported(account.id.as_str(), cap);
                log::warn!(
                    "event=gateway_files_capability_probe account_id={} capability={} status=unsupported",
                    account.id,
                    cap.as_str()
                );
                CapabilityStatus::Unsupported
            } else {
                CapabilityStatus::Unknown
            }
        }
        Ok(_) | Err(_) => CapabilityStatus::Unknown,
    }
}

fn select_candidates_for_file_upload(
    storage: &Storage,
    upstream_base: &str,
    candidates: Vec<(Account, Token)>,
    required_cap: Option<super::account_capabilities::AccountCapability>,
) -> Vec<(Account, Token)> {
    use super::account_capabilities::{capability_status, CapabilityStatus};

    let Some(cap) = required_cap else {
        return candidates;
    };
    if candidates.len() <= 1 || !super::upstream::config::is_chatgpt_backend_base(upstream_base) {
        return candidates;
    }

    let fallback = candidates.clone();
    let mut deferred_unsupported = Vec::new();
    let mut iter = candidates.into_iter();
    while let Some((account, mut token)) = iter.next() {
        match capability_status(account.id.as_str(), cap) {
            CapabilityStatus::Supported => {
                let mut ordered = vec![(account, token)];
                ordered.extend(iter);
                ordered.extend(deferred_unsupported);
                return ordered;
            }
            CapabilityStatus::Unsupported => {
                deferred_unsupported.push((account, token));
            }
            CapabilityStatus::Unknown => {
                let probe_status = match resolve_account_bearer(storage, &account, &mut token) {
                    Ok(bearer) => probe_chatgpt_account_media_capability(
                        upstream_base,
                        &account,
                        bearer.as_str(),
                        cap,
                    ),
                    Err(_) => CapabilityStatus::Unknown,
                };
                match probe_status {
                    CapabilityStatus::Unsupported => {
                        deferred_unsupported.push((account, token));
                    }
                    CapabilityStatus::Supported | CapabilityStatus::Unknown => {
                        let mut ordered = vec![(account, token)];
                        ordered.extend(iter);
                        ordered.extend(deferred_unsupported);
                        return ordered;
                    }
                }
            }
        }
    }
    fallback
}

fn prioritize_thread_bound_account(
    storage: &Storage,
    api_key: &ApiKey,
    incoming_headers: &super::IncomingHeaderSnapshot,
    codex_thread_id: Option<&str>,
    candidates: &mut Vec<(Account, Token)>,
) {
    let candidate_conv_ids = [
        codex_thread_id.map(str::trim).filter(|v| !v.is_empty()),
        incoming_headers.conversation_id(),
        incoming_headers.session_affinity(),
    ];
    for conv_id in candidate_conv_ids.into_iter().flatten() {
        if let Ok(Some(binding)) =
            storage.get_conversation_binding(api_key.key_hash.as_str(), conv_id)
        {
            if let Some(pos) = candidates
                .iter()
                .position(|(acc, _)| acc.id == binding.account_id)
            {
                if pos > 0 {
                    let chosen = candidates.remove(pos);
                    candidates.insert(0, chosen);
                }
                return;
            }
        }
    }
}

fn load_bound_account_and_token(
    storage: &Storage,
    account_id: &str,
) -> Result<Option<(Account, Token)>, String> {
    let list = storage
        .list_gateway_candidates_unfiltered_for_accounts(&[account_id.to_string()])
        .map_err(|err| format!("load file-bound account failed: {err}"))?;
    Ok(list.into_iter().find(|(acc, _)| acc.id == account_id))
}

#[derive(Debug)]
struct ParsedMultipartFile {
    file_name: String,
    content_type: Option<String>,
    purpose: String,
    bytes: Vec<u8>,
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((key, val)) = trimmed.split_once('=') {
            if key.trim().eq_ignore_ascii_case("boundary") {
                let boundary = val.trim().trim_matches('"').trim();
                if !boundary.is_empty() {
                    return Some(boundary.to_string());
                }
            }
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start >= haystack.len() || haystack.len() < needle.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|pos| start + pos)
}

fn parse_disposition_param(header_val: &str, param: &str) -> Option<String> {
    for seg in header_val.split(';').skip(1) {
        let trimmed = seg.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case(param) {
                let unquoted = v.trim().trim_matches('"').trim();
                if !unquoted.is_empty() {
                    return Some(unquoted.to_string());
                }
            }
        }
    }
    None
}

fn parse_multipart_file_upload(
    body: &[u8],
    content_type: &str,
) -> Result<ParsedMultipartFile, String> {
    let boundary = extract_multipart_boundary(content_type)
        .ok_or_else(|| "missing multipart boundary in Content-Type".to_string())?;
    let marker = format!("--{boundary}").into_bytes();
    let delim = format!("\r\n--{boundary}").into_bytes();
    let mut cursor = find_bytes(body, &marker, 0)
        .ok_or_else(|| "multipart opening boundary not found".to_string())?
        + marker.len();

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name: Option<String> = None;
    let mut part_content_type: Option<String> = None;
    let mut purpose: Option<String> = None;

    loop {
        if body.get(cursor..cursor + 2) == Some(b"--") {
            break;
        }
        if body.get(cursor..cursor + 2) == Some(b"\r\n") {
            cursor += 2;
        } else if body.get(cursor..cursor + 1) == Some(b"\n") {
            cursor += 1;
        } else {
            return Err("malformed multipart boundary delimiter".to_string());
        }

        let (header_end, body_start) = if let Some(pos) = find_bytes(body, b"\r\n\r\n", cursor) {
            (pos, pos + 4)
        } else if let Some(pos) = find_bytes(body, b"\n\n", cursor) {
            (pos, pos + 2)
        } else {
            return Err("malformed multipart part headers".to_string());
        };

        let headers_str = String::from_utf8_lossy(&body[cursor..header_end]);
        let next_pos = find_bytes(body, &delim, body_start)
            .or_else(|| find_bytes(body, &marker, body_start))
            .ok_or_else(|| "closing multipart boundary not found".to_string())?;
        let part_data = if body[next_pos..].starts_with(&delim) {
            &body[body_start..next_pos]
        } else {
            body[body_start..next_pos]
                .strip_suffix(b"\r\n")
                .or_else(|| body[body_start..next_pos].strip_suffix(b"\n"))
                .unwrap_or(&body[body_start..next_pos])
        };

        let mut field_name = None;
        let mut filename = None;
        let mut ctype = None;
        for line in headers_str.lines() {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-disposition") {
                    field_name = parse_disposition_param(v, "name");
                    filename = parse_disposition_param(v, "filename");
                } else if k.trim().eq_ignore_ascii_case("content-type") {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        ctype = Some(trimmed.to_string());
                    }
                }
            }
        }

        match field_name.as_deref() {
            Some("file") => {
                file_bytes = Some(part_data.to_vec());
                file_name = filename;
                part_content_type = ctype;
            }
            Some("purpose") => {
                let p = String::from_utf8_lossy(part_data).trim().to_string();
                if !p.is_empty() {
                    purpose = Some(p);
                }
            }
            _ => {}
        }

        cursor = if body[next_pos..].starts_with(&delim) {
            next_pos + delim.len()
        } else {
            next_pos + marker.len()
        };
    }

    let bytes = file_bytes.ok_or_else(|| "multipart form missing required `file` field".to_string())?;
    let file_name = file_name
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "upload.bin".to_string());
    Ok(ParsedMultipartFile {
        file_name,
        content_type: part_content_type,
        purpose: purpose.unwrap_or_else(|| "user_data".to_string()),
        bytes,
    })
}

fn log_file_request(
    storage: &Storage,
    trace_id: &str,
    key_id: &str,
    account_id: Option<&str>,
    path: &str,
    method: &str,
    status: u16,
    error: Option<&str>,
    started_at: Instant,
) {
    super::write_request_log(
        storage,
        super::request_log::RequestLogTraceContext {
            trace_id: Some(trace_id),
            original_path: Some(path),
            adapted_path: Some(path),
            request_type: Some("http"),
            gateway_mode: Some("files"),
            route_strategy: Some("file_id_affinity"),
            route_source: Some("file_binding"),
            ..Default::default()
        },
        Some(key_id),
        account_id,
        path,
        method,
        None,
        None,
        None,
        Some(status),
        super::request_log::RequestLogUsage::default(),
        error,
        Some(started_at.elapsed().as_millis()),
    );
}

fn should_failover_create_status(status: u16) -> bool {
    matches!(status, 401 | 403 | 429 | 500..=599)
}

fn send_sediment_create(
    client: &reqwest::blocking::Client,
    files_base: &str,
    upstream_base: &str,
    account: &Account,
    bearer: &str,
    payload: &Value,
) -> Result<(u16, Vec<u8>), String> {
    let url = format!("{files_base}/files");
    let mut req = client
        .post(&url)
        .timeout(Duration::from_secs(60))
        .header(
            AUTHORIZATION,
            crate::agent_identity::format_upstream_authorization(bearer),
        )
        .header(ACCEPT, "application/json")
        .header(ACCEPT_ENCODING, "identity")
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, super::current_gateway_user_agent())
        .header("originator", super::current_wire_originator());
    if let Some(cgpt_id) = official_chatgpt_account_id(account, upstream_base) {
        req = req.header("ChatGPT-Account-ID", cgpt_id);
    }
    let resp = req
        .json(payload)
        .send()
        .map_err(|err| format!("upstream POST /files failed: {err}"))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .map_err(|err| format!("read upstream POST /files body failed: {err}"))?
        .to_vec();
    Ok((status, bytes))
}

fn send_sediment_finalize(
    client: &reqwest::blocking::Client,
    files_base: &str,
    upstream_base: &str,
    account: &Account,
    bearer: &str,
    file_id: &str,
    payload: &Value,
) -> Result<(u16, Vec<u8>), String> {
    let url = format!("{files_base}/files/{file_id}/uploaded");
    let mut req = client
        .post(&url)
        .timeout(Duration::from_secs(60))
        .header(
            AUTHORIZATION,
            crate::agent_identity::format_upstream_authorization(bearer),
        )
        .header(ACCEPT, "application/json")
        .header(ACCEPT_ENCODING, "identity")
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, super::current_gateway_user_agent())
        .header("originator", super::current_wire_originator());
    if let Some(cgpt_id) = official_chatgpt_account_id(account, upstream_base) {
        req = req.header("ChatGPT-Account-ID", cgpt_id);
    }
    let resp = req
        .json(payload)
        .send()
        .map_err(|err| format!("upstream POST /files/{file_id}/uploaded failed: {err}"))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .map_err(|err| format!("read upstream finalize body failed: {err}"))?
        .to_vec();
    Ok((status, bytes))
}

fn upload_blob_to_presigned_url(
    client: &reqwest::blocking::Client,
    upload_url: &str,
    upload_headers: Option<&HashMap<String, String>>,
    fallback_content_type: Option<&str>,
    bytes: &[u8],
) -> Result<(), String> {
    let mut last_err = String::new();
    for attempt in 1..=MAX_BLOB_UPLOAD_ATTEMPTS {
        let mut req = client
            .put(upload_url)
            .timeout(Duration::from_secs(300))
            .header("x-ms-blob-type", "BlockBlob")
            .header("x-ms-client-request-id", generate_uuid_v4())
            .header(CONTENT_LENGTH, bytes.len());
        let mut has_content_type = false;
        if let Some(headers) = upload_headers {
            for (k, v) in headers {
                if k.eq_ignore_ascii_case("authorization")
                    || k.eq_ignore_ascii_case("chatgpt-account-id")
                {
                    continue;
                }
                if k.eq_ignore_ascii_case("content-type") {
                    has_content_type = true;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    req = req.header(name, val);
                }
            }
        }
        if !has_content_type {
            if let Some(ct) = fallback_content_type.filter(|v| !v.trim().is_empty()) {
                req = req.header(CONTENT_TYPE, ct);
            }
        }
        match req.body(bytes.to_vec()).send() {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => {
                let status = resp.status().as_u16();
                let body_snippet = resp.text().unwrap_or_default();
                last_err = format!(
                    "presigned blob PUT returned HTTP {status}: {}",
                    body_snippet.chars().take(240).collect::<String>()
                );
                if !matches!(status, 502 | 503 | 504) || attempt == MAX_BLOB_UPLOAD_ATTEMPTS {
                    return Err(last_err);
                }
            }
            Err(err) => {
                last_err = format!("presigned blob PUT transport error: {err}");
                if attempt == MAX_BLOB_UPLOAD_ATTEMPTS {
                    return Err(last_err);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200 * attempt as u64));
    }
    Err(last_err)
}

fn handle_json_sediment_create(
    mut request: Request,
    storage: &Storage,
    incoming_headers: &super::IncomingHeaderSnapshot,
    api_key: &ApiKey,
    trace_id: &str,
    started_at: Instant,
) -> Result<(), String> {
    let raw_body = match read_bounded_body(&mut request, MAX_JSON_FILES_BODY_BYTES) {
        Ok(b) => b,
        Err((status, msg)) => {
            log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", status, Some(&msg), started_at);
            return respond_json_error(request, status, &msg);
        }
    };
    let mut payload: Value = match serde_json::from_slice(&raw_body) {
        Ok(v) => v,
        Err(err) => {
            let msg = format!("invalid JSON body for POST /v1/files: {err}");
            log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 400, Some(&msg), started_at);
            return respond_json_error(request, 400, &msg);
        }
    };
    let Some(obj) = payload.as_object_mut() else {
        let msg = "POST /v1/files JSON body must be an object";
        log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 400, Some(msg), started_at);
        return respond_json_error(request, 400, msg);
    };
    obj.entry("use_case".to_string())
        .or_insert_with(|| Value::String("codex".to_string()));
    let codex_thread_id = obj
        .get("codex_thread_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let file_name = obj
        .get("file_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let file_size = obj.get("file_size").and_then(Value::as_i64);
    let purpose = obj
        .get("use_case")
        .and_then(Value::as_str)
        .map(str::to_string);

    let upstream_base = super::gateway_resolve_effective_upstream_base(api_key);
    let files_base = resolve_chatgpt_files_base(upstream_base.as_str());
    let mut candidates = match super::gateway_collect_routed_candidates_with_log_source(
        storage,
        api_key.id.as_str(),
        None,
    ) {
        Ok(routed) => routed.candidates,
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 503, Some(&err), started_at);
            return respond_json_error(request, 503, &err);
        }
    };
    if candidates.is_empty() {
        let msg = super::bilingual_error("没有可用的上游账号", "no available upstream accounts");
        log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 503, Some(&msg), started_at);
        return respond_json_error(request, 503, &msg);
    }
    prioritize_thread_bound_account(
        storage,
        api_key,
        incoming_headers,
        codex_thread_id.as_deref(),
        &mut candidates,
    );
    let required_media_cap = super::account_capabilities::detect_file_upload_capability(
        file_name.as_deref(),
        obj.get("mime_type").and_then(Value::as_str),
    );
    let candidates = select_candidates_for_file_upload(
        storage,
        upstream_base.as_str(),
        candidates,
        required_media_cap,
    );

    let mut last_error: Option<(u16, String)> = None;
    for (account, mut token) in candidates {
        let bearer = match resolve_account_bearer(storage, &account, &mut token) {
            Ok(b) => b,
            Err(err) => {
                last_error = Some((502, err));
                continue;
            }
        };
        let client = match super::upstream_client_for_account(account.id.as_str()) {
            Ok(c) => c,
            Err(err) => {
                last_error = Some((502, err));
                continue;
            }
        };
        match send_sediment_create(
            &client,
            files_base.as_str(),
            upstream_base.as_str(),
            &account,
            bearer.as_str(),
            &payload,
        ) {
            Ok((status, resp_bytes)) if (200..300).contains(&status) => {
                if let Ok(resp_json) = serde_json::from_slice::<Value>(&resp_bytes) {
                    if let Some(file_id) = resp_json
                        .get("file_id")
                        .or_else(|| resp_json.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                    {
                        let now = now_ts();
                        let _ = storage.upsert_openai_file_binding(&OpenaiFileBinding {
                            file_id: file_id.to_string(),
                            platform_key_hash: api_key.key_hash.clone(),
                            account_id: account.id.clone(),
                            file_name: file_name.clone(),
                            mime_type: None,
                            purpose: purpose.clone(),
                            byte_size: file_size,
                            status: "pending_upload".to_string(),
                            created_at: now,
                            updated_at: now,
                            last_used_at: now,
                        });
                    }
                }
                log_file_request(
                    storage,
                    trace_id,
                    &api_key.id,
                    Some(account.id.as_str()),
                    "/v1/files",
                    "POST",
                    status,
                    None,
                    started_at,
                );
                return respond_json_bytes(request, status, resp_bytes);
            }
            Ok((status, resp_bytes)) if !should_failover_create_status(status) => {
                let err_txt = String::from_utf8_lossy(&resp_bytes).chars().take(240).collect::<String>();
                log_file_request(
                    storage,
                    trace_id,
                    &api_key.id,
                    Some(account.id.as_str()),
                    "/v1/files",
                    "POST",
                    status,
                    Some(err_txt.as_str()),
                    started_at,
                );
                return respond_json_bytes(request, status, resp_bytes);
            }
            Ok((status, resp_bytes)) => {
                last_error = Some((
                    status,
                    format!(
                        "upstream /files returned HTTP {status}: {}",
                        String::from_utf8_lossy(&resp_bytes)
                            .chars()
                            .take(240)
                            .collect::<String>()
                    ),
                ));
            }
            Err(err) => {
                last_error = Some((502, err));
            }
        }
    }

    let (status, msg) = last_error.unwrap_or_else(|| (502, "upstream /files request failed".to_string()));
    log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", status, Some(&msg), started_at);
    respond_json_error(request, status, &msg)
}

fn handle_multipart_openai_file_upload(
    mut request: Request,
    content_type: &str,
    storage: &Storage,
    incoming_headers: &super::IncomingHeaderSnapshot,
    api_key: &ApiKey,
    trace_id: &str,
    started_at: Instant,
) -> Result<(), String> {
    let raw_body = match read_bounded_body(&mut request, max_files_upload_bytes()) {
        Ok(b) => b,
        Err((status, msg)) => {
            log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", status, Some(&msg), started_at);
            return respond_json_error(request, status, &msg);
        }
    };
    let parsed = match parse_multipart_file_upload(&raw_body, content_type) {
        Ok(p) => p,
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 400, Some(&err), started_at);
            return respond_json_error(request, 400, &err);
        }
    };

    let upstream_base = super::gateway_resolve_effective_upstream_base(api_key);
    let files_base = resolve_chatgpt_files_base(upstream_base.as_str());
    let mut candidates = match super::gateway_collect_routed_candidates_with_log_source(
        storage,
        api_key.id.as_str(),
        None,
    ) {
        Ok(routed) => routed.candidates,
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 503, Some(&err), started_at);
            return respond_json_error(request, 503, &err);
        }
    };
    if candidates.is_empty() {
        let msg = super::bilingual_error("没有可用的上游账号", "no available upstream accounts");
        log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", 503, Some(&msg), started_at);
        return respond_json_error(request, 503, &msg);
    }
    prioritize_thread_bound_account(storage, api_key, incoming_headers, None, &mut candidates);
    let required_media_cap = super::account_capabilities::detect_file_upload_capability(
        Some(parsed.file_name.as_str()),
        parsed.content_type.as_deref(),
    );
    let candidates = select_candidates_for_file_upload(
        storage,
        upstream_base.as_str(),
        candidates,
        required_media_cap,
    );

    let create_payload = json!({
        "file_name": parsed.file_name,
        "file_size": parsed.bytes.len(),
        "use_case": "codex",
    });

    let mut chosen: Option<(Account, String, reqwest::blocking::Client, Value)> = None;
    let mut last_error: Option<(u16, String)> = None;
    for (account, mut token) in candidates {
        let bearer = match resolve_account_bearer(storage, &account, &mut token) {
            Ok(b) => b,
            Err(err) => {
                last_error = Some((502, err));
                continue;
            }
        };
        let client = match super::upstream_client_for_account(account.id.as_str()) {
            Ok(c) => c,
            Err(err) => {
                last_error = Some((502, err));
                continue;
            }
        };
        match send_sediment_create(
            &client,
            files_base.as_str(),
            upstream_base.as_str(),
            &account,
            bearer.as_str(),
            &create_payload,
        ) {
            Ok((status, resp_bytes)) if (200..300).contains(&status) => {
                match serde_json::from_slice::<Value>(&resp_bytes) {
                    Ok(v) => {
                        chosen = Some((account, bearer, client, v));
                        break;
                    }
                    Err(err) => {
                        last_error = Some((502, format!("decode upstream /files response failed: {err}")));
                        break;
                    }
                }
            }
            Ok((status, resp_bytes)) if !should_failover_create_status(status) => {
                let err_txt = String::from_utf8_lossy(&resp_bytes).chars().take(240).collect::<String>();
                log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", status, Some(&err_txt), started_at);
                return respond_json_bytes(request, status, resp_bytes);
            }
            Ok((status, resp_bytes)) => {
                last_error = Some((
                    status,
                    format!(
                        "upstream /files returned HTTP {status}: {}",
                        String::from_utf8_lossy(&resp_bytes).chars().take(240).collect::<String>()
                    ),
                ));
            }
            Err(err) => {
                last_error = Some((502, err));
            }
        }
    }

    let Some((account, bearer, client, create_json)) = chosen else {
        let (status, msg) = last_error.unwrap_or_else(|| (502, "upstream /files create failed".to_string()));
        log_file_request(storage, trace_id, &api_key.id, None, "/v1/files", "POST", status, Some(&msg), started_at);
        return respond_json_error(request, status, &msg);
    };

    let Some(file_id) = create_json
        .get("file_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
    else {
        let msg = "upstream /files response missing file_id";
        log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 502, Some(msg), started_at);
        return respond_json_error(request, 502, msg);
    };
    let Some(upload_url) = create_json
        .get("upload_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        let msg = "upstream /files response missing upload_url";
        log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 502, Some(msg), started_at);
        return respond_json_error(request, 502, msg);
    };
    let upload_headers: Option<HashMap<String, String>> = create_json
        .get("upload_headers")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        });
    let pdf_c2pa_reservation = create_json
        .get("pdf_c2pa_reservation")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Err(err) = upload_blob_to_presigned_url(
        &client,
        upload_url,
        upload_headers.as_ref(),
        parsed.content_type.as_deref(),
        parsed.bytes.as_slice(),
    ) {
        log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 502, Some(&err), started_at);
        return respond_json_error(request, 502, &err);
    }

    let finalize_payload = if pdf_c2pa_reservation {
        json!({ "pdf_c2pa_create_request": create_payload })
    } else {
        json!({})
    };
    let finalize_started = Instant::now();
    let mut final_mime = parsed.content_type.clone();
    let mut final_size = parsed.bytes.len() as i64;
    let mut final_name = parsed.file_name.clone();
    loop {
        let (status, fin_bytes) = match send_sediment_finalize(
            &client,
            files_base.as_str(),
            upstream_base.as_str(),
            &account,
            bearer.as_str(),
            file_id.as_str(),
            &finalize_payload,
        ) {
            Ok(v) => v,
            Err(err) => {
                log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 502, Some(&err), started_at);
                return respond_json_error(request, 502, &err);
            }
        };
        if !(200..300).contains(&status) {
            let err_txt = String::from_utf8_lossy(&fin_bytes).chars().take(240).collect::<String>();
            log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", status, Some(&err_txt), started_at);
            return respond_json_bytes(request, status, fin_bytes);
        }
        let fin_json: Value = match serde_json::from_slice(&fin_bytes) {
            Ok(v) => v,
            Err(err) => {
                let msg = format!("decode upstream finalize response failed: {err}");
                log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 502, Some(&msg), started_at);
                return respond_json_error(request, 502, &msg);
            }
        };
        let fin_status = fin_json
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("success");
        match fin_status {
            "success" => {
                if let Some(mime) = fin_json.get("mime_type").and_then(Value::as_str) {
                    final_mime = Some(mime.to_string());
                }
                if let Some(size) = fin_json.get("file_size_bytes").and_then(Value::as_i64) {
                    final_size = size;
                }
                if let Some(name) = fin_json.get("file_name").and_then(Value::as_str) {
                    final_name = name.to_string();
                }
                break;
            }
            "retry" => {
                if finalize_started.elapsed() >= FINALIZE_TIMEOUT {
                    let msg = format!("file `{file_id}` upload finalization timed out");
                    log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 504, Some(&msg), started_at);
                    return respond_json_error(request, 504, &msg);
                }
                std::thread::sleep(FINALIZE_RETRY_DELAY);
            }
            _ => {
                let msg = fin_json
                    .get("error_message")
                    .and_then(Value::as_str)
                    .unwrap_or("upstream file upload finalization failed")
                    .to_string();
                log_file_request(storage, trace_id, &api_key.id, Some(&account.id), "/v1/files", "POST", 502, Some(&msg), started_at);
                return respond_json_error(request, 502, &msg);
            }
        }
    }

    let now = now_ts();
    let binding = OpenaiFileBinding {
        file_id: file_id.clone(),
        platform_key_hash: api_key.key_hash.clone(),
        account_id: account.id.clone(),
        file_name: Some(final_name),
        mime_type: final_mime,
        purpose: Some(parsed.purpose),
        byte_size: Some(final_size),
        status: "processed".to_string(),
        created_at: now,
        updated_at: now,
        last_used_at: now,
    };
    if let Err(err) = storage.upsert_openai_file_binding(&binding) {
        log::warn!("event=openai_file_binding_save_failed file_id={file_id} err={err}");
    }
    log_file_request(
        storage,
        trace_id,
        &api_key.id,
        Some(account.id.as_str()),
        "/v1/files",
        "POST",
        200,
        None,
        started_at,
    );
    respond_json_value(request, 200, file_object_json(&binding))
}

fn handle_sediment_uploaded(
    mut request: Request,
    file_id: &str,
    storage: &Storage,
    api_key: &ApiKey,
    trace_id: &str,
    started_at: Instant,
) -> Result<(), String> {
    let path_log = format!("/v1/files/{file_id}/uploaded");
    let binding = match storage.get_openai_file_binding_for_key(api_key.key_hash.as_str(), file_id) {
        Ok(Some(b)) => b,
        Ok(None) => {
            let msg = super::bilingual_error("未找到对应的文件上传记录", "file not found");
            log_file_request(storage, trace_id, &api_key.id, None, &path_log, "POST", 404, Some(&msg), started_at);
            return respond_json_error(request, 404, &msg);
        }
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, None, &path_log, "POST", 500, Some(&err.to_string()), started_at);
            return respond_json_error(request, 500, &err.to_string());
        }
    };
    let raw_body = match read_bounded_body(&mut request, MAX_JSON_FILES_BODY_BYTES) {
        Ok(b) => b,
        Err((status, msg)) => {
            log_file_request(storage, trace_id, &api_key.id, Some(&binding.account_id), &path_log, "POST", status, Some(&msg), started_at);
            return respond_json_error(request, status, &msg);
        }
    };
    let payload: Value = if raw_body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&raw_body) {
            Ok(v) => v,
            Err(err) => {
                let msg = format!("invalid JSON body for finalize: {err}");
                log_file_request(storage, trace_id, &api_key.id, Some(&binding.account_id), &path_log, "POST", 400, Some(&msg), started_at);
                return respond_json_error(request, 400, &msg);
            }
        }
    };
    let (account, mut token) = match load_bound_account_and_token(storage, binding.account_id.as_str()) {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            let msg = super::bilingual_error("文件归属账号不可用", "bound account unavailable");
            log_file_request(storage, trace_id, &api_key.id, Some(&binding.account_id), &path_log, "POST", 503, Some(&msg), started_at);
            return respond_json_error(request, 503, &msg);
        }
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, Some(&binding.account_id), &path_log, "POST", 500, Some(&err), started_at);
            return respond_json_error(request, 500, &err);
        }
    };
    let bearer = match resolve_account_bearer(storage, &account, &mut token) {
        Ok(b) => b,
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, Some(&account.id), &path_log, "POST", 502, Some(&err), started_at);
            return respond_json_error(request, 502, &err);
        }
    };
    let client = match super::upstream_client_for_account(account.id.as_str()) {
        Ok(c) => c,
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, Some(&account.id), &path_log, "POST", 502, Some(&err), started_at);
            return respond_json_error(request, 502, &err);
        }
    };
    let upstream_base = super::gateway_resolve_effective_upstream_base(api_key);
    let files_base = resolve_chatgpt_files_base(upstream_base.as_str());
    match send_sediment_finalize(
        &client,
        files_base.as_str(),
        upstream_base.as_str(),
        &account,
        bearer.as_str(),
        file_id,
        &payload,
    ) {
        Ok((status, resp_bytes)) => {
            if (200..300).contains(&status) {
                if let Ok(fin_json) = serde_json::from_slice::<Value>(&resp_bytes) {
                    if fin_json.get("status").and_then(Value::as_str) == Some("success") {
                        let now = now_ts();
                        let updated = OpenaiFileBinding {
                            file_id: binding.file_id.clone(),
                            platform_key_hash: binding.platform_key_hash.clone(),
                            account_id: binding.account_id.clone(),
                            file_name: fin_json
                                .get("file_name")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or(binding.file_name),
                            mime_type: fin_json
                                .get("mime_type")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or(binding.mime_type),
                            purpose: binding.purpose,
                            byte_size: fin_json
                                .get("file_size_bytes")
                                .and_then(Value::as_i64)
                                .or(binding.byte_size),
                            status: "processed".to_string(),
                            created_at: binding.created_at,
                            updated_at: now,
                            last_used_at: now,
                        };
                        let _ = storage.upsert_openai_file_binding(&updated);
                    }
                }
            }
            log_file_request(storage, trace_id, &api_key.id, Some(&account.id), &path_log, "POST", status, None, started_at);
            respond_json_bytes(request, status, resp_bytes)
        }
        Err(err) => {
            log_file_request(storage, trace_id, &api_key.id, Some(&account.id), &path_log, "POST", 502, Some(&err), started_at);
            respond_json_error(request, 502, &err)
        }
    }
}

fn handle_get_file(
    request: Request,
    file_id: &str,
    storage: &Storage,
    api_key: &ApiKey,
    trace_id: &str,
    started_at: Instant,
) -> Result<(), String> {
    let path_log = format!("/v1/files/{file_id}");
    match storage.get_openai_file_binding_for_key(api_key.key_hash.as_str(), file_id) {
        Ok(Some(binding)) => {
            let _ = storage.touch_openai_file_bindings(&[binding.file_id.clone()], now_ts());
            log_file_request(storage, trace_id, &api_key.id, Some(&binding.account_id), &path_log, "GET", 200, None, started_at);
            respond_json_value(request, 200, file_object_json(&binding))
        }
        Ok(None) => {
            let msg = super::bilingual_error("未找到对应的文件", "file not found");
            log_file_request(storage, trace_id, &api_key.id, None, &path_log, "GET", 404, Some(&msg), started_at);
            respond_json_error(request, 404, &msg)
        }
        Err(err) => {
            let msg = err.to_string();
            log_file_request(storage, trace_id, &api_key.id, None, &path_log, "GET", 500, Some(&msg), started_at);
            respond_json_error(request, 500, &msg)
        }
    }
}

fn handle_delete_file(
    request: Request,
    file_id: &str,
    storage: &Storage,
    api_key: &ApiKey,
    trace_id: &str,
    started_at: Instant,
) -> Result<(), String> {
    let path_log = format!("/v1/files/{file_id}");
    let binding = match storage.get_openai_file_binding_for_key(api_key.key_hash.as_str(), file_id) {
        Ok(Some(b)) => b,
        Ok(None) => {
            let msg = super::bilingual_error("未找到对应的文件", "file not found");
            log_file_request(storage, trace_id, &api_key.id, None, &path_log, "DELETE", 404, Some(&msg), started_at);
            return respond_json_error(request, 404, &msg);
        }
        Err(err) => {
            let msg = err.to_string();
            log_file_request(storage, trace_id, &api_key.id, None, &path_log, "DELETE", 500, Some(&msg), started_at);
            return respond_json_error(request, 500, &msg);
        }
    };

    // Best-effort upstream DELETE on the bound account before removing local metadata.
    if let Ok(Some((account, mut token))) =
        load_bound_account_and_token(storage, binding.account_id.as_str())
    {
        if let (Ok(bearer), Ok(client)) = (
            resolve_account_bearer(storage, &account, &mut token),
            super::upstream_client_for_account(account.id.as_str()),
        ) {
            let upstream_base = super::gateway_resolve_effective_upstream_base(api_key);
            let files_base = resolve_chatgpt_files_base(upstream_base.as_str());
            let mut req = client
                .delete(format!("{files_base}/files/{file_id}"))
                .timeout(Duration::from_secs(15))
                .header(
                    AUTHORIZATION,
                    crate::agent_identity::format_upstream_authorization(&bearer),
                )
                .header(USER_AGENT, super::current_gateway_user_agent())
                .header("originator", super::current_wire_originator());
            if let Some(cgpt_id) = official_chatgpt_account_id(&account, upstream_base.as_str()) {
                req = req.header("ChatGPT-Account-ID", cgpt_id);
            }
            let _ = req.send();
        }
    }

    let _ = storage.delete_openai_file_binding_for_key(api_key.key_hash.as_str(), file_id);
    log_file_request(storage, trace_id, &api_key.id, Some(&binding.account_id), &path_log, "DELETE", 200, None, started_at);
    respond_json_value(
        request,
        200,
        json!({
            "id": file_id,
            "object": "file",
            "deleted": true,
        }),
    )
}

pub(crate) fn handle_request(request: Request) -> Result<Option<Request>, String> {
    let Some(route) = parse_files_route(request.url()) else {
        return Ok(Some(request));
    };

    let started_at = Instant::now();
    let trace_id = super::trace_log::next_trace_id();
    let (storage, incoming_headers, api_key) =
        match super::local_validation::authenticate_platform_request(&request, false) {
            Ok(authenticated) => authenticated,
            Err(err) => {
                respond_json_error(request, err.status_code, err.message.as_str())?;
                return Ok(None);
            }
        };

    // Aggregate API keys pointing at real OpenAI Platform suppliers pass straight through.
    if api_key.rotation_strategy == crate::apikey_profile::ROTATION_AGGREGATE_API {
        return Ok(Some(request));
    }

    match (request.method(), route) {
        (Method::Post, FilesRoute::Collection) => {
            let content_type = header_value(&request, "content-type").unwrap_or_default();
            if content_type.to_ascii_lowercase().starts_with("multipart/form-data") {
                handle_multipart_openai_file_upload(
                    request,
                    content_type.as_str(),
                    &storage,
                    &incoming_headers,
                    &api_key,
                    trace_id.as_str(),
                    started_at,
                )?;
            } else {
                handle_json_sediment_create(
                    request,
                    &storage,
                    &incoming_headers,
                    &api_key,
                    trace_id.as_str(),
                    started_at,
                )?;
            }
            Ok(None)
        }
        (Method::Post, FilesRoute::Uploaded(file_id)) => {
            handle_sediment_uploaded(
                request,
                file_id.as_str(),
                &storage,
                &api_key,
                trace_id.as_str(),
                started_at,
            )?;
            Ok(None)
        }
        (Method::Get, FilesRoute::Item(file_id)) => {
            handle_get_file(
                request,
                file_id.as_str(),
                &storage,
                &api_key,
                trace_id.as_str(),
                started_at,
            )?;
            Ok(None)
        }
        (Method::Delete, FilesRoute::Item(file_id)) => {
            handle_delete_file(
                request,
                file_id.as_str(),
                &storage,
                &api_key,
                trace_id.as_str(),
                started_at,
            )?;
            Ok(None)
        }
        _ => {
            respond_json_error(request, 405, "method not allowed")?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[test]
    fn files_route_parsing_and_chatgpt_base_resolution() {
        assert_eq!(parse_files_route("/v1/files"), Some(FilesRoute::Collection));
        assert_eq!(parse_files_route("/v1/v1/files?foo=1"), Some(FilesRoute::Collection));
        assert_eq!(parse_files_route("/files"), Some(FilesRoute::Collection));
        assert_eq!(
            parse_files_route("/v1/files/file_abc-123"),
            Some(FilesRoute::Item("file_abc-123".to_string()))
        );
        assert_eq!(
            parse_files_route("/v1/files/file_abc-123/uploaded"),
            Some(FilesRoute::Uploaded("file_abc-123".to_string()))
        );
        assert_eq!(parse_files_route("/v1/files/../etc/passwd"), None);
        assert_eq!(parse_files_route("/v1/responses"), None);
        assert_eq!(
            resolve_chatgpt_files_base("https://chatgpt.com/backend-api/codex"),
            "https://chatgpt.com/backend-api"
        );
        assert_eq!(
            resolve_chatgpt_files_base("https://chatgpt.com/backend-api/codex/"),
            "https://chatgpt.com/backend-api"
        );
        assert_eq!(
            resolve_chatgpt_files_base("http://127.0.0.1:9999"),
            "http://127.0.0.1:9999"
        );
    }

    #[test]
    fn multipart_file_parser_extracts_purpose_and_binary_file() {
        let body = concat!(
            "--bound123\r\n",
            "Content-Disposition: form-data; name=\"purpose\"\r\n\r\n",
            "user_data\r\n",
            "--bound123\r\n",
            "Content-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\n",
            "Content-Type: audio/wav\r\n\r\n",
            "RIFF\x00\x01WAVE\r\n",
            "--bound123--\r\n"
        )
        .as_bytes();
        let parsed = parse_multipart_file_upload(body, "multipart/form-data; boundary=bound123")
            .expect("parse multipart");
        assert_eq!(parsed.file_name, "clip.wav");
        assert_eq!(parsed.content_type.as_deref(), Some("audio/wav"));
        assert_eq!(parsed.purpose, "user_data");
        assert_eq!(parsed.bytes, b"RIFF\x00\x01WAVE");
    }

    #[test]
    fn presigned_blob_put_omits_auth_and_forwards_upload_headers() {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind mock blob server");
        let addr = server.server_addr().to_ip().expect("ip addr");
        let observed = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let observed_clone = Arc::clone(&observed);
        let handle = thread::spawn(move || {
            if let Ok(mut req) = server.recv() {
                let mut hdrs = Vec::new();
                for h in req.headers() {
                    hdrs.push((h.field.as_str().to_string().to_ascii_lowercase(), h.value.as_str().to_string()));
                }
                let mut body = Vec::new();
                let _ = req.as_reader().read_to_end(&mut body);
                assert_eq!(body, b"hello-audio");
                *observed_clone.lock().unwrap() = hdrs;
                let _ = req.respond(Response::empty(200));
            }
        });

        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let mut upload_headers = HashMap::new();
        upload_headers.insert("Content-Type".to_string(), "audio/wav".to_string());
        upload_headers.insert("x-amz-tagging".to_string(), "purpose=codex".to_string());
        upload_headers.insert("Authorization".to_string(), "should-not-forward".to_string());

        upload_blob_to_presigned_url(
            &client,
            &format!("http://{addr}/blob/file_1"),
            Some(&upload_headers),
            None,
            b"hello-audio",
        )
        .expect("upload blob");
        handle.join().expect("join server");

        let hdrs = observed.lock().unwrap();
        assert!(!hdrs.iter().any(|(k, _)| k == "authorization"));
        assert!(!hdrs.iter().any(|(k, _)| k == "chatgpt-account-id"));
        assert!(hdrs.iter().any(|(k, v)| k == "x-ms-blob-type" && v == "BlockBlob"));
        assert!(hdrs.iter().any(|(k, v)| k == "x-amz-tagging" && v == "purpose=codex"));
        assert!(hdrs.iter().any(|(k, _)| k == "x-ms-client-request-id"));
    }
}
