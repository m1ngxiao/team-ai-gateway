import asyncio
import hashlib
import hmac
import http.client
import json
import logging
import os
import re
import threading
import time
from pathlib import Path
from urllib import request as urlrequest
from urllib.parse import quote, urlsplit

from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse, RedirectResponse, Response
from pydantic import ValidationError
from starlette.concurrency import run_in_threadpool
from starlette.middleware.gzip import GZipMiddleware

from .models import Snapshot
from .security import Authentication

LOG = logging.getLogger("dashboard")
STATIC = Path(__file__).with_name("static")
MAX_BODY = 2048
MAX_SNAPSHOT = 4 * 1024 * 1024
MAX_SPEED_BODY = 8192
ASSET_CACHE_CONTROL = "public, max-age=31536000, immutable"
DEFAULT_SPEEDTEST_URL = "http://gateway:48760/v1/responses"
DEFAULT_GATEWAY_RPC_URL = "http://gateway:48760/rpc"
DEFAULT_GATEWAY_METRICS_URL = "http://gateway:48760/metrics"
DEFAULT_RPC_TOKEN_FILE = "/run/gateway/rpc-token"
DEFAULT_QUOTA_RESET_PASSWORD = ""
GATEWAY_METRICS_URL = os.environ.get("DASHBOARD_GATEWAY_METRICS_URL", DEFAULT_GATEWAY_METRICS_URL)
_ACCOUNT_INFLIGHT_RE = re.compile(r'^codexmanager_gateway_account_inflight\{account_id="([^"]+)"\}\s+(\d+)')
_KEY_INFLIGHT_RE = re.compile(r'^codexmanager_gateway_key_inflight\{key_id="([^"]+)"\}\s+(\d+)')


class SnapshotCache:
    """Reuse the validated JSON until the collector replaces the file."""

    def __init__(self, path: Path):
        self.path = path
        self.lock = threading.Lock()
        self.version = None
        self.data = None

    @staticmethod
    def _version(stat):
        return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns

    def read(self) -> tuple[int, bytes]:
        with self.lock:
            version = self._version(self.path.stat())
            if version != self.version:
                with self.path.open("rb") as handle:
                    version = self._version(os.fstat(handle.fileno()))
                    raw = handle.read(MAX_SNAPSHOT + 1)
                if len(raw) > MAX_SNAPSHOT:
                    raise ValueError("snapshot too large")
                snapshot = Snapshot.model_validate_json(raw)
                self.data = snapshot.generated_at, snapshot.model_dump_json().encode()
                self.version = version
            return self.data


class LiveInflightCache:
    """Coalesce concurrent viewer polls into one gateway metrics scrape."""

    def __init__(self, id_secret, metrics_url: str | None = None):
        self.id_secret = id_secret
        self.metrics_url = metrics_url
        self.lock = threading.Lock()
        self.until = 0.0
        self.value = None

    def read(self):
        with self.lock:
            if time.monotonic() >= self.until:
                self.value = collect_live_inflight(self.id_secret, metrics_url=self.metrics_url)
                self.until = time.monotonic() + 2
            return self.value


def _public_account_id(raw_id, secret):
    digest = hmac.new(bytes.fromhex(secret), f"acct:{raw_id}".encode(), hashlib.sha256).hexdigest()
    return f"acct-{digest[:12]}"


def _public_key_id(raw_id, secret):
    digest = hmac.new(bytes.fromhex(secret), f"key:{raw_id}".encode(), hashlib.sha256).hexdigest()
    return f"key-{digest[:12]}"


def collect_live_inflight(id_secret=None, metrics_url: str | None = None):
    target_url = metrics_url or os.environ.get("DASHBOARD_GATEWAY_METRICS_URL", GATEWAY_METRICS_URL)
    try:
        with urlrequest.urlopen(target_url, timeout=1.5) as response:
            text = response.read(1_000_000).decode("utf-8", "replace")
    except Exception:
        return {"accounts": {}, "keys": {}, "total": 0, "key_total": 0, "available": False, "at": int(time.time())}
    accounts = {}
    keys = {}
    for line in text.splitlines():
        stripped = line.strip()
        match = _ACCOUNT_INFLIGHT_RE.match(stripped)
        if match:
            account_id = _public_account_id(match.group(1), id_secret) if id_secret else match.group(1)
            accounts[account_id] = int(match.group(2))
            continue
        key_match = _KEY_INFLIGHT_RE.match(stripped)
        if key_match:
            key_id = _public_key_id(key_match.group(1), id_secret) if id_secret else key_match.group(1)
            keys[key_id] = int(key_match.group(2))
    return {
        "accounts": accounts,
        "keys": keys,
        "total": sum(accounts.values()),
        "key_total": sum(keys.values()),
        "available": True,
        "at": int(time.time()),
    }


