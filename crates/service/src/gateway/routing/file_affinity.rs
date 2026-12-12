use codexmanager_core::storage::{now_ts, Account, Storage, Token};
use serde_json::Value;
use std::collections::BTreeSet;

fn normalize_file_id_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.strip_prefix("sediment://").unwrap_or(trimmed).trim();
    (!normalized.is_empty()).then(|| normalized.to_string())
}

fn collect_file_ids_recursive(value: &Value, seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(file_id) = map
                .get("file_id")
                .and_then(Value::as_str)
                .and_then(normalize_file_id_token)
            {
                if seen.insert(file_id.clone()) {
                    out.push(file_id);
                }
            }
            for field in ["audio_url", "image_url", "video_url", "file_url", "uri", "url"] {
                if let Some(raw) = map.get(field).and_then(Value::as_str) {
                    let trimmed = raw.trim();
                    if let Some(id) = trimmed
                        .strip_prefix("sediment://")
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                    {
                        if seen.insert(id.to_string()) {
                            out.push(id.to_string());
                        }
                    }
                }
            }
            for child in map.values() {
                collect_file_ids_recursive(child, seen, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_file_ids_recursive(item, seen, out);
            }
        }
        _ => {}
    }
}

/// Extract referenced OpenAI/Sediment file IDs strictly from conversation input/messages
/// (never from `tools` schemas, where `file_id` can legitimately appear as a property name).
pub(crate) fn extract_referenced_file_ids_from_value(value: &Value) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    match value {
        Value::Object(map) => {
            if let Some(input) = map.get("input") {
                collect_file_ids_recursive(input, &mut seen, &mut out);
            }
            if let Some(messages) = map.get("messages") {
                collect_file_ids_recursive(messages, &mut seen, &mut out);
            }
        }
        Value::Array(_) => {
            collect_file_ids_recursive(value, &mut seen, &mut out);
        }
        _ => {}
    }
    out
}

