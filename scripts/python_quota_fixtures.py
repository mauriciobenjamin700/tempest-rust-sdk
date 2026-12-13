"""Record the Python quotas (``api.middlewares.quota``) for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/quota.json``. Sections:

- ``rules``: the derived fields of every rule of :data:`RULES`.
- ``config_errors``: the ``ValueError`` of every invalid configuration.
- ``store``: :data:`STORE_SCENARIOS` on ``MemoryQuotaStore`` with a fake
  clock: each ``consume`` step's ``QuotaResult``.
- ``middleware``: :data:`MIDDLEWARE_SCENARIOS`, requests against an app
  wrapped by ``RateLimitMiddleware(policy=..., quota_store=...)``.
- ``redis``: :data:`REDIS_SCENARIOS` on ``RedisQuotaStore`` against the
  disposable Redis of ``scripts/with_redis.sh``, whose clock is frozen,
  plus a store pointed at a closed port with ``fail_open`` on and off.
"""

from __future__ import annotations

import asyncio
import os
import uuid
from typing import Any

import redis.asyncio as redis_asyncio
from fastapi import FastAPI
from fastapi.responses import PlainTextResponse
from python_rate_limit_clock import START, FakeClock
from python_rate_limit_fixtures import SECRET, answer, key_func, run_steps, token
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.api import RateLimitMiddleware
from tempest_fastapi_sdk.utils import JWTUtils
from tempest_fastapi_sdk.api.middlewares.quota import (
    MemoryQuotaStore,
    PlanRateLimitPolicy,
    QuotaResult,
    RateLimitRule,
    RedisQuotaStore,
    StaticRateLimitPolicy,
    key_by_plan_principal,
    plan_by_header,
    plan_by_jwt_claim,
)

RULES: dict[str, dict[str, Any]] = {
    "window": {"max_requests": 3, "window_seconds": 10},
    "fraction": {"max_requests": 1, "window_seconds": 0.5},
    "bucket": {"max_requests": 2, "window_seconds": 1, "burst": 4},
    "slow_bucket": {"max_requests": 1, "window_seconds": 3600, "burst": 2},
    "daily": {"max_requests": 5, "window_seconds": 86400, "scope": "day"},
    "minute": {"max_requests": 4, "window_seconds": 60},
    "big": {"max_requests": 7, "window_seconds": 1_000_000},
    "window_60": {"max_requests": 3, "window_seconds": 60},
}
"""Named rules; scenarios refer to lists of names."""

TOKENS: dict[str, str] = {
    "pro": token({"sub": "1", "plan": "pro"}),
    "enterprise": token({"sub": "2", "plan": "enterprise"}),
    "number": token({"sub": "3", "plan": 7}),
    "no-plan": token({"sub": "4"}),
}
"""Bearer tokens carrying a ``plan`` claim."""


def rule(name: str) -> RateLimitRule:
    """The named rule.

    Args:
        name (str): A key of :data:`RULES`.

    Returns:
        RateLimitRule: The rule.
    """
    return RateLimitRule(**RULES[name])


def describe(result: QuotaResult) -> dict[str, Any]:
    """A result as plain data.

    Args:
        result (QuotaResult): The result.

    Returns:
        dict[str, Any]: Its fields.
    """
    return {
        "allowed": result.allowed,
        "limit": result.limit,
        "remaining": result.remaining,
        "reset_seconds": result.reset_seconds,
        "retry_after": result.retry_after,
        "scope": result.scope,
    }


def record_rules() -> dict[str, Any]:
    """Every rule's derived fields.

    Returns:
        dict[str, Any]: Name to fields.
    """
    return {
        name: {
            "is_bucket": rule(name).is_bucket,
            "capacity": rule(name).capacity,
            "refill_per_second": rule(name).refill_per_second,
            "effective_scope": rule(name).effective_scope,
        }
        for name in RULES
    }


