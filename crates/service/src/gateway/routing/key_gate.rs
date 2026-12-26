use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use codexmanager_core::storage::now_ts;

const KEY_GATE_TTL_SECS: i64 = 30 * 60;
const KEY_GATE_CLEANUP_INTERVAL_SECS: i64 = 60;

struct KeyGateEntry {
    lock: Arc<KeyGateLock>,
    last_seen_at: i64,
}

#[derive(Default)]
struct KeyGateTable {
    entries: HashMap<String, KeyGateEntry>,
    last_cleanup_at: i64,
}

static KEY_GATES: OnceLock<Mutex<KeyGateTable>> = OnceLock::new();

#[derive(Default)]
struct KeyGateState {
    active: usize,
    next_ticket: u64,
    waiters: VecDeque<u64>,
}

struct KeyGateLock {
    state: Mutex<KeyGateState>,
    available: Condvar,
    available_async: tokio::sync::Notify,
}

impl KeyGateLock {
    fn new() -> Self {
        Self {
            state: Mutex::new(KeyGateState::default()),
            available: Condvar::new(),
            available_async: tokio::sync::Notify::new(),
        }
    }
}

fn notify_waiters(lock: &KeyGateLock) {
    lock.available.notify_all();
    lock.available_async.notify_waiters();
}

pub(crate) struct KeyConcurrencyGuard {
    lock: Arc<KeyGateLock>,
}

impl Drop for KeyConcurrencyGuard {
    fn drop(&mut self) {
        let mut state = match self.lock.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.active = state.active.saturating_sub(1);
        let has_waiters = !state.waiters.is_empty();
        drop(state);
        if has_waiters {
            notify_waiters(&self.lock);
        }
    }
}

struct AsyncWaiterTicketGuard<'a> {
    lock: &'a KeyGateLock,
    ticket: u64,
    armed: bool,
}

