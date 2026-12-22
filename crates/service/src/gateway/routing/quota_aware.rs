use codexmanager_core::storage::{Account, ConversationBinding, Storage, Token};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const RECENT_WINDOW_SECS_ENV: &str = "CODEXMANAGER_QUOTA_AWARE_RECENT_WINDOW_SECS";
const REBALANCE_IDLE_SECS_ENV: &str = "CODEXMANAGER_QUOTA_AWARE_REBALANCE_IDLE_SECS";
const REBALANCE_MIN_REMAINING_GAIN_ENV: &str =
    "CODEXMANAGER_QUOTA_AWARE_REBALANCE_MIN_REMAINING_GAIN_PERCENT";
const REBALANCE_MIN_SCORE_GAIN_ENV: &str = "CODEXMANAGER_QUOTA_AWARE_REBALANCE_MIN_SCORE_GAIN";
const ACTIVE_REBALANCE_MIN_REMAINING_GAIN_ENV: &str =
    "CODEXMANAGER_QUOTA_AWARE_ACTIVE_REBALANCE_MIN_REMAINING_GAIN_PERCENT";
const ACTIVE_REBALANCE_MIN_DWELL_SECS_ENV: &str =
    "CODEXMANAGER_QUOTA_AWARE_ACTIVE_REBALANCE_MIN_DWELL_SECS";
const SNAPSHOT_TTL_MS_ENV: &str = "CODEXMANAGER_QUOTA_AWARE_SNAPSHOT_TTL_MS";

const DEFAULT_RECENT_WINDOW_SECS: i64 = 60 * 60;
const DEFAULT_REBALANCE_IDLE_SECS: i64 = 30 * 60;
const DEFAULT_REBALANCE_MIN_REMAINING_GAIN: f64 = 10.0;
const DEFAULT_REBALANCE_MIN_SCORE_GAIN: f64 = 0.08;
const DEFAULT_ACTIVE_REBALANCE_MIN_REMAINING_GAIN: f64 = 20.0;
const DEFAULT_ACTIVE_REBALANCE_MIN_DWELL_SECS: i64 = 5 * 60;
const DEFAULT_SNAPSHOT_TTL_MS: u64 = 3_000;
const RECENT_BINDING_SWITCH_TTL_SECS: i64 = 24 * 60 * 60;
const MAX_RECENT_BINDING_SWITCHES: usize = 10_000;
const UNKNOWN_REMAINING_PERCENT: f64 = 50.0;
const ROUTE_HEALTH_MAX: f64 = 200.0;

const REMAINING_WEIGHT: f64 = 0.68;
const RECENT_TOKENS_WEIGHT: f64 = 0.17;
const ACTIVE_BINDINGS_WEIGHT: f64 = 0.07;
const INFLIGHT_WEIGHT: f64 = 0.04;
const ROUTE_HEALTH_WEIGHT: f64 = 0.04;

