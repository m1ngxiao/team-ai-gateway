use super::super::quota_aware::{QuotaAwareAccountMetrics, QuotaAwareSnapshot};
use super::{
    apply_candidate_rotation, apply_candidate_rotation_with_quota, cache_affinity_route_id,
    claim_initial_conversation_binding, effective_thread_anchor, prepare_conversation_routing,
    prepare_conversation_routing_with_source, record_conversation_binding_terminal_response,
    resolve_attempt_thread, CacheAffinityKeySource, CandidateRotationSource,
    ConversationBindingWrite, InitialBindingClaim, RouteConversationSource,
};
use codexmanager_core::storage::{now_ts, Account, ConversationBinding, Storage, Token};
use std::collections::HashMap;

/// 函数 `sample_account`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - id: 参数 id
/// - sort: 参数 sort
///
/// # 返回
/// 返回函数执行结果
fn sample_account(id: &str, sort: i64) -> Account {
    Account {
        id: id.to_string(),
        label: id.to_string(),
        issuer: "https://auth.openai.com".to_string(),
        chatgpt_account_id: None,
        workspace_id: None,
        group_name: None,
        sort,
        status: "active".to_string(),
        created_at: 1,
        updated_at: 1,
    }
}

/// 函数 `sample_token`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - account_id: 参数 account_id
///
/// # 返回
/// 返回函数执行结果
fn sample_token(account_id: &str) -> Token {
    Token {
        account_id: account_id.to_string(),
        id_token: String::new(),
        access_token: "access".to_string(),
        refresh_token: "refresh".to_string(),
        api_key_access_token: None,
        last_refresh: 1,
    }
}

/// 函数 `sample_binding`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// - account_id: 参数 account_id
///
/// # 返回
/// 返回函数执行结果
fn sample_binding(account_id: &str) -> ConversationBinding {
    ConversationBinding {
        platform_key_hash: "key-hash-1".to_string(),
        conversation_id: "conv-1".to_string(),
        account_id: account_id.to_string(),
        thread_epoch: 1,
        thread_anchor: "thread-anchor-1".to_string(),
        status: "active".to_string(),
        last_model: Some("gpt-5.4".to_string()),
        last_switch_reason: None,
        created_at: 1,
        updated_at: 1,
        last_used_at: 1,
    }
}

/// 函数 `prepare_conversation_routing_rotates_bound_account_first`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// 无
///
/// # 返回
/// 无
#[test]
fn prepare_conversation_routing_rotates_bound_account_first() {
    let mut candidates = vec![
        (sample_account("acc-1", 0), sample_token("acc-1")),
        (sample_account("acc-2", 1), sample_token("acc-2")),
    ];
    let binding = sample_binding("acc-2");

    let actual = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&binding),
        &mut candidates,
    )
    .expect("routing context");

    assert!(actual.binding_selected);
    assert_eq!(candidates[0].0.id, "acc-2");
    assert_eq!(candidates[1].0.id, "acc-1");
}

/// 函数 `effective_thread_anchor_prefers_existing_binding_anchor`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// 无
///
/// # 返回
/// 无
#[test]
fn effective_thread_anchor_prefers_existing_binding_anchor() {
    let binding = sample_binding("acc-1");

    let actual = effective_thread_anchor(Some("conv-1"), Some(&binding));

    assert_eq!(actual.as_deref(), Some("thread-anchor-1"));
}

/// 函数 `resolve_attempt_thread_uses_next_generation_for_switched_account`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// 无
///
/// # 返回
/// 无
#[test]
fn resolve_attempt_thread_keeps_anchor_for_switched_account() {
    let binding = sample_binding("acc-1");
    let routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&binding),
        &mut vec![(sample_account("acc-2", 0), sample_token("acc-2"))],
    )
    .expect("routing context");

    let actual =
        resolve_attempt_thread(Some(&routing), &sample_account("acc-2", 0)).expect("thread");

    assert!(actual.reset_session_affinity);
    assert_eq!(actual.thread_epoch, 2);
    assert_eq!(actual.thread_anchor, binding.thread_anchor);
}