def config_errors() -> list[dict[str, Any]]:
    """The message of every invalid configuration.

    Returns:
        list[dict[str, Any]]: Target, arguments and message.
    """
    cases: list[tuple[str, dict[str, Any]]] = [
        ("rule", {"max_requests": 0, "window_seconds": 1}),
        ("rule", {"max_requests": 1, "window_seconds": 0}),
        ("rule", {"max_requests": 1, "window_seconds": 1, "burst": 0}),
        ("plan", {"plans": {}, "default_plan": "free"}),
        ("plan", {"plans": {"free": ["window"]}, "default_plan": "pro"}),
        ("plan", {"plans": {"free": ["window"], "pro": []}, "default_plan": "free"}),
        ("static", {"rules": []}),
        ("middleware", {}),
    ]
    recorded: list[dict[str, Any]] = []
    for target, arguments in cases:
        try:
            if target == "rule":
                RateLimitRule(**arguments)
            elif target == "plan":
                PlanRateLimitPolicy(
                    {name: [rule(item) for item in rules] for name, rules in arguments["plans"].items()},
                    resolve=lambda request: None,
                    default_plan=arguments["default_plan"],
                )
            elif target == "static":
                StaticRateLimitPolicy([])
            else:
                from tempest_fastapi_sdk.api import MemoryRateLimitStore

                RateLimitMiddleware(
                    FastAPI(),
                    store=MemoryRateLimitStore(),
                    policy=StaticRateLimitPolicy([rule("window")]),
                )
        except ValueError as error:
            recorded.append({"target": target, "arguments": arguments, "message": str(error)})
    return recorded


STORE_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "window",
        "steps": [
            {"key": "a", "rules": ["window"]},
            {"advance": 1.0},
            {"key": "a", "rules": ["window"]},
            {"key": "a", "rules": ["window"]},
            {"key": "a", "rules": ["window"]},
            {"key": "b", "rules": ["window"]},
            {"advance": 8.5},
            {"key": "a", "rules": ["window"]},
            {"advance": 0.6},
            {"key": "a", "rules": ["window"]},
        ],
    },
    {
        "name": "bucket burst and refill",
        "steps": [
            *[{"key": "a", "rules": ["bucket"]} for _ in range(5)],
            {"advance": 0.25},
            {"key": "a", "rules": ["bucket"]},
            {"advance": 0.3},
            {"key": "a", "rules": ["bucket"]},
            {"key": "a", "rules": ["bucket"]},
            {"advance": 10.0},
            {"key": "a", "rules": ["bucket"]},
        ],
    },
    {
        "name": "tiers checked together",
        "steps": [
            *[{"key": "a", "rules": ["minute", "daily"]} for _ in range(5)],
            {"advance": 61.0},
            {"key": "a", "rules": ["minute", "daily"]},
            {"key": "a", "rules": ["minute", "daily"]},
            {"key": "a", "rules": ["minute"]},
        ],
    },
    {
        "name": "a refusal spends nothing",
        "steps": [
            {"key": "a", "rules": ["slow_bucket", "fraction"]},
            {"key": "a", "rules": ["slow_bucket", "fraction"]},
            {"advance": 0.6},
            {"key": "a", "rules": ["slow_bucket", "fraction"]},
            {"key": "a", "rules": ["slow_bucket"]},
            {"key": "a", "rules": ["slow_bucket"]},
        ],
    },
    {
        "name": "binding rule",
        "steps": [
            {"key": "a", "rules": ["big", "window", "daily"]},
            {"key": "a", "rules": ["daily", "minute"]},
            {"key": "a", "rules": ["daily", "minute"]},
        ],
    },
    {"name": "tie on remaining, longest reset", "steps": [{"key": "a", "rules": ["window", "window_60"]}]},
    {"name": "no rules", "steps": [{"key": "a", "rules": []}]},
]
"""Store scenarios: consume steps (key, rule names) and clock advances."""


async def run_store(store: Any, steps: list[dict[str, Any]], clock: FakeClock | None) -> list[dict[str, Any]]:
    """Run the consume steps on ``store``.

    Args:
        store (Any): A quota store.
        steps (list[dict[str, Any]]): The steps.
        clock (FakeClock | None): The clock moved by advance steps.

    Returns:
        list[dict[str, Any]]: One result (or error) per consume step.
    """
    results: list[dict[str, Any]] = []
    for step in steps:
        if "advance" in step:
            if clock is not None:
                clock.now += step["advance"]
            continue
        try:
            results.append(describe(await store.consume(step["key"], [rule(name) for name in step["rules"]])))
        except Exception as error:
            results.append({"error": type(error).__name__, "message": str(error)})
    return results


