use super::{order_candidates, rebalance_target, QuotaAwareAccountMetrics, QuotaAwareSnapshot};
use codexmanager_core::storage::{
    now_ts, Account, ConversationBinding, Storage, Token, UsageSnapshotRecord,
};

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

fn sample_token(id: &str) -> Token {
    Token {
        account_id: id.to_string(),
        id_token: String::new(),
        access_token: "access".to_string(),
        refresh_token: "refresh".to_string(),
        api_key_access_token: None,
        last_refresh: 1,
    }
}

fn sample_candidates(ids: &[&str]) -> Vec<(Account, Token)> {
    ids.iter()
        .enumerate()
        .map(|(index, id)| (sample_account(id, index as i64), sample_token(id)))
        .collect()
}

fn metrics(remaining_percent: f64, recent_tokens: i64) -> QuotaAwareAccountMetrics {
    QuotaAwareAccountMetrics {
        remaining_percent: Some(remaining_percent),
        recent_tokens,
        active_bindings: 1,
    }
}

#[test]
fn quota_aware_order_prefers_remaining_quota_then_lower_recent_tokens() {
    let _guard = crate::test_env_guard();
    let mut candidates = sample_candidates(&["quota-low", "quota-busy", "quota-idle"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-low".to_string(), metrics(60.0, 0)),
        ("quota-busy".to_string(), metrics(90.0, 1_000_000)),
        ("quota-idle".to_string(), metrics(90.0, 10_000)),
    ]);

    assert!(order_candidates(candidates.as_mut_slice(), &snapshot));
    assert_eq!(candidates[0].0.id, "quota-idle");
    assert_eq!(candidates[1].0.id, "quota-busy");
    assert_eq!(candidates[2].0.id, "quota-low");
}

#[test]
fn quota_aware_rebalance_keeps_active_conversations_sticky() {
    let _guard = crate::test_env_guard();
    let now = now_ts();
    let candidates = sample_candidates(&["quota-target", "quota-bound"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-target".to_string(), metrics(99.0, 0)),
        ("quota-bound".to_string(), metrics(55.0, 50_000_000)),
    ]);
    let binding = ConversationBinding {
        platform_key_hash: "quota-key".to_string(),
        conversation_id: "quota-conversation".to_string(),
        account_id: "quota-bound".to_string(),
        thread_epoch: 1,
        thread_anchor: "quota-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: None,
        created_at: now.saturating_sub(60),
        updated_at: now.saturating_sub(60),
        last_used_at: now.saturating_sub(60),
    };

    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        None
    );
}

#[test]
fn quota_aware_rebalance_moves_idle_conversation_to_materially_better_account() {
    let _guard = crate::test_env_guard();
    let now = now_ts();
    let candidates = sample_candidates(&["quota-target", "quota-bound"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-target".to_string(), metrics(99.0, 0)),
        ("quota-bound".to_string(), metrics(55.0, 50_000_000)),
    ]);
    let binding = ConversationBinding {
        platform_key_hash: "quota-key".to_string(),
        conversation_id: "quota-conversation".to_string(),
        account_id: "quota-bound".to_string(),
        thread_epoch: 1,
        thread_anchor: "quota-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: None,
        created_at: now.saturating_sub(7_200),
        updated_at: now.saturating_sub(7_200),
        last_used_at: now.saturating_sub(7_200),
    };

    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        Some(0)
    );
}

#[test]
fn quota_aware_rebalance_never_moves_to_lower_remaining_quota() {
    let _guard = crate::test_env_guard();
    let now = now_ts();
    let candidates = sample_candidates(&["quota-low-target", "quota-high-bound"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-low-target".to_string(), metrics(45.0, 0)),
        ("quota-high-bound".to_string(), metrics(80.0, 100_000_000)),
    ]);
    let binding = ConversationBinding {
        platform_key_hash: "quota-key".to_string(),
        conversation_id: "quota-conversation".to_string(),
        account_id: "quota-high-bound".to_string(),
        thread_epoch: 1,
        thread_anchor: "quota-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: None,
        created_at: now.saturating_sub(7_200),
        updated_at: now.saturating_sub(7_200),
        last_used_at: now.saturating_sub(7_200),
    };

    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        None
    );
}