#[test]
fn prompt_cache_route_binding_does_not_create_attempt_thread() {
    let binding = sample_binding("acc-1");
    let routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v1:abcdef"),
        Some(&binding),
        &mut vec![(sample_account("acc-1", 0), sample_token("acc-1"))],
        RouteConversationSource::PromptCacheKey,
    )
    .expect("routing context");

    let actual = resolve_attempt_thread(Some(&routing), &sample_account("acc-1", 0));

    assert!(actual.is_none());
}

#[test]
fn prompt_cache_route_binding_records_without_attempt_thread() {
    let storage = Storage::open_in_memory().expect("open in memory");
    storage.init().expect("init schema");
    let mut candidates = vec![(sample_account("acc-1", 0), sample_token("acc-1"))];
    let routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v1:abcdef"),
        None,
        &mut candidates,
        RouteConversationSource::PromptCacheKey,
    )
    .expect("routing context");

    record_conversation_binding_terminal_response(
        &storage,
        Some(&routing),
        &candidates[0].0,
        Some("gpt-5.5"),
        200,
    )
    .expect("record prompt cache route binding");

    let created = storage
        .get_conversation_binding("key-hash-1", "pck:v1:abcdef")
        .expect("load binding")
        .expect("binding exists");
    assert_eq!(created.account_id, "acc-1");
    assert_eq!(created.thread_anchor, "pck:v1:abcdef");
}

#[test]
fn prompt_cache_route_binding_rotates_bound_account_first() {
    let mut binding = sample_binding("acc-2");
    binding.conversation_id = "pck:v1:abcdef".to_string();
    binding.thread_anchor = "pck:v1:abcdef".to_string();
    let mut candidates = vec![
        (sample_account("acc-1", 0), sample_token("acc-1")),
        (sample_account("acc-2", 1), sample_token("acc-2")),
    ];

    let routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v1:abcdef"),
        Some(&binding),
        &mut candidates,
        RouteConversationSource::PromptCacheKey,
    )
    .expect("routing context");

    assert!(routing.binding_selected);
    assert_eq!(candidates[0].0.id, "acc-2");
    assert_eq!(candidates[1].0.id, "acc-1");
}

#[test]
fn prompt_cache_route_binding_rebinds_after_selected_binding_failover_success() {
    let storage = Storage::open_in_memory().expect("open in memory");
    storage.init().expect("init schema");
    let mut binding = sample_binding("acc-1");
    binding.conversation_id = "pck:v1:abcdef".to_string();
    binding.thread_anchor = "pck:v1:abcdef".to_string();
    storage
        .upsert_conversation_binding(&binding)
        .expect("seed binding");
    let mut candidates = vec![
        (sample_account("acc-1", 0), sample_token("acc-1")),
        (sample_account("acc-2", 1), sample_token("acc-2")),
    ];
    let routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v1:abcdef"),
        Some(&binding),
        &mut candidates,
        RouteConversationSource::PromptCacheKey,
    )
    .expect("routing context");
    assert!(routing.binding_selected);

    record_conversation_binding_terminal_response(
        &storage,
        Some(&routing),
        &candidates[1].0,
        Some("gpt-5.5"),
        200,
    )
    .expect("record failover success");

    let actual = storage
        .get_conversation_binding("key-hash-1", "pck:v1:abcdef")
        .expect("load binding")
        .expect("binding exists");
    assert_eq!(actual.account_id, "acc-2");
    assert_eq!(actual.thread_anchor, "pck:v1:abcdef");
    assert_eq!(actual.thread_epoch, 2);
    assert_eq!(
        actual.last_switch_reason.as_deref(),
        Some("automatic_account_switch")
    );
}

