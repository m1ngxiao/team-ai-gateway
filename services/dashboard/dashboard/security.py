"""Dashboard-only sessions and login throttling."""

import hashlib
import hmac
import secrets
import sqlite3
import threading
import time
from collections import OrderedDict, deque
from contextlib import closing, contextmanager
from pathlib import Path


PERSISTENT_COOKIE_AGE = 400 * 24 * 3600


def password_hash(password: str, salt: str) -> str:
    return hashlib.scrypt(
        password.encode("utf-8"), salt=bytes.fromhex(salt), n=32768, r=8, p=1,
        maxmem=64 * 1024 * 1024, dklen=32,
    ).hex()


class PersistentSessions:
    """Store opaque token digests in a separate private database with no session deadline."""

    def __init__(self, path: Path, username: str, salt: str, digest: str):
        self.path = path
        self.generation = hashlib.sha256(f"{username}\0{salt}\0{digest}".encode()).hexdigest()
        with self.connection() as db:
            db.execute("""
                CREATE TABLE IF NOT EXISTS sessions (
                    token_hash TEXT PRIMARY KEY,
                    generation TEXT NOT NULL,
                    scope TEXT NOT NULL,
                    csrf TEXT NOT NULL
                )
            """)
            db.execute("DELETE FROM sessions WHERE generation <> ?", (self.generation,))

    @contextmanager
    def connection(self):
        with closing(sqlite3.connect(self.path, timeout=2)) as db, db:
            yield db

    def issue(self, key: str, csrf: str, scope: str) -> None:
        with self.connection() as db:
            db.execute("INSERT INTO sessions (token_hash, generation, scope, csrf) VALUES (?, ?, ?, ?)",
                       (key, self.generation, scope, csrf))

    def lookup(self, key: str, scope: str) -> str | None:
        with self.connection() as db:
            row = db.execute("SELECT csrf FROM sessions WHERE token_hash = ? AND generation = ? AND scope = ?",
                             (key, self.generation, scope)).fetchone()
        return row[0] if row else None

    def revoke(self, key: str) -> None:
        with self.connection() as db:
            db.execute("DELETE FROM sessions WHERE token_hash = ? AND generation = ?", (key, self.generation))


class Authentication:
    def __init__(self, username: str, salt: str, digest: str, ttl: int = 8 * 3600,
                 session_path: Path | None = None):
        self.username, self.salt, self.digest, self.ttl = username, salt, digest, ttl
        self.store = PersistentSessions(session_path, username, salt, digest) if session_path is not None else None
        self.sessions: OrderedDict[str, tuple[float, str, str]] = OrderedDict()
        self.attempts: OrderedDict[str, deque[float]] = OrderedDict()
        self.global_attempts: deque[float] = deque()
        self.lock = threading.Lock()

    def allow_attempt(self, address: str) -> bool:
        now = time.monotonic()
        with self.lock:
            while self.global_attempts and self.global_attempts[0] < now - 60:
                self.global_attempts.popleft()
            if address not in self.attempts:
                if len(self.attempts) >= 2048:
                    self.attempts.popitem(last=False)
                self.attempts[address] = deque()
            bucket = self.attempts[address]
            while bucket and bucket[0] < now - 60:
                bucket.popleft()
            if len(bucket) >= 10 or len(self.global_attempts) >= 60:
                return False
            bucket.append(now)
            self.global_attempts.append(now)
            return True

    def verify(self, username: str, password: str) -> bool:
        # Always hash, including a wrong username, to avoid a username timing oracle.
        digest = password_hash(password, self.salt)
        return hmac.compare_digest(digest, self.digest) & hmac.compare_digest(
            username.encode(), self.username.encode()
        )

    @property
    def cookie_max_age(self) -> int:
        return PERSISTENT_COOKIE_AGE if self.store is not None else self.ttl

    def issue(self, scope: str = "") -> tuple[str, str]:
        token, csrf = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
        key = hashlib.sha256(token.encode()).hexdigest()
        if self.store is not None:
            self.store.issue(key, csrf, scope)
            return token, csrf
        with self.lock:
            now = time.monotonic()
            self.sessions = OrderedDict(
                (key, value) for key, value in self.sessions.items() if value[0] > now
            )
            if len(self.sessions) >= 1024:
                self.sessions.popitem(last=False)
            self.sessions[key] = (now + self.ttl, csrf, scope)
        return token, csrf

    def lookup(self, token: str | None, scope: str = "") -> str | None:
        if not token or len(token) > 128:
            return None
        key = hashlib.sha256(token.encode()).hexdigest()
        if self.store is not None:
            return self.store.lookup(key, scope)
        with self.lock:
            item = self.sessions.get(key)
            if not item:
                return None
            if item[0] <= time.monotonic():
                self.sessions.pop(key, None)
                return None
            return item[1] if item[2] == scope else None

    def revoke(self, token: str | None) -> None:
        if not token:
            return
        key = hashlib.sha256(token.encode()).hexdigest()
        if self.store is not None:
            self.store.revoke(key)
        else:
            with self.lock:
                self.sessions.pop(key, None)