#[derive(Debug, Clone)]
struct RecentBindingSwitch {
    account_id: String,
    thread_epoch: i64,
    switched_at: i64,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<Option<SnapshotCache>>> = OnceLock::new();
static RECENT_BINDING_SWITCHES: OnceLock<Mutex<HashMap<(String, String), RecentBindingSwitch>>> =
    OnceLock::new();

#[derive(Debug, Clone, Default)]
pub(crate) struct QuotaAwareSnapshot {
    accounts: HashMap<String, QuotaAwareAccountMetrics>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct QuotaAwareAccountMetrics {
    pub(crate) remaining_percent: Option<f64>,
    pub(crate) recent_tokens: i64,
    pub(crate) active_bindings: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct QuotaAwareCandidateScore {
    pub(crate) score: f64,
    pub(crate) remaining_percent: Option<f64>,
}

#[derive(Clone)]
struct SnapshotCache {
    key: String,
    expires_at: Instant,
    snapshot: QuotaAwareSnapshot,
}

impl QuotaAwareSnapshot {
    #[cfg(test)]
    pub(crate) fn new(
        accounts: impl IntoIterator<Item = (String, QuotaAwareAccountMetrics)>,
    ) -> Self {
        Self {
            accounts: accounts.into_iter().collect(),
        }
    }

    pub(crate) fn load(
        storage: &Storage,
        platform_key_hash: &str,
        account_ids: &[String],
        now: i64,
    ) -> Result<Self, String> {
        let mut account_ids = account_ids
            .iter()
            .map(|account_id| account_id.trim().to_string())
            .filter(|account_id| !account_id.is_empty())
            .collect::<Vec<_>>();
        account_ids.sort();
        account_ids.dedup();
        if account_ids.is_empty() {
            return Ok(Self::default());
        }

        let cache_key = snapshot_cache_key(platform_key_hash, &account_ids);
        if let Some(snapshot) = read_cached_snapshot(cache_key.as_str()) {
            return Ok(snapshot);
        }

        let usage_snapshots = storage
            .latest_usage_snapshots_for_accounts(&account_ids)
            .map_err(|err| format!("load quota-aware usage snapshots failed: {err}"))?;
        let token_start = now.saturating_sub(recent_window_secs());
        let token_rollups = storage
            .summarize_request_token_stats_by_source_between("openai_account", token_start, now)
            .map_err(|err| format!("load quota-aware recent token usage failed: {err}"))?;
        let binding_counts = storage
            .active_conversation_binding_account_counts(platform_key_hash)
            .map_err(|err| format!("load quota-aware binding counts failed: {err}"))?;

        let mut accounts = account_ids
            .iter()
            .map(|account_id| (account_id.clone(), QuotaAwareAccountMetrics::default()))
            .collect::<HashMap<_, _>>();
        for snapshot in usage_snapshots {
            if let Some(metrics) = accounts.get_mut(snapshot.account_id.as_str()) {
                metrics.remaining_percent = remaining_percent_from_snapshot(&snapshot, now);
            }
        }
        for rollup in token_rollups {
            if let Some(metrics) = accounts.get_mut(rollup.source_id.as_str()) {
                metrics.recent_tokens = rollup.usage.total_tokens.max(0);
            }
        }
        for (account_id, count) in binding_counts {
            if let Some(metrics) = accounts.get_mut(account_id.as_str()) {
                metrics.active_bindings = count;
            }
        }

        let snapshot = Self { accounts };
        write_cached_snapshot(cache_key, snapshot.clone());
        Ok(snapshot)
    }

    pub(crate) fn metrics(&self, account_id: &str) -> Option<QuotaAwareAccountMetrics> {
        self.accounts.get(account_id).copied()
    }
}

#[cfg(test)]
pub(crate) fn rank_candidates(
    candidates: &[(Account, Token)],
    snapshot: &QuotaAwareSnapshot,
) -> Vec<QuotaAwareCandidateScore> {
    rank_candidates_for_model(candidates, snapshot, None)
}

pub(crate) fn rank_candidates_for_model(
    candidates: &[(Account, Token)],
    snapshot: &QuotaAwareSnapshot,
    model: Option<&str>,
) -> Vec<QuotaAwareCandidateScore> {
    let raw_scores = candidates
        .iter()
        .map(|(account, _)| {
            let metrics = snapshot.metrics(account.id.as_str()).unwrap_or_default();
            let inflight = super::account_inflight_count(account.id.as_str());
            let health = super::route_quality::route_health_score(account.id.as_str()) as f64;
            (metrics, inflight, health)
        })
        .collect::<Vec<_>>();
    let max_tokens = raw_scores
        .iter()
        .map(|(metrics, _, _)| metrics.recent_tokens.max(0) as f64)
        .fold(0.0_f64, f64::max);
    let max_bindings = raw_scores
        .iter()
        .map(|(metrics, _, _)| metrics.active_bindings as f64)
        .fold(0.0_f64, f64::max);
    let max_inflight = raw_scores
        .iter()
        .map(|(_, inflight, _)| *inflight as f64)
        .fold(0.0_f64, f64::max);

    candidates
        .iter()
        .zip(raw_scores)
        .map(|((account, _), (metrics, inflight, health))| {
            let remaining = metrics
                .remaining_percent
                .unwrap_or(UNKNOWN_REMAINING_PERCENT)
                .clamp(0.0, 100.0)
                / 100.0;
            let recent_fairness = inverse_ratio(metrics.recent_tokens.max(0) as f64, max_tokens);
            let binding_fairness = inverse_ratio(metrics.active_bindings as f64, max_bindings);
            let inflight_fairness = inverse_ratio(inflight as f64, max_inflight);
            let health_score = (health / ROUTE_HEALTH_MAX).clamp(0.0, 1.0);
            let health_deficit = ((100.0 - health).max(0.0) / 100.0).clamp(0.0, 1.0);
            let circuit_hint =
                super::dynamic_pool::account_model_circuit_hint(account.id.as_str(), model);
            let (effective_health_deficit, circuit_penalty) =
                adjust_health_deficit_for_circuit_hint(health_deficit, circuit_hint);
            let quarantine_penalty =
                if super::dynamic_pool::is_account_quarantined(account.id.as_str()) {
                    0.40
                } else {
                    0.0
                };
            let overload_penalty = effective_health_deficit + quarantine_penalty + circuit_penalty;
            QuotaAwareCandidateScore {
                score: remaining * REMAINING_WEIGHT
                    + recent_fairness * RECENT_TOKENS_WEIGHT
                    + binding_fairness * ACTIVE_BINDINGS_WEIGHT
                    + inflight_fairness * INFLIGHT_WEIGHT
                    + health_score * ROUTE_HEALTH_WEIGHT
                    - overload_penalty,
                remaining_percent: metrics.remaining_percent,
            }
        })
        .collect()
}

fn adjust_health_deficit_for_circuit_hint(
    health_deficit: f64,
    hint: super::dynamic_pool::DynamicCircuitHint,
) -> (f64, f64) {
    use super::dynamic_pool::DynamicCircuitHint;
    match hint {
        DynamicCircuitHint::Untracked | DynamicCircuitHint::Healthy => (health_deficit, 0.0),
        DynamicCircuitHint::CoolingDown => (health_deficit, 0.50),
        DynamicCircuitHint::ProbeDue {
            has_spare_retry_budget: true,
        } => (health_deficit.min(0.32), 0.0),
        DynamicCircuitHint::ProbeDue {
            has_spare_retry_budget: false,
        } => (health_deficit, 0.15),
        DynamicCircuitHint::Recovering {
            saturated: true, ..
        } => (health_deficit, 0.50),
        DynamicCircuitHint::Recovering {
            successes,
            saturated: false,
        } => {
            let dampener = match successes {
                0 => 0.45,
                1 => 0.25,
                2 => 0.10,
                _ => 0.0,
            };
            (health_deficit * dampener, 0.0)
        }
    }
}

#[cfg(test)]
pub(crate) fn order_candidates(
    candidates: &mut [(Account, Token)],
    snapshot: &QuotaAwareSnapshot,
) -> bool {
    order_candidates_for_model(candidates, snapshot, None)
}

pub(crate) fn order_candidates_for_model(
    candidates: &mut [(Account, Token)],
    snapshot: &QuotaAwareSnapshot,
    model: Option<&str>,
) -> bool {
    if candidates.len() <= 1 {
        return false;
    }
    let scores = rank_candidates_for_model(candidates, snapshot, model);
    let mut indices = (0..candidates.len()).collect::<Vec<_>>();
    indices.sort_by(|left, right| {
        scores[*right]
            .score
            .total_cmp(&scores[*left].score)
            .then_with(|| left.cmp(right))
    });
    if indices
        .iter()
        .enumerate()
        .all(|(position, index)| position == *index)
    {
        return false;
    }

    let ordered = indices
        .into_iter()
        .map(|index| candidates[index].clone())
        .collect::<Vec<_>>();
    candidates.clone_from_slice(ordered.as_slice());
    true
}

pub(crate) fn record_binding_account_switch(
    platform_key_hash: &str,
    conversation_id: &str,
    account_id: &str,
    thread_epoch: i64,
    switched_at: i64,
) {
    let mutex = RECENT_BINDING_SWITCHES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.len() >= MAX_RECENT_BINDING_SWITCHES {
        guard.retain(|_, entry| {
            switched_at.saturating_sub(entry.switched_at) < RECENT_BINDING_SWITCH_TTL_SECS
        });
        if guard.len() >= MAX_RECENT_BINDING_SWITCHES {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.switched_at)
                .map(|(key, _)| key.clone())
            {
                guard.remove(&oldest_key);
            }
        }
    }
    guard.insert(
        (platform_key_hash.to_string(), conversation_id.to_string()),
        RecentBindingSwitch {
            account_id: account_id.to_string(),
            thread_epoch,
            switched_at,
        },
    );
}

fn binding_account_dwell_secs(binding: &ConversationBinding, now: i64) -> i64 {
    if binding.created_at <= 1
        || binding.updated_at < binding.created_at
        || binding.updated_at < binding.last_used_at
    {
        return now.saturating_sub(binding.last_used_at);
    }
    let created_age = now.saturating_sub(binding.created_at);
    if binding.thread_epoch <= 1 {
        return created_age;
    }
    let Some(mutex) = RECENT_BINDING_SWITCHES.get() else {
        return created_age;
    };
    let guard = match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let key = (
        binding.platform_key_hash.clone(),
        binding.conversation_id.clone(),
    );
    match guard.get(&key) {
        Some(entry)
            if entry.account_id == binding.account_id
                && entry.thread_epoch == binding.thread_epoch =>
        {
            now.saturating_sub(entry.switched_at).min(created_age)
        }
        _ => created_age,
    }
}

fn is_candidate_healthy_for_rebalance(account_id: &str, model: Option<&str>) -> bool {
    super::route_quality::route_health_score(account_id) >= 90
        && !super::dynamic_pool::is_account_quarantined(account_id)
        && !super::is_account_in_cooldown(account_id)
        && !matches!(
            super::dynamic_pool::account_model_circuit_hint(account_id, model),
            super::dynamic_pool::DynamicCircuitHint::CoolingDown
                | super::dynamic_pool::DynamicCircuitHint::ProbeDue { .. }
                | super::dynamic_pool::DynamicCircuitHint::Recovering {
                    saturated: true,
                    ..
                }
        )
}

#[cfg(test)]
pub(crate) fn rebalance_target(
    candidates: &[(Account, Token)],
    binding: &ConversationBinding,
    snapshot: &QuotaAwareSnapshot,
    now: i64,
) -> Option<usize> {
    rebalance_target_for_model(candidates, binding, snapshot, None, now)
}

pub(crate) fn rebalance_target_for_model(
    candidates: &[(Account, Token)],
    binding: &ConversationBinding,
    snapshot: &QuotaAwareSnapshot,
    model: Option<&str>,
    now: i64,
) -> Option<usize> {
    if candidates.len() <= 1 {
        return None;
    }
    let scores = rank_candidates_for_model(candidates, snapshot, model);
    let bound_index = candidates
        .iter()
        .position(|(account, _)| account.id == binding.account_id)?;
    let bound_health = super::route_quality::route_health_score(binding.account_id.as_str());
    let bound_degraded = bound_health < 70
        || super::dynamic_pool::is_account_quarantined(binding.account_id.as_str())
        || super::is_account_in_cooldown(binding.account_id.as_str())
        || matches!(
            super::dynamic_pool::account_model_circuit_hint(binding.account_id.as_str(), model),
            super::dynamic_pool::DynamicCircuitHint::CoolingDown
        );
    if bound_degraded {
        return scores
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                *index != bound_index
                    && is_candidate_healthy_for_rebalance(candidates[*index].0.id.as_str(), model)
            })
            .max_by(|(left_idx, left_score), (right_idx, right_score)| {
                left_score
                    .score
                    .total_cmp(&right_score.score)
                    .then_with(|| right_idx.cmp(left_idx))
            })
            .map(|(index, _)| index);
    }
    let idle_eligible = now.saturating_sub(binding.last_used_at) >= rebalance_idle_secs();
    let active_skew_eligible =
        binding_account_dwell_secs(binding, now) >= active_rebalance_min_dwell_secs();
    if !idle_eligible && !active_skew_eligible {
        return None;
    }
    let bound = scores.get(bound_index)?;
    let (best_index, best) = scores
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            if *index == bound_index {
                return true;
            }
            let account_id = candidates[*index].0.id.as_str();
            if idle_eligible {
                !matches!(
                    super::dynamic_pool::account_model_circuit_hint(account_id, model),
                    super::dynamic_pool::DynamicCircuitHint::CoolingDown
                )
            } else {
                is_candidate_healthy_for_rebalance(account_id, model)
            }
        })
        .fold(
            None,
            |best: Option<(usize, &QuotaAwareCandidateScore)>, (index, score)| match best {
                Some((_, current)) if current.score >= score.score => best,
                _ => Some((index, score)),
            },
        )?;
    if best_index == bound_index {
        return None;
    }
    let bound_remaining = bound.remaining_percent?;
    let best_remaining = best.remaining_percent?;
    if best_remaining + f64::EPSILON < bound_remaining {
        return None;
    }
    let remaining_gain = best_remaining - bound_remaining;
    let score_gain = best.score - bound.score;
    if idle_eligible {
        if remaining_gain < rebalance_min_remaining_gain()
            && score_gain < rebalance_min_score_gain()
        {
            return None;
        }
    } else if remaining_gain < active_rebalance_min_remaining_gain()
        || !is_candidate_healthy_for_rebalance(candidates[best_index].0.id.as_str(), model)
    {
        return None;
    }
    Some(best_index)
}

