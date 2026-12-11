from typing import Literal

from pydantic import BaseModel, ConfigDict, Field


ErrorLayer = Literal["gateway_pool", "upstream_openai", "member_policy", "client_cancelled"]
ErrorSeverity = Literal["critical", "warn", "info", "muted"]


class ClosedModel(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, allow_inf_nan=False)


class Usage(ClosedModel):
    requests: int = Field(ge=0)
    input_tokens: int = Field(ge=0)
    cached_tokens: int = Field(ge=0)
    output_tokens: int = Field(ge=0)
    total_tokens: int = Field(ge=0)
    estimated_usd: float = Field(ge=0)


class Periods(ClosedModel):
    today: Usage
    week: Usage
    recorded: Usage


class PoolUsage(ClosedModel):
    openai: Periods
    claude: Periods
    unattributed: Periods


class Window(ClosedModel):
    minutes: int | None = Field(default=None, gt=0)
    remaining_percent: float | None = Field(default=None, ge=0, le=100)
    resets_at: int | None = Field(default=None, ge=0)


class Account(ClosedModel):
    id: str = Field(pattern=r"^acct-[a-f0-9]{12}$")
    label: str = Field(min_length=1, max_length=32)
    group_name: str | None = Field(default=None, min_length=1, max_length=128)
    plan: Literal["pro", "plus", "team", "business", "enterprise", "free", "unknown"]
    status: Literal["enabled", "disabled", "unavailable", "unknown"]
    force_enabled: bool = False
    primary: Window
    secondary: Window
    captured_at: int | None = Field(default=None, ge=0)
    email: str | None = Field(default=None, max_length=254, pattern=r"^[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,63}$")
    subscription_expires_at: int | None = Field(default=None, gt=0)
    subscription_renews_at: int | None = Field(default=None, gt=0)
    sort_order: int | None = None
    proxy_state: Literal["configured", "disabled", "inherited", "unknown"] = "unknown"
    capacity_override: bool = False
    capacity_primary_tokens: int | None = Field(default=None, gt=0)
    capacity_secondary_tokens: int | None = Field(default=None, gt=0)
    spark_primary: Window = Field(default_factory=Window)
    spark_secondary: Window = Field(default_factory=Window)
    reset_available_count: int | None = Field(default=None, ge=0, le=9007199254740991)
    reset_next_expires_at: int | None = Field(default=None, gt=0)
    weekly_used_cents: int = Field(default=0, ge=0, le=9007199254740991)
    weekly_limit_cents: int | None = Field(default=None, ge=0, le=9007199254740991)
    weekly_remaining_cents: int | None = Field(default=None, ge=0, le=9007199254740991)
    weekly_reset_at: int | None = Field(default=None, ge=0)
    today_requests: int = Field(default=0, ge=0)
    today_success_rate: float | None = Field(default=None, ge=0, le=100)
    week_requests: int = Field(default=0, ge=0)
    last_used_at: int | None = Field(default=None, ge=0)


class ClaudeAccount(ClosedModel):
    id: str = Field(pattern=r"^acct-[a-f0-9]{12}$")
    label: str = Field(min_length=1, max_length=32)
    email: str | None = Field(default=None, max_length=254, pattern=r"^[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,63}$")
    plan: Literal["pro", "max", "team", "enterprise", "free", "unknown"] = "unknown"
    status: Literal["enabled", "disabled", "needs_login", "unknown"] = "unknown"
    sort_order: int | None = None
    updated_at: int | None = Field(default=None, ge=0)
    five_hour: Window = Field(default_factory=Window)
    seven_day: Window = Field(default_factory=Window)
    captured_at: int | None = Field(default=None, ge=0)
    last_attempt_at: int | None = Field(default=None, ge=0)
    next_attempt_at: int | None = Field(default=None, ge=0)
    last_error: Literal["rate_limited", "auth_error", "timeout", "network_error", "invalid_response", "upstream_error", "query_failed"] | None = None


class FailureLog(ClosedModel):
    occurred_at: int = Field(ge=0)
    date: str = Field(default="", max_length=10)
    status_code: int = Field(ge=100, le=599)
    category: str = Field(min_length=1, max_length=32)
    signature: str = Field(default="unknown_error", min_length=1, max_length=48)
    layer: ErrorLayer = "upstream_openai"
    severity: ErrorSeverity = "warn"
    title: str = Field(default="", max_length=80)
    meaning: str = Field(default="", max_length=240)
    action: str = Field(default="", max_length=240)
    model: str | None = Field(default=None, max_length=64)
    key_id: str | None = Field(default=None, pattern=r"^key-[a-f0-9]{12}$")
    key_label: str | None = Field(default=None, max_length=128)
    account_label: str | None = Field(default=None, max_length=32)
    duration_ms: int | None = Field(default=None, ge=0)
    message: str = Field(default="", max_length=500)