#[test]
fn concurrent_cold_start_claims_converge_on_first_account() {
    let storage = Storage::open_in_memory().expect("open in memory");
    storage.init().expect("init schema");

    let mut first_candidates = vec![
        (sample_account("acc-1", 0), sample_token("acc-1")),
        (sample_account("acc-2", 1), sample_token("acc-2")),
    ];
    let mut first_routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v2:shared"),
        None,
        &mut first_candidates,
        RouteConversationSource::PromptCacheKey,
    )
    .expect("first routing");
    let first_claim = claim_initial_conversation_binding(
        &storage,
        Some(&mut first_routing),
        &mut first_candidates,
        Some("gpt-5.4"),
    )
    .expect("first claim");
    assert_eq!(first_claim, InitialBindingClaim::Created);
    assert_eq!(first_candidates[0].0.id, "acc-1");

    // Simulate a concurrent request that read before the first INSERT became
    // visible and independently selected the other account.
    let mut second_candidates = vec![
        (sample_account("acc-2", 0), sample_token("acc-2")),
        (sample_account("acc-1", 1), sample_token("acc-1")),
    ];
    let mut second_routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v2:shared"),
        None,
        &mut second_candidates,
        RouteConversationSource::PromptCacheKey,
    )
    .expect("second routing");
    let second_claim = claim_initial_conversation_binding(
        &storage,
        Some(&mut second_routing),
        &mut second_candidates,
        Some("gpt-5.4"),
    )
    .expect("second claim");
    assert_eq!(second_claim, InitialBindingClaim::Joined);
    assert_eq!(second_candidates[0].0.id, "acc-1");
    assert!(second_routing.binding_selected);
}

#[test]
fn cache_affinity_routes_partition_model_and_key_source() {
    let pck_model_a = cache_affinity_route_id(
        "key-hash-1",
        "openai_compat",
        Some("gpt-5.4"),
        CacheAffinityKeySource::PromptCacheKey,
        "root-session",
    );
    let pck_model_b = cache_affinity_route_id(
        "key-hash-1",
        "openai_compat",
        Some("gpt-5.5"),
        CacheAffinityKeySource::PromptCacheKey,
        "root-session",
    );
    let session_model_a = cache_affinity_route_id(
        "key-hash-1",
        "openai_compat",
        Some("gpt-5.4"),
        CacheAffinityKeySource::SessionId,
        "root-session",
    );

    assert_ne!(pck_model_a, pck_model_b);
    assert_ne!(pck_model_a, session_model_a);
    assert!(pck_model_a.starts_with("pck:v2:"));
    assert!(session_model_a.starts_with("sid:v2:"));
}

#[test]
fn prompt_cache_route_binding_rebinds_when_bound_account_is_not_selected() {
    let storage = Storage::open_in_memory().expect("open in memory");
    storage.init().expect("init schema");
    let mut binding = sample_binding("acc-1");
    binding.conversation_id = "pck:v1:abcdef".to_string();
    binding.thread_anchor = "pck:v1:abcdef".to_string();
    storage
        .upsert_conversation_binding(&binding)
        .expect("seed binding");
    let mut candidates = vec![(sample_account("acc-2", 0), sample_token("acc-2"))];
    let routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v1:abcdef"),
        Some(&binding),
        &mut candidates,
        RouteConversationSource::PromptCacheKey,
    )
    .expect("routing context");
    assert!(!routing.binding_selected);

    record_conversation_binding_terminal_response(
        &storage,
        Some(&routing),
        &candidates[0].0,
        Some("gpt-5.5"),
        200,
    )
    .expect("record stale rebind success");

    let actual = storage
        .get_conversation_binding("key-hash-1", "pck:v1:abcdef")
        .expect("load binding")
        .expect("binding exists");
    assert_eq!(actual.account_id, "acc-2");
    assert_eq!(actual.thread_anchor, "pck:v1:abcdef");
    assert_eq!(actual.thread_epoch, 2);
}

#[test]
fn prompt_cache_existing_only_route_binding_does_not_create_initial_binding() {
    let storage = Storage::open_in_memory().expect("open in memory");
    storage.init().expect("init schema");
    let mut candidates = vec![(sample_account("acc-1", 0), sample_token("acc-1"))];
    let routing = prepare_conversation_routing_with_source(
        "key-hash-1",
        Some("pck:v1:abcdef"),
        None,
        &mut candidates,
        RouteConversationSource::PromptCacheKeyExistingOnly,
    )
    .expect("routing context");

    record_conversation_binding_terminal_response(
        &storage,
        Some(&routing),
        &candidates[0].0,
        Some("gpt-5.5"),
        200,
    )
    .expect("record existing-only success");

    let actual = storage
        .get_conversation_binding("key-hash-1", "pck:v1:abcdef")
        .expect("load binding");
    assert!(actual.is_none());
}

