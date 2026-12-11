-- 143_quota_policy_and_key_weekly_limits.sql
-- Per-key rolling weekly USD budget override (NULL = inherit global default,
-- 0 = unlimited weekly quota, >0 = custom weekly limit in cents) and
-- credential-free numeric gateway policy mirror for read-only collectors.

ALTER TABLE key_quota_state ADD COLUMN weekly_limit_cents INTEGER;

CREATE TABLE IF NOT EXISTS gateway_public_policy (
  singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
  key_weekly_limit_cents INTEGER NOT NULL,
  key_max_concurrency INTEGER NOT NULL,
  account_max_inflight INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