fn remaining_percent_from_snapshot(
    snapshot: &codexmanager_core::storage::UsageSnapshotRecord,
    now: i64,
) -> Option<f64> {
    [
        window_remaining_percent(snapshot.used_percent, snapshot.resets_at, now),
        window_remaining_percent(
            snapshot.secondary_used_percent,
            snapshot.secondary_resets_at,
            now,
        ),
    ]
    .into_iter()
    .flatten()
    .reduce(f64::min)
}

fn window_remaining_percent(
    used_percent: Option<f64>,
    resets_at: Option<i64>,
    now: i64,
) -> Option<f64> {
    let used_percent = used_percent.filter(|value| value.is_finite())?;
    if resets_at.is_some_and(|resets_at| resets_at <= now) {
        Some(100.0)
    } else {
        Some(used_to_remaining(used_percent))
    }
}

fn used_to_remaining(used_percent: f64) -> f64 {
    (100.0 - used_percent).clamp(0.0, 100.0)
}

fn inverse_ratio(value: f64, maximum: f64) -> f64 {
    if maximum <= 0.0 {
        1.0
    } else {
        (1.0 - value / maximum).clamp(0.0, 1.0)
    }
}

fn recent_window_secs() -> i64 {
    env_i64_or(RECENT_WINDOW_SECS_ENV, DEFAULT_RECENT_WINDOW_SECS).max(1)
}

