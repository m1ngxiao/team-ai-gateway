"""Schema-pinned, credential-free catalogue and platform-key presentation fields."""

from datetime import datetime, timezone
import re
import sqlite3

from .account_details import positive_int

OFFICIAL_RELEASE_DATES = {
    "gpt-6.3-astra": "2026-12-11",
    "gpt-6.2-sol": "2026-11-17",
    "gpt-6.2-astra": "2026-11-17",
    "gpt-6.1-terra": "2026-10-26",
    "gpt-6.1-sol": "2026-09-29",
    "gpt-6-sol": "2026-09-22",
    "gpt-6-luna": "2026-09-22",
    "gpt-6-astra": "2026-09-03",
    "gpt-5.6-sol": "2026-07-09",
    "gpt-5.6-terra": "2026-07-09",
    "gpt-5.6-luna": "2026-07-09",
    "gpt-image-2": "2026-04-21",
}

# Translate the known source copy, not arbitrary changed descriptions by slug.
DESCRIPTION_ZH = {
    "Our most capable and intuitive model.": "我们最强大、最直观的旗舰模型。",
    "Fast, go-to model for coding and everyday work.": "适合编码与日常工作的高速主力模型。",
    "Our most capable model for complex coding and professional work.": "适合复杂编码与专业工作的最强旗舰模型。",
    "Efficient model that excels at visual understanding and computer use.": "擅长视觉理解与计算机操作的高效模型。",
    "Our most capable model for complex, demanding work.": "能力最强的模型，适合复杂、高要求的任务。",
    "Latest workhorse model for coding and everyday work.": "适合复杂编程与日常工作的主力模型。",
    "Fast and affordable model for easier tasks.": "适合较简单任务的快速、经济模型。",
    "Built to power complex coding and agentic workflows.": "适合复杂编程和智能体工作流。",
    "Latest frontier agentic coding model.": "最新前沿模型，适合自主编程。",
    "Balanced agentic coding model for everyday work.": "能力均衡的编程模型，适合日常工作。",
    "Fast and affordable agentic coding model.": "快速、经济的自主编程模型。",
    "Frontier model for complex coding, research, and real-world work.": "适合复杂编程、研究和实际工作。",
    "Strong model for everyday coding.": "能力出色的日常编程模型。",
    "Small, fast, and cost-efficient model for simpler coding tasks.": "小巧、快速且经济，适合简单编程任务。",
    "Optimized for professional work and long-running agents.": "适合专业工作和需要长时间执行的任务。",
    "State-of-the-art image generation and editing model.": "先进的图像生成与编辑模型。",
}

CATALOG_COLUMNS = {
    "models": {"id", "slug", "display_name", "description", "origin", "enabled", "visibility",
               "supported_in_api", "instructions_mode", "sort_order", "created_at"},
    "model_prices": {"model_id", "price_status", "input_microusd_per_1m", "cached_input_microusd_per_1m",
                     "cache_write_microusd_per_1m", "output_microusd_per_1m"},
    "model_routes": {"model_id", "enabled", "source_kind"},
}

CATALOG_SQL = """
SELECT m.slug,m.display_name,m.description,m.origin,m.enabled,m.supported_in_api,m.instructions_mode,
  m.sort_order,m.created_at,
  p.price_status,p.input_microusd_per_1m,p.cached_input_microusd_per_1m,
  p.cache_write_microusd_per_1m,p.output_microusd_per_1m,
  COALESCE(r.route_count,0) AS route_count,COALESCE(r.account_pool_count,0) AS account_pool_count,
  COALESCE(r.aggregate_api_count,0) AS aggregate_api_count
FROM models m LEFT JOIN model_prices p ON p.model_id=m.id
LEFT JOIN (
  SELECT model_id,COUNT(model_id) AS route_count,
    SUM(CASE WHEN source_kind='account_pool' THEN 1 ELSE 0 END) AS account_pool_count,
    SUM(CASE WHEN source_kind='aggregate_api' THEN 1 ELSE 0 END) AS aggregate_api_count
  FROM model_routes WHERE enabled=1 GROUP BY model_id
) r ON r.model_id=m.id
WHERE m.visibility='list'
ORDER BY m.sort_order,m.slug
"""

CATALOG_SQL_NO_CREATED_AT = CATALOG_SQL.replace(",m.created_at,", ",NULL AS created_at,")


