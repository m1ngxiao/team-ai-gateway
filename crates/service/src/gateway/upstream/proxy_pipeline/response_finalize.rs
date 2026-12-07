use std::sync::Arc;
use tiny_http::{Header, Request};

use super::super::super::anthropic_context_management::AnthropicContextEnrichment;
use super::super::super::anthropic_safeguards::SafeguardEvaluator;
use super::super::super::request_log::RequestLogUsage;
use super::super::GatewayUpstreamResponse;
use super::execution_context::GatewayUpstreamExecutionContext;

pub(super) enum FinalizeUpstreamResponseOutcome {
    Handled { final_status: u16 },
}

/// 函数 `respond_terminal`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - in super: 参数 in super
///
/// # 返回
/// 返回函数执行结果
pub(in super::super) fn respond_terminal(
    request: Request,
    status_code: u16,
    message: String,
    trace_id: Option<&str>,
) -> Result<(), String> {
    let response_message = super::super::super::error_message_for_client(
        super::super::super::prefers_raw_errors_for_tiny_http_request(&request),
        message,
    );
    let response = super::super::super::error_response::terminal_text_response(
        status_code,
        response_message,
        trace_id,
    );
    let _ = request.respond(response);
    Ok(())
}

pub(in super::super) fn respond_temporary_unavailable(
    request: Request,
    message: String,
    retry_after_secs: u64,
    trace_id: Option<&str>,
) -> Result<(), String> {
    let response = temporary_unavailable_response(
        super::super::super::prefers_raw_errors_for_tiny_http_request(&request),
        message,
        retry_after_secs,
        trace_id,
    );
    let _ = request.respond(response);
    Ok(())
}

pub(in super::super) fn respond_conversation_rebind_required(
    request: Request,
    message: String,
    trace_id: Option<&str>,
) -> Result<(), String> {
    let response_message = super::super::super::error_message_for_client(
        super::super::super::prefers_raw_errors_for_tiny_http_request(&request),
        message,
    );
    let response = super::super::super::error_response::terminal_text_response(
        409,
        response_message,
        trace_id,
    );
    let _ = request.respond(response);
    Ok(())
}

fn temporary_unavailable_response(
    raw_errors: bool,
    message: String,
    retry_after_secs: u64,
    trace_id: Option<&str>,
) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let response_message = super::super::super::error_message_for_client(raw_errors, message);
    let mut response = super::super::super::error_response::terminal_text_response(
        429,
        response_message,
        trace_id,
    );
    let retry_after = retry_after_secs.max(1).to_string();
    if let Ok(header) = Header::from_bytes(b"Retry-After", retry_after.as_bytes()) {
        response.add_header(header);
    }
    response
}

/// 函数 `is_client_disconnect_error`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - message: 参数 message
///
/// # 返回
/// 返回函数执行结果
fn is_client_disconnect_error(message: &str) -> bool {
    let normalized = message.trim().to_ascii_lowercase();
    normalized.contains("broken pipe")
        || normalized.contains("connection reset")
        || normalized.contains("connection aborted")
        || normalized.contains("connection was forcibly closed")
        || normalized.contains("os error 32")
        || normalized.contains("os error 54")
        || normalized.contains("os error 104")
}

fn classify_stream_terminal_error_status(stream_terminal_error: Option<&str>) -> Option<u16> {
    let raw = stream_terminal_error.map(str::trim).filter(|s| !s.is_empty())?;
    let normalized = raw.to_ascii_lowercase();
    if normalized.contains("type=invalid_request")
        || normalized.contains("cyber_policy")
        || normalized.contains("content_policy")
        || normalized.contains("usage_policy")
        || normalized.contains("safety_system")
        || normalized.contains("invalid_prompt")
    {
        Some(400)
    } else {
        Some(502)
    }
}

