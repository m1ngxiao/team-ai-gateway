use codexmanager_core::storage::{Account, Token};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const ACCOUNT_CAPABILITY_FAILOVER_PREFIX: &str = "account_capability_unsupported:";
const CAPABILITY_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AccountCapability {
    PersistentReasoning,
    NativeAudioInput,
    NativeVideoInput,
}

impl AccountCapability {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::PersistentReasoning => "persistent_reasoning",
            Self::NativeAudioInput => "native_audio_input",
            Self::NativeVideoInput => "native_video_input",
        }
    }

    pub(crate) fn failover_reason(self) -> &'static str {
        match self {
            Self::PersistentReasoning => "account_capability_unsupported:persistent_reasoning",
            Self::NativeAudioInput => "account_capability_unsupported:native_audio_input",
            Self::NativeVideoInput => "account_capability_unsupported:native_video_input",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CapabilityStatus {
    Unknown,
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Copy)]
struct CapabilityEntry {
    status: CapabilityStatus,
    recorded_at: Instant,
}

static ACCOUNT_CAPABILITY_CACHE: OnceLock<Mutex<HashMap<(String, AccountCapability), CapabilityEntry>>> =
    OnceLock::new();

fn cache() -> &'static Mutex<HashMap<(String, AccountCapability), CapabilityEntry>> {
    ACCOUNT_CAPABILITY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn is_account_capability_failover_error(error: Option<&str>) -> bool {
    error.is_some_and(|msg| msg.trim().starts_with(ACCOUNT_CAPABILITY_FAILOVER_PREFIX))
}

pub(crate) fn capability_status(account_id: &str, cap: AccountCapability) -> CapabilityStatus {
    let trimmed = account_id.trim();
    if trimmed.is_empty() {
        return CapabilityStatus::Unknown;
    }
    let mut guard = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (trimmed.to_string(), cap);
    if let Some(entry) = guard.get(&key).copied() {
        if entry.recorded_at.elapsed() < CAPABILITY_TTL {
            return entry.status;
        }
        guard.remove(&key);
    }
    CapabilityStatus::Unknown
}

fn record_capability_status(account_id: &str, cap: AccountCapability, status: CapabilityStatus) {
    let trimmed = account_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut guard = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(
        (trimmed.to_string(), cap),
        CapabilityEntry {
            status,
            recorded_at: Instant::now(),
        },
    );
}

pub(crate) fn mark_account_capability_supported(account_id: &str, cap: AccountCapability) {
    record_capability_status(account_id, cap, CapabilityStatus::Supported);
}

pub(crate) fn mark_account_capability_unsupported(account_id: &str, cap: AccountCapability) {
    record_capability_status(account_id, cap, CapabilityStatus::Unsupported);
}

pub(crate) fn account_is_known_unsupported(
    account_id: &str,
    required: &[AccountCapability],
) -> bool {
    required
        .iter()
        .any(|cap| capability_status(account_id, *cap) == CapabilityStatus::Unsupported)
}

fn push_unique(out: &mut Vec<AccountCapability>, cap: AccountCapability) {
    if !out.contains(&cap) {
        out.push(cap);
    }
}

fn has_non_empty_string_or_object(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        _ => false,
    }
}

