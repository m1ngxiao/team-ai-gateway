//! Short-lived, process-local capacity circuits and atomic fallback selection.
//!
//! Lock ordering is pool state -> global account inflight. No I/O or sleeping
//! occurs under either lock. Every reservation owns the existing metrics guard,
//! so old and new routing paths (and every API key) observe the same load.
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::metrics::{select_and_acquire_account_inflight, AccountInFlightGuard};

const ENV_ENABLED: &str = "CODEXMANAGER_DYNAMIC_OVERLOAD_ENABLED";
const ENV_RECOVERY_LIMIT: &str = "CODEXMANAGER_DYNAMIC_RECOVERY_LIMIT";
const DEFAULT_RECOVERY_LIMIT: usize = 8;
const MAX_RECOVERY_LIMIT: usize = 64;
const RECOVERY_MS: u64 = 30_000;
const RECOVERY_SUCCESSES: u32 = 3;
const ACCOUNT_OVERLOAD_WINDOW_MS: u64 = 600_000;
const ACCOUNT_OVERLOAD_COOLDOWN_LADDER_MS: [u64; 3] = [180_000, 300_000, 600_000];
const ACCOUNT_OVERLOAD_RECOVERY_SUCCESSES: u32 = 3;
const RESET_BACKOFF_MS: u64 = 300_000;
const BUCKET_CAPACITY: u8 = 15; // Fifths of a generation POST; capacity = 3.
const RETRY_COST: u8 = 5;
const MAX_CIRCUITS: usize = 10_000;
const MAX_POOLS: usize = 10_000;
const IDLE_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const MAINTENANCE_INTERVAL_MS: u64 = 60_000;

static RUNTIME: OnceLock<Arc<Runtime>> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();
static RECOVERY_LIMIT: OnceLock<usize> = OnceLock::new();

/// A startup-only switch. It intentionally cannot change during a request.
pub(crate) fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        std::env::var(ENV_ENABLED)
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false)
    })
}

trait Clock: Send + Sync {
    fn millis(&self) -> u64;
}
struct MonotonicClock(Instant);
impl Clock for MonotonicClock {
    fn millis(&self) -> u64 {
        self.0.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
}
fn runtime() -> Arc<Runtime> {
    RUNTIME
        .get_or_init(|| Arc::new(Runtime::new(Arc::new(MonotonicClock(Instant::now())))))
        .clone()
}

fn recovery_limit() -> usize {
    *RECOVERY_LIMIT.get_or_init(|| {
        std::env::var(ENV_RECOVERY_LIMIT)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|limit| *limit > 0)
            .map(|limit| limit.min(MAX_RECOVERY_LIMIT))
            .unwrap_or(DEFAULT_RECOVERY_LIMIT)
    })
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
struct CircuitKey {
    account: String,
    model: String,
}
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
struct PoolKey {
    pool: String,
    model: String,
}
impl PoolKey {
    fn new(pool: &str, model: &str) -> Self {
        Self {
            pool: pool.to_owned(),
            model: model.to_owned(),
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Healthy { since: u64, successes: u32 },
    Open { until: u64 },
    HalfOpen { owner: u64 },
    Recovering { since: u64, successes: u32 },
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Healthy { .. } => "healthy",
            Self::Open { .. } => "open",
            Self::HalfOpen { .. } => "half_open",
            Self::Recovering { .. } => "recovering",
        }
    }
}
struct Circuit {
    phase: Phase,
    generation: u64,
    backoff_level: u32,
    inflight: usize,
    last_used: u64,
}
impl Circuit {
    fn new(now: u64) -> Self {
        // A restart has no durable evidence of health. Admit one real request
        // as a probe, then use the configured recovery concurrency limit.
        Self {
            phase: Phase::Open { until: now },
            generation: 0,
            backoff_level: 0,
            inflight: 0,
            last_used: now,
        }
    }
    fn promote_stable_recovery(&mut self, now: u64) {
        if let Phase::Recovering { since, successes } = self.phase {
            if now.saturating_sub(since) >= RECOVERY_MS && successes >= RECOVERY_SUCCESSES {
                self.phase = Phase::Healthy { since, successes };
            }
        }
        if let Phase::Healthy { since, successes } = self.phase {
            if now.saturating_sub(since) >= RESET_BACKOFF_MS && successes >= RECOVERY_SUCCESSES {
                self.backoff_level = 0;
            }
        }
    }
}
struct PoolState {
    last_selected: Option<String>,
    retry_units: u8,
    last_used: u64,
    active_permits: usize,
    retry_reservations: usize,
}
impl PoolState {
    fn new(now: u64) -> Self {
        Self {
            last_selected: None,
            retry_units: BUCKET_CAPACITY,
            last_used: now,
            active_permits: 0,
            retry_reservations: 0,
        }
    }
}
#[derive(Default)]
struct AccountOverloadState {
    recent_overloads: VecDeque<(u64, String)>,
    quarantine_until: u64,
    quarantine_level: u32,
    probe_owner: Option<u64>,
    stable_successes: u32,
    last_used: u64,
}

#[derive(Default)]
struct State {
    circuits: HashMap<CircuitKey, Circuit>,
    account_overloads: HashMap<String, AccountOverloadState>,
    pools: HashMap<PoolKey, PoolState>,
    next_owner: u64,
    last_maintenance: u64,
}
impl State {
    fn maintain(&mut self, now: u64) {
        if now.saturating_sub(self.last_maintenance) < MAINTENANCE_INTERVAL_MS {
            return;
        }
        self.last_maintenance = now;
        self.circuits.retain(|_, circuit| {
            circuit.inflight > 0
                || now.saturating_sub(circuit.last_used) < IDLE_TTL_MS
                || matches!(circuit.phase, Phase::Open { until } if now < until)
                || matches!(circuit.phase, Phase::HalfOpen { .. })
        });
        self.account_overloads.retain(|_, acct| {
            acct.probe_owner.is_some()
                || now < acct.quarantine_until
                || now.saturating_sub(acct.last_used) < IDLE_TTL_MS
        });
        self.pools.retain(|_, pool| {
            pool.active_permits > 0
                || pool.retry_reservations > 0
                || now.saturating_sub(pool.last_used) < IDLE_TTL_MS
        });
    }

