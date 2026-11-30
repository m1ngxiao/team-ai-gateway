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
}

impl KeyGateLock {
    fn new() -> Self {
        Self {
            state: Mutex::new(KeyGateState::default()),
            available: Condvar::new(),
        }
    }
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
            self.lock.available.notify_all();
        }
    }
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
/// parent/subagent role. When all slots are occupied or waiters are already
/// queued, arrivals enqueue a ticket and wait in FIFO order to prevent
/// barging and starvation.
pub(crate) fn acquire_key_concurrency(
    key_id: &str,
    max_active: usize,
    timeout: Duration,
) -> Option<KeyConcurrencyGuard> {
    if key_id.trim().is_empty() {
        return None;
    }
    let max_active = max_active.max(1);
    let lock = key_gate(key_id);
    let mut state = match lock.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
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
                lock.available.notify_all();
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
                lock.available.notify_all();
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
}
