use super::*;

/// 函数 `route_quality_penalty_prefers_successful_accounts`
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
fn route_quality_penalty_prefers_successful_accounts() {
    let _guard = crate::test_env_guard();
    clear_route_quality_for_tests();
    record_route_quality("acc_a", 403);
    record_route_quality("acc_a", 403);
    record_route_quality("acc_b", 200);
    assert!(route_quality_penalty("acc_a") > route_quality_penalty("acc_b"));
    assert!(route_health_score("acc_b") > route_health_score("acc_a"));
}

/// 函数 `route_quality_penalty_evicts_expired_record`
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
fn route_quality_penalty_evicts_expired_record() {
    let _guard = crate::test_env_guard();
    clear_route_quality_for_tests();
    let lock = ROUTE_QUALITY.get_or_init(|| Mutex::new(RouteQualityState::default()));
    let mut state = lock.lock().expect("route quality state lock");
    let now = now_ts();
    state.entries.insert(
        "acc_old".to_string(),
        RouteQualityRecord {
            success_2xx: 0,
            challenge_403: 1,
            throttle_429: 0,
            upstream_5xx: 0,
            upstream_4xx: 0,
            health_score: DEFAULT_ROUTE_HEALTH_SCORE,
            updated_at: now - ROUTE_QUALITY_TTL_SECS - 1,
        },
    );
    drop(state);

    assert_eq!(route_quality_penalty("acc_old"), 0);
    let state = lock.lock().expect("route quality state lock");
    assert!(!state.entries.contains_key("acc_old"));
}

/// 函数 `record_path_cleanup_prunes_expired_records`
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
fn record_path_cleanup_prunes_expired_records() {
    let _guard = crate::test_env_guard();
    clear_route_quality_for_tests();
    let lock = ROUTE_QUALITY.get_or_init(|| Mutex::new(RouteQualityState::default()));
    let mut state = lock.lock().expect("route quality state lock");
    let now = now_ts();
    state.entries.insert(
        "acc_stale".to_string(),
        RouteQualityRecord {
            success_2xx: 0,
            challenge_403: 1,
            throttle_429: 0,
            upstream_5xx: 0,
            upstream_4xx: 0,
            health_score: DEFAULT_ROUTE_HEALTH_SCORE,
            updated_at: now - ROUTE_QUALITY_TTL_SECS - 1,
        },
    );
    state.last_cleanup_at = now - ROUTE_QUALITY_CLEANUP_INTERVAL_SECS - 1;
    drop(state);

    record_route_quality("acc_fresh", 200);
    let state = lock.lock().expect("route quality state lock");
    assert!(!state.entries.contains_key("acc_stale"));
    assert!(state.entries.contains_key("acc_fresh"));
}

#[test]
fn record_route_overload_penalizes_health_score_and_clamps_at_zero() {
    let _guard = crate::test_env_guard();
    clear_route_quality_for_tests();
    record_route_quality("acc_overload", 200);
    assert_eq!(route_health_score("acc_overload"), 104);
    record_route_overload("acc_overload");
    assert_eq!(route_health_score("acc_overload"), 69);
    record_route_overload("acc_overload");
    record_route_overload("acc_overload");
    assert_eq!(route_health_score("acc_overload"), 0);
}

#[test]
fn degraded_route_health_decays_toward_default_with_half_life_while_high_scores_stay() {
    let _guard = crate::test_env_guard();
    clear_route_quality_for_tests();
    let previous = std::env::var(ROUTE_HEALTH_HALF_LIFE_SECS_ENV).ok();
    std::env::remove_var(ROUTE_HEALTH_HALF_LIFE_SECS_ENV);

    let t0 = now_ts();
    record_route_overload_at("acc_decay", t0);
    record_route_overload_at("acc_decay", t0);
    record_route_overload_at("acc_decay", t0);
    assert_eq!(route_health_score_at("acc_decay", t0), 0);
    assert_eq!(route_health_score_at("acc_decay", t0 + 180), 50);
    assert_eq!(route_health_score_at("acc_decay", t0 + 360), 75);
    assert_eq!(route_health_score_at("acc_decay", t0 + 1260), 100);

    for _ in 0..10 {
        record_route_quality_at("acc_high", 200, t0);
    }
    assert_eq!(route_health_score_at("acc_high", t0), 140);
    assert_eq!(route_health_score_at("acc_high", t0 + 3600), 140);

    if let Some(value) = previous {
        std::env::set_var(ROUTE_HEALTH_HALF_LIFE_SECS_ENV, value);
    }
}

#[test]
fn recovery_success_boosts_degraded_health_and_healthy_promotion_lifts_floor() {
    let _guard = crate::test_env_guard();
    clear_route_quality_for_tests();
    let t0 = now_ts();
    record_route_overload_at("acc_boost", t0);
    assert_eq!(route_health_score_at("acc_boost", t0), 65);
    record_route_quality_at("acc_boost", 200, t0);
    assert_eq!(route_health_score_at("acc_boost", t0), 81);
    record_route_quality_at("acc_boost", 200, t0);
    assert_eq!(route_health_score_at("acc_boost", t0), 97);
    record_route_quality_at("acc_boost", 200, t0);
    assert_eq!(route_health_score_at("acc_boost", t0), 113);
    // At or above 100, successes revert to +4.
    record_route_quality_at("acc_boost", 200, t0);
    assert_eq!(route_health_score_at("acc_boost", t0), 117);

    record_route_overload_at("acc_promote", t0);
    record_route_overload_at("acc_promote", t0);
    record_route_overload_at("acc_promote", t0);
    assert_eq!(route_health_score_at("acc_promote", t0), 0);
    record_route_recovery_healthy_at("acc_promote", t0);
    assert_eq!(route_health_score_at("acc_promote", t0), 92);
    // Promotion never lowers an already higher score.
    record_route_recovery_healthy_at("acc_boost", t0);
    assert_eq!(route_health_score_at("acc_boost", t0), 117);
}