fn should_mark_stream_network_failure(
    upstream_stream_failed: bool,
    stream_terminal_error: Option<&str>,
    client_delivery_failed: bool,
    semantic_health: Option<super::super::semantic_health::SemanticHealth>,
) -> bool {
    if !upstream_stream_failed || semantic_health.is_some_and(|health| health.overloaded) {
        return false;
    }
    // Upstream client/policy rejections (e.g. cyber_policy / invalid_request)
    // reflect request content rather than account network health and must not
    // cool down the shared Pro account.
    if classify_stream_terminal_error_status(stream_terminal_error) == Some(400) {
        return false;
    }
    // A failed downstream write stops the reader before the terminal event. That
    // missing event alone says nothing about upstream health and must not cool
    // the account for other clients. Preserve failures actually observed upstream
    // before the disconnect, while capacity errors keep their model-scoped circuit.
    !client_delivery_failed
        || stream_terminal_error.is_some()
        || semantic_health.is_some_and(|health| health.failed)
}

fn derive_final_error(
    status_code: u16,
    last_attempt_error: Option<&str>,
    upstream_error_hint: Option<&str>,
    bridge_error_message: Option<String>,
) -> Option<String> {
    upstream_error_hint
        .map(str::to_string)
        .or_else(|| {
            (status_code >= 400)
                .then(|| last_attempt_error.map(str::to_string))
                .flatten()
        })
        .or(bridge_error_message)
}

#[cfg(test)]
fn derive_status_for_log(
    status_code: u16,
    delivered_status_code: Option<u16>,
    bridge_ok: bool,
    gateway_failover: bool,
    upstream_stream_failed: bool,
    client_delivery_failed: bool,
) -> u16 {
    derive_status_for_log_with_terminal_error(
        status_code,
        delivered_status_code,
        bridge_ok,
        gateway_failover,
        upstream_stream_failed,
        client_delivery_failed,
        None,
    )
}

fn derive_status_for_log_with_terminal_error(
    status_code: u16,
    delivered_status_code: Option<u16>,
    bridge_ok: bool,
    gateway_failover: bool,
    upstream_stream_failed: bool,
    client_delivery_failed: bool,
    stream_terminal_error: Option<&str>,
) -> u16 {
    if delivered_status_code.is_none() && status_code < 400 {
        if let Some(term_status) = classify_stream_terminal_error_status(stream_terminal_error) {
            return term_status;
        }
    }
    if client_delivery_failed {
        499
    } else if let Some(delivered_status_code) = delivered_status_code {
        delivered_status_code
    } else if status_code >= 400 {
        status_code
    } else if upstream_stream_failed || gateway_failover || !bridge_ok {
        502
    } else {
        status_code
    }
}

fn binding_status(status_for_log: u16, bridge_succeeded: bool) -> u16 {
    // The log may intentionally preserve the HTTP status already delivered to a
    // client. A failed body must still never establish a successful new binding.
    if status_for_log < 400 && !bridge_succeeded {
        502
    } else {
        status_for_log
    }
}

/// 函数 `respond_total_timeout`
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
pub(super) fn respond_total_timeout(
    request: Request,
    context: &GatewayUpstreamExecutionContext<'_>,
    trace_id: &str,
    started_at: std::time::Instant,
    model_for_log: Option<&str>,
    attempted_account_ids: Option<&[String]>,
) -> Result<(), String> {
    let message = "upstream total timeout exceeded".to_string();
    context.log_final_result_with_model(
        None,
        None,
        model_for_log,
        504,
        RequestLogUsage::default(),
        Some(message.as_str()),
        started_at.elapsed().as_millis(),
        attempted_account_ids,
    );
    respond_terminal(request, 504, message, Some(trace_id))
}

/// 函数 `finalize_terminal_candidate`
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
pub(super) fn finalize_terminal_candidate(
    request: Request,
    context: &GatewayUpstreamExecutionContext<'_>,
    account_id: &str,
    last_attempt_url: Option<&str>,
    status_code: u16,
    message: String,
    trace_id: &str,
    started_at: std::time::Instant,
    model_for_log: Option<&str>,
    attempted_account_ids: Option<&[String]>,
) -> Result<(), String> {
    let _ = context.mark_account_unavailable_for_gateway_error(account_id, &message);
    context.log_final_result_with_model(
        Some(account_id),
        last_attempt_url,
        model_for_log,
        status_code,
        RequestLogUsage::default(),
        Some(message.as_str()),
        started_at.elapsed().as_millis(),
        attempted_account_ids,
    );
    respond_terminal(request, status_code, message, Some(trace_id))
}