async def record_store() -> list[dict[str, Any]]:
    """Every store scenario on its own memory store and clock.

    Returns:
        list[dict[str, Any]]: The scenarios with their results.
    """
    recorded: list[dict[str, Any]] = []
    for scenario in STORE_SCENARIOS:
        clock = FakeClock()
        results = await run_store(MemoryQuotaStore(clock=clock), scenario["steps"], clock)
        recorded.append({**scenario, "results": results})
    return recorded


PLANS: dict[str, list[str]] = {
    "free": ["fraction", "daily"],
    "team": ["fraction", "daily"],
    "pro": ["bucket"],
    "enterprise": ["big"],
}
"""The plans of the plan policy."""

MIDDLEWARE_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "static bucket",
        "options": {"policy": {"kind": "static", "rules": ["bucket"]}},
        "steps": [
            *[{"path": "/items"} for _ in range(5)],
            {"advance": 0.5},
            {"path": "/items"},
            {"path": "/health", "peer": "10.0.0.9"},
        ],
    },
    {
        "name": "plan by header",
        "options": {
            "policy": {"kind": "plan", "resolve": {"kind": "header", "name": "X-Plan"}, "default": "free"},
            "exempt_paths": ["/health"],
        },
        "steps": [
            {"path": "/items"},
            {"path": "/items"},
            {"path": "/items", "headers": {"X-Plan": " pro "}},
            {"path": "/items", "headers": {"X-Plan": "pro"}},
            {"path": "/items", "headers": {"X-Plan": "gold"}},
            {"path": "/health"},
            {"path": "/health"},
        ],
    },
    {
        "name": "plan by jwt claim, keyed per plan",
        "options": {
            "policy": {"kind": "plan", "resolve": {"kind": "jwt_claim", "claim": "plan"}, "default": "free"},
            "key": "plan_principal",
            "limit_headers": False,
        },
        "steps": [
            {"path": "/items", "bearer": "enterprise"},
            {"path": "/items", "bearer": "pro"},
            {"path": "/items", "bearer": "number"},
            {"path": "/items", "bearer": "number"},
            {"path": "/items", "bearer": "no-plan"},
            {"path": "/items", "headers": {"Authorization": "Bearer garbage"}},
            {"path": "/missing", "bearer": "enterprise"},
        ],
    },
    {
        "name": "plans sharing rules keep their own counters",
        "options": {
            "policy": {"kind": "plan", "resolve": {"kind": "header", "name": "x-plan"}, "default": "free"},
            "key": "plan_principal",
        },
        "steps": [
            {"path": "/items"},
            {"path": "/items", "headers": {"X-Plan": "team"}},
            {"path": "/items", "headers": {"X-Plan": "team"}},
        ],
    },
    {
        "name": "custom refusal",
        "options": {
            "policy": {"kind": "static", "rules": ["slow_bucket"]},
            "retry_after_header": False,
            "error_message": "Quota exceeded",
            "error_code": "QUOTA",
        },
        "steps": [{"path": "/a"}, {"path": "/b"}, {"path": "/c"}],
    },
]
"""Middleware scenarios; ``bearer`` names a token of :data:`TOKENS`."""


