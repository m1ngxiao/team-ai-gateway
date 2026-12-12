use codexmanager_core::storage::{ApiKey, Storage};

use crate::storage_helpers::{hash_platform_key, open_storage, StorageHandle};

/// 函数 `open_storage_or_error`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - super: 参数 super
///
/// # 返回
/// 返回函数执行结果
pub(super) fn open_storage_or_error() -> Result<StorageHandle, super::LocalValidationError> {
    open_storage().ok_or_else(|| {
        super::LocalValidationError::new(
            500,
            crate::gateway::bilingual_error("存储不可用", "storage unavailable"),
        )
    })
}

/// 函数 `load_active_api_key`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - super: 参数 super
///
/// # 返回
/// 返回函数执行结果
pub(super) fn load_active_api_key(
    storage: &Storage,
    platform_key: &str,
    request_url: &str,
    debug: bool,
) -> Result<ApiKey, super::LocalValidationError> {
    load_active_api_key_with_options(storage, platform_key, request_url, debug, false)
}

pub(super) fn load_active_api_key_with_options(
    storage: &Storage,
    platform_key: &str,
    request_url: &str,
    debug: bool,
    skip_quota_check: bool,
) -> Result<ApiKey, super::LocalValidationError> {
    let key_hash = hash_platform_key(platform_key);
    let api_key = storage.find_api_key_by_hash(&key_hash).map_err(|err| {
        super::LocalValidationError::new(
            500,
            crate::gateway::bilingual_error("读取存储失败", format!("storage read failed: {err}")),
        )
    })?;

    let Some(api_key) = api_key else {
        if debug {
            log::warn!(
                "event=gateway_auth_invalid path={} status=403 key_hash_prefix={}",
                request_url,
                &key_hash[..8]
            );
        }
        return Err(super::LocalValidationError::new(
            403,
            crate::gateway::MISSING_AUTH_JSON_OPENAI_API_KEY_ERROR,
        ));
    };

    ensure_active_api_key(storage, api_key, request_url, debug, skip_quota_check)
}

pub(super) fn load_active_api_key_by_id(
    storage: &Storage,
    key_id: &str,
    request_url: &str,
) -> Result<ApiKey, super::LocalValidationError> {
    load_active_api_key_by_id_with_options(storage, key_id, request_url, false)
}

pub(super) fn load_active_api_key_by_id_with_options(
    storage: &Storage,
    key_id: &str,
    request_url: &str,
    skip_quota_check: bool,
) -> Result<ApiKey, super::LocalValidationError> {
    let api_key = storage.find_api_key_by_id(key_id).map_err(|err| {
        super::LocalValidationError::new(
            500,
            crate::gateway::bilingual_error("读取存储失败", format!("storage read failed: {err}")),
        )
    })?;
    let Some(api_key) = api_key else {
        return Err(super::LocalValidationError::new(
            403,
            crate::gateway::bilingual_error("API Key 不存在", "api key not found"),
        ));
    };
    ensure_active_api_key(storage, api_key, request_url, false, skip_quota_check)
}

