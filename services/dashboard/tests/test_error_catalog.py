import json
import sqlite3
import pytest

from dashboard.collector import collect, public_id
from dashboard.error_catalog import classify_failure, public_catalog_entries, safe_failure_message
from dashboard.models import Snapshot


@pytest.mark.parametrize(
    ("status_code", "error", "expected_sig", "expected_layer"),
    [
        (499, "连接中断（可能是网络波动或客户端主动取消）", "client_cancelled", "client_cancelled"),
        (500, "读取用量失败(read api key weekly usage failed: database is locked)", "gateway_storage_error", "gateway_pool"),
        (503, "无可用账号(no available account); kind=no_available_account_exhausted; attempted=auth0|abc::cgpt=123; last_attempt=generation retry budget exhausted: shared pool limit", "pool_exhausted", "gateway_pool"),
        (429, "API Key 周额度已用尽（滚动 7 天）(api key weekly quota exhausted: used 24000 cents, limit 24000 cents)", "key_weekly_quota_exhausted", "member_policy"),
        (429, "请求触发单 Key 单并发限制", "key_concurrency_limit", "member_policy"),
        (429, "API Key 并发请求已达上限，请稍后重试", "key_concurrency_limit", "member_policy"),
        (429, "API Key 额度已用尽(api key quota exhausted: used 100, limit 100)", "key_weekly_quota_exhausted", "member_policy"),
        (502, "response write failed: upstream stream read failed", "upstream_stream_interrupted", "upstream_openai"),
        (429, "account temporarily unavailable; kind=bound_account_cooldown; retry_after=18s; account_id=auth0|secret", "pool_cooldown", "gateway_pool"),
        (403, "API Key 已禁用(api key disabled)", "key_disabled", "member_policy"),
        (401, "缺少 API Key(missing api key)", "auth_missing_or_invalid", "member_policy"),
        (502, "code=server_is_overloaded Our servers are currently overloaded", "upstream_overloaded", "upstream_openai"),
        (502, "code=cyber_policy type=invalid_request flagged for cybersecurity risk", "upstream_cyber_policy", "upstream_openai"),
        (499, "code=cyber_policy type=invalid_request flagged for cybersecurity risk", "upstream_cyber_policy", "upstream_openai"),
        (400, "code=cyber_policy type=invalid_request flagged for cybersecurity risk", "upstream_cyber_policy", "upstream_openai"),
        (503, "无可用账号(no available account); kind=no_available_account_exhausted; attempted=auth0|abc; last_attempt=error sending request for url (https://chatgpt.com/backend-api/codex/responses)", "upstream_stream_interrupted", "upstream_openai"),
        (503, "无可用账号(no available account); kind=no_available_account_exhausted; attempted=auth0|abc; last_attempt=upstream response headers timed out after 599986 ms", "upstream_timeout", "upstream_openai"),
        (504, "request timed out after 120s", "upstream_timeout", "upstream_openai"),
        (502, "upstream error: error sending request for url (https://chatgpt.com/secret)", "upstream_stream_interrupted", "upstream_openai"),
        (404, "model_not_found: gpt-6.1-terra", "model_or_param_invalid", "member_policy"),
        (500, "internal panic in router", "gateway_internal_error", "gateway_pool"),
        (502, "code=server_error type=server_error An error occurred while processing", "upstream_server_error", "upstream_openai"),
        (418, "unexpected odd response", "unknown_error", "upstream_openai"),
    ],
)
def test_classify_failure_signatures_and_layers(status_code, error, expected_sig, expected_layer):
    diag = classify_failure(status_code, error)
    assert diag["signature"] == expected_sig
    assert diag["layer"] == expected_layer
    assert diag["meaning"]
    assert diag["action"]