/// 函数 `apply_candidate_rotation_reports_binding_source_when_binding_selected`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// 无
///
/// # 返回
/// 无
#[test]
fn apply_candidate_rotation_reports_binding_source_when_binding_selected() {
    let binding = sample_binding("acc-1");
    let mut routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&binding),
        &mut vec![
            (sample_account("acc-2", 0), sample_token("acc-2")),
            (sample_account("acc-1", 1), sample_token("acc-1")),
        ],
    )
    .expect("routing context");
    routing.manual_preferred_account_id = Some("acc-1".to_string());
    let mut candidates = vec![
        (sample_account("acc-2", 0), sample_token("acc-2")),
        (sample_account("acc-1", 1), sample_token("acc-1")),
    ];

    let plan = apply_candidate_rotation(
        &mut candidates,
        Some(&routing),
        "key-hash-1",
        Some("gpt-5.4"),
        None,
    );

    assert_eq!(plan.source, CandidateRotationSource::ConversationBinding);
    assert_eq!(plan.strategy_label, "conversation_bound");
    assert!(!plan.strategy_applied);
    assert_eq!(candidates[0].0.id, "acc-2");
}

#[test]
fn apply_candidate_rotation_reports_manual_preferred_source() {
    let mut routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        None,
        &mut vec![
            (sample_account("acc-2", 0), sample_token("acc-2")),
            (sample_account("acc-1", 1), sample_token("acc-1")),
        ],
    )
    .expect("routing context");
    routing.manual_preferred_account_id = Some("acc-2".to_string());
    let mut candidates = vec![
        (sample_account("acc-2", 0), sample_token("acc-2")),
        (sample_account("acc-1", 1), sample_token("acc-1")),
    ];

    let plan = apply_candidate_rotation(
        &mut candidates,
        Some(&routing),
        "key-hash-1",
        Some("gpt-5.4"),
        None,
    );

    assert_eq!(plan.source, CandidateRotationSource::ManualPreferredAccount);
    assert_eq!(plan.strategy_label, "manual_preferred_account");
    assert!(!plan.strategy_applied);
}

#[test]
fn apply_candidate_rotation_prefers_less_bound_account_for_new_thread() {
    let routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        None,
        &mut vec![
            (sample_account("acc-1", 0), sample_token("acc-1")),
            (sample_account("acc-2", 1), sample_token("acc-2")),
            (sample_account("acc-3", 2), sample_token("acc-3")),
        ],
    )
    .expect("routing context");
    let mut candidates = vec![
        (sample_account("acc-1", 0), sample_token("acc-1")),
        (sample_account("acc-2", 1), sample_token("acc-2")),
        (sample_account("acc-3", 2), sample_token("acc-3")),
    ];
    let account_binding_counts = HashMap::from([
        ("acc-1".to_string(), 2),
        ("acc-2".to_string(), 1),
        ("acc-3".to_string(), 0),
    ]);

    let plan = apply_candidate_rotation(
        &mut candidates,
        Some(&routing),
        "key-hash-1",
        Some("gpt-5.4"),
        Some(&account_binding_counts),
    );

    assert_eq!(
        plan.source,
        CandidateRotationSource::ThreadAwareDistribution
    );
    assert!(plan.strategy_applied);
    assert_eq!(candidates[0].0.id, "acc-3");
}

#[test]
fn apply_candidate_rotation_keeps_existing_binding_before_thread_distribution() {
    let binding = sample_binding("acc-1");
    let routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&binding),
        &mut vec![
            (sample_account("acc-1", 0), sample_token("acc-1")),
            (sample_account("acc-2", 1), sample_token("acc-2")),
        ],
    )
    .expect("routing context");
    let mut candidates = vec![
        (sample_account("acc-1", 0), sample_token("acc-1")),
        (sample_account("acc-2", 1), sample_token("acc-2")),
    ];
    let account_binding_counts = HashMap::from([("acc-1".to_string(), 4)]);

    let plan = apply_candidate_rotation(
        &mut candidates,
        Some(&routing),
        "key-hash-1",
        Some("gpt-5.4"),
        Some(&account_binding_counts),
    );

    assert_eq!(plan.source, CandidateRotationSource::ConversationBinding);
    assert_eq!(candidates[0].0.id, "acc-1");
}