def _validate_plain_http_url(url: str, err_msg: str):
    parsed = urlsplit(url)
    if (
        parsed.scheme not in {"http", "https"}
        or not parsed.hostname
        or parsed.username is not None
        or parsed.password is not None
    ):
        raise ValueError(err_msg)
    return parsed


def call_gateway_global_quota_reset(
    rpc_url: str, rpc_token_file: Path, confirmed_by: str = "dashboard_admin"
) -> dict:
    """Invoke codexmanager quota/officialGlobalReset RPC to reset all keys' rolling weekly epoch."""
    parsed = _validate_plain_http_url(rpc_url, "invalid_gateway_rpc_url")
    try:
        token = rpc_token_file.read_text(encoding="utf-8").strip()
    except OSError as exc:
        raise ValueError("rpc_token_unavailable") from exc
    if not token:
        raise ValueError("rpc_token_unavailable")
    connection_class = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    connection = connection_class(parsed.hostname, port, timeout=15)
    path = parsed.path or "/rpc"
    if parsed.query:
        path += "?" + parsed.query
    payload = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "quota/officialGlobalReset",
        "params": {"confirmedBy": confirmed_by},
    }).encode("utf-8")
    try:
        connection.request(
            "POST",
            path,
            body=payload,
            headers={
                "Content-Type": "application/json",
                "X-CodexManager-Rpc-Token": token,
            },
        )
        response = connection.getresponse()
        raw = response.read(65536)
        if response.status != 200:
            raise ValueError(f"gateway_rpc_http_{response.status}")
        data = json.loads(raw.decode("utf-8"))
        if not isinstance(data, dict) or data.get("error"):
            err = data.get("error") if isinstance(data, dict) else None
            msg = err.get("message") if isinstance(err, dict) else "gateway_rpc_error"
            raise ValueError(str(msg)[:200])
        result = data.get("result")
        if not isinstance(result, dict):
            raise ValueError("invalid_gateway_rpc_result")
        return {
            "ok": True,
            "reset_keys": int(result.get("resetKeys") or 0),
            "occurred_at": int(result.get("occurredAt") or int(time.time())),
        }
    finally:
        connection.close()