fn rebalance_idle_secs() -> i64 {
    env_i64_or(REBALANCE_IDLE_SECS_ENV, DEFAULT_REBALANCE_IDLE_SECS).max(0)
}

fn rebalance_min_remaining_gain() -> f64 {
    env_f64_or(
        REBALANCE_MIN_REMAINING_GAIN_ENV,
        DEFAULT_REBALANCE_MIN_REMAINING_GAIN,
    )
    .clamp(0.0, 100.0)
}

fn rebalance_min_score_gain() -> f64 {
    env_f64_or(
        REBALANCE_MIN_SCORE_GAIN_ENV,
        DEFAULT_REBALANCE_MIN_SCORE_GAIN,
    )
    .clamp(0.0, 1.0)
}

fn active_rebalance_min_remaining_gain() -> f64 {
    env_f64_or(
        ACTIVE_REBALANCE_MIN_REMAINING_GAIN_ENV,
        DEFAULT_ACTIVE_REBALANCE_MIN_REMAINING_GAIN,
    )
    .clamp(0.0, 100.0)
}

fn active_rebalance_min_dwell_secs() -> i64 {
    env_i64_or(
        ACTIVE_REBALANCE_MIN_DWELL_SECS_ENV,
        DEFAULT_ACTIVE_REBALANCE_MIN_DWELL_SECS,
    )
    .max(0)
}