def test_safe_failure_message_strips_secrets_urls_and_account_ids():
    canary = "SECRET-CANARY-VALUE-12345"
    raw = (
        f"无可用账号(no available account); kind=no_available_account_exhausted; "
        f"attempted=auth0|YPycGZB::cgpt=e0a6,google-oauth2|11418::cgpt=9605; "
        f"url=https://private.internal/path {canary} user@example.com sk-1234567890abcdef"
    )
    msg = safe_failure_message(503, raw)
    assert canary not in msg
    assert "auth0|" not in msg
    assert "google-oauth2" not in msg
    assert "private.internal" not in msg
    assert "user@example.com" not in msg
    assert "sk-1234567890" not in msg
    assert "kind=no_available_account_exhausted" in msg
    assert "已尝试 2 个共享账号" in msg


def test_collector_enriches_daily_signatures_model_weather_and_fractional_cents(sample):
    with sqlite3.connect(sample["db"]) as db:
        db.execute("ALTER TABLE request_logs ADD COLUMN key_id TEXT")
        db.execute("ALTER TABLE request_logs ADD COLUMN account_id TEXT")
        db.execute("ALTER TABLE request_logs ADD COLUMN model TEXT")
        db.execute(
            "INSERT INTO request_logs(id,error,upstream_url,status_code,duration_ms,first_response_ms,created_at,key_id,account_id,model) VALUES(?,?,?,?,?,?,?,?,?,?)",
            (100, "code=server_is_overloaded " + sample["canary"], sample["canary"], 502, 400, None, sample["day"] + 20, "internal-key-a", "internal-account", "gpt-6-astra"),
        )
        db.execute(
            "INSERT INTO request_logs(id,error,upstream_url,status_code,duration_ms,first_response_ms,created_at,key_id,account_id,model) VALUES(?,?,?,?,?,?,?,?,?,?)",
            (101, None, sample["canary"], 200, 1400, 350, sample["day"] + 25, "internal-key-a", "internal-account", "gpt-6-astra"),
        )
        db.execute(
            "INSERT INTO request_token_stats VALUES(?,?,?,?,?,?,?,?,?,?)",
            (101, "internal-key-a", "gpt-6-astra", 1, sample["day"] + 25, 100, 0, 50, 150, 0.27),
        )
    snap = collect(sample["config"], sample["now"])
    Snapshot.model_validate(snap)

    encoded = json.dumps(snap, ensure_ascii=False)
    assert sample["canary"] not in encoded

    # Verify fractional weekly cents accuracy (0.10 + 0.20 + 0.27 = 0.57 => 57 cents) and next release
    key_a = next(k for k in snap["keys"] if k["id"] == public_id("key", "internal-key-a", sample["config"]["id_secret"]))
    assert key_a["weekly_used_cents"] == 57
    assert key_a["weekly_remaining_cents"] == 96000 - 57
    assert key_a["next_release_at"] is not None
    assert key_a["next_release_cents"] > 0

    # Verify daily signature explanation & effective_success_rate
    today_h = snap["request_health"]["today"]
    assert today_h["signatures"]
    sig_names = {s["signature"] for s in today_h["signatures"]}
    assert {"no_available_account", "pool_exhausted"} & sig_names
    assert "upstream_overloaded" in sig_names
    assert today_h["effective_success_rate"] >= today_h["success_rate"]

    # Verify model weather and safe account label in failures (never canary accounts.label)
    assert any(w["model"] == "gpt-6-astra" and w["today_overload_count"] >= 1 for w in snap["model_weather"])
    acct_failure = next(f for f in snap["recent_failures"] if f["signature"] == "upstream_overloaded")
    assert acct_failure["account_label"] == "账号 01"
    assert acct_failure["key_label"] == "测试 A / Codex CLI"


def test_catalog_entries_complete():
    entries = public_catalog_entries()
    assert len(entries) == 16
    assert len({e["signature"] for e in entries}) == 16


def test_error_catalog_has_no_stale_240_copy():
    import dashboard.error_catalog as ec
    from pathlib import Path
    text = Path(ec.__file__).read_text(encoding="utf-8")
    assert "$240" not in text