#[test]
fn quota_aware_snapshot_loads_remaining_quota_and_active_bindings() {
    let _guard = crate::test_env_guard();
    super::clear_snapshot_cache_for_tests();
    let storage = Storage::open_in_memory().expect("open storage");
    storage.init().expect("init storage");
    let now = now_ts();
    for (account_id, used_percent) in [("quota-load-a", 1.0), ("quota-load-b", 34.0)] {
        storage
            .insert_usage_snapshot(&UsageSnapshotRecord {
                account_id: account_id.to_string(),
                used_percent: Some(used_percent),
                window_minutes: Some(300),
                resets_at: None,
                secondary_used_percent: Some(used_percent + 20.0),
                secondary_window_minutes: Some(10_080),
                secondary_resets_at: None,
                credits_json: None,
                captured_at: now,
            })
            .expect("insert usage snapshot");
    }
    for conversation_id in ["quota-load-conv-1", "quota-load-conv-2"] {
        storage
            .upsert_conversation_binding(&ConversationBinding {
                platform_key_hash: "quota-load-key".to_string(),
                conversation_id: conversation_id.to_string(),
                account_id: "quota-load-b".to_string(),
                thread_epoch: 1,
                thread_anchor: conversation_id.to_string(),
                status: "active".to_string(),
                last_model: None,
                last_switch_reason: None,
                created_at: now,
                updated_at: now,
                last_used_at: now,
            })
            .expect("insert conversation binding");
    }

    let snapshot = QuotaAwareSnapshot::load(
        &storage,
        "quota-load-key",
        &["quota-load-a".to_string(), "quota-load-b".to_string()],
        now,
    )
    .expect("load snapshot");

    let account_a = snapshot.metrics("quota-load-a").expect("account a");
    let account_b = snapshot.metrics("quota-load-b").expect("account b");
    assert_eq!(account_a.remaining_percent, Some(79.0));
    assert_eq!(account_b.remaining_percent, Some(46.0));
    assert_eq!(account_a.active_bindings, 0);
    assert_eq!(account_b.active_bindings, 2);
}

#[test]
fn quota_aware_snapshot_treats_elapsed_usage_windows_as_reset() {
    let _guard = crate::test_env_guard();
    super::clear_snapshot_cache_for_tests();
    let storage = Storage::open_in_memory().expect("open storage");
    storage.init().expect("init storage");
    let now = now_ts();
    storage
        .insert_usage_snapshot(&UsageSnapshotRecord {
            account_id: "quota-reset-window".to_string(),
            used_percent: Some(92.0),
            window_minutes: Some(300),
            resets_at: Some(now.saturating_sub(1)),
            secondary_used_percent: Some(80.0),
            secondary_window_minutes: Some(10_080),
            secondary_resets_at: Some(now + 3_600),
            credits_json: None,
            captured_at: now,
        })
        .expect("insert usage snapshot");

    let snapshot = QuotaAwareSnapshot::load(
        &storage,
        "quota-reset-window-key",
        &["quota-reset-window".to_string()],
        now,
    )
    .expect("load snapshot");

    assert_eq!(
        snapshot
            .metrics("quota-reset-window")
            .expect("account metrics")
            .remaining_percent,
        Some(20.0)
    );
}

#[test]
fn quota_aware_order_penalizes_degraded_account_even_with_higher_quota_and_zero_tokens() {
    let _guard = crate::test_env_guard();
    super::super::route_quality::clear_route_quality_for_tests();
    let sick = "quota-sick-account";
    let healthy = "quota-healthy-busy";
    super::super::route_quality::record_route_quality(sick, 200);
    super::super::route_quality::record_route_overload(sick);
    super::super::route_quality::record_route_quality(healthy, 200);

    let mut candidates = sample_candidates(&[sick, healthy]);
    let snapshot = QuotaAwareSnapshot::new([
        (sick.to_string(), metrics(99.0, 0)),
        (healthy.to_string(), metrics(85.0, 1_000_000)),
    ]);

    assert!(order_candidates(candidates.as_mut_slice(), &snapshot));
    assert_eq!(candidates[0].0.id, healthy);
    assert_eq!(candidates[1].0.id, sick);
}