pub(crate) fn extract_referenced_file_ids_from_bytes(body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    extract_referenced_file_ids_from_value(&value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FileAffinityResolution {
    None,
    BoundAccount(String),
    Conflict {
        first_account_id: String,
        second_account_id: String,
    },
}

pub(crate) fn resolve_file_affinity_account(
    storage: &Storage,
    platform_key_hash: &str,
    file_ids: &[String],
) -> Result<FileAffinityResolution, String> {
    if file_ids.is_empty() {
        return Ok(FileAffinityResolution::None);
    }
    let mut matched_account: Option<String> = None;
    let mut matched_ids = Vec::new();
    for file_id in file_ids {
        let binding = storage
            .get_openai_file_binding_for_key(platform_key_hash, file_id.as_str())
            .map_err(|err| format!("read openai file binding failed: {err}"))?;
        let Some(binding) = binding else {
            continue;
        };
        matched_ids.push(binding.file_id);
        match matched_account.as_deref() {
            None => matched_account = Some(binding.account_id),
            Some(existing) if existing == binding.account_id => {}
            Some(existing) => {
                return Ok(FileAffinityResolution::Conflict {
                    first_account_id: existing.to_string(),
                    second_account_id: binding.account_id,
                });
            }
        }
    }
    if let Some(account_id) = matched_account {
        let _ = storage.touch_openai_file_bindings(matched_ids.as_slice(), now_ts());
        return Ok(FileAffinityResolution::BoundAccount(account_id));
    }
    Ok(FileAffinityResolution::None)
}

fn account_is_disabled_for_file_pin(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "disabled" | "deactivated" | "banned" | "revoked" | "deleted"
    )
}

pub(crate) fn pin_candidates_to_file_account(
    storage: &Storage,
    candidates: &mut Vec<(Account, Token)>,
    bound_account_id: &str,
) -> Result<bool, String> {
    if let Some(pos) = candidates
        .iter()
        .position(|(account, _)| account.id == bound_account_id)
    {
        let pinned = candidates.swap_remove(pos);
        candidates.clear();
        candidates.push(pinned);
        return Ok(true);
    }

    let unfiltered = storage
        .list_gateway_candidates_unfiltered_for_accounts(&[bound_account_id.to_string()])
        .map_err(|err| format!("load file-bound candidate failed: {err}"))?;
    if let Some((account, token)) = unfiltered
        .into_iter()
        .find(|(account, _)| {
            account.id == bound_account_id && !account_is_disabled_for_file_pin(&account.status)
        })
    {
        candidates.clear();
        candidates.push((account, token));
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codexmanager_core::storage::{Account, OpenaiFileBinding, Token};

    #[test]
    fn extract_file_ids_ignores_tool_schemas_and_handles_sediment_uris() {
        let payload = serde_json::json!({
            "model": "gpt-6.3-astra",
            "tools": [
                {
                    "type": "function",
                    "name": "lookup",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "file_id": { "type": "string" }
                        }
                    }
                }
            ],
            "input": [
                {
                    "role": "user",
                    "content": [
                        { "type": "input_audio", "file_id": "file_aud_1" },
                        { "type": "input_image", "image_url": "sediment://file_img_2" },
                        { "type": "input_video_reference", "execution": "server", "file_id": "sediment://file_vid_3" }
                    ]
                }
            ]
        });
        assert_eq!(
            extract_referenced_file_ids_from_value(&payload),
            vec![
                "file_aud_1".to_string(),
                "file_img_2".to_string(),
                "file_vid_3".to_string()
            ]
        );
    }

    #[test]
    fn resolve_file_affinity_detects_single_binding_and_cross_account_conflict() {
        let storage = Storage::open_in_memory().expect("open storage");
        storage.init().expect("init storage");
        let now = now_ts();
        for (file_id, account_id) in [("file_1", "acc-a"), ("file_2", "acc-a"), ("file_3", "acc-b")]
        {
            storage
                .upsert_openai_file_binding(&OpenaiFileBinding {
                    file_id: file_id.to_string(),
                    platform_key_hash: "key_h".to_string(),
                    account_id: account_id.to_string(),
                    file_name: Some("a.wav".to_string()),
                    mime_type: Some("audio/wav".to_string()),
                    purpose: Some("user_data".to_string()),
                    byte_size: Some(128),
                    status: "processed".to_string(),
                    created_at: now,
                    updated_at: now,
                    last_used_at: now,
                })
                .expect("upsert");
        }

        assert_eq!(
            resolve_file_affinity_account(
                &storage,
                "key_h",
                &["file_1".to_string(), "file_2".to_string()]
            )
            .expect("resolve same account"),
            FileAffinityResolution::BoundAccount("acc-a".to_string())
        );

        assert_eq!(
            resolve_file_affinity_account(
                &storage,
                "key_h",
                &["file_1".to_string(), "file_3".to_string()]
            )
            .expect("resolve conflict"),
            FileAffinityResolution::Conflict {
                first_account_id: "acc-a".to_string(),
                second_account_id: "acc-b".to_string()
            }
        );

        assert_eq!(
            resolve_file_affinity_account(&storage, "other_key", &["file_1".to_string()])
                .expect("isolated by key"),
            FileAffinityResolution::None
        );
    }

    #[test]
    fn pin_candidates_keeps_only_bound_account_or_recovers_from_storage() {
        let storage = Storage::open_in_memory().expect("open storage");
        storage.init().expect("init storage");
        let now = now_ts();
        for id in ["acc-a", "acc-b"] {
            storage
                .insert_account(&Account {
                    id: id.to_string(),
                    label: id.to_string(),
                    issuer: "https://auth.openai.com".to_string(),
                    chatgpt_account_id: Some(format!("cgpt-{id}")),
                    workspace_id: None,
                    group_name: None,
                    sort: 0,
                    status: "active".to_string(),
                    created_at: now,
                    updated_at: now,
                })
                .expect("insert account");
            storage
                .insert_token(&Token {
                    account_id: id.to_string(),
                    id_token: String::new(),
                    access_token: format!("tok-{id}"),
                    refresh_token: String::new(),
                    api_key_access_token: None,
                    last_refresh: now,
                })
                .expect("insert token");
        }
        let mut candidates = storage
            .list_gateway_candidates_unfiltered_for_accounts(&["acc-b".to_string()])
            .expect("load b");
        assert_eq!(candidates.len(), 1);
        assert!(pin_candidates_to_file_account(&storage, &mut candidates, "acc-a").expect("pin"));
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0.id, "acc-a");
    }
}