/// 函数 `finalize_upstream_response`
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
#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_upstream_response(
    request: Request,
    response: GatewayUpstreamResponse,
    inflight_guard: super::super::super::AccountInFlightGuard,
    context: &GatewayUpstreamExecutionContext<'_>,
    account_id: &str,
    last_attempt_url: Option<&str>,
    last_attempt_error: Option<&str>,
    response_adapter: super::super::super::ResponseAdapter,
    gemini_stream_output_mode: Option<super::super::super::GeminiStreamOutputMode>,
    tool_name_restore_map: &super::super::super::ToolNameRestoreMap,
    client_is_stream: bool,
    path: &str,
    trace_id: &str,
    started_at: std::time::Instant,
    model_for_log: Option<&str>,
    attempted_account_ids: Option<&[String]>,
    has_more_candidates: bool,
    mut dynamic_permit: Option<crate::gateway::dynamic_pool::DynamicAccountPermit>,
    health_observer: Option<super::super::semantic_health::HealthObserver>,
    health_retry_after: Option<std::time::Duration>,
    safeguards_evaluator: Option<Arc<dyn SafeguardEvaluator>>,
    context_enrichment: Option<Arc<AnthropicContextEnrichment>>,
) -> Result<FinalizeUpstreamResponseOutcome, String> {
    let status_code = response.status().as_u16();
    // Diagnostic only: retain the old header predicate to distinguish header
    // incompatibility from missing bytes/framing without logging header text.
    let health_header_sse = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    let health_header_kind = match response.headers().get(reqwest::header::CONTENT_TYPE) {
        None => "missing",
        Some(value) => match value
            .to_str()
            .ok()
            .and_then(|value| value.split(';').next())
            .map(str::trim)
        {
            Some(value) if value.eq_ignore_ascii_case("text/event-stream") => "sse",
            Some(value) if value.eq_ignore_ascii_case("application/json") => "json",
            _ => "other",
        },
    };

    let quota_headers = super::super::super::local_usage::build_key_quota_response_headers(
        context.storage(),
        context.key_id(),
    );
    let bridge = super::super::super::respond_with_upstream(
        request,
        response,
        inflight_guard,
        response_adapter,
        None,
        gemini_stream_output_mode,
        path,
        Some(tool_name_restore_map),
        client_is_stream,
        // Once the bridge starts, tiny_http owns the request and it cannot be retried.
        // Retryable stream errors are therefore gated before this function is called.
        false,
        Some(trace_id),
        model_for_log,
        started_at,
        safeguards_evaluator,
        context_enrichment,
        &quota_headers,
    );
    let bridge = match bridge {
        Ok(bridge) => bridge,
        Err(err) => {
            if health_observer
                .as_ref()
                .is_some_and(|observer| observer.snapshot().overloaded)
            {
                if let Some(permit) = dynamic_permit.as_mut() {
                    permit.record_overload(health_retry_after);
                }
            }
            return Err(err);
        }
    };
    let bridge_output_text_len = bridge
        .usage
        .output_text
        .as_deref()
        .map(str::trim)
        .map(str::len)
        .unwrap_or(0);
    super::super::super::trace_log::log_bridge_result(
        super::super::super::trace_log::BridgeResultLog {
            trace_id,
            adapter: format!("{response_adapter:?}").as_str(),
            path,
            is_stream: client_is_stream,
            stream_terminal_seen: bridge.stream_terminal_seen,
            stream_terminal_error: bridge.stream_terminal_error.as_deref(),
            delivery_error: bridge.delivery_error.as_deref(),
            output_text_len: bridge_output_text_len,
            output_tokens: bridge.usage.output_tokens,
            first_response_ms: bridge.usage.first_response_ms,
            delivered_status_code: bridge.delivered_status_code,
            upstream_error_hint: bridge.upstream_error_hint.as_deref(),
            upstream_request_id: bridge.upstream_request_id.as_deref(),
            upstream_cf_ray: bridge.upstream_cf_ray.as_deref(),
            upstream_auth_error: bridge.upstream_auth_error.as_deref(),
            upstream_identity_error_code: bridge.upstream_identity_error_code.as_deref(),
            upstream_content_type: bridge.upstream_content_type.as_deref(),
            last_sse_event_type: bridge.last_sse_event_type.as_deref(),
        },
    );
    let bridge_ok = bridge.is_ok(client_is_stream);
    let bridge_error_message = (!bridge_ok).then(|| {
        bridge
            .error_message(client_is_stream)
            .unwrap_or_else(|| "upstream response incomplete".to_string())
    });
    let final_error = derive_final_error(
        status_code,
        last_attempt_error,
        bridge.upstream_error_hint.as_deref(),
        bridge_error_message,
    );
    let gateway_error_follow_up = final_error
        .as_deref()
        .map(|error| context.apply_gateway_error_follow_up(account_id, error, has_more_candidates));
    let gateway_failover =
        gateway_error_follow_up.is_some_and(|follow_up| follow_up.should_failover);

    let upstream_stream_failed = client_is_stream
        && (!bridge.stream_terminal_seen || bridge.stream_terminal_error.is_some());
    let client_delivery_failed = bridge
        .delivery_error
        .as_deref()
        .is_some_and(is_client_disconnect_error);
    let status_for_log = derive_status_for_log_with_terminal_error(
        status_code,
        bridge.delivered_status_code,
        bridge_ok,
        gateway_failover,
        upstream_stream_failed,
        client_delivery_failed,
        bridge.stream_terminal_error.as_deref(),
    );
    let status_for_binding = binding_status(
        status_for_log,
        bridge_ok && final_error.is_none() && !upstream_stream_failed && !client_delivery_failed,
    );

    let semantic_health = health_observer.as_ref().map(|observer| observer.snapshot());
    if let (Some(permit), Some(health)) = (dynamic_permit.as_mut(), semantic_health) {
        if health.overloaded {
            permit.record_overload(health_retry_after);
        } else if status_code < 400 && health.completed && !health.failed {
            permit.record_success();
        }
        let preflight_stop = health_observer
            .as_ref()
            .and_then(|observer| observer.preflight_commit_reason())
            .unwrap_or_else(|| "-".to_string());
        log::info!("event=gateway_dynamic_account_terminal trace_id={} account_id={} model={} overloaded={} completed={} failed={} delivered={} health_bytes={} health_values={} health_frames={} health_format={} health_header_sse={} health_header_kind={} preflight_stop={}",
            trace_id, account_id, model_for_log.unwrap_or("unknown"), health.overloaded, health.completed, health.failed, status_for_binding < 400,
            health.bytes_seen, health.parsed_values, health.parsed_frames, health.format, health_header_sse, health_header_kind, preflight_stop);
    }
    if should_mark_stream_network_failure(
        upstream_stream_failed,
        bridge.stream_terminal_error.as_deref(),
        client_delivery_failed,
        semantic_health,
    ) {
        super::super::super::mark_account_cooldown(
            account_id,
            super::super::super::CooldownReason::Network,
        );
        super::super::super::record_route_quality(account_id, 502);
    }

    let usage = bridge.usage;
    context.log_final_result_with_model(
        Some(account_id),
        last_attempt_url,
        model_for_log,
        status_for_log,
        RequestLogUsage {
            input_tokens: usage.input_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            reasoning_output_tokens: usage.reasoning_output_tokens,
            first_response_ms: usage.first_response_ms,
            estimated_input_tokens: None,
        },
        final_error.as_deref(),
        started_at.elapsed().as_millis(),
        attempted_account_ids,
    );
    // A 200 HTTP head does not mean the stream succeeded. Only the final bridge
    // result may promote a fallback account to the conversation's bound account.
    Ok(FinalizeUpstreamResponseOutcome::Handled {
        final_status: status_for_binding,
    })
}

#[cfg(test)]
#[path = "response_finalize_tests.rs"]
mod tests;