    fn pool_mut(&mut self, key: PoolKey, now: u64) -> Option<&mut PoolState> {
        if !self.pools.contains_key(&key) && self.pools.len() >= MAX_POOLS {
            return None;
        }
        let pool = self.pools.entry(key).or_insert_with(|| PoolState::new(now));
        pool.last_used = now;
        Some(pool)
    }
}
struct Runtime {
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
}

/// Owns both the model circuit permit and the global account inflight slot.
/// Dropping an unfinished probe never certifies the account as healthy.
pub(crate) struct DynamicAccountPermit {
    runtime: Arc<Runtime>,
    key: CircuitKey,
    pool_key: PoolKey,
    generation: u64,
    owner: u64,
    phase: &'static str,
    inflight_before: usize,
    completed: bool,
    // Kept private to prevent accounting from being split or counted twice.
    account_guard: Option<AccountInFlightGuard>,
}
impl DynamicAccountPermit {
    pub(crate) fn account_id(&self) -> &str {
        &self.key.account
    }
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
    pub(crate) fn phase(&self) -> &'static str {
        self.phase
    }
    pub(crate) fn inflight_before(&self) -> usize {
        self.inflight_before
    }

    /// Transfer only the global load guard into the existing response bridge.
    /// Keep this permit alive alongside that bridge to record semantic health.
    /// The guard must be transferred exactly once.
    pub(crate) fn take_inflight_guard(&mut self) -> AccountInFlightGuard {
        self.account_guard
            .take()
            .expect("dynamic account guard transferred once")
    }