class Key(ClosedModel):
    id: str = Field(pattern=r"^key-[a-f0-9]{12}$")
    label: str = Field(min_length=1, max_length=128)
    group_name: str | None = Field(default=None, min_length=1, max_length=128)
    status: Literal["enabled", "disabled", "unavailable", "unknown"]
    last_used_at: int | None = Field(default=None, ge=0)
    usage: Periods
    display_id: str | None = Field(default=None, pattern=r"^gk_[a-f0-9]{12}$")
    protocol: Literal["openai_compat", "anthropic_native", "gemini_native", "unknown"] = "unknown"
    rotation: Literal["account_rotation", "aggregate_api_rotation", "hybrid_rotation", "hybrid_aggregate_first_rotation", "unknown"] = "unknown"
    model_binding: Literal["request", "fixed", "unlisted", "unknown"] = "unknown"
    bound_model: str | None = Field(default=None, pattern=r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")
    quota_limit_tokens: int | None = Field(default=None, gt=0, le=9007199254740991)
    quota_config_known: bool = False
    weekly_used_cents: int = Field(default=0, ge=0, le=9007199254740991)
    weekly_limit_cents: int = Field(default=48000, ge=0, le=9007199254740991)
    weekly_remaining_cents: int = Field(default=48000, ge=0, le=9007199254740991)
    weekly_unlimited: bool = False
    next_release_at: int | None = Field(default=None, ge=0)
    next_release_cents: int = Field(default=0, ge=0, le=9007199254740991)
    is_historical: bool = False
    upstream_provider: Literal["openai", "claude", "unknown"] = "unknown"


class KeyGroup(ClosedModel):
    id: str = Field(pattern=r"^group-[a-f0-9]{12}$")
    label: str = Field(min_length=1, max_length=128)
    kind: Literal["named", "unrestricted", "unattributed"]
    key_count: int = Field(ge=0, le=5000)
    usage: Periods


class ModelPrice(ClosedModel):
    status: Literal["official", "estimated", "custom", "missing", "unknown"] = "missing"
    input_usd_per_million: float | None = Field(default=None, ge=0)
    cached_input_usd_per_million: float | None = Field(default=None, ge=0)
    cache_write_usd_per_million: float | None = Field(default=None, ge=0)
    output_usd_per_million: float | None = Field(default=None, ge=0)


class CatalogModel(ClosedModel):
    model: str = Field(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")
    name: str = Field(min_length=1, max_length=128)
    release_date: str | None = Field(default=None, pattern=r"^\d{4}-\d{2}-\d{2}$")
    description: str = Field(default="", max_length=600)
    origin: Literal["builtin", "custom", "unknown"] = "unknown"
    enabled: bool | None = None
    supported_in_api: bool | None = None
    instructions_mode: Literal["passthrough", "fallback", "override", "unknown"] = "unknown"
    price: ModelPrice = Field(default_factory=ModelPrice)
    route_count: int = Field(default=0, ge=0)
    account_pool_routes: int = Field(default=0, ge=0)
    aggregate_api_routes: int = Field(default=0, ge=0)


class ModelUsage(ClosedModel):
    model: str = Field(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")
    usage: Usage


class ModelWeather(ClosedModel):
    model: str = Field(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")
    today_requests: int = Field(default=0, ge=0)
    week_requests: int = Field(default=0, ge=0)
    today_success_rate: float | None = Field(default=None, ge=0, le=100)
    week_effective_success_rate: float | None = Field(default=None, ge=0, le=100)
    today_overload_count: int = Field(default=0, ge=0)
    week_overload_count: int = Field(default=0, ge=0)
    decode_p50: float | None = Field(default=None, ge=0)
    ttft_p50_ms: float | None = Field(default=None, ge=0)
    status: Literal["smooth", "busy", "degraded", "idle"] = "idle"


class ErrorCategoryCount(ClosedModel):
    kind: Literal[
        "no_available_account",
        "rate_limited",
        "auth_error",
        "timeout",
        "client_cancelled",
        "network_error",
        "upstream_overloaded",
        "invalid_request",
        "upstream_error",
        "unknown_error",
    ]
    count: int = Field(ge=0)


class ErrorLayerCount(ClosedModel):
    layer: ErrorLayer
    count: int = Field(ge=0)


class DailyErrorSignature(ClosedModel):
    signature: str = Field(min_length=1, max_length=48)
    layer: ErrorLayer
    severity: ErrorSeverity
    title: str = Field(min_length=1, max_length=80)
    meaning: str = Field(min_length=1, max_length=240)
    action: str = Field(min_length=1, max_length=240)
    count: int = Field(ge=0)
    status_codes: list[int] = Field(default_factory=list, max_length=12)
    top_models: list[str] = Field(default_factory=list, max_length=6)
    affected_keys: int = Field(default=0, ge=0)
    last_seen_at: int | None = Field(default=None, ge=0)
    sample_message: str = Field(default="", max_length=320)


class FailureStatusCount(ClosedModel):
    status_code: int = Field(ge=100, le=599)
    count: int = Field(ge=0)


class RequestHealthSummary(ClosedModel):
    requests: int = Field(ge=0)
    success: int = Field(ge=0)
    failed: int = Field(ge=0)
    success_rate: float = Field(ge=0, le=100)
    effective_success_rate: float = Field(default=0.0, ge=0, le=100)
    client_cancelled_count: int = Field(default=0, ge=0)
    member_policy_count: int = Field(default=0, ge=0)
    system_failed_count: int = Field(default=0, ge=0)
    error_categories: list[ErrorCategoryCount] = Field(max_length=10)
    error_layers: list[ErrorLayerCount] = Field(default_factory=list, max_length=8)
    signatures: list[DailyErrorSignature] = Field(default_factory=list, max_length=25)
    failure_statuses: list[FailureStatusCount] = Field(max_length=500)
    average_duration_ms: float | None = Field(default=None, ge=0)
    average_first_response_ms: float | None = Field(default=None, ge=0)
    last_success_at: int | None = Field(default=None, ge=0)
    last_failure_at: int | None = Field(default=None, ge=0)


class DailyRequestHealth(RequestHealthSummary):
    date: str = Field(pattern=r"^\d{4}-\d{2}-\d{2}$")


class RequestHealth(ClosedModel):
    today: RequestHealthSummary
    week: RequestHealthSummary
    recorded: RequestHealthSummary
    days: list[DailyRequestHealth] = Field(max_length=31)
    history_days: int = Field(ge=1, le=31)


class SpeedPoint(ClosedModel):
    samples: int = Field(default=0, ge=0)
    output_tokens: int = Field(default=0, ge=0)
    e2e_p50: float | None = Field(default=None, ge=0)
    e2e_p90: float | None = Field(default=None, ge=0)
    decode_p50: float | None = Field(default=None, ge=0)
    decode_p90: float | None = Field(default=None, ge=0)


class ModelSpeed(SpeedPoint):
    model: str = Field(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$")


class SpeedStats(SpeedPoint):
    models: list[ModelSpeed] = Field(default_factory=list, max_length=50)


class TerminalOriginItem(ClosedModel):
    label: str = Field(min_length=1, max_length=80)
    url: str = Field(min_length=1, max_length=200, pattern=r"^https?://[A-Za-z0-9._:-]+$")


class TerminalOrigins(ClosedModel):
    public: TerminalOriginItem
    intranet: TerminalOriginItem | None = None


class SnapshotPolicy(ClosedModel):
    key_weekly_limit_cents: int = Field(default=48000, ge=0, le=9007199254740991)
    key_max_concurrency: int = Field(default=3, ge=1, le=64)
    account_max_inflight: int = Field(default=5, ge=0, le=256)


class Snapshot(ClosedModel):
    schema_version: Literal[1]
    generated_at: int = Field(ge=0)
    timezone: Literal["Asia/Shanghai"]
    accounts: list[Account] = Field(max_length=1000)
    claude_accounts: list[ClaudeAccount] = Field(default_factory=list, max_length=1000)
    keys: list[Key] = Field(max_length=5000)
    key_groups: list[KeyGroup] = Field(default_factory=list, max_length=5001)
    totals: Periods
    pool_usage: PoolUsage | None = None
    models_week: list[ModelUsage] = Field(max_length=50)
    model_catalog: list[CatalogModel] = Field(default_factory=list, max_length=500)
    catalog_unlisted_count: int = Field(default=0, ge=0)
    model_weather: list[ModelWeather] = Field(default_factory=list, max_length=50)
    request_health: RequestHealth | None = None
    recent_failures: list[FailureLog] = Field(default_factory=list, max_length=250)
    speed: SpeedStats | None = None
    terminal_origins: TerminalOrigins | None = None
    policy: SnapshotPolicy | None = None