#[test]
fn quota_aware_rebalance_immediately_escapes_degraded_bound_account() {
    let _guard = crate::test_env_guard();
    super::super::route_quality::clear_route_quality_for_tests();
    let now = now_ts();
    let sick = "quota-rebalance-sick";
    let healthy = "quota-rebalance-healthy";
    super::super::route_quality::record_route_quality(sick, 200);
    super::super::route_quality::record_route_overload(sick);
    super::super::route_quality::record_route_quality(healthy, 200);

    let candidates = sample_candidates(&[sick, healthy]);
    let snapshot = QuotaAwareSnapshot::new([
        (sick.to_string(), metrics(95.0, 0)),
        (healthy.to_string(), metrics(80.0, 500_000)),
    ]);
    let binding = ConversationBinding {
        platform_key_hash: "quota-key".to_string(),
        conversation_id: "quota-active-conv".to_string(),
        account_id: sick.to_string(),
        thread_epoch: 1,
        thread_anchor: "quota-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: None,
        created_at: now.saturating_sub(30),
        updated_at: now.saturating_sub(30),
        last_used_at: now.saturating_sub(30),
    };

    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        Some(1)
    );
}

#[test]
fn quota_aware_rebalance_moves_active_conversation_when_skew_and_dwell_exceed_thresholds() {
    let _guard = crate::test_env_guard();
    super::super::route_quality::clear_route_quality_for_tests();
    super::clear_recent_binding_switches_for_tests();
    let now = now_ts();
    let candidates = sample_candidates(&["quota-rich", "quota-low"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-rich".to_string(), metrics(77.0, 0)),
        ("quota-low".to_string(), metrics(21.0, 10_000_000)),
    ]);
    let binding = ConversationBinding {
        platform_key_hash: "quota-skew-key".to_string(),
        conversation_id: "quota-skew-conv".to_string(),
        account_id: "quota-low".to_string(),
        thread_epoch: 1,
        thread_anchor: "quota-skew-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: None,
        created_at: now.saturating_sub(600),
        updated_at: now.saturating_sub(30),
        last_used_at: now.saturating_sub(30),
    };

    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        Some(0)
    );
}

#[test]
fn quota_aware_rebalance_keeps_active_conversation_sticky_for_modest_skew() {
    let _guard = crate::test_env_guard();
    super::super::route_quality::clear_route_quality_for_tests();
    super::clear_recent_binding_switches_for_tests();
    let now = now_ts();
    let candidates = sample_candidates(&["quota-slightly-rich", "quota-modest"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-slightly-rich".to_string(), metrics(74.0, 0)),
        ("quota-modest".to_string(), metrics(60.0, 10_000_000)),
    ]);
    let mut binding = ConversationBinding {
        platform_key_hash: "quota-modest-key".to_string(),
        conversation_id: "quota-modest-conv".to_string(),
        account_id: "quota-modest".to_string(),
        thread_epoch: 1,
        thread_anchor: "quota-modest-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: None,
        created_at: now.saturating_sub(600),
        updated_at: now.saturating_sub(30),
        last_used_at: now.saturating_sub(30),
    };

    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        None
    );

    // Once idle past 1800s, the normal 10% gain threshold applies.
    binding.created_at = now.saturating_sub(3_600);
    binding.updated_at = now.saturating_sub(1_900);
    binding.last_used_at = now.saturating_sub(1_900);
    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        Some(0)
    );
}

