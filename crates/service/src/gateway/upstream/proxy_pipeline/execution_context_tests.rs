use super::{resolve_direct_upstream_model_for_log, GatewayUpstreamExecutionContext};
use crate::gateway::ResponseAdapter;
use codexmanager_core::storage::Storage;

fn context_with_reasoning<'a>(
    storage: &'a Storage,
    model: Option<&'a str>,
    client_reasoning: Option<&'a str>,
    effective_reasoning: Option<&'a str>,
) -> GatewayUpstreamExecutionContext<'a> {
    GatewayUpstreamExecutionContext::new(
        "trace-test",
        storage,
        "key-test",
        "/v1/responses",
        "/v1/responses",
        "POST",
        ResponseAdapter::Passthrough,
        "openai_compat",
        model,
        model,
        Some("client_request"),
        client_reasoning,
        effective_reasoning,
        Some("client_request"),
        None,
        None,
        None,
        None,
        None,
        None,
        0,
        1,
        4,
    )
}

#[test]
fn direct_upstream_model_is_logged_for_override() {
    assert_eq!(
        resolve_direct_upstream_model_for_log(Some("gpt-5"), Some("gpt-5.4-openai-compact"),),
        Some("gpt-5.4-openai-compact")
    );
}

#[test]
fn direct_upstream_model_is_ignored_when_same_as_platform_model() {
    assert_eq!(
        resolve_direct_upstream_model_for_log(Some("gpt-5"), Some("gpt-5")),
        None
    );
}

#[test]
fn is_ultra_request_grants_headroom_for_ultra_and_persistent_modes() {
    let storage = Storage::open_in_memory().expect("open in-memory storage");

    assert!(context_with_reasoning(&storage, Some("gpt-6.3-astra"), Some("ultra"), Some("max")).is_ultra_request());
    assert!(context_with_reasoning(&storage, Some("gpt-6.3-astra"), Some("persistent"), Some("disabled")).is_ultra_request());
    assert!(context_with_reasoning(&storage, Some("gpt-6.3-astra"), Some("disabled"), Some("disabled")).is_ultra_request());
    assert!(context_with_reasoning(&storage, Some("gpt-6.3-astra"), None, Some("disabled")).is_ultra_request());
    assert!(!context_with_reasoning(&storage, Some("gpt-6.3-astra"), Some("high"), Some("high")).is_ultra_request());
    assert!(!context_with_reasoning(&storage, Some("gpt-6.3-astra"), Some("max"), Some("max")).is_ultra_request());
}