fn snapshot_cache_ttl() -> Duration {
    Duration::from_millis(env_u64_or(SNAPSHOT_TTL_MS_ENV, DEFAULT_SNAPSHOT_TTL_MS))
}

fn snapshot_cache_key(platform_key_hash: &str, account_ids: &[String]) -> String {
    format!(
        "{}\0{}\0{}",
        std::env::var("CODEXMANAGER_DB_PATH").unwrap_or_else(|_| "<unset>".to_string()),
        platform_key_hash,
        account_ids.join(",")
    )
}

fn read_cached_snapshot(key: &str) -> Option<QuotaAwareSnapshot> {
    let ttl = snapshot_cache_ttl();
    if ttl.is_zero() {
        return None;
    }
    let mutex = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cached = guard.as_ref()?;
    if cached.key != key || cached.expires_at <= Instant::now() {
        *guard = None;
        return None;
    }
    Some(cached.snapshot.clone())
}

fn write_cached_snapshot(key: String, snapshot: QuotaAwareSnapshot) {
    let ttl = snapshot_cache_ttl();
    if ttl.is_zero() {
        return;
    }
    let mutex = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Some(SnapshotCache {
        key,
        expires_at: Instant::now() + ttl,
        snapshot,
    });
}

fn env_i64_or(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(default)
}

fn env_u64_or(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_f64_or(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(default)
}

#[cfg(test)]
pub(crate) fn clear_snapshot_cache_for_tests() {
    if let Some(mutex) = SNAPSHOT_CACHE.get() {
        let mut guard = match mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = None;
    }
}

#[cfg(test)]
pub(crate) fn clear_recent_binding_switches_for_tests() {
    if let Some(mutex) = RECENT_BINDING_SWITCHES.get() {
        let mut guard = match mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.clear();
    }
}

#[cfg(test)]
#[path = "tests/quota_aware_tests.rs"]
mod tests;
