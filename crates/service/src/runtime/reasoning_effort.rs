/// 函数 `normalize_reasoning_effort`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - crate: 参数 crate
///
/// # 返回
/// 返回函数执行结果
pub(crate) fn normalize_reasoning_effort(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        // 兼容历史写法；统一改写为官方使用的 xhigh，避免不同拼写在上游行为不一致。
        "extra_high" => Some("xhigh"),
        _ => None,
    }
}

/// 函数 `normalize_reasoning_effort_owned`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - crate: 参数 crate
///
/// # 返回
/// 返回函数执行结果
pub(crate) fn normalize_reasoning_effort_owned(value: Option<String>) -> Option<String> {
    value
        .as_deref()
        .and_then(normalize_reasoning_effort)
        .map(str::to_string)
}

/// Codex 的 Ultra 与 Persistent 是客户端编排模式：
/// - Ultra 对应的上游单次推理强度为 Max；
/// - Persistent 对应的 Responses API 线上字段为 disabled（与官方 codex-rs 0.177+ 一致）。
pub(crate) fn normalize_client_reasoning_effort_for_upstream(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "ultra" => Some("max"),
        "persistent" | "disabled" => Some("disabled"),
        _ => normalize_reasoning_effort(value),
    }
}

pub(crate) fn is_persistent_mode_effort_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "persistent" | "disabled"
    )
}

pub(crate) fn is_ultra_to_max_normalization(
    client_value: Option<&str>,
    effective_value: Option<&str>,
) -> bool {
    client_value.is_some_and(|value| value.trim().eq_ignore_ascii_case("ultra"))
        && effective_value.is_some_and(|value| value.trim().eq_ignore_ascii_case("max"))
}

pub(crate) fn is_persistent_to_disabled_normalization(
    client_value: Option<&str>,
    effective_value: Option<&str>,
) -> bool {
    client_value.is_some_and(|value| value.trim().eq_ignore_ascii_case("persistent"))
        && effective_value.is_some_and(|value| value.trim().eq_ignore_ascii_case("disabled"))
}

pub(crate) fn is_client_reasoning_effort_normalization(
    client_value: Option<&str>,
    effective_value: Option<&str>,
) -> bool {
    is_ultra_to_max_normalization(client_value, effective_value)
        || is_persistent_to_disabled_normalization(client_value, effective_value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_reasoning_effort_accepts_max_but_not_ultra_or_persistent() {
        assert_eq!(normalize_reasoning_effort(" MAX "), Some("max"));
        assert_eq!(normalize_reasoning_effort("ultra"), None);
        assert_eq!(normalize_reasoning_effort("persistent"), None);
        assert_eq!(normalize_reasoning_effort("disabled"), None);
    }

    #[test]
    fn client_ultra_is_preserved_as_a_distinct_input_but_sent_upstream_as_max() {
        assert_eq!(
            normalize_client_reasoning_effort_for_upstream(" Ultra "),
            Some("max")
        );
        assert!(is_ultra_to_max_normalization(Some("ultra"), Some("max")));
        assert!(is_client_reasoning_effort_normalization(
            Some("ultra"),
            Some("max")
        ));
        assert!(!is_ultra_to_max_normalization(Some("max"), Some("max")));
    }

    #[test]
    fn client_persistent_normalizes_to_disabled_for_upstream() {
        assert_eq!(
            normalize_client_reasoning_effort_for_upstream(" Persistent "),
            Some("disabled")
        );
        assert_eq!(
            normalize_client_reasoning_effort_for_upstream("disabled"),
            Some("disabled")
        );
        assert!(is_persistent_mode_effort_value("persistent"));
        assert!(is_persistent_mode_effort_value(" DISABLED "));
        assert!(!is_persistent_mode_effort_value("high"));
        assert!(is_persistent_to_disabled_normalization(
            Some("persistent"),
            Some("disabled")
        ));
        assert!(is_client_reasoning_effort_normalization(
            Some("persistent"),
            Some("disabled")
        ));
        assert!(!is_persistent_to_disabled_normalization(
            Some("disabled"),
            Some("disabled")
        ));
    }
}