    /// Record only an explicitly classified semantic capacity failure. The
    /// first failure in a generation opens the circuit; concurrent old failures
    /// cannot repeatedly extend or double the same failure wave's cooldown.
    pub(crate) fn record_overload(&mut self, retry_after: Option<Duration>) {
        if self.completed {
            return;
        }
        self.completed = true;
        let now = self.runtime.clock.millis();
        let retry_after_ms = retry_after
            .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        let mut should_record_route_overload = false;
        {
            let mut state = crate::lock_utils::lock_recover(&self.runtime.state, "dynamic_pool");
            let generation_matches = {
                let Some(circuit) = state.circuits.get_mut(&self.key) else {
                    return;
                };
                circuit.last_used = now;
                if circuit.generation != self.generation {
                    false
                } else {
                    circuit.backoff_level = circuit.backoff_level.saturating_add(1).min(3);
                    circuit.generation = circuit.generation.saturating_add(1);
                    let base = 30_000u64 << (circuit.backoff_level - 1);
                    let cooldown = jittered_cooldown(base, &self.key, circuit.generation)
                        .max(retry_after_ms);
                    circuit.phase = Phase::Open {
                        until: now.saturating_add(cooldown),
                    };
                    true
                }
            };
            if generation_matches {
                should_record_route_overload = true;
                let acct = state
                    .account_overloads
                    .entry(self.key.account.clone())
                    .or_default();
                acct.last_used = now;
                while let Some((ts, _)) = acct.recent_overloads.front() {
                    if now.saturating_sub(*ts) > ACCOUNT_OVERLOAD_WINDOW_MS {
                        acct.recent_overloads.pop_front();
                    } else {
                        break;
                    }
                }
                acct.recent_overloads
                    .push_back((now, self.key.model.clone()));
                let total_overloads = acct.recent_overloads.len();
                let distinct_models = acct
                    .recent_overloads
                    .iter()
                    .map(|(_, model)| model.as_str())
                    .collect::<HashSet<_>>()
                    .len();
                let was_account_probe = acct.probe_owner == Some(self.owner);
                if was_account_probe {
                    acct.probe_owner = None;
                }
                if distinct_models >= 2 || total_overloads >= 3 || was_account_probe {
                    acct.stable_successes = 0;
                    acct.quarantine_level = acct
                        .quarantine_level
                        .saturating_add(1)
                        .min(ACCOUNT_OVERLOAD_COOLDOWN_LADDER_MS.len() as u32);
                    let base =
                        ACCOUNT_OVERLOAD_COOLDOWN_LADDER_MS[(acct.quarantine_level - 1) as usize];
                    let cooldown = jittered_cooldown(base, &self.key, acct.quarantine_level as u64)
                        .max(retry_after_ms);
                    acct.quarantine_until = now.saturating_add(cooldown);
                    log::warn!(
                        "event=gateway_dynamic_account_quarantined account_id={} model={} level={} cooldown_ms={} recent_overloads={} distinct_models={}",
                        self.key.account,
                        self.key.model,
                        acct.quarantine_level,
                        cooldown,
                        total_overloads,
                        distinct_models
                    );
                }
            } else if let Some(acct) = state.account_overloads.get_mut(&self.key.account) {
                if acct.probe_owner == Some(self.owner) {
                    acct.probe_owner = None;
                }
            }
        }
        if should_record_route_overload {
            super::route_quality::record_route_overload(&self.key.account);
        }
    }

    /// Requires complete upstream semantic success. HTTP 200, a first token,
    /// and a client disconnect are deliberately not sufficient.
    pub(crate) fn record_success(&mut self) {
        if self.completed {
            return;
        }
        self.completed = true;
        let now = self.runtime.clock.millis();
        let mut state = crate::lock_utils::lock_recover(&self.runtime.state, "dynamic_pool");
        let generation_matches = {
            let Some(circuit) = state.circuits.get_mut(&self.key) else {
                return;
            };
            circuit.last_used = now;
            if circuit.generation != self.generation {
                false
            } else {
                match circuit.phase {
                    Phase::HalfOpen { owner } if owner == self.owner => {
                        circuit.phase = Phase::Recovering {
                            since: now,
                            successes: 0,
                        };
                    }
                    Phase::Recovering { since, successes } => {
                        circuit.phase = Phase::Recovering {
                            since,
                            successes: successes.saturating_add(1),
                        };
                    }
                    Phase::Healthy { since, successes } => {
                        circuit.phase = Phase::Healthy {
                            since,
                            successes: successes.saturating_add(1),
                        };
                    }
                    _ => {}
                }
                circuit.promote_stable_recovery(now);
                true
            }
        };
        if generation_matches {
            if let Some(acct) = state.account_overloads.get_mut(&self.key.account) {
                acct.last_used = now;
                if acct.probe_owner == Some(self.owner) {
                    acct.probe_owner = None;
                    acct.quarantine_until = 0;
                    acct.recent_overloads.clear();
                    acct.stable_successes = acct.stable_successes.saturating_add(1);
                } else if acct.quarantine_level > 0 {
                    acct.stable_successes = acct.stable_successes.saturating_add(1);
                }
                if acct.stable_successes >= ACCOUNT_OVERLOAD_RECOVERY_SUCCESSES {
                    acct.quarantine_level = 0;
                    acct.quarantine_until = 0;
                    acct.stable_successes = 0;
                    acct.recent_overloads.clear();
                }
            }
        } else if let Some(acct) = state.account_overloads.get_mut(&self.key.account) {
            if acct.probe_owner == Some(self.owner) {
                acct.probe_owner = None;
            }
        }
    }
}
impl Drop for DynamicAccountPermit {
    fn drop(&mut self) {
        let now = self.runtime.clock.millis();
        let mut state = crate::lock_utils::lock_recover(&self.runtime.state, "dynamic_pool");
        if let Some(circuit) = state.circuits.get_mut(&self.key) {
            circuit.last_used = now;
            circuit.inflight = circuit.inflight.saturating_sub(1);
            if circuit.generation == self.generation
                && matches!(circuit.phase, Phase::HalfOpen { owner } if owner == self.owner)
            {
                circuit.phase = Phase::Open { until: now };
            }
        }
        if !self.completed {
            if let Some(acct) = state.account_overloads.get_mut(&self.key.account) {
                if acct.probe_owner == Some(self.owner) {
                    acct.probe_owner = None;
                    acct.quarantine_until = now;
                    acct.last_used = now;
                }
            }
        }
        if let Some(pool) = state.pools.get_mut(&self.pool_key) {
            pool.active_permits = pool.active_permits.saturating_sub(1);
            pool.last_used = now;
        }
        // The state lock is released before Rust drops the account guard.
    }
}