def middleware_app(options: dict[str, Any], clock: FakeClock) -> FastAPI:
    """An app wrapped by the middleware in policy mode.

    Args:
        options (dict[str, Any]): ``policy`` and ``key`` descriptions plus
            middleware arguments.
        clock (FakeClock): The quota store's clock.

    Returns:
        FastAPI: The app.
    """
    app = FastAPI()

    @app.get("/{path:path}")
    async def anything(path: str) -> PlainTextResponse:
        """Answer every path but ``/missing``."""
        if path == "missing":
            return PlainTextResponse("missing", status_code=404)
        return PlainTextResponse("ok")

    spec = options["policy"]
    policy: Any
    if spec["kind"] == "static":
        policy = StaticRateLimitPolicy([rule(name) for name in spec["rules"]])
    else:
        resolver = spec["resolve"]
        resolve = (
            plan_by_header(resolver["name"])
            if resolver["kind"] == "header"
            else plan_by_jwt_claim(JWTUtils(SECRET), resolver["claim"])
        )
        policy = PlanRateLimitPolicy(
            {name: [rule(item) for item in rules] for name, rules in PLANS.items()},
            resolve=resolve,
            default_plan=spec["default"],
        )
    arguments: dict[str, Any] = {key: value for key, value in options.items() if key not in ("policy", "key")}
    for name in ("exempt_paths", "exempt_prefixes"):
        if name in arguments:
            arguments[name] = tuple(arguments[name])
    if options.get("key") == "plan_principal":
        arguments["key_func"] = key_by_plan_principal(policy, key_func({"kind": "ip"}))
    app.add_middleware(RateLimitMiddleware, policy=policy, quota_store=MemoryQuotaStore(clock=clock), **arguments)
    register_exception_handlers(app)
    return app


def record_middleware() -> list[dict[str, Any]]:
    """Every middleware scenario on its own app and clock.

    Returns:
        list[dict[str, Any]]: The scenarios with their answers.
    """
    import python_rate_limit_fixtures as base

    saved = dict(base.TOKENS)
    base.TOKENS.update(TOKENS)
    try:
        recorded: list[dict[str, Any]] = []
        for scenario in MIDDLEWARE_SCENARIOS:
            clock = FakeClock()
            answers = run_steps(middleware_app(scenario["options"], clock), scenario["steps"], clock)
            recorded.append({**scenario, "answers": answers})
        return recorded
    finally:
        base.TOKENS.clear()
        base.TOKENS.update(saved)


REDIS_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "window",
        "steps": [*[{"key": "a", "rules": ["window"]} for _ in range(4)], {"key": "b", "rules": ["window"]}],
    },
    {"name": "bucket", "steps": [{"key": "a", "rules": ["bucket"]} for _ in range(5)]},
    {
        "name": "tiers",
        "steps": [
            *[{"key": "a", "rules": ["minute", "daily"]} for _ in range(5)],
            {"key": "a", "rules": ["daily"]},
        ],
    },
    {
        "name": "a refusal spends nothing",
        "steps": [
            {"key": "a", "rules": ["slow_bucket", "fraction"]},
            {"key": "a", "rules": ["slow_bucket", "fraction"]},
            {"key": "a", "rules": ["slow_bucket"]},
            {"key": "a", "rules": ["slow_bucket"]},
        ],
    },
    {"name": "binding rule", "steps": [{"key": "a", "rules": ["big", "window", "daily"]}]},
]
"""Redis scenarios. The server clock is frozen, so nothing refills."""


async def record_redis() -> dict[str, Any]:
    """Every Redis scenario in its own namespace, and the fail-open store.

    Returns:
        dict[str, Any]: ``scenarios`` and ``unreachable``.
    """
    client = redis_asyncio.from_url(os.environ["TEMPEST_TEST_REDIS_URL"])
    recorded: list[dict[str, Any]] = []
    for scenario in REDIS_SCENARIOS:
        store = RedisQuotaStore(client, namespace=f"quota-fixture-{uuid.uuid4().hex}")
        recorded.append({**scenario, "results": await run_store(store, scenario["steps"], None)})
    await client.aclose()
    unreachable: dict[str, Any] = {}
    dead = redis_asyncio.from_url("redis://127.0.0.1:1", socket_connect_timeout=0.2)
    for fail_open in (True, False):
        store = RedisQuotaStore(dead, fail_open=fail_open)
        try:
            outcome: Any = describe(await store.consume("a", [rule("bucket"), rule("daily")]))
        except Exception as error:
            outcome = {"error": "raised", "type": type(error).__name__}
        unreachable["fail_open" if fail_open else "fail_closed"] = outcome
    await dead.aclose()
    return {"scenarios": recorded, "unreachable": unreachable}


def record_quota() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "start": START,
        "rule_specs": RULES,
        "plans": PLANS,
        "tokens": TOKENS,
        "rules": record_rules(),
        "config_errors": config_errors(),
        "store": asyncio.run(record_store()),
        "middleware": record_middleware(),
        "redis": asyncio.run(record_redis()),
    }