def public_text(value, fallback="", maximum=128):
    """Names/descriptions are in scope, but obvious credential/URL blobs are not."""
    if not isinstance(value, str):
        return fallback
    value = value.strip()
    if not value or len(value) > maximum or any(ord(char) < 32 for char in value):
        return fallback
    if re.search(r"[<>@]|https?://|\b(?:sk-|hf_|gh[pousr]_|github_pat_|AIza|Bearer\s|eyJ)|(?:api[_ -]?key|access[_ -]?token|refresh[_ -]?token|secret|password)\s*[:=]|[a-zA-Z0-9_\-]{40,}", value, re.IGNORECASE):
        return fallback
    return value


def public_model_slug(value):
    """Return a public model ID, never a URL, credential or free-form value."""
    if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}", value):
        return None
    return value if public_text(value, maximum=128) == value else None


def choice(value, options, fallback="unknown"):
    return value if isinstance(value, str) and value in options else fallback


def key_metadata(row, public_models=frozenset()):
    if row is None:
        return {"is_historical": True}
    protocol = str(row["protocol_type"] or "").strip().lower().replace("-", "_")
    protocol = {"openai": "openai_compat", "anthropic": "anthropic_native", "gemini": "gemini_native"}.get(protocol, protocol)
    model = row["model_slug"]
    binding = "request" if model is None or (isinstance(model, str) and not model.strip()) else "fixed" if isinstance(model, str) and model in public_models else "unlisted"
    return {"display_id": row["id"] if re.fullmatch(r"gk_[a-f0-9]{12}", str(row["id"])) else None,
            "upstream_provider": choice(row["upstream_provider"], {"openai", "claude"}),
            "protocol": choice(protocol, {"openai_compat", "anthropic_native", "gemini_native"}),
            "rotation": choice(row["rotation_strategy"], {"account_rotation", "aggregate_api_rotation", "hybrid_rotation", "hybrid_aggregate_first_rotation"}),
            "model_binding": binding, "bound_model": model if binding == "fixed" else None,
            "quota_limit_tokens": positive_int(row["quota_limit_tokens"]),
            "quota_config_known": row["quota_limit_tokens"] is None or (type(row["quota_limit_tokens"]) is int and abs(row["quota_limit_tokens"]) <= 2**53-1),
            "is_historical": False}


def nullable_bool(value):
    return bool(value) if type(value) is int and value in {0, 1} else None


def price_value(value):
    return value / 1_000_000 if type(value) is int and 0 <= value <= 2**53-1 else None


def model_release_date(slug, created_at):
    if slug in OFFICIAL_RELEASE_DATES:
        return OFFICIAL_RELEASE_DATES[slug]
    if type(created_at) is int and 946684800 <= created_at <= 32503680000:
        return datetime.fromtimestamp(created_at, timezone.utc).strftime("%Y-%m-%d")
    return None


def collect_catalog(connection):
    try:
        rows = connection.execute(CATALOG_SQL).fetchall()
    except sqlite3.OperationalError as exc:
        if "created_at" not in str(exc):
            raise
        rows = connection.execute(CATALOG_SQL_NO_CREATED_AT).fetchall()
    ranked, unlisted = [], 0
    for row in rows:
        slug = public_model_slug(row["slug"])
        if slug is None:
            unlisted += 1
            continue
        price_status = choice(row["price_status"], {"official", "estimated", "custom", "missing"}, "missing")
        price = {"status": price_status}
        if price_status != "missing":
            for source, target in (("input", "input"), ("cached_input", "cached_input"), ("cache_write", "cache_write"), ("output", "output")):
                value = row[source + "_microusd_per_1m"]
                price[target + "_usd_per_million"] = price_value(value)
        description = public_text(row["description"], maximum=600)
        release_date = model_release_date(slug, row["created_at"])
        sort_key = row["sort_order"] if type(row["sort_order"]) is int else 10**9
        order_tuple = (0, -int(release_date.replace("-", "")), sort_key, slug) if release_date else (1, 0, sort_key, slug)
        ranked.append((order_tuple, {
            "model": slug, "name": public_text(row["display_name"], slug),
            "release_date": release_date,
            "description": DESCRIPTION_ZH.get(description, description),
            "origin": choice(row["origin"], {"builtin", "custom"}),
            "enabled": nullable_bool(row["enabled"]), "supported_in_api": nullable_bool(row["supported_in_api"]),
            "instructions_mode": choice(row["instructions_mode"], {"passthrough", "fallback", "override"}),
            "price": price, "route_count": row["route_count"],
            "account_pool_routes": row["account_pool_count"], "aggregate_api_routes": row["aggregate_api_count"],
        }))
    ranked.sort(key=lambda pair: pair[0])
    return [item for _, item in ranked], unlisted