fn ensure_active_api_key(
    storage: &Storage,
    api_key: ApiKey,
    request_url: &str,
    debug: bool,
    skip_quota_check: bool,
) -> Result<ApiKey, super::LocalValidationError> {
    if api_key.status != "active" {
        if debug {
            log::warn!(
                "event=gateway_auth_disabled path={} status=403 key_id={}",
                request_url,
                api_key.id
            );
        }
        return Err(super::LocalValidationError::new(
            403,
            crate::gateway::bilingual_error("API Key 已禁用", "api key disabled"),
        )
        .with_key_id(api_key.id.clone()));
    }

    if skip_quota_check {
        return Ok(api_key);
    }

    if let Some(limit) = storage
        .find_api_key_quota_limit(&api_key.id)
        .map_err(|err| {
            super::LocalValidationError::new(
                500,
                crate::gateway::bilingual_error(
                    "读取存储失败",
                    format!("storage read failed: {err}"),
                ),
            )
            .with_key_id(api_key.id.clone())
        })?
    {
        let used = storage
            .api_key_total_token_usage(&api_key.id)
            .map_err(|err| {
                super::LocalValidationError::new(
                    500,
                    crate::gateway::bilingual_error(
                        "读取用量失败",
                        format!("read api key usage failed: {err}"),
                    ),
                )
                .with_key_id(api_key.id.clone())
            })?;
        if limit > 0 && used >= limit {
            if debug {
                log::warn!(
                    "event=gateway_auth_quota_exhausted path={} status=429 key_id={} used={} limit={}",
                    request_url,
                    api_key.id,
                    used,
                    limit
                );
            }
            return Err(super::LocalValidationError::new(
                429,
                crate::gateway::bilingual_error(
                    "API Key 额度已用尽",
                    format!("api key quota exhausted: used {used}, limit {limit}"),
                ),
            )
            .with_key_id(api_key.id.clone()));
        }
    }

    let limit_cents = storage
        .effective_key_weekly_limit_cents(&api_key.id)
        .map_err(|err| {
            super::LocalValidationError::new(
                500,
                crate::gateway::bilingual_error(
                    "读取额度配置失败",
                    format!("read api key weekly limit failed: {err}"),
                ),
            )
            .with_key_id(api_key.id.clone())
        })?;
    if limit_cents > 0 {
        let now = codexmanager_core::storage::now_ts();
        let used_cents = storage
            .key_usage_cents_rolling_7d(&api_key.id, now)
            .map_err(|err| {
                super::LocalValidationError::new(
                    500,
                    crate::gateway::bilingual_error(
                        "读取用量失败",
                        format!("read api key weekly usage failed: {err}"),
                    ),
                )
                .with_key_id(api_key.id.clone())
            })?;
        if used_cents >= limit_cents {
            if debug {
                log::warn!(
                    "event=gateway_auth_weekly_quota_exhausted path={} status=429 key_id={} used_cents={} limit_cents={}",
                    request_url,
                    api_key.id,
                    used_cents,
                    limit_cents
                );
            }
            return Err(super::LocalValidationError::new(
                429,
                crate::gateway::bilingual_error(
                    "API Key 周额度已用尽（滚动 7 天）",
                    format!(
                        "api key weekly quota exhausted: used {used_cents} cents, limit {limit_cents} cents"
                    ),
                ),
            )
            .with_key_id(api_key.id.clone()));
        }
    }

    Ok(api_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codexmanager_core::storage::{now_ts, RequestTokenStat, UpstreamProvider};

    #[test]
    fn unlimited_weekly_key_bypasses_rolling_cap_while_default_key_is_blocked() {
        let storage = Storage::open_in_memory().expect("open");
        storage.init().expect("init");
        let now = now_ts();
        for (id, raw_key) in [("gk_capped", "sk-test-capped-key"), ("gk_unlim", "sk-test-unlim-key")]
        {
            storage
                .insert_api_key(&ApiKey {
                    id: id.to_string(),
                    name: Some(id.to_string()),
                    model_slug: None,
                    reasoning_effort: None,
                    service_tier: None,
                    rotation_strategy: "account_rotation".to_string(),
                    upstream_provider: UpstreamProvider::Openai,
                    aggregate_api_id: None,
                    account_plan_filter: None,
                    aggregate_api_url: None,
                    client_type: "codex".to_string(),
                    protocol_type: "openai_compat".to_string(),
                    auth_scheme: "authorization_bearer".to_string(),
                    upstream_base_url: None,
                    static_headers_json: None,
                    key_hash: hash_platform_key(raw_key),
                    status: "active".to_string(),
                    created_at: now,
                    last_used_at: None,
                })
                .expect("insert key");
            storage
                .insert_request_token_stat(&RequestTokenStat {
                    request_log_id: if id == "gk_capped" { 101 } else { 102 },
                    key_id: Some(id.to_string()),
                    estimated_cost_usd: Some((codexmanager_core::storage::DEFAULT_KEY_WEEKLY_LIMIT_CENTS as f64 / 100.0) + 20.0),
                    created_at: now - 60,
                    ..RequestTokenStat::default()
                })
                .expect("insert cost over default $480");
        }
        storage
            .set_key_weekly_limit_cents("gk_unlim", Some(0))
            .expect("set unlimited");

        let capped_err = load_active_api_key(&storage, "sk-test-capped-key", "/v1/responses", false)
            .expect_err("capped key must be rejected");
        assert_eq!(capped_err.status_code, 429);

        let unlim_ok = load_active_api_key(&storage, "sk-test-unlim-key", "/v1/responses", false)
            .expect("unlimited key must bypass rolling weekly cap");
        assert_eq!(unlim_ok.id, "gk_unlim");
    }
}