#[test]
fn quota_aware_rotation_rebinds_idle_conversation_to_better_quota_account() {
    let _guard = crate::test_env_guard();
    let previous_strategy = std::env::var("CODEXMANAGER_ROUTE_STRATEGY").ok();
    std::env::set_var("CODEXMANAGER_ROUTE_STRATEGY", "quota_aware");
    super::super::route_hint::reload_from_env();

    let now = now_ts();
    let mut binding = sample_binding("quota-bound");
    binding.last_used_at = now.saturating_sub(7_200);
    let mut candidates = vec![
        (
            sample_account("quota-target", 0),
            sample_token("quota-target"),
        ),
        (
            sample_account("quota-bound", 1),
            sample_token("quota-bound"),
        ),
    ];
    let routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&binding),
        &mut candidates,
    )
    .expect("routing context");
    let snapshot = QuotaAwareSnapshot::new([
        (
            "quota-target".to_string(),
            QuotaAwareAccountMetrics {
                remaining_percent: Some(98.0),
                recent_tokens: 2_000,
                active_bindings: 2,
            },
        ),
        (
            "quota-bound".to_string(),
            QuotaAwareAccountMetrics {
                remaining_percent: Some(55.0),
                recent_tokens: 80_000_000,
                active_bindings: 8,
            },
        ),
    ]);

    let plan = apply_candidate_rotation_with_quota(
        &mut candidates,
        Some(&routing),
        "key-hash-1",
        Some("gpt-5.4"),
        None,
        Some(&snapshot),
    );

    assert_eq!(plan.source, CandidateRotationSource::QuotaAwareRebalance);
    assert_eq!(plan.strategy_label, "quota_aware_rebalance");
    assert_eq!(candidates[0].0.id, "quota-target");

    if let Some(value) = previous_strategy {
        std::env::set_var("CODEXMANAGER_ROUTE_STRATEGY", value);
    } else {
        std::env::remove_var("CODEXMANAGER_ROUTE_STRATEGY");
    }
    super::super::route_hint::reload_from_env();
}

#[test]
fn quota_aware_rotation_keeps_recent_conversation_on_bound_account() {
    let _guard = crate::test_env_guard();
    let previous_strategy = std::env::var("CODEXMANAGER_ROUTE_STRATEGY").ok();
    std::env::set_var("CODEXMANAGER_ROUTE_STRATEGY", "quota_aware");
    super::super::route_hint::reload_from_env();

    let now = now_ts();
    let mut binding = sample_binding("quota-recent-bound");
    binding.last_used_at = now.saturating_sub(30);
    let mut candidates = vec![
        (
            sample_account("quota-recent-target", 0),
            sample_token("quota-recent-target"),
        ),
        (
            sample_account("quota-recent-bound", 1),
            sample_token("quota-recent-bound"),
        ),
    ];
    let routing = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&binding),
        &mut candidates,
    )
    .expect("routing context");
    let snapshot = QuotaAwareSnapshot::new([
        (
            "quota-recent-target".to_string(),
            QuotaAwareAccountMetrics {
                remaining_percent: Some(98.0),
                recent_tokens: 2_000,
                active_bindings: 2,
            },
        ),
        (
            "quota-recent-bound".to_string(),
            QuotaAwareAccountMetrics {
                remaining_percent: Some(55.0),
                recent_tokens: 80_000_000,
                active_bindings: 8,
            },
        ),
    ]);

    let plan = apply_candidate_rotation_with_quota(
        &mut candidates,
        Some(&routing),
        "key-hash-1",
        Some("gpt-5.4"),
        None,
        Some(&snapshot),
    );

    assert_eq!(plan.source, CandidateRotationSource::ConversationBinding);
    assert_eq!(candidates[0].0.id, "quota-recent-bound");

    if let Some(value) = previous_strategy {
        std::env::set_var("CODEXMANAGER_ROUTE_STRATEGY", value);
    } else {
        std::env::remove_var("CODEXMANAGER_ROUTE_STRATEGY");
    }
    super::super::route_hint::reload_from_env();
}