def run_speedtest(url, api_key, model, prompt):
    """Run a small streaming request and measure visible-output tok/s."""
    parsed = urlsplit(url)
    connection_class = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    connection = connection_class(parsed.hostname, port, timeout=150)
    path = parsed.path or "/v1/responses"
    if parsed.query:
        path += "?" + parsed.query
    payload = json.dumps({
        "model": model,
        "input": prompt,
        "stream": True,
        "max_output_tokens": 256,
    }).encode("utf-8")
    started = time.monotonic()
    try:
        connection.request("POST", path, payload, {
            "Authorization": "Bearer " + api_key,
            "Content-Type": "application/json",
            "Accept": "text/event-stream",
            "User-Agent": "team-gateway-dashboard-speedtest/1",
        })
        response = connection.getresponse()
        if response.status != 200:
            detail = response.read(2048).decode("utf-8", "replace").strip()
            raise ValueError("HTTP %d: %s" % (response.status, detail[:300]))
        first_delta_ms = None
        text = []
        output_tokens = 0
        reasoning_tokens = 0
        for raw in response:
            line = raw.decode("utf-8", "replace").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if not data or data == "[DONE]":
                continue
            try:
                event = json.loads(data)
            except ValueError:
                continue
            kind = event.get("type")
            if kind == "response.output_text.delta":
                if first_delta_ms is None:
                    first_delta_ms = (time.monotonic() - started) * 1000
                delta = event.get("delta") or ""
                if delta:
                    text.append(delta)
            elif kind == "response.completed":
                usage = (event.get("response") or {}).get("usage") or {}
                output_tokens = max(output_tokens, int(usage.get("output_tokens") or 0))
                details = usage.get("output_tokens_details") or {}
                reasoning_tokens = max(reasoning_tokens, int(details.get("reasoning_tokens") or 0))
            elif kind == "response.failed":
                error = (event.get("response") or {}).get("error") or {}
                message = str(error.get("message") or error.get("code") or "upstream failed")
                raise ValueError(message[:300])
        duration_ms = (time.monotonic() - started) * 1000
        joined = "".join(text)
        if output_tokens <= 0:
            output_tokens = max(1, len(joined) // 3)
        visible_tokens = max(output_tokens - reasoning_tokens, 0)
        if visible_tokens <= 0:
            visible_tokens = output_tokens
        if first_delta_ms is None:
            first_delta_ms = duration_ms
        decode_ms = max(1.0, duration_ms - first_delta_ms)
        return {
            "model": model,
            "output_tokens": output_tokens,
            "visible_tokens": visible_tokens,
            "first_delta_ms": round(first_delta_ms, 1),
            "duration_ms": round(duration_ms, 1),
            "e2e_tps": round(output_tokens / max(duration_ms / 1000, 0.001), 1),
            "decode_tps": round(visible_tokens / (decode_ms / 1000), 1),
            "text": joined[:600],
        }
    finally:
        connection.close()


def create_app(config_path: Path | None = None, snapshot_path: Path | None = None) -> FastAPI:
    config_path = config_path or Path(os.environ.get("DASHBOARD_AUTH_FILE", "/run/dashboard/auth.json"))
    snapshot_path = snapshot_path or Path(os.environ.get("DASHBOARD_SNAPSHOT", "/data/snapshot.json"))
    config = json.loads(config_path.read_text(encoding="utf-8"))
    collector_config_path = Path(os.environ.get("DASHBOARD_COLLECTOR_CONFIG", "/run/dashboard/collector.json"))
    try:
        collector_config = json.loads(collector_config_path.read_text(encoding="utf-8"))
        id_secret = collector_config.get("id_secret")
        if not isinstance(id_secret, str) or not re.fullmatch(r"[a-f0-9]{64}", id_secret):
            id_secret = None
    except (OSError, ValueError):
        id_secret = None
    origins = config.get("origins", [])
    speedtest_url = os.environ.get("DASHBOARD_SPEEDTEST_URL", DEFAULT_SPEEDTEST_URL)
    gateway_rpc_url = os.environ.get("DASHBOARD_GATEWAY_RPC_URL", DEFAULT_GATEWAY_RPC_URL)
    gateway_metrics_url = os.environ.get("DASHBOARD_GATEWAY_METRICS_URL", GATEWAY_METRICS_URL)
    rpc_token_file = Path(os.environ.get("DASHBOARD_RPC_TOKEN_FILE", DEFAULT_RPC_TOKEN_FILE))
    quota_reset_password = os.environ.get("DASHBOARD_QUOTA_RESET_PASSWORD", DEFAULT_QUOTA_RESET_PASSWORD)
    parsed_speedtest = urlsplit(speedtest_url)
    if (
        parsed_speedtest.scheme not in {"http", "https"}
        or not parsed_speedtest.hostname
        or parsed_speedtest.username is not None
        or parsed_speedtest.password is not None
    ):
        raise RuntimeError("DASHBOARD_SPEEDTEST_URL must be a plain HTTP(S) URL")
    if not origins or any(
        urlsplit(origin).scheme not in {"http", "https"}
        or not urlsplit(origin).netloc or urlsplit(origin).path
        or (urlsplit(origin).scheme == "http" and urlsplit(origin).hostname not in {"localhost", "127.0.0.1"})
        for origin in origins
    ):
        raise RuntimeError("Only exact HTTPS origins or local loopback HTTP origins are allowed")
    tunnel_origins = config.get("cloudflare_tunnel_origins", [])
    if not isinstance(tunnel_origins, list) or any(
        not isinstance(origin, str) or origin not in origins
        or urlsplit(origin).scheme != "https"
        or origin != f"https://{urlsplit(origin).netloc}"
        or urlsplit(origin).username is not None
        or urlsplit(origin).password is not None
        for origin in tunnel_origins
    ):
        raise RuntimeError("Cloudflare Tunnel origins must be exact HTTPS origins from origins")
    tunnel_hosts = {urlsplit(origin).netloc.lower(): origin for origin in tunnel_origins}
    if not re.fullmatch(r"[a-f0-9]{32}", config.get("salt", "")) or not re.fullmatch(
        r"[a-f0-9]{64}", config.get("password_hash", "")
    ):
        raise RuntimeError("Initialize a password hash before starting")
    session_db = os.environ.get("DASHBOARD_SESSION_DB")
    auth = Authentication(config["username"], config["salt"], config["password_hash"],
                          session_path=Path(session_db) if session_db else None)
    snapshots = SnapshotCache(snapshot_path)
    live_inflight = LiveInflightCache(id_secret, metrics_url=gateway_metrics_url)
    assets = {filename: hashlib.sha256((STATIC / filename).read_bytes()).hexdigest()[:16]
              for filename in ("app.css", "app.js")}
    index_html = (STATIC / "index.html").read_text(encoding="utf-8")
    for filename, version in assets.items():
        index_html = index_html.replace(f'"/static/{filename}"', f'"/static/{version}/{filename}"')
    allowed_hosts = {urlsplit(origin).netloc.lower() for origin in origins}
    app = FastAPI(docs_url=None, redoc_url=None, openapi_url=None)
    app.add_middleware(GZipMiddleware, minimum_size=1024, compresslevel=4)
    app.state.auth = auth
    app.state.id_secret = id_secret
    kdf_slots = asyncio.Semaphore(2)
    speedtest_slots = asyncio.Semaphore(1)

    def cookie_name(request):
        return "__Host-dashboard_session" if f"https://{request.headers['host'].lower()}" in origins else "local_dashboard_session"

    @app.middleware("http")
    async def guard(request: Request, call_next):
        hosts = request.headers.getlist("host")
        host = hosts[0].lower() if len(hosts) == 1 else ""
        response = None
        if host not in allowed_hosts:
            response = JSONResponse({"error": "host_not_allowed"}, status_code=400)
        elif request.url.query:
            response = JSONResponse({"error": "query_not_allowed"}, status_code=400)
        elif host in tunnel_hosts:
            # Explicit deployment opt-in only: Cloudflare overwrites this header at
            # its edge, and this origin must remain reachable only through the
            # trusted local Tunnel. Never enable generic proxy-header/IP trust.
            schemes = request.headers.getlist("x-forwarded-proto")
            if len(schemes) != 1 or schemes[0] not in {"http", "https"}:
                response = JSONResponse({"error": "invalid_forwarded_proto"}, status_code=400)
            elif schemes[0] == "http":
                if request.method in {"GET", "HEAD"}:
                    # The authority is configured, never supplied by forwarding
                    # headers or the request path. Encode control characters too.
                    target = tunnel_hosts[host] + quote(request.url.path, safe="/")
                    response = RedirectResponse(target, status_code=308)
                else:
                    # Do not read credentials, issue cookies, or replay a body
                    # that was submitted over the client's cleartext connection.
                    response = JSONResponse({"error": "https_required"}, status_code=400)
        if response is None:
            response = await call_next(request)
        response.headers.setdefault("Cache-Control", "no-store")
        response.headers.update({
            "X-Content-Type-Options": "nosniff",
            "Referrer-Policy": "no-referrer",
            "X-Frame-Options": "DENY",
            "Content-Security-Policy": "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
            "Permissions-Policy": "camera=(), microphone=(), geolocation=()",
        })
        if f"https://{host}" in origins:
            response.headers["Strict-Transport-Security"] = "max-age=31536000"
        return response

    def session(request: Request) -> str:
        csrf = auth.lookup(request.cookies.get(cookie_name(request)), request.headers["host"].lower())
        if not csrf:
            raise HTTPException(401, "login_required")
        return csrf

    def write_cookie(request: Request, response: Response, token: str) -> None:
        name = cookie_name(request)
        response.set_cookie(name, token, httponly=True, secure=name.startswith("__Host-"),
                            samesite="strict", max_age=auth.cookie_max_age, path="/")

    def renew_cookie(request: Request, response: Response) -> None:
        if auth.store is not None:
            write_cookie(request, response, request.cookies[cookie_name(request)])

    def require_origin(request: Request) -> None:
        origin = request.headers.get("origin", "")
        if origin not in origins or urlsplit(origin).netloc.lower() != request.headers.get("host", "").lower():
            raise HTTPException(403, "origin_not_allowed")

    @app.get("/healthz")
    def health():
        return {"status": "ok"}

    @app.api_route("/", methods=["GET", "HEAD"])
    def index():
        return HTMLResponse(index_html)

    @app.api_route("/static/{filename}", methods=["GET", "HEAD"])
    def asset(filename: str):
        if filename not in assets:
            raise HTTPException(404)
        return FileResponse(STATIC / filename)

    @app.api_route("/static/{version}/{filename}", methods=["GET", "HEAD"])
    def versioned_asset(version: str, filename: str):
        if assets.get(filename) != version:
            raise HTTPException(404)
        return FileResponse(STATIC / filename, headers={"Cache-Control": ASSET_CACHE_CONTROL})

    @app.post("/api/login")
    async def login(request: Request):
        require_origin(request)
        address = request.client.host if request.client else "unknown"
        # Deliberately ignore X-Forwarded-For / CF-Connecting-IP: no spoofable trust chain.
        if not auth.allow_attempt(address):
            raise HTTPException(429, "try_again_later", headers={"Retry-After": "60"})
        if request.headers.get("content-type", "").split(";")[0].strip() != "application/json":
            raise HTTPException(415, "json_required")
        raw = bytearray()
        try:
            async with asyncio.timeout(5):
                async for chunk in request.stream():
                    raw.extend(chunk)
                    if len(raw) > MAX_BODY:
                        raise HTTPException(413, "request_too_large")
        except TimeoutError:
            raise HTTPException(408, "body_timeout") from None
        try:
            body = json.loads(raw)
            if not isinstance(body, dict) or set(body) != {"username", "password"}:
                raise ValueError()
            username, password = body["username"], body["password"]
            if not isinstance(username, str) or not isinstance(password, str) or len(username) > 64 or len(password) > 256:
                raise ValueError()
            username.encode("utf-8")
            password.encode("utf-8")
        except (ValueError, KeyError, TypeError, UnicodeError):
            raise HTTPException(400, "invalid_login") from None
        try:
            await asyncio.wait_for(kdf_slots.acquire(), timeout=3)
        except TimeoutError:
            raise HTTPException(429, "server_busy", headers={"Retry-After": "5"}) from None
        try:
            verified = await run_in_threadpool(auth.verify, username, password)
        finally:
            kdf_slots.release()
        if not verified:
            LOG.info("login_rejected")
            raise HTTPException(401, "invalid_credentials")
        token, csrf = auth.issue(request.headers["host"].lower())
        response = JSONResponse({"csrf": csrf})
        write_cookie(request, response, token)
        LOG.info("login_accepted")
        return response

    @app.get("/api/session")
    def session_info(request: Request):
        response = JSONResponse({"csrf": session(request), "role": "viewer"})
        renew_cookie(request, response)
        return response

    @app.post("/api/logout")
    def logout(request: Request):
        require_origin(request)
        csrf = session(request)
        if not hmac.compare_digest(request.headers.get("x-csrf-token", "").encode(), csrf.encode()):
            raise HTTPException(403, "csrf_invalid")
        auth.revoke(request.cookies.get(cookie_name(request)))
        response = JSONResponse({"ok": True})
        response.delete_cookie(cookie_name(request), path="/", secure=cookie_name(request).startswith("__Host-"), httponly=True, samesite="strict")
        return response

    @app.post("/api/speedtest")
    async def speedtest(request: Request):
        require_origin(request)
        csrf = session(request)
        if not hmac.compare_digest(request.headers.get("x-csrf-token", "").encode(), csrf.encode()):
            raise HTTPException(403, "csrf_invalid")
        if request.headers.get("content-type", "").split(";")[0].strip() != "application/json":
            raise HTTPException(415, "json_required")
        raw = bytearray()
        try:
            async with asyncio.timeout(5):
                async for chunk in request.stream():
                    raw.extend(chunk)
                    if len(raw) > MAX_SPEED_BODY:
                        raise HTTPException(413, "request_too_large")
        except TimeoutError:
            raise HTTPException(408, "body_timeout") from None
        try:
            body = json.loads(raw)
            if not isinstance(body, dict) or set(body) != {"api_key", "model", "prompt"}:
                raise ValueError()
            api_key, model, prompt = body["api_key"], body["model"], body["prompt"]
            if not isinstance(api_key, str) or not re.fullmatch(r"[A-Za-z0-9._-]{8,200}", api_key):
                raise ValueError()
            if not isinstance(model, str) or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}", model):
                raise ValueError()
            if not isinstance(prompt, str) or not 1 <= len(prompt.strip()) <= 2000:
                raise ValueError()
        except (ValueError, KeyError, TypeError, UnicodeError):
            raise HTTPException(400, "invalid_speedtest") from None
        try:
            await asyncio.wait_for(speedtest_slots.acquire(), timeout=1)
        except TimeoutError:
            raise HTTPException(429, "speedtest_busy", headers={"Retry-After": "3"}) from None
        try:
            return await run_in_threadpool(run_speedtest, speedtest_url, api_key, model, prompt.strip())
        except ValueError as error:
            raise HTTPException(502, str(error)[:320]) from None
        finally:
            speedtest_slots.release()

    @app.post("/api/quota/reset-all")
    async def reset_all_quotas(request: Request):
        require_origin(request)
        csrf = session(request)
        if not hmac.compare_digest(request.headers.get("x-csrf-token", "").encode(), csrf.encode()):
            raise HTTPException(403, "csrf_invalid")
        address = request.client.host if request.client else "unknown"
        if not auth.allow_attempt(f"quota-reset:{address}"):
            raise HTTPException(429, "try_again_later", headers={"Retry-After": "60"})
        if request.headers.get("content-type", "").split(";")[0].strip() != "application/json":
            raise HTTPException(415, "json_required")
        raw = bytearray()
        try:
            async with asyncio.timeout(5):
                async for chunk in request.stream():
                    raw.extend(chunk)
                    if len(raw) > MAX_BODY:
                        raise HTTPException(413, "request_too_large")
        except TimeoutError:
            raise HTTPException(408, "body_timeout") from None
        try:
            body = json.loads(raw)
            if not isinstance(body, dict) or set(body) != {"password"}:
                raise ValueError()
            password = body["password"]
            if not isinstance(password, str) or not 1 <= len(password) <= 128:
                raise ValueError()
            password.encode("utf-8")
        except (ValueError, KeyError, TypeError, UnicodeError):
            raise HTTPException(400, "invalid_reset_request") from None
        if not quota_reset_password or not hmac.compare_digest(
            password.encode("utf-8"), quota_reset_password.encode("utf-8")
        ):
            LOG.info("quota_reset_rejected")
            raise HTTPException(403, "invalid_reset_password")
        try:
            result = await run_in_threadpool(
                call_gateway_global_quota_reset, gateway_rpc_url, rpc_token_file, "dashboard_admin"
            )
        except (ValueError, OSError) as error:
            LOG.warning("quota_reset_failed type=%s", type(error).__name__)
            raise HTTPException(502, str(error)[:200]) from None
        LOG.info("quota_reset_accepted reset_keys=%s", result.get("reset_keys"))
        response = JSONResponse(result)
        renew_cookie(request, response)
        return response

    @app.get("/api/live")
    def live(request: Request):
        session(request)
        return live_inflight.read()

    def dashboard_response(request: Request, *, bootstrap: bool):
        csrf = session(request)
        try:
            generated_at, data_json = snapshots.read()
            age = int(time.time()) - generated_at
            if age < -120:
                raise ValueError("future snapshot")
        except (OSError, ValueError, ValidationError):
            # Validation errors can contain the offending data.
            LOG.warning("snapshot_unavailable")
            response = JSONResponse({"detail": "snapshot_unavailable"}, status_code=503)
        else:
            if age > 86400:
                response = JSONResponse({"detail": "snapshot_expired"}, status_code=503)
            else:
                stale = "true" if age > 180 else "false"
                suffix = f',"stale":{stale},"age_seconds":{max(age, 0)}}}'.encode()
                response = Response(b'{"data":' + data_json + suffix, media_type="application/json")

        if bootstrap:
            # Keep the CSRF secret out of the compressed data body.
            response.headers["X-CSRF-Token"] = csrf
        renew_cookie(request, response)
        return response

    @app.get("/api/dashboard/bootstrap")
    def dashboard_bootstrap(request: Request):
        return dashboard_response(request, bootstrap=True)

    @app.get("/api/dashboard")
    def dashboard(request: Request):
        # Support viewers who have the app open across a deployment.
        return dashboard_response(request, bootstrap=request.headers.get("x-dashboard-bootstrap") == "1")

    return app
