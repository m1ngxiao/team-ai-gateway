use super::should_failover_transport_error;

#[test]
fn chatgpt_transport_error_fails_over_when_more_candidates_exist() {
    assert!(should_failover_transport_error(
        "https://chatgpt.com/backend-api/codex/responses",
        true
    ));
}

#[test]
fn chatgpt_transport_error_stops_without_more_candidates() {
    assert!(!should_failover_transport_error(
        "https://chatgpt.com/backend-api/codex/responses",
        false
    ));
}

#[test]
fn openai_api_transport_error_keeps_terminal_behavior() {
    assert!(!should_failover_transport_error(
        "https://api.openai.com/v1/responses",
        true
    ));
}

#[test]
fn custom_upstream_transport_error_keeps_existing_failover_behavior() {
    assert!(should_failover_transport_error(
        "https://example.test/v1/responses",
        true
    ));
}

#[test]
fn exhausted_budget_primary_attempt_does_not_cooldown_account() {
    use super::super::transport::UpstreamRequestContext;
    use super::{run_primary_upstream_attempt, PrimaryAttemptResult};
    use crate::gateway::upstream::generation_budget;
    use bytes::Bytes;
    use codexmanager_core::storage::Account;
    use std::time::Instant;

    let pool = "primary_attempt_budget_no_cooldown_pool";
    let account = Account {
        id: "acc_primary_budget_test".to_string(),
        label: "test".to_string(),
        issuer: String::new(),
        chatgpt_account_id: None,
        workspace_id: None,
        group_name: None,
        sort: 0,
        status: "active".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    let client = reqwest::blocking::Client::new();
    let incoming_headers = crate::gateway::IncomingHeaderSnapshot::default();
    let body = Bytes::from_static(b"{}");
    let request_ctx = UpstreamRequestContext {
        request_path: "/v1/responses",
        protocol_type: crate::apikey_profile::PROTOCOL_OPENAI_COMPAT,
        is_fedramp: false,
    };

    // Expired deadline budget must return 504 Terminal without marking Network cooldown.
    let _deadline_scope = generation_budget::enter(
        true,
        pool,
        "gpt-6.1-sol",
        "trace-deadline",
        Some(Instant::now()),
    );
    let result = run_primary_upstream_attempt(
        &client,
        &reqwest::Method::POST,
        "https://chatgpt.com/backend-api/codex/responses",
        None,
        request_ctx,
        &incoming_headers,
        &body,
        true,
        "tok",
        &account,
        false,
        true,
        |_, _, _| {},
    );
    assert!(matches!(
        result,
        PrimaryAttemptResult::Terminal { status_code: 504, .. }
    ));
    assert!(!crate::gateway::is_account_in_cooldown(&account.id));
    drop(_deadline_scope);

    // Exhausted shared retry pool after send #1 must not mark Network cooldown on next candidate.
    for _ in 0..3 {
        crate::gateway::dynamic_pool::reserve_retry(pool, "gpt-6.1-sol")
            .expect("retry token")
            .commit();
    }
    let _shared_scope = generation_budget::enter(true, pool, "gpt-6.1-sol", "trace-shared", None);
    let budget = generation_budget::current().expect("budget");
    budget.before_send().expect("first send allowed");
    let shared_res = run_primary_upstream_attempt(
        &client,
        &reqwest::Method::POST,
        "https://chatgpt.com/backend-api/codex/responses",
        None,
        request_ctx,
        &incoming_headers,
        &body,
        true,
        "tok",
        &account,
        false,
        true,
        |_, _, _| {},
    );
    assert!(matches!(shared_res, PrimaryAttemptResult::Failover));
    assert!(!crate::gateway::is_account_in_cooldown(&account.id));
}

#[test]
fn transport_timeout_error_helper_classifies_timeout_messages() {
    assert!(super::is_transport_timeout_error(
        "upstream response headers timed out after 120000 ms"
    ));
    assert!(super::is_transport_timeout_error("operation timed out"));
    assert!(super::is_transport_timeout_error(
        "upstream deadline exceeded"
    ));
    assert!(!super::is_transport_timeout_error(
        "connection reset by peer"
    ));
}

#[test]
fn terminal_response_headers_timeout_maps_to_504_while_failover_still_triggers_with_more_candidates()
{
    use super::super::transport::UpstreamRequestContext;
    use super::{run_primary_upstream_attempt, PrimaryAttemptResult};
    use bytes::Bytes;
    use codexmanager_core::storage::Account;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    struct EnvGuard {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }
    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(value) = &self.original {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }
    struct RuntimeConfigAndCooldownReset;
    impl Drop for RuntimeConfigAndCooldownReset {
        fn drop(&mut self) {
            let _ = std::panic::catch_unwind(crate::gateway::reload_runtime_config_from_env);
            crate::gateway::gateway_clear_account_cooldowns_for_tests();
        }
    }

    let _env_lock = crate::test_env_guard();
    let _reset_guard = RuntimeConfigAndCooldownReset;
    let _headers_timeout_guard =
        EnvGuard::set("CODEXMANAGER_UPSTREAM_RESPONSE_HEADERS_TIMEOUT_MS", "50");
    let _stream_timeout_guard = EnvGuard::set("CODEXMANAGER_UPSTREAM_STREAM_TIMEOUT_MS", "5000");
    let _proxy_guard = EnvGuard::set("CODEXMANAGER_UPSTREAM_PROXY_URL", "");
    let _proxy_list_guard = EnvGuard::set("CODEXMANAGER_PROXY_LIST", "");
    let _no_proxy_guard = EnvGuard::set("no_proxy", "127.0.0.1,localhost");
    let _upper_no_proxy_guard = EnvGuard::set("NO_PROXY", "127.0.0.1,localhost");
    crate::gateway::reload_runtime_config_from_env();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind delayed-header mock upstream");
    listener
        .set_nonblocking(true)
        .expect("set mock upstream listener nonblocking");
    let addr = listener.local_addr().expect("mock upstream addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let server = thread::spawn(move || {
        let mut held_streams = Vec::new();
        while !stop_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                    let mut buf = [0_u8; 1024];
                    let _ = stream.read(&mut buf);
                    held_streams.push(stream);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        drop(held_streams);
    });

    let account = Account {
        id: "acc_primary_headers_timeout_504".to_string(),
        label: "test".to_string(),
        issuer: String::new(),
        chatgpt_account_id: None,
        workspace_id: None,
        group_name: None,
        sort: 0,
        status: "active".to_string(),
        created_at: 0,
        updated_at: 0,
    };
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .expect("build blocking client");
    let incoming_headers = crate::gateway::IncomingHeaderSnapshot::default();
    let body = Bytes::from_static(br#"{"model":"gpt-6.3-astra","input":"hello"}"#);
    let request_ctx = UpstreamRequestContext {
        request_path: "/v1/responses",
        protocol_type: crate::apikey_profile::PROTOCOL_OPENAI_COMPAT,
        is_fedramp: false,
    };
    let target_url = format!("http://{addr}/backend-api/codex/responses");

    let mut logged_status = None;
    let mut logged_error = None;
    let terminal_result = run_primary_upstream_attempt(
        &client,
        &reqwest::Method::POST,
        target_url.as_str(),
        Some(Instant::now() + Duration::from_secs(5)),
        request_ctx,
        &incoming_headers,
        &body,
        true,
        "tok",
        &account,
        false,
        false,
        |_, status, err| {
            logged_status = Some(status);
            logged_error = err.map(str::to_string);
        },
    );
    assert_eq!(logged_status, Some(504));
    assert!(logged_error
        .as_deref()
        .is_some_and(|msg| msg.contains("upstream response headers timed out after 50 ms")));
    match terminal_result {
        PrimaryAttemptResult::Terminal {
            status_code,
            message,
        } => {
            assert_eq!(status_code, 504);
            assert!(
                message.contains("upstream response headers timed out after 50 ms"),
                "unexpected message: {message}"
            );
            assert!(
                !message.starts_with("upstream error:"),
                "timeout terminal message should match exhausted 504 format, got: {message}"
            );
        }
        _ => panic!("expected 504 Terminal result without more candidates"),
    }

    let mut failover_logged_status = None;
    let failover_result = run_primary_upstream_attempt(
        &client,
        &reqwest::Method::POST,
        target_url.as_str(),
        Some(Instant::now() + Duration::from_secs(5)),
        request_ctx,
        &incoming_headers,
        &body,
        true,
        "tok",
        &account,
        false,
        true,
        |_, status, _| {
            failover_logged_status = Some(status);
        },
    );
    stop.store(true, Ordering::SeqCst);
    server.join().expect("join mock upstream server");

    assert_eq!(failover_logged_status, Some(504));
    assert!(matches!(failover_result, PrimaryAttemptResult::Failover));
}