/// 函数 `terminal_response_creates_and_rebinds_conversation_binding_on_success`
///
/// 作者: gaohongshun
///
/// 时间: 2026-04-02
///
/// # 参数
/// 无
///
/// # 返回
/// 无
#[test]
fn terminal_response_creates_and_rebinds_conversation_binding_on_success() {
    let storage = Storage::open_in_memory().expect("open in memory");
    storage.init().expect("init schema");

    let mut candidates = vec![(sample_account("acc-1", 0), sample_token("acc-1"))];
    let routing = prepare_conversation_routing("key-hash-1", Some("conv-1"), None, &mut candidates)
        .expect("routing context");
    record_conversation_binding_terminal_response(
        &storage,
        Some(&routing),
        &candidates[0].0,
        Some("gpt-5.4"),
        200,
    )
    .expect("create binding");

    let created = storage
        .get_conversation_binding("key-hash-1", "conv-1")
        .expect("load binding")
        .expect("binding exists");
    assert_eq!(created.account_id, "acc-1");

    let rebound_context = prepare_conversation_routing(
        "key-hash-1",
        Some("conv-1"),
        Some(&created),
        &mut vec![(sample_account("acc-2", 0), sample_token("acc-2"))],
    )
    .expect("rebound routing");
    record_conversation_binding_terminal_response(
        &storage,
        Some(&rebound_context),
        &sample_account("acc-2", 0),
        Some("gpt-5.5"),
        200,
    )
    .expect("rebind binding");

    let rebound = storage
        .get_conversation_binding("key-hash-1", "conv-1")
        .expect("reload binding")
        .expect("binding exists");
    assert_eq!(rebound.account_id, "acc-2");
    assert_eq!(rebound.thread_epoch, 2);
    assert_eq!(rebound.thread_anchor, created.thread_anchor);
    assert_eq!(rebound.last_model.as_deref(), Some("gpt-5.5"));
    assert_eq!(
        rebound.last_switch_reason.as_deref(),
        Some("automatic_account_switch")
    );
}

#[test]
fn concurrent_successful_migrations_keep_first_completed_binding() {
    for source in [
        RouteConversationSource::StickyFallback,
        RouteConversationSource::PromptCacheKey,
    ] {
        let storage = Storage::open_in_memory().unwrap();
        storage.init().unwrap();
        let original = sample_binding("acc-1");
        storage.upsert_conversation_binding(&original).unwrap();
        // Both in-flight requests observed the same original account and epoch.
        let routing = prepare_conversation_routing_with_source(
            "key-hash-1",
            Some("conv-1"),
            Some(&original),
            &mut vec![],
            source,
        )
        .unwrap();
        let first = record_conversation_binding_terminal_response(
            &storage,
            Some(&routing),
            &sample_account("acc-2", 0),
            Some("winner"),
            200,
        )
        .unwrap();
        let late = record_conversation_binding_terminal_response(
            &storage,
            Some(&routing),
            &sample_account("acc-3", 0),
            Some("late"),
            200,
        )
        .unwrap();
        assert_eq!(first, ConversationBindingWrite::Rebound);
        assert_eq!(late, ConversationBindingWrite::Conflict);
        let saved = storage
            .get_conversation_binding("key-hash-1", "conv-1")
            .unwrap()
            .unwrap();
        assert_eq!(saved.account_id, "acc-2");
        assert_eq!(saved.thread_epoch, 2);
        assert_eq!(saved.last_model.as_deref(), Some("winner"));
        assert_eq!(saved.thread_anchor, original.thread_anchor);
    }
}

#[test]
fn successful_initial_binding_never_overwrites_concurrent_claim() {
    let storage = Storage::open_in_memory().unwrap();
    storage.init().unwrap();
    let stale_routing =
        prepare_conversation_routing("key-hash-1", Some("conv-1"), None, &mut vec![]).unwrap();
    let first = sample_binding("acc-1");
    storage.claim_conversation_binding(&first).unwrap();
    let result = record_conversation_binding_terminal_response(
        &storage,
        Some(&stale_routing),
        &sample_account("acc-2", 0),
        Some("late"),
        200,
    )
    .unwrap();
    assert_eq!(result, ConversationBindingWrite::Conflict);
    let saved = storage
        .get_conversation_binding("key-hash-1", "conv-1")
        .unwrap()
        .unwrap();
    assert_eq!(saved.account_id, "acc-1");
    assert_eq!(saved.thread_epoch, 1);
    assert_eq!(saved.thread_anchor, first.thread_anchor);
}