def test_member_policy_excluded_from_system_failures_and_anon_probes_filtered(sample):
    with sqlite3.connect(sample["db"]) as db:
        db.execute("ALTER TABLE request_logs ADD COLUMN key_id TEXT")
        db.execute("ALTER TABLE request_logs ADD COLUMN account_id TEXT")
        db.execute("ALTER TABLE request_logs ADD COLUMN model TEXT")
        db.execute("ALTER TABLE request_logs ADD COLUMN original_path TEXT")
        db.execute("DELETE FROM request_logs")
        rows = [
            (201, None, sample["canary"], 200, 1200, 300, sample["day"] + 10, "internal-key-a", "internal-account", "gpt-6-astra", "/v1/responses"),
            (202, None, sample["canary"], 200, 1400, 350, sample["day"] + 15, "internal-key-a", "internal-account", "gpt-6-astra", "/v1/responses"),
            (203, "缺少 API Key(missing api key)", None, 401, 2, None, sample["day"] + 20, None, None, None, "/v1/models"),
            (204, "缺少 API Key(missing api key)", None, 401, 2, None, sample["day"] + 25, None, None, None, "/v1/models"),
            (205, "配置错误：未配置auth.json的OPENAI_API_KEY(invalid api key)", None, 403, 2, None, sample["day"] + 26, None, None, None, "/v1/models"),
            (206, "API Key 并发请求已达上限，请稍后重试", None, 429, 10, None, sample["day"] + 30, "internal-key-a", None, "gpt-6-astra", "/v1/responses"),
            (207, "model_not_found: auto-flash", None, 404, 5, None, sample["day"] + 35, "internal-key-a", None, "auto-flash", "/v1/responses"),
            (208, "连接中断（可能是网络波动或客户端主动取消）", sample["canary"], 499, 500, None, sample["day"] + 40, "internal-key-a", "internal-account", "gpt-6-astra", "/v1/responses"),
            (209, "response write failed: upstream stream read failed", sample["canary"], 502, 800, None, sample["day"] - 86300, "internal-key-a", "internal-account", "gpt-6-astra", "/v1/responses"),
        ]
        db.executemany(
            "INSERT INTO request_logs(id,error,upstream_url,status_code,duration_ms,first_response_ms,created_at,key_id,account_id,model,original_path) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
            rows,
        )
    snap = collect(sample["config"], sample["now"])
    Snapshot.model_validate(snap)

    today = snap["request_health"]["today"]
    assert today["requests"] == 5
    assert today["success"] == 2
    assert today["failed"] == 3
    assert today["member_policy_count"] == 2
    assert today["client_cancelled_count"] == 1
    assert today["system_failed_count"] == 0
    assert today["effective_success_rate"] == 100.0
    layers = {item["layer"]: item["count"] for item in today["error_layers"]}
    assert layers == {"gateway_pool": 0, "upstream_openai": 0, "member_policy": 2, "client_cancelled": 1}
    sig_map = {item["signature"]: item for item in today["signatures"]}
    assert "key_concurrency_limit" in sig_map
    assert sig_map["key_concurrency_limit"]["layer"] == "member_policy"
    assert "pool_cooldown" not in sig_map

    yesterday = snap["request_health"]["days"][-2]
    assert yesterday["system_failed_count"] == 1
    assert yesterday["client_cancelled_count"] == 0
    y_cats = {item["kind"]: item["count"] for item in yesterday["error_categories"]}
    assert y_cats["network_error"] == 1
    assert y_cats["client_cancelled"] == 0

    assert all(f["status_code"] != 401 for f in snap["recent_failures"])
    assert any(f["signature"] == "key_concurrency_limit" for f in snap["recent_failures"])

    astra = next(w for w in snap["model_weather"] if w["model"] == "gpt-6-astra")
    assert astra["today_success_rate"] == 100.0
    assert astra["status"] == "smooth"