/// The caller supplies a freshly authorized, model/plan/quota filtered list.
/// No account is invented here. A first attempt can probe with non-portable
/// context on its original account; a fallback must obey replay safety.
pub(crate) fn select_and_reserve(
    pool: &str,
    model: &str,
    eligible_accounts: &[String],
    excluded_accounts: &[String],
    account_limit: usize,
    allow_probe: bool,
) -> Option<DynamicAccountPermit> {
    runtime().select(
        pool,
        model,
        eligible_accounts,
        excluded_accounts,
        account_limit,
        allow_probe,
    )
}

/// Select from an already ranked candidate list. Circuit health still wins so
/// recovery probes are not starved, but equal-health candidates follow the
/// caller's ordering instead of being reshuffled by global in-flight load.
pub(crate) fn select_and_reserve_ranked(
    pool: &str,
    model: &str,
    eligible_accounts: &[String],
    excluded_accounts: &[String],
    account_limit: usize,
    allow_probe: bool,
) -> Option<DynamicAccountPermit> {
    runtime().select_ranked(
        pool,
        model,
        eligible_accounts,
        excluded_accounts,
        account_limit,
        allow_probe,
    )
}

/// Preserve normal session affinity while enforcing the same circuit and cap.
pub(crate) fn reserve_account(
    pool: &str,
    model: &str,
    account_id: &str,
    account_limit: usize,
    allow_probe: bool,
) -> Option<DynamicAccountPermit> {
    select_and_reserve(
        pool,
        model,
        &[account_id.to_owned()],
        &[],
        account_limit,
        allow_probe,
    )
}