#[test]
fn failed_terminal_response_neither_migrates_nor_touches_binding() {
    let storage = Storage::open_in_memory().unwrap();
    storage.init().unwrap();
    let original = sample_binding("acc-1");
    storage.upsert_conversation_binding(&original).unwrap();
    let routing =
        prepare_conversation_routing("key-hash-1", Some("conv-1"), Some(&original), &mut vec![])
            .unwrap();
    for account_id in ["acc-1", "acc-2"] {
        for status in [302, 429, 503] {
            let result = record_conversation_binding_terminal_response(
                &storage,
                Some(&routing),
                &sample_account(account_id, 0),
                Some("failed"),
                status,
            )
            .unwrap();
            assert_eq!(result, ConversationBindingWrite::Skipped);
        }
    }
    let saved = storage
        .get_conversation_binding("key-hash-1", "conv-1")
        .unwrap()
        .unwrap();
    assert_eq!(saved.account_id, "acc-1");
    assert_eq!(saved.thread_epoch, 1);
    assert_eq!(saved.updated_at, original.updated_at);
    assert_eq!(saved.last_model, original.last_model);
}

#[test]
fn quota_aware_active_skew_rebalance_skips_existing_only_sources_and_moves_portable_sources() {
    let _guard = crate::test_env_guard();
    super::super::route_quality::clear_route_quality_for_tests();
    super::super::quota_aware::clear_recent_binding_switches_for_tests();
    let previous_strategy = std::env::var("CODEXMANAGER_ROUTE_STRATEGY").ok();
    std::env::set_var("CODEXMANAGER_ROUTE_STRATEGY", "quota_aware");
    super::super::route_hint::reload_from_env();

    let now = now_ts();
    let snapshot = QuotaAwareSnapshot::new([
        (
            "quota-skew-rich".to_string(),
            QuotaAwareAccountMetrics {
                remaining_percent: Some(77.0),
                recent_tokens: 1_000,
                active_bindings: 1,
            },
        ),
        (
            "quota-skew-low".to_string(),
            QuotaAwareAccountMetrics {
                remaining_percent: Some(21.0),
                recent_tokens: 50_000_000,
                active_bindings: 5,
            },
        ),
    ]);

    for (source, expect_rebalance) in [
        (RouteConversationSource::PromptCacheKeyExistingOnly, false),
        (RouteConversationSource::SessionAffinityExistingOnly, false),
        (RouteConversationSource::PromptCacheKey, true),
        (RouteConversationSource::NativeConversation, true),
    ] {
        let mut binding = sample_binding("quota-skew-low");
        binding.created_at = now.saturating_sub(600);
        binding.updated_at = now.saturating_sub(30);
        binding.last_used_at = now.saturating_sub(30);
        let mut candidates = vec![
            (
                sample_account("quota-skew-rich", 0),
                sample_token("quota-skew-rich"),
            ),
            (
                sample_account("quota-skew-low", 1),
                sample_token("quota-skew-low"),
            ),
        ];
        let routing = prepare_conversation_routing_with_source(
            "key-hash-skew",
            Some("conv-skew"),
            Some(&binding),
            &mut candidates,
            source,
        )
        .expect("routing context");

        let plan = apply_candidate_rotation_with_quota(
            &mut candidates,
            Some(&routing),
            "key-hash-skew",
            Some("gpt-5.4"),
            None,
            Some(&snapshot),
        );
        if expect_rebalance {
            assert_eq!(
                plan.source,
                CandidateRotationSource::QuotaAwareRebalance,
                "source {source:?} should rebalance active large skew"
            );
            assert_eq!(candidates[0].0.id, "quota-skew-rich");
        } else {
            assert_eq!(
                plan.source,
                CandidateRotationSource::ConversationBinding,
                "source {source:?} with previous_response_id must stay on bound account"
            );
            assert_eq!(candidates[0].0.id, "quota-skew-low");
        }
    }

    if let Some(value) = previous_strategy {
        std::env::set_var("CODEXMANAGER_ROUTE_STRATEGY", value);
    } else {
        std::env::remove_var("CODEXMANAGER_ROUTE_STRATEGY");
    }
    super::super::route_hint::reload_from_env();
}