impl<'a> AsyncWaiterTicketGuard<'a> {
    fn new(lock: &'a KeyGateLock, ticket: u64) -> Self {
        Self {
            lock,
            ticket,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AsyncWaiterTicketGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = match self.lock.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(pos) = state.waiters.iter().position(|queued| *queued == self.ticket) {
            state.waiters.remove(pos);
        }
        let has_waiters = !state.waiters.is_empty();
        drop(state);
        if has_waiters {
            notify_waiters(self.lock);
        }
    }
}

pub(crate) fn key_inflight_count(key_id: &str) -> usize {
    let trimmed = key_id.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let Some(table) = KEY_GATES.get() else {
        return 0;
    };
    let lock = {
        let table = crate::lock_utils::lock_recover(table, "key_gates");
        table.entries.get(trimmed).map(|entry| entry.lock.clone())
    };
    let Some(lock) = lock else {
        return 0;
    };
    let state = match lock.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    state.active
}

pub(crate) fn key_inflight_snapshot() -> Vec<(String, usize)> {
    let Some(table) = KEY_GATES.get() else {
        return Vec::new();
    };
    let entries: Vec<(String, Arc<KeyGateLock>)> = {
        let table = crate::lock_utils::lock_recover(table, "key_gates");
        table
            .entries
            .iter()
            .map(|(k, entry)| (k.clone(), entry.lock.clone()))
            .collect()
    };
    let mut snapshot = Vec::new();
    for (key_id, lock) in entries {
        let state = match lock.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.active > 0 {
            snapshot.push((key_id, state.active));
        }
    }
    snapshot.sort_by(|a, b| a.0.cmp(&b.0));
    snapshot
}

fn key_gate(key_id: &str) -> Arc<KeyGateLock> {
    let table = KEY_GATES.get_or_init(|| Mutex::new(KeyGateTable::default()));
    let mut table = crate::lock_utils::lock_recover(table, "key_gates");
    let now = now_ts();
    if table.last_cleanup_at == 0
        || now.saturating_sub(table.last_cleanup_at) >= KEY_GATE_CLEANUP_INTERVAL_SECS
    {
        table.last_cleanup_at = now;
        table.entries.retain(|_, entry| {
            now.saturating_sub(entry.last_seen_at) <= KEY_GATE_TTL_SECS
                || Arc::strong_count(&entry.lock) > 1
        });
    }
    let entry = table
        .entries
        .entry(key_id.trim().to_string())
        .or_insert_with(|| KeyGateEntry {
            lock: Arc::new(KeyGateLock::new()),
            last_seen_at: now,
        });
    entry.last_seen_at = now;
    entry.lock.clone()
}

/// Acquire one key-level concurrency slot in strict FIFO order.
///
/// Allows up to `max_active` concurrent requests per API key regardless of
/// parent/subagent role. A `max_active` of `0` disables enforcement while still
/// tracking active in-flight concurrency for live metrics. When bounded and all
/// slots are occupied or waiters are already queued, arrivals enqueue a ticket
/// and wait in FIFO order to prevent barging and starvation.
pub(crate) fn acquire_key_concurrency(
    key_id: &str,
    max_active: usize,
    timeout: Duration,
) -> Option<KeyConcurrencyGuard> {
    if key_id.trim().is_empty() {
        return None;
    }
    let lock = key_gate(key_id);
    let mut state = match lock.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    // Unlimited mode (0) never blocks or rejects, while still tracking active turns.
    if max_active == 0 {
        state.active += 1;
        drop(state);
        return Some(KeyConcurrencyGuard { lock });
    }
    // Fast path only when no waiters are queued (prevents barging ahead of FIFO waiters).
    if state.waiters.is_empty() && state.active < max_active {
        state.active += 1;
        drop(state);
        return Some(KeyConcurrencyGuard { lock });
    }
    let ticket = state.next_ticket;
    state.next_ticket = state.next_ticket.wrapping_add(1);
    state.waiters.push_back(ticket);
    let deadline = Instant::now() + timeout;

    loop {
        if state.waiters.front() == Some(&ticket) && state.active < max_active {
            state.waiters.pop_front();
            state.active += 1;
            let wake_more = state.active < max_active && !state.waiters.is_empty();
            drop(state);
            if wake_more {
                notify_waiters(&lock);
            }
            return Some(KeyConcurrencyGuard { lock });
        }
        let now = Instant::now();
        if now >= deadline {
            if let Some(pos) = state.waiters.iter().position(|queued| *queued == ticket) {
                state.waiters.remove(pos);
            }
            let wake_more = state.active < max_active && !state.waiters.is_empty();
            drop(state);
            if wake_more {
                notify_waiters(&lock);
            }
            return None;
        }
        let remaining = deadline.saturating_duration_since(now);
        state = match lock.available.wait_timeout(state, remaining) {
            Ok((guard, _)) => guard,
            Err(poisoned) => poisoned.into_inner().0,
        };
    }
}

/// Async counterpart to `acquire_key_concurrency` for Tokio tasks (e.g. Responses WebSocket turns).
/// Shares the exact same `KeyGateState` and strict FIFO waiter queue without blocking Tokio worker threads.
pub(crate) async fn acquire_key_concurrency_async(
    key_id: &str,
    max_active: usize,
    timeout: Duration,
) -> Option<KeyConcurrencyGuard> {
    if key_id.trim().is_empty() {
        return None;
    }
    let lock = key_gate(key_id);
    let ticket = {
        let mut state = match lock.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if max_active == 0 || (state.waiters.is_empty() && state.active < max_active) {
            state.active += 1;
            drop(state);
            return Some(KeyConcurrencyGuard { lock });
        }
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        state.waiters.push_back(ticket);
        ticket
    };

    let mut ticket_guard = AsyncWaiterTicketGuard::new(&lock, ticket);
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let notified = lock.available_async.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        {
            let mut state = match lock.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if state.waiters.front() == Some(&ticket) && state.active < max_active {
                state.waiters.pop_front();
                state.active += 1;
                ticket_guard.disarm();
                let wake_more = state.active < max_active && !state.waiters.is_empty();
                drop(state);
                if wake_more {
                    notify_waiters(&lock);
                }
                return Some(KeyConcurrencyGuard {
                    lock: Arc::clone(&lock),
                });
            }
        }

        if tokio::time::Instant::now() >= deadline {
            return None;
        }

        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    fn wait_for_queued_count(key_id: &str, expected: usize) {
        let lock = key_gate(key_id);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let len = lock.state.lock().unwrap().waiters.len();
            if len == expected {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "timed out waiting for {expected} queued waiters on {key_id}, saw {}",
            lock.state.lock().unwrap().waiters.len()
        );
    }

    #[test]
    fn single_slot_is_exclusive_per_key() {
        let first = acquire_key_concurrency("key-single-a", 1, Duration::from_millis(50))
            .expect("first slot");
        assert!(acquire_key_concurrency("key-single-a", 1, Duration::from_millis(10)).is_none());
        drop(first);
        assert!(acquire_key_concurrency("key-single-a", 1, Duration::from_millis(10)).is_some());
    }

    #[test]
    fn multi_slot_allows_configured_parallelism_for_any_request() {
        let g1 = acquire_key_concurrency("key-multi-3", 3, Duration::from_millis(50))
            .expect("slot 1");
        let g2 = acquire_key_concurrency("key-multi-3", 3, Duration::from_millis(50))
            .expect("slot 2");
        let g3 = acquire_key_concurrency("key-multi-3", 3, Duration::from_millis(50))
            .expect("slot 3");
        assert!(
            acquire_key_concurrency("key-multi-3", 3, Duration::from_millis(20)).is_none(),
            "4th concurrent request must wait when max_active=3"
        );
        drop(g2);
        let g4 = acquire_key_concurrency("key-multi-3", 3, Duration::from_millis(50))
            .expect("slot 4 after release");
        drop(g1);
        drop(g3);
        drop(g4);
    }

    #[test]
    fn waiters_acquire_in_strict_fifo_order_without_barging() {
        let key = "key-fifo-strict";
        let initial = acquire_key_concurrency(key, 1, Duration::from_millis(50))
            .expect("initial slot");
        let (order_tx, order_rx) = mpsc::channel();
        let (a_release_tx, a_release_rx) = mpsc::channel();

        let tx_a = order_tx.clone();
        let handle_a = thread::spawn(move || {
            let guard = acquire_key_concurrency(key, 1, Duration::from_secs(2))
                .expect("waiter A should acquire");
            tx_a.send("A").unwrap();
            a_release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(guard);
        });
        wait_for_queued_count(key, 1);

        let tx_b = order_tx.clone();
        let handle_b = thread::spawn(move || {
            let guard = acquire_key_concurrency(key, 1, Duration::from_secs(2))
                .expect("waiter B should acquire");
            tx_b.send("B").unwrap();
            thread::sleep(Duration::from_millis(15));
            drop(guard);
        });
        wait_for_queued_count(key, 2);

        // Release initial slot; A must wake first while B remains queued.
        drop(initial);
        assert_eq!(order_rx.recv_timeout(Duration::from_secs(2)).unwrap(), "A");
        wait_for_queued_count(key, 1);

        // Spawn late contender C while A holds the slot and B is waiting; C must queue behind B.
        let tx_c = order_tx;
        let handle_c = thread::spawn(move || {
            let guard = acquire_key_concurrency(key, 1, Duration::from_secs(2))
                .expect("contender C should acquire");
            tx_c.send("C").unwrap();
            drop(guard);
        });
        wait_for_queued_count(key, 2);

        // Release A; B must acquire before C (no barging).
        a_release_tx.send(()).unwrap();
        assert_eq!(order_rx.recv_timeout(Duration::from_secs(2)).unwrap(), "B");
        assert_eq!(order_rx.recv_timeout(Duration::from_secs(2)).unwrap(), "C");

        handle_a.join().unwrap();
        handle_b.join().unwrap();
        handle_c.join().unwrap();
    }

    #[test]
    fn timed_out_front_waiter_promotes_next_waiter() {
        let key = "key-timeout-promote";
        let initial = acquire_key_concurrency(key, 1, Duration::from_millis(50))
            .expect("initial slot");
        let (a_tx, a_rx) = mpsc::channel();
        let (b_tx, b_rx) = mpsc::channel();

        let handle_a = thread::spawn(move || {
            let acquired = acquire_key_concurrency(key, 1, Duration::from_millis(30)).is_some();
            a_tx.send(acquired).unwrap();
        });
        wait_for_queued_count(key, 1);

        let handle_b = thread::spawn(move || {
            let guard = acquire_key_concurrency(key, 1, Duration::from_secs(2));
            b_tx.send(guard.is_some()).unwrap();
            drop(guard);
        });
        wait_for_queued_count(key, 2);

        // Wait for front waiter A to time out and drop out of queue.
        assert!(!a_rx.recv_timeout(Duration::from_secs(1)).unwrap());
        wait_for_queued_count(key, 1);

        // Now release initial slot; B is promoted to front and must acquire immediately.
        drop(initial);
        assert!(b_rx.recv_timeout(Duration::from_secs(1)).unwrap());

        handle_a.join().unwrap();
        handle_b.join().unwrap();
    }

    #[test]
    fn unlimited_zero_max_active_never_blocks_and_tracks_active_count() {
        let key = "key-unlimited-zero";
        assert_eq!(key_inflight_count(key), 0);
        let g1 = acquire_key_concurrency(key, 0, Duration::from_millis(10)).expect("slot 1");
        let g2 = acquire_key_concurrency(key, 0, Duration::from_millis(10)).expect("slot 2");
        let g3 = acquire_key_concurrency(key, 0, Duration::from_millis(10)).expect("slot 3");
        assert_eq!(key_inflight_count(key), 3);
        assert!(key_inflight_snapshot()
            .into_iter()
            .any(|(id, count)| id == key && count == 3));
        drop(g2);
        assert_eq!(key_inflight_count(key), 2);
        drop(g1);
        drop(g3);
        assert_eq!(key_inflight_count(key), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_acquire_respects_fifo_and_cancellation_cleans_up_waiter_ticket() {
        let key = "key-async-fifo-cancel";
        let initial = acquire_key_concurrency_async(key, 1, Duration::from_millis(50))
            .await
            .expect("initial async slot");
        assert_eq!(key_inflight_count(key), 1);

        let waiter_a = tokio::spawn(async move {
            acquire_key_concurrency_async(key, 1, Duration::from_secs(5)).await
        });
        wait_for_queued_count(key, 1);

        let waiter_b = tokio::spawn(async move {
            acquire_key_concurrency_async(key, 1, Duration::from_secs(5)).await
        });
        wait_for_queued_count(key, 2);

        // Cancel front waiter A while queued; its Drop guard must remove its ticket.
        waiter_a.abort();
        let _ = waiter_a.await;
        wait_for_queued_count(key, 1);

        // Releasing initial must promote waiter B cleanly.
        drop(initial);
        let guard_b = tokio::time::timeout(Duration::from_secs(2), waiter_b)
            .await
            .expect("waiter B timeout")
            .expect("waiter B join")
            .expect("waiter B acquired");
        assert_eq!(key_inflight_count(key), 1);
        drop(guard_b);
        assert_eq!(key_inflight_count(key), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mixed_sync_and_async_waiters_share_key_concurrency_slots() {
        let key = "key-mixed-sync-async";
        let initial = acquire_key_concurrency(key, 1, Duration::from_millis(50))
            .expect("sync initial slot");
        let async_waiter = tokio::spawn(async move {
            let guard = acquire_key_concurrency_async(key, 1, Duration::from_secs(2))
                .await
                .expect("async waiter should acquire");
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(guard);
        });
        wait_for_queued_count(key, 1);

        let sync_waiter = thread::spawn(move || {
            acquire_key_concurrency(key, 1, Duration::from_secs(2))
                .expect("sync waiter behind async should acquire")
        });
        wait_for_queued_count(key, 2);

        drop(initial);
        async_waiter.await.expect("async waiter completes");
        let sync_guard = sync_waiter.join().expect("sync waiter completes");
        assert_eq!(key_inflight_count(key), 1);
        drop(sync_guard);
        assert_eq!(key_inflight_count(key), 0);
    }
}