impl Runtime {
    fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            clock,
        }
    }

    fn select(
        self: &Arc<Self>,
        pool: &str,
        model: &str,
        eligible_accounts: &[String],
        excluded_accounts: &[String],
        account_limit: usize,
        allow_probe: bool,
    ) -> Option<DynamicAccountPermit> {
        self.select_with_order(
            pool,
            model,
            eligible_accounts,
            excluded_accounts,
            account_limit,
            allow_probe,
            false,
        )
    }

    fn select_ranked(
        self: &Arc<Self>,
        pool: &str,
        model: &str,
        eligible_accounts: &[String],
        excluded_accounts: &[String],
        account_limit: usize,
        allow_probe: bool,
    ) -> Option<DynamicAccountPermit> {
        self.select_with_order(
            pool,
            model,
            eligible_accounts,
            excluded_accounts,
            account_limit,
            allow_probe,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn select_with_order(
        self: &Arc<Self>,
        pool: &str,
        model: &str,
        eligible_accounts: &[String],
        excluded_accounts: &[String],
        account_limit: usize,
        allow_probe: bool,
        prefer_input_order: bool,
    ) -> Option<DynamicAccountPermit> {
        let now = self.clock.millis();
        let mut state = crate::lock_utils::lock_recover(&self.state, "dynamic_pool");
        state.maintain(now);
        let pool_key = PoolKey::new(pool, model);
        state.pool_mut(pool_key.clone(), now)?;
        let exclusions = excluded_accounts
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let mut unique = HashSet::new();
        let mut eligible = Vec::new();
        for (rank, account) in eligible_accounts.iter().enumerate() {
            if exclusions.contains(account.as_str()) || !unique.insert(account.as_str()) {
                continue;
            }
            let mut account_probe_priority = 1u8;
            if let Some(acct_state) = state.account_overloads.get(account.as_str()) {
                if now < acct_state.quarantine_until || acct_state.probe_owner.is_some() {
                    continue;
                }
                if acct_state.quarantine_level > 0 && acct_state.quarantine_until > 0 {
                    if !allow_probe {
                        continue;
                    }
                    account_probe_priority = 0;
                }
            }
            let key = CircuitKey {
                account: account.clone(),
                model: model.to_owned(),
            };
            if !state.circuits.contains_key(&key) && state.circuits.len() >= MAX_CIRCUITS {
                continue;
            }
            let circuit = state
                .circuits
                .entry(key)
                .or_insert_with(|| Circuit::new(now));
            circuit.last_used = now;
            circuit.promote_stable_recovery(now);
            let model_probe_priority = match circuit.phase {
                // Expired probes get a separate priority lane. Selecting only
                // healthy accounts would otherwise starve recovery indefinitely.
                Phase::Open { until } if allow_probe && now >= until => 0,
                Phase::Healthy { .. } => 1,
                Phase::Recovering { .. } if circuit.inflight < recovery_limit() => 1,
                _ => continue,
            };
            let probe_priority = account_probe_priority.min(model_probe_priority);
            eligible.push((account.clone(), probe_priority, rank));
        }
        let pool_state = state.pools.get_mut(&pool_key).expect("reserved pool state");
        let (guard, inflight_before) = select_and_acquire_account_inflight(|counts| {
            eligible
                .iter()
                .filter(|(account, _, _)| {
                    account_limit == 0 || counts.get(account).copied().unwrap_or(0) < account_limit
                })
                .min_by_key(|(account, probe_priority, rank)| {
                    (
                        *probe_priority,
                        if prefer_input_order { *rank } else { 0 },
                        counts.get(account).copied().unwrap_or(0),
                        pool_state
                            .last_selected
                            .as_ref()
                            .is_some_and(|last| account <= last),
                        account.as_str(),
                    )
                })
                .map(|(account, _, _)| account.clone())
        })?;
        // The selected ID is carried by the guard; avoid another load read.
        let account = guard.account_id().to_owned();
        pool_state.last_selected = Some(account.clone());
        pool_state.active_permits += 1;
        state.next_owner = state.next_owner.wrapping_add(1);
        let owner = state.next_owner;
        if let Some(acct_state) = state.account_overloads.get_mut(account.as_str()) {
            if acct_state.quarantine_level > 0
                && acct_state.quarantine_until > 0
                && now >= acct_state.quarantine_until
                && acct_state.probe_owner.is_none()
            {
                acct_state.probe_owner = Some(owner);
                acct_state.last_used = now;
            }
        }
        let key = CircuitKey {
            account,
            model: model.to_owned(),
        };
        let circuit = state
            .circuits
            .get_mut(&key)
            .expect("selected eligible circuit");
        if matches!(circuit.phase, Phase::Open { .. }) {
            circuit.phase = Phase::HalfOpen { owner };
        }
        circuit.inflight += 1;
        Some(DynamicAccountPermit {
            runtime: self.clone(),
            key,
            pool_key,
            generation: circuit.generation,
            owner,
            phase: circuit.phase.name(),
            inflight_before,
            completed: false,
            account_guard: Some(guard),
        })
    }

    fn credit_first(&self, pool: &str, model: &str) {
        let now = self.clock.millis();
        let mut state = crate::lock_utils::lock_recover(&self.state, "dynamic_pool");
        state.maintain(now);
        let Some(bucket) = state.pool_mut(PoolKey::new(pool, model), now) else {
            return;
        };
        bucket.retry_units = bucket.retry_units.saturating_add(1).min(BUCKET_CAPACITY);
    }

    fn reserve_retry(self: &Arc<Self>, pool: &str, model: &str) -> Option<RetryReservation> {
        let key = PoolKey::new(pool, model);
        let now = self.clock.millis();
        let mut state = crate::lock_utils::lock_recover(&self.state, "dynamic_pool");
        state.maintain(now);
        let bucket = state.pool_mut(key.clone(), now)?;
        if bucket.retry_units < RETRY_COST {
            return None;
        }
        bucket.retry_units -= RETRY_COST;
        bucket.retry_reservations += 1;
        Some(RetryReservation {
            runtime: self.clone(),
            key,
            committed: false,
        })
    }
}

fn jittered_cooldown(base: u64, key: &CircuitKey, generation: u64) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    generation.hash(&mut hasher);
    base.saturating_mul(8_000 + hasher.finish() % 4_001) / 10_000
}