fn scan_content_for_media_capabilities(value: &Value, out: &mut Vec<AccountCapability>) {
    match value {
        Value::Array(items) => {
            for item in items {
                scan_content_for_media_capabilities(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(kind) = map.get("type").and_then(Value::as_str) {
                match kind.trim().to_ascii_lowercase().as_str() {
                    "input_audio" | "audio" | "audio_url" => {
                        push_unique(out, AccountCapability::NativeAudioInput);
                    }
                    "input_video" | "input_video_reference" | "video" | "video_url" => {
                        push_unique(out, AccountCapability::NativeVideoInput);
                    }
                    _ => {}
                }
            }
            if has_non_empty_string_or_object(map.get("input_audio"))
                || has_non_empty_string_or_object(map.get("audio_url"))
            {
                push_unique(out, AccountCapability::NativeAudioInput);
            }
            if has_non_empty_string_or_object(map.get("input_video"))
                || has_non_empty_string_or_object(map.get("video_url"))
            {
                push_unique(out, AccountCapability::NativeVideoInput);
            }
            for (key, child) in map {
                if matches!(
                    key.as_str(),
                    "content" | "input" | "messages" | "output" | "parts" | "item" | "items"
                ) {
                    scan_content_for_media_capabilities(child, out);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn detect_required_capabilities_from_value(value: &Value) -> Vec<AccountCapability> {
    let mut out = Vec::new();
    let Some(obj) = value.as_object() else {
        return out;
    };

    if obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(crate::reasoning_effort::is_persistent_mode_effort_value)
    {
        push_unique(&mut out, AccountCapability::PersistentReasoning);
    }

    if let Some(reasoning) = obj.get("reasoning").and_then(Value::as_object) {
        if reasoning
            .get("effort")
            .and_then(Value::as_str)
            .is_some_and(crate::reasoning_effort::is_persistent_mode_effort_value)
        {
            push_unique(&mut out, AccountCapability::PersistentReasoning);
        }
        if reasoning
            .get("experimental")
            .and_then(Value::as_object)
            .and_then(|exp| exp.get("persistent"))
            .is_some_and(|v| !v.is_null())
        {
            push_unique(&mut out, AccountCapability::PersistentReasoning);
        }
    }

    if let Some(input) = obj.get("input") {
        scan_content_for_media_capabilities(input, &mut out);
    }
    if let Some(messages) = obj.get("messages") {
        scan_content_for_media_capabilities(messages, &mut out);
    }
    if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
        if tools.iter().any(|tool| {
            tool.as_object()
                .and_then(|t| t.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("video_read"))
        }) {
            push_unique(&mut out, AccountCapability::NativeVideoInput);
        }
    }

    out
}

pub(crate) fn detect_required_capabilities_from_body(body: &[u8]) -> Vec<AccountCapability> {
    if body.is_empty() {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    detect_required_capabilities_from_value(&value)
}

pub(crate) fn detect_file_upload_capability(
    file_name: Option<&str>,
    content_type: Option<&str>,
) -> Option<AccountCapability> {
    if let Some(ct) = content_type.map(str::trim).filter(|v| !v.is_empty()) {
        let low = ct.to_ascii_lowercase();
        if low.starts_with("audio/") {
            return Some(AccountCapability::NativeAudioInput);
        }
        if low.starts_with("video/") {
            return Some(AccountCapability::NativeVideoInput);
        }
    }
    if let Some(name) = file_name.map(str::trim).filter(|v| !v.is_empty()) {
        let lower = name.to_ascii_lowercase();
        if let Some((_, ext)) = lower.rsplit_once('.') {
            match ext {
                "wav" | "mp3" | "m4a" | "aac" | "ogg" | "oga" | "flac" | "opus" => {
                    return Some(AccountCapability::NativeAudioInput);
                }
                "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => {
                    return Some(AccountCapability::NativeVideoInput);
                }
                _ => {}
            }
        }
    }
    None
}

pub(crate) fn detect_unsupported_capability_from_error(
    status_code: u16,
    body_or_msg: &str,
) -> Option<AccountCapability> {
    if !matches!(status_code, 400 | 422) {
        return None;
    }
    let low = body_or_msg.to_ascii_lowercase();
    if low.contains("'disabled' is not supported")
        || (low.contains("reasoning.effort")
            && low.contains("disabled")
            && low.contains("not supported"))
    {
        return Some(AccountCapability::PersistentReasoning);
    }
    if low.contains("audio input is not supported") {
        return Some(AccountCapability::NativeAudioInput);
    }
    if low.contains("video input is not supported")
        || low.contains("unsupported tool type: video_read")
    {
        return Some(AccountCapability::NativeVideoInput);
    }
    None
}

pub(crate) fn filter_candidates_for_capabilities(
    candidates: &mut Vec<(Account, Token)>,
    required: &[AccountCapability],
    pinned_file_account_id: Option<&str>,
    allow_drop: bool,
) {
    if required.is_empty() || pinned_file_account_id.is_some() || candidates.len() <= 1 {
        return;
    }
    let mut eligible = Vec::with_capacity(candidates.len());
    let mut unsupported = Vec::new();
    for pair in candidates.drain(..) {
        if account_is_known_unsupported(pair.0.id.as_str(), required) {
            unsupported.push(pair);
        } else {
            eligible.push(pair);
        }
    }
    if eligible.is_empty() {
        *candidates = unsupported;
        return;
    }
    if allow_drop {
        *candidates = eligible;
    } else {
        eligible.extend(unsupported);
        *candidates = eligible;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_pair(id: &str) -> (Account, Token) {
        (
            Account {
                id: id.to_string(),
                label: id.to_string(),
                issuer: "https://auth.openai.com".to_string(),
                chatgpt_account_id: Some(format!("cgpt-{id}")),
                workspace_id: None,
                group_name: None,
                sort: 0,
                status: "active".to_string(),
                created_at: 0,
                updated_at: 0,
            },
            Token {
                account_id: id.to_string(),
                id_token: String::new(),
                access_token: format!("tok-{id}"),
                refresh_token: String::new(),
                api_key_access_token: None,
                last_refresh: 0,
            },
        )
    }

    #[test]
    fn detect_required_capabilities_finds_persistent_audio_and_video_ignoring_tool_schemas() {
        let payload = json!({
            "model": "gpt-6.3-astra",
            "reasoning": { "effort": "disabled" },
            "tools": [
                {
                    "type": "function",
                    "name": "describe_media",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "input_audio": { "type": "string" },
                            "video_url": { "type": "string" }
                        }
                    }
                }
            ],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_text", "text": "hello" }
                    ]
                }
            ]
        });
        assert_eq!(
            detect_required_capabilities_from_value(&payload),
            vec![AccountCapability::PersistentReasoning]
        );

        let media_payload = json!({
            "model": "gpt-6.3-astra",
            "reasoning": { "experimental": { "persistent": { "deadline": "24h" } } },
            "tools": [{ "type": "video_read" }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_audio", "audio_url": "data:audio/wav;base64,QQ==" }
                    ]
                }
            ]
        });
        assert_eq!(
            detect_required_capabilities_from_value(&media_payload),
            vec![
                AccountCapability::PersistentReasoning,
                AccountCapability::NativeAudioInput,
                AccountCapability::NativeVideoInput,
            ]
        );

        let chat_audio = json!({
            "model": "gpt-6.3-astra",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        { "type": "input_audio", "input_audio": { "data": "QQ==", "format": "wav" } }
                    ]
                }
            ]
        });
        assert_eq!(
            detect_required_capabilities_from_value(&chat_audio),
            vec![AccountCapability::NativeAudioInput]
        );
    }

    #[test]
    fn detect_unsupported_capability_matches_disabled_effort_and_audio_errors_only() {
        assert_eq!(
            detect_unsupported_capability_from_error(
                400,
                r#"{"error":{"code":"unsupported_value","param":"reasoning.effort","message":"Unsupported value: 'disabled' is not supported with the 'gpt-6.3-astra' model."}}"#
            ),
            Some(AccountCapability::PersistentReasoning)
        );
        assert_eq!(
            detect_unsupported_capability_from_error(
                400,
                r#"{"error":{"code":"invalid_value","message":"Audio input is not supported by this model."}}"#
            ),
            Some(AccountCapability::NativeAudioInput)
        );
        assert_eq!(
            detect_unsupported_capability_from_error(
                400,
                r#"{"error":{"code":"invalid_value","message":"Video input is not supported by this model."}}"#
            ),
            Some(AccountCapability::NativeVideoInput)
        );
        assert_eq!(
            detect_unsupported_capability_from_error(400, "Stream must be set to true"),
            None
        );
        assert_eq!(
            detect_unsupported_capability_from_error(
                500,
                "Audio input is not supported by this model."
            ),
            None
        );
    }

    #[test]
    fn detect_file_upload_capability_matches_mime_and_extensions() {
        assert_eq!(
            detect_file_upload_capability(Some("tone.wav"), Some("audio/wav")),
            Some(AccountCapability::NativeAudioInput)
        );
        assert_eq!(
            detect_file_upload_capability(Some("voice.M4A"), None),
            Some(AccountCapability::NativeAudioInput)
        );
        assert_eq!(
            detect_file_upload_capability(Some("clip.mp4"), None),
            Some(AccountCapability::NativeVideoInput)
        );
        assert_eq!(
            detect_file_upload_capability(Some("doc.pdf"), Some("application/pdf")),
            None
        );
    }

    #[test]
    fn filter_candidates_drops_known_unsupported_accounts_but_preserves_fallback_when_all_unsupported() {
        let acc_unsup = "cap-test-unsup-1";
        let acc_ok = "cap-test-ok-1";
        let acc_unsup_2 = "cap-test-unsup-2";
        mark_account_capability_unsupported(acc_unsup, AccountCapability::NativeAudioInput);
        mark_account_capability_supported(acc_ok, AccountCapability::NativeAudioInput);
        mark_account_capability_unsupported(acc_unsup_2, AccountCapability::NativeAudioInput);

        let mut list = vec![make_pair(acc_unsup), make_pair(acc_ok)];
        filter_candidates_for_capabilities(
            &mut list,
            &[AccountCapability::NativeAudioInput],
            None,
            true,
        );
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0.id, acc_ok);

        let mut list_reorder = vec![make_pair(acc_unsup), make_pair(acc_ok)];
        filter_candidates_for_capabilities(
            &mut list_reorder,
            &[AccountCapability::NativeAudioInput],
            None,
            false,
        );
        assert_eq!(list_reorder.len(), 2);
        assert_eq!(list_reorder[0].0.id, acc_ok);
        assert_eq!(list_reorder[1].0.id, acc_unsup);

        // When all candidates are unsupported, preserve them so real upstream 400 is returned.
        let mut all_unsup = vec![make_pair(acc_unsup), make_pair(acc_unsup_2)];
        filter_candidates_for_capabilities(
            &mut all_unsup,
            &[AccountCapability::NativeAudioInput],
            None,
            true,
        );
        assert_eq!(all_unsup.len(), 2);

        // When file_id affinity pins an account, do not filter.
        let mut pinned = vec![make_pair(acc_unsup), make_pair(acc_ok)];
        filter_candidates_for_capabilities(
            &mut pinned,
            &[AccountCapability::NativeAudioInput],
            Some(acc_unsup),
            true,
        );
        assert_eq!(pinned.len(), 2);
        assert_eq!(pinned[0].0.id, acc_unsup);
    }
}
