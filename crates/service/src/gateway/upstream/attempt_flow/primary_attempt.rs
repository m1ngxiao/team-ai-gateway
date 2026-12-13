use bytes::Bytes;
use codexmanager_core::storage::Account;
use std::time::Instant;

use super::super::support::deadline;
use super::super::GatewayUpstreamResponse;
use super::transport::UpstreamRequestContext;

pub(super) enum PrimaryAttemptResult {
    Upstream(GatewayUpstreamResponse),
    Failover,
    Terminal { status_code: u16, message: String },
}

/// 函数 `run_primary_upstream_attempt`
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
pub(super) fn run_primary_upstream_attempt<F>(
    client: &reqwest::blocking::Client,
    method: &reqwest::Method,
    url: &str,
    request_deadline: Option<Instant>,
    request_ctx: UpstreamRequestContext<'_>,
    incoming_headers: &super::super::super::IncomingHeaderSnapshot,
    body: &Bytes,
    is_stream: bool,
    auth_token: &str,
    account: &Account,
    strip_session_affinity: bool,
    has_more_candidates: bool,
    mut log_gateway_result: F,
) -> PrimaryAttemptResult
where
    F: FnMut(Option<&str>, u16, Option<&str>),
{
    if deadline::is_expired(request_deadline) {
        log_gateway_result(Some(url), 504, Some("upstream total timeout exceeded"));
        return PrimaryAttemptResult::Terminal {
            status_code: 504,
            message: "upstream total timeout exceeded".to_string(),
        };
    }
    match super::transport::send_upstream_request(
        client,
        method,
        url,
        request_deadline,
        request_ctx,
        incoming_headers,
        body,
        is_stream,
        auth_token,
        account,
        strip_session_affinity,
    ) {
        Ok(resp) => PrimaryAttemptResult::Upstream(resp),
        Err(err) => {
            let err_msg = err.to_string();
            if super::super::generation_budget::is_deadline_error_message(&err_msg) {
                log_gateway_result(Some(url), 504, Some(err_msg.as_str()));
                return PrimaryAttemptResult::Terminal {
                    status_code: 504,
                    message: err_msg,
                };
            }
            if super::super::generation_budget::is_budget_error_message(&err_msg) {
                log::warn!(
                    "event=gateway_primary_attempt_budget_exhausted path={} account_id={} reason={}",
                    request_ctx.request_path,
                    account.id,
                    err_msg
                );
                return if has_more_candidates {
                    PrimaryAttemptResult::Failover
                } else {
                    PrimaryAttemptResult::Terminal {
                        status_code: 503,
                        message: err_msg,
                    }
                };
            }
            let is_timeout = is_transport_timeout_error(err_msg.as_str());
            let attempt_status = if is_timeout { 504 } else { 502 };
            super::super::super::mark_account_cooldown(
                &account.id,
                super::super::super::CooldownReason::Network,
            );
            log_gateway_result(Some(url), attempt_status, Some(err_msg.as_str()));
            if should_failover_transport_error(url, has_more_candidates) {
                PrimaryAttemptResult::Failover
            } else {
                PrimaryAttemptResult::Terminal {
                    status_code: attempt_status,
                    message: if is_timeout {
                        err_msg
                    } else {
                        format!("upstream error: {err}")
                    },
                }
            }
        }
    }
}

fn is_transport_timeout_error(message: &str) -> bool {
    let lower = message.trim().to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
}

fn should_failover_transport_error(url: &str, has_more_candidates: bool) -> bool {
    if !has_more_candidates {
        return false;
    }

    super::super::config::is_chatgpt_backend_base(url)
        || !super::super::config::is_official_openai_target(url)
}

#[cfg(test)]
#[path = "primary_attempt_tests.rs"]
mod tests;