impl Runtime {
    fn is_account_quarantined(&self, account_id: &str) -> bool {
        let now = self.clock.millis();
        let state = crate::lock_utils::lock_recover(&self.state, "dynamic_pool");
        state.account_overloads.get(account_id).is_some_and(|acct| {
            now < acct.quarantine_until || acct.probe_owner.is_some() || acct.quarantine_level > 0
        })
    }

    fn is_account_model_in_cooldown(&self, account_id: &str, model: &str) -> bool {
        let now = self.clock.millis();
        let state = crate::lock_utils::lock_recover(&self.state, "dynamic_pool");
        if state
            .account_overloads
            .get(account_id)
            .is_some_and(|acct| now < acct.quarantine_until || acct.probe_owner.is_some())
        {
            return true;
        }
        let key = CircuitKey {
            account: account_id.to_owned(),
            model: model.to_owned(),
        };
        state.circuits.get(&key).is_some_and(|circuit| {
            matches!(circuit.phase, Phase::Open { until } if now < until)
                || matches!(circuit.phase, Phase::HalfOpen { .. })
        })
    }
}

pub(crate) fn is_account_quarantined(account_id: &str) -> bool {
    runtime().is_account_quarantined(account_id)
}

pub(crate) fn is_account_model_in_cooldown(account_id: &str, model: &str) -> bool {
    runtime().is_account_model_in_cooldown(account_id, model)
}

/// Call exactly once, immediately before the first generation POST is sent.
/// Retried POSTs and non-generation credential refreshes must not replenish it.
pub(crate) fn record_first_generation(pool: &str, model: &str) {
    runtime().credit_first(pool, model);
}

/// Shared by every Key in the same authorized pool and effective model.
pub(crate) fn reserve_retry(pool: &str, model: &str) -> Option<RetryReservation> {
    runtime().reserve_retry(pool, model)
}

/// Refunds a committed retry token when transport failed during TCP/proxy
/// connection setup (`is_connect()`) before any HTTP request bytes could
/// reach the upstream generation server.
pub(crate) fn refund_unconnected_retry(pool: &str, model: &str) {
    let runtime = runtime();
    let now = runtime.clock.millis();
    let mut state = crate::lock_utils::lock_recover(&runtime.state, "dynamic_pool");
    if let Some(bucket) = state.pools.get_mut(&PoolKey::new(pool, model)) {
        bucket.last_used = now;
        bucket.retry_units = bucket
            .retry_units
            .saturating_add(RETRY_COST)
            .min(BUCKET_CAPACITY);
    }
}

/// Advisory only: the transport must still reserve atomically before sending.
pub(crate) fn retry_available(pool: &str, model: &str) -> bool {
    let runtime = runtime();
    let state = crate::lock_utils::lock_recover(&runtime.state, "dynamic_pool");
    state
        .pools
        .get(&PoolKey::new(pool, model))
        .map(|bucket| bucket.retry_units >= RETRY_COST)
        .unwrap_or(state.pools.len() < MAX_POOLS)
}

pub(crate) struct RetryReservation {
    runtime: Arc<Runtime>,
    key: PoolKey,
    committed: bool,
}
impl RetryReservation {
    /// Commit immediately before an extra generation POST. Committed tokens
    /// are never refunded, even when the send fails before receiving headers.
    pub(crate) fn commit(&mut self) {
        if self.committed {
            return;
        }
        let mut state = crate::lock_utils::lock_recover(&self.runtime.state, "dynamic_pool");
        if let Some(bucket) = state.pools.get_mut(&self.key) {
            bucket.retry_reservations = bucket.retry_reservations.saturating_sub(1);
            bucket.last_used = self.runtime.clock.millis();
        }
        self.committed = true;
    }
}
impl Drop for RetryReservation {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut state = crate::lock_utils::lock_recover(&self.runtime.state, "dynamic_pool");
        if let Some(bucket) = state.pools.get_mut(&self.key) {
            bucket.retry_reservations = bucket.retry_reservations.saturating_sub(1);
            bucket.last_used = self.runtime.clock.millis();
            bucket.retry_units = bucket
                .retry_units
                .saturating_add(RETRY_COST)
                .min(BUCKET_CAPACITY);
        }
    }
}

#[cfg(test)]
#[path = "tests/dynamic_pool_tests.rs"]
mod tests;