#[test]
fn quota_aware_rebalance_respects_recent_binding_switch_dwell_to_prevent_flap() {
    let _guard = crate::test_env_guard();
    super::super::route_quality::clear_route_quality_for_tests();
    super::clear_recent_binding_switches_for_tests();
    let now = now_ts();
    let candidates = sample_candidates(&["quota-rich-2", "quota-low-2"]);
    let snapshot = QuotaAwareSnapshot::new([
        ("quota-rich-2".to_string(), metrics(77.0, 0)),
        ("quota-low-2".to_string(), metrics(21.0, 10_000_000)),
    ]);
    let binding = ConversationBinding {
        platform_key_hash: "quota-flap-key".to_string(),
        conversation_id: "quota-flap-conv".to_string(),
        account_id: "quota-low-2".to_string(),
        thread_epoch: 2,
        thread_anchor: "quota-flap-thread".to_string(),
        status: "active".to_string(),
        last_model: None,
        last_switch_reason: Some("automatic_account_switch".to_string()),
        created_at: now.saturating_sub(3_600),
        updated_at: now.saturating_sub(30),
        last_used_at: now.saturating_sub(30),
    };

    super::record_binding_account_switch(
        "quota-flap-key",
        "quota-flap-conv",
        "quota-low-2",
        2,
        now.saturating_sub(60),
    );
    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        None
    );

    super::record_binding_account_switch(
        "quota-flap-key",
        "quota-flap-conv",
        "quota-low-2",
        2,
        now.saturating_sub(360),
    );
    assert_eq!(
        rebalance_target(candidates.as_slice(), &binding, &snapshot, now),
        Some(0)
    );
}

#[test]
fn quota_aware_circuit_hint_adjustments_throttle_or_dampen_health_deficit() {
    use super::super::dynamic_pool::DynamicCircuitHint;
    assert_eq!(
        super::adjust_health_deficit_for_circuit_hint(0.80, DynamicCircuitHint::Untracked),
        (0.80, 0.0)
    );
    assert_eq!(
        super::adjust_health_deficit_for_circuit_hint(0.80, DynamicCircuitHint::Healthy),
        (0.80, 0.0)
    );
    assert_eq!(
        super::adjust_health_deficit_for_circuit_hint(0.80, DynamicCircuitHint::CoolingDown),
        (0.80, 0.50)
    );
    assert_eq!(
        super::adjust_health_deficit_for_circuit_hint(
            1.0,
            DynamicCircuitHint::ProbeDue {
                has_spare_retry_budget: true
            }
        ),
        (0.32, 0.0)
    );
    assert_eq!(
        super::adjust_health_deficit_for_circuit_hint(
            1.0,
            DynamicCircuitHint::ProbeDue {
                has_spare_retry_budget: false
            }
        ),
        (1.0, 0.15)
    );
    assert_eq!(
        super::adjust_health_deficit_for_circuit_hint(
            0.80,
            DynamicCircuitHint::Recovering {
                successes: 0,
                saturated: true
            }
        ),
        (0.80, 0.50)
    );
    let (d0, p0) = super::adjust_health_deficit_for_circuit_hint(
        1.0,
        DynamicCircuitHint::Recovering {
            successes: 0,
            saturated: false,
        },
    );
    let (d1, _) = super::adjust_health_deficit_for_circuit_hint(
        1.0,
        DynamicCircuitHint::Recovering {
            successes: 1,
            saturated: false,
        },
    );
    let (d2, _) = super::adjust_health_deficit_for_circuit_hint(
        1.0,
        DynamicCircuitHint::Recovering {
            successes: 2,
            saturated: false,
        },
    );
    let (d3, _) = super::adjust_health_deficit_for_circuit_hint(
        1.0,
        DynamicCircuitHint::Recovering {
            successes: 3,
            saturated: false,
        },
    );
    assert_eq!(p0, 0.0);
    assert!((d0 - 0.45).abs() < 1e-9);
    assert!((d1 - 0.25).abs() < 1e-9);
    assert!((d2 - 0.10).abs() < 1e-9);
    assert!((d3 - 0.0).abs() < 1e-9);
}
