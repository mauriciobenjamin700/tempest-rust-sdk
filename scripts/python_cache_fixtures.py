"""Record the Python cache and Redis stores against a real Redis for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/cache.json``. Needs
``TEMPEST_TEST_REDIS_URL`` pointing at a disposable Redis
(``scripts/with_redis.sh`` starts one); every scenario flushes database 0
first. Sections:

- ``keys``: what ``_default_key_builder`` answers for a set of arguments.
- ``cached``: scenarios of ``@cached`` and ``CacheInvalidator``, each a list
  of operations with their answer and the Redis contents after them.
- ``rate_limit``: ``RedisRateLimitStore`` hits, plus the SHA-1 of its Lua
  script, so the Rust side proves it loads the same script.
- ``throttle``: ``AttemptThrottle`` over the Redis client.
- ``ban``: ``RedisBanStore``.
- ``idempotency``: ``RedisIdempotencyStore`` writes and reads, including
  entries written by hand.
- ``fail_open``: the stores against a closed port and an unconnected manager.

A Redis dump lists every key in order with its type, ``TTL`` and value (a
set's sorted members, a hash's fields in field order). ``with_redis.sh``
freezes the server's wall clock at ``FROZEN_EPOCH``, so the ``TTL`` read back
is the one the code asked for however long the step took; the dump refuses a
server whose clock runs. The rate limit's
sorted-set members are random and its scores are the server clock, so only
their count and shape are kept.
"""

import asyncio
import dataclasses
import hashlib
import os
import re
from collections.abc import Awaitable, Callable
from typing import Any

import redis as redis_sync

from tempest_fastapi_sdk.exceptions import TooManyRequestsException
from tempest_fastapi_sdk.utils import AttemptThrottle
from tempest_fastapi_sdk.api.middlewares.honeypot import RedisBanStore
from tempest_fastapi_sdk.api.middlewares.idempotency import CachedResponse, RedisIdempotencyStore
from tempest_fastapi_sdk.api.middlewares.rate_limit import _SLIDING_WINDOW_LUA, RedisRateLimitStore
from tempest_fastapi_sdk.cache import AsyncRedisManager, CacheInvalidator, cached
from tempest_fastapi_sdk.cache.decorator import _default_key_builder

FROZEN_EPOCH: int = 1767225600
"""The instant ``scripts/with_redis.sh`` freezes the server's wall clock at.

2026-01-01T00:00:00Z; ``redis_support::FROZEN_EPOCH`` on the Rust side."""

CLOSED_URL: str = "redis://127.0.0.1:1/0"
"""A port nothing listens on: every command fails to connect."""

KEY_CASES: list[tuple[str, list[Any], dict[str, Any]]] = [
    ("get_profile", [], {}),
    ("get_profile", [1, "a"], {}),
    ("get_profile", [], {"user_id": 42}),
    ("calc", [1.5, 1e16, -0.0, 1e-7, 100.0, 0.1, 123456789.125], {}),
    ("text", ["café", "\x7f", "tab\there", "emoji 😀", 'quote"back\\slash', "\x00\x1f "], {}),
    ("nested", [{"b": 1, "a": [1, 2, {"z": None, "y": True}]}], {"z": False, "a": None, "é": 1, "B": 2}),
    ("empty", [[], {}], {"x": {}, "y": []}),
    ("ints", [2**63 - 1, -(2**63), 0], {"big": 2**64 - 1}),
]
"""``(name, args, kwargs)`` handed to ``_default_key_builder``."""


def redis_url() -> str:
    """Return the disposable Redis URL, database 0.

    Returns:
        str: ``$TEMPEST_TEST_REDIS_URL/0``.

    Raises:
        RuntimeError: When the variable is not set.
    """
    base: str | None = os.environ.get("TEMPEST_TEST_REDIS_URL")
    if not base:
        raise RuntimeError("TEMPEST_TEST_REDIS_URL is not set: run through scripts/with_redis.sh")
    return f"{base}/0"


def flush() -> None:
    """Empty database 0 and the script cache."""
    client = redis_sync.Redis.from_url(redis_url())
    client.flushdb()
    client.script_flush()


def raw_set(key: str, value: str) -> None:
    """Write a string value by hand, without TTL.

    Args:
        key (str): The key.
        value (str): The value.
    """
    redis_sync.Redis.from_url(redis_url()).set(key, value)


def dump() -> list[dict[str, Any]]:
    """Return every key of database 0 with its type, TTL and value.

    Returns:
        list[dict[str, Any]]: One entry per key, sorted by key.

    Raises:
        RuntimeError: When the server's clock is not frozen at
            ``FROZEN_EPOCH``: its ``TTL`` would be what is left, not what the
            code asked for.
    """
    client = redis_sync.Redis.from_url(redis_url())
    clock: tuple[int, int] = client.time()
    if clock != (FROZEN_EPOCH, 0):
        raise RuntimeError(f"Redis clock reads {clock}, not {FROZEN_EPOCH}: run through scripts/with_redis.sh")
    entries: list[dict[str, Any]] = []
    for key in sorted(client.scan_iter("*")):
        kind: str = client.type(key).decode()
        entry: dict[str, Any] = {"key": key.decode(), "type": kind, "ttl": client.ttl(key)}
        if kind == "string":
            entry["value"] = client.get(key).decode()
        elif kind == "set":
            entry["members"] = sorted(member.decode() for member in client.smembers(key))
        elif kind == "hash":
            entry["fields"] = {
                field.decode(): value.decode() for field, value in sorted(client.hgetall(key).items())
            }
        elif kind == "zset":
            members: list[bytes] = client.zrange(key, 0, -1)
            entry["card"] = len(members)
            entry["members_hex32"] = all(re.fullmatch(rb"[0-9a-f]{32}", member) for member in members)
        entries.append(entry)
    return entries


CALLS: dict[str, int] = {"n": 0}
"""How many times the cached functions really ran in the current scenario."""


async def get_profile(*, user_id: int) -> dict[str, Any]:
    """Return a profile, counting the real executions.

    Args:
        user_id (int): The user id.

    Returns:
        dict[str, Any]: ``id``, ``name`` and the running call count.
    """
    CALLS["n"] += 1
    return {"id": user_id, "name": "Zoë", "calls": CALLS["n"]}


async def lookup(code: str, *, lang: str = "pt") -> dict[str, Any]:
    """Return a label, counting the real executions.

    Args:
        code (str): The code.
        lang (str): The language.

    Returns:
        dict[str, Any]: The code, the language and the running call count.
    """
    CALLS["n"] += 1
    return {"code": code, "lang": lang, "calls": CALLS["n"]}


async def run_cached(options: dict[str, Any], operations: list[dict[str, Any]]) -> dict[str, Any]:
    """Run one ``@cached`` scenario and record every operation.

    Args:
        options (dict[str, Any]): The JSON-able options of the scenario;
            ``tags`` is a list, or ``{"per_call": prefix}`` for
            ``[prefix + user_id, "all"]``; ``skip_user_id`` and
            ``key_builder`` pick the predicate and the custom builder.
        operations (list[dict[str, Any]]): ``call`` / ``invalidate_*`` /
            ``raw_set`` steps.

    Returns:
        dict[str, Any]: The options and the operations with their answers.
    """
    flush()
    CALLS["n"] = 0
    manager = AsyncRedisManager(redis_url())
    await manager.connect()
    tags: Any = options.get("tags")
    if isinstance(tags, dict):
        prefix: str = tags["per_call"]
        tags = lambda args, kwargs: [f"{prefix}{kwargs['user_id']}", "all"]  # noqa: E731
    skip: Callable[[tuple[Any, ...], dict[str, Any]], bool] | None = None
    if "skip_user_id" in options:
        skip_id: int = options["skip_user_id"]
        skip = lambda args, kwargs: kwargs.get("user_id") == skip_id  # noqa: E731
    key_builder: Callable[[str, tuple[Any, ...], dict[str, Any]], str] | None = None
    if options.get("key_builder"):
        key_builder = lambda name, args, kwargs: f"{name}/{kwargs['user_id']}"  # noqa: E731
    decorate = cached(
        manager,
        ttl=options["ttl"],
        key_prefix=options["key_prefix"],
        namespace=options.get("namespace"),
        tags=tags,
        skip_cache=skip,
        key_builder=key_builder,
    )
    functions: dict[str, Callable[..., Awaitable[Any]]] = {
        "get_profile": decorate(get_profile),
        "lookup": decorate(lookup),
    }
    invalidator = CacheInvalidator(manager, key_prefix=options["key_prefix"])
    recorded: list[dict[str, Any]] = []
    for operation in operations:
        step: dict[str, Any] = dict(operation)
        op: str = operation["op"]
        if op == "call":
            step["result"] = await functions[operation["func"]](*operation["args"], **operation["kwargs"])
        elif op == "raw_set":
            raw_set(operation["key"], operation["value"])
        elif op == "invalidate_namespace":
            step["deleted"] = await invalidator.invalidate_namespace(operation["name"])
        elif op == "invalidate_tag":
            step["deleted"] = await invalidator.invalidate_tag(operation["name"])
        elif op == "invalidate_tags":
            step["deleted"] = await invalidator.invalidate_tags(*operation["names"])
        elif op == "invalidate_keys":
            step["deleted"] = await invalidator.invalidate_keys(*operation["keys"])
        step["redis"] = dump()
        recorded.append(step)
    await manager.disconnect()
    return {"options": options, "operations": recorded}


def profile_key(prefix: str, user_id: int) -> str:
    """Return the entry key of ``get_profile(user_id=...)``.

    Args:
        prefix (str): The cache's ``key_prefix``.
        user_id (int): The argument.

    Returns:
        str: The full Redis key.
    """
    return prefix + _default_key_builder("get_profile", (), {"user_id": user_id})


def call(user_id: int) -> dict[str, Any]:
    """Return a ``get_profile`` call step.

    Args:
        user_id (int): The argument.

    Returns:
        dict[str, Any]: The step.
    """
    return {"op": "call", "func": "get_profile", "args": [], "kwargs": {"user_id": user_id}}


CACHED_SCENARIOS: list[tuple[str, dict[str, Any], list[dict[str, Any]]]] = [
    (
        "labels",
        {"ttl": 60, "key_prefix": "users:", "namespace": "profiles", "tags": {"per_call": "user:"}},
        [
            call(1),
            call(1),
            call(2),
            {"op": "invalidate_tag", "name": "user:1"},
            call(1),
            {"op": "invalidate_tags", "names": ["user:1", "user:2", "user:9"]},
            call(1),
            call(2),
            {"op": "invalidate_tags", "names": []},
            {"op": "invalidate_namespace", "name": "profiles"},
            call(1),
            {"op": "invalidate_keys", "keys": []},
            {"op": "invalidate_keys", "keys": [profile_key("users:", 1), "users:missing"]},
            call(3),
            {"op": "invalidate_tag", "name": "all"},
        ],
    ),
    ("no_ttl", {"ttl": 0, "key_prefix": "", "tags": ["t", "u"]}, [call(1), call(1)]),
    (
        "corrupt",
        {"ttl": 60, "key_prefix": "c:"},
        [{"op": "raw_set", "key": profile_key("c:", 1), "value": "not json"}, call(1), call(1)],
    ),
    ("skip", {"ttl": 60, "key_prefix": "s:", "skip_user_id": 0, "namespace": "n"}, [call(0), call(0), call(1)]),
    ("key_builder", {"ttl": 45, "key_prefix": "kb:", "key_builder": True}, [call(5), call(5)]),
    (
        "positional",
        {"ttl": 30, "key_prefix": "p:"},
        [
            {"op": "call", "func": "lookup", "args": ["BR"], "kwargs": {"lang": "pt-BR"}},
            {"op": "call", "func": "lookup", "args": ["BR"], "kwargs": {"lang": "pt-BR"}},
            {"op": "call", "func": "lookup", "args": ["BR"], "kwargs": {}},
        ],
    ),
]
"""``(name, options, operations)`` of every ``@cached`` scenario."""


async def record_rate_limit_store() -> dict[str, Any]:
    """Run ``RedisRateLimitStore`` hits and record answers and Redis contents.

    Returns:
        dict[str, Any]: The script SHA-1 and the scenarios.
    """
    scenarios: list[dict[str, Any]] = []
    for namespace, key, max_requests, window, hits in (
        (None, "client-a", 3, 60.0, 4),
        ("rl", "client-b", 1, 90.25, 2),
    ):
        flush()
        manager = AsyncRedisManager(redis_url())
        await manager.connect()
        kwargs: dict[str, Any] = {} if namespace is None else {"namespace": namespace}
        store = RedisRateLimitStore(manager.client, **kwargs)
        results: list[dict[str, Any]] = []
        for _ in range(hits):
            results.append(dataclasses.asdict(await store.hit(key, max_requests, window)))
        scenarios.append(
            {
                "namespace": namespace,
                "key": key,
                "max_requests": max_requests,
                "window_seconds": window,
                "results": results,
                "redis": dump(),
            }
        )
        await manager.disconnect()
    return {
        "script_sha1": hashlib.sha1(_SLIDING_WINDOW_LUA.encode()).hexdigest(),
        "scenarios": scenarios,
    }


async def record_throttle() -> list[dict[str, Any]]:
    """Run ``AttemptThrottle`` over the Redis client.

    Returns:
        list[dict[str, Any]]: Every operation with its answer and the dump.
    """
    flush()
    manager = AsyncRedisManager(redis_url())
    await manager.connect()
    throttles: dict[str, AttemptThrottle] = {
        "default": AttemptThrottle(manager.client, max_attempts=3, window_seconds=60),
        "login": AttemptThrottle(manager.client, max_attempts=2, window_seconds=900, namespace="login"),
    }
    operations: list[tuple[str, str, str]] = [
        ("default", "status", "k"),
        ("default", "hit", "k"),
        ("default", "hit", "k"),
        ("default", "hit", "k"),
        ("default", "status", "k"),
        ("default", "reserve", "k"),
        ("default", "release", "k"),
        ("default", "status", "k"),
        ("default", "reset", "k"),
        ("default", "status", "k"),
        ("default", "reserve", "k"),
        ("default", "release", "k"),
        ("default", "release", "k"),
        ("login", "reserve", "ana"),
        ("login", "raise_if_blocked", "ana"),
        ("login", "hit", "ana"),
        ("login", "raise_if_blocked", "ana"),
    ]
    recorded: list[dict[str, Any]] = []
    for throttle_name, op, key in operations:
        throttle: AttemptThrottle = throttles[throttle_name]
        step: dict[str, Any] = {"throttle": throttle_name, "op": op, "key": key}
        try:
            answer: Any = await getattr(throttle, op)(key)
            step["result"] = None if answer is None else dataclasses.asdict(answer)
        except TooManyRequestsException as exc:
            step["refused"] = {"status": exc.status_code, "retry_after_seconds": exc.details["retry_after_seconds"]}
        step["redis"] = dump()
        recorded.append(step)
    await manager.disconnect()
    return recorded


async def record_ban() -> list[dict[str, Any]]:
    """Run ``RedisBanStore`` operations.

    Returns:
        list[dict[str, Any]]: Every operation with its answer and the dump.
    """
    flush()
    manager = AsyncRedisManager(redis_url())
    await manager.connect()
    stores: dict[str, RedisBanStore] = {
        "default": RedisBanStore(manager.client),
        "custom": RedisBanStore(manager.client, prefix="ban:"),
    }
    operations: list[dict[str, Any]] = [
        {"store": "default", "op": "is_banned", "ip": "203.0.113.7"},
        {"store": "default", "op": "ban", "ip": "203.0.113.7", "ttl_seconds": 86400, "reason": "/.env?x=1"},
        {"store": "default", "op": "is_banned", "ip": "203.0.113.7"},
        {"store": "custom", "op": "is_banned", "ip": "203.0.113.7"},
        {"store": "custom", "op": "ban", "ip": "2001:db8::1", "ttl_seconds": 60, "reason": "/wp-login.php"},
        {"store": "custom", "op": "is_banned", "ip": "2001:db8::1"},
    ]
    recorded: list[dict[str, Any]] = []
    for operation in operations:
        store: RedisBanStore = stores[operation["store"]]
        step: dict[str, Any] = dict(operation)
        if operation["op"] == "ban":
            await store.ban(operation["ip"], ttl_seconds=operation["ttl_seconds"], reason=operation["reason"])
        else:
            step["result"] = await store.is_banned(operation["ip"])
        step["redis"] = dump()
        recorded.append(step)
    await manager.disconnect()
    return recorded


def describe(response: CachedResponse | None) -> dict[str, Any] | None:
    """Return the JSON form of a cached response.

    Args:
        response (CachedResponse | None): The response read back.

    Returns:
        dict[str, Any] | None: Status, headers, body in hex and fingerprint.
    """
    if response is None:
        return None
    return {
        "status_code": response.status_code,
        "headers": [list(pair) for pair in response.headers],
        "body_hex": response.body.hex(),
        "fingerprint": response.fingerprint,
    }


async def record_idempotency_store() -> list[dict[str, Any]]:
    """Run ``RedisIdempotencyStore`` writes and reads.

    Returns:
        list[dict[str, Any]]: Every operation with its answer and the dump.
    """
    flush()
    manager = AsyncRedisManager(redis_url())
    await manager.connect()
    stores: dict[str, RedisIdempotencyStore] = {
        "default": RedisIdempotencyStore(manager.client),
        "custom": RedisIdempotencyStore(manager.client, prefix="idem2:"),
    }
    response: dict[str, Any] = {
        "status_code": 201,
        "headers": [
            ["content-type", "application/json"],
            ["x-name", "Zoë"],
            ["x-dup", "1"],
            ["x-dup", "2"],
        ],
        "body_hex": (b'{"id":1}' + bytes([0, 255, 10])).hex(),
        "fingerprint": "f" * 64,
    }
    operations: list[dict[str, Any]] = [
        {"store": "default", "op": "get", "key": "k1"},
        {"store": "default", "op": "set", "key": "k1", "response": response, "ttl_seconds": 60},
        {"store": "default", "op": "get", "key": "k1"},
        {"store": "custom", "op": "set", "key": "k1", "response": {**response, "body_hex": ""}, "ttl_seconds": 5},
        {"store": "custom", "op": "get", "key": "k1"},
        {
            "store": "default",
            "op": "raw_set",
            "key": "idem:legacy",
            "value": '{"status_code": 200, "headers": [], "body_b64": "aGk=", "media_type": "text/plain"}',
        },
        {"store": "default", "op": "get", "key": "legacy"},
        {
            "store": "default",
            "op": "raw_set",
            "key": "idem:odd",
            "value": '{"status_code": 204, "headers": [["a", "b"]], "body_b64": "a G\\nk=", "fingerprint": null}',
        },
        {"store": "default", "op": "get", "key": "odd"},
        {
            "store": "default",
            "op": "raw_set",
            "key": "idem:number",
            "value": '{"status_code": 200, "headers": [], "body_b64": "", "fingerprint": 5}',
        },
        {"store": "default", "op": "get", "key": "number"},
        {"store": "default", "op": "raw_set", "key": "idem:pad", "value": '{"status_code": 200, "headers": [], "body_b64": "aGk"}'},
        {"store": "default", "op": "get", "key": "pad"},
        {"store": "default", "op": "raw_set", "key": "idem:garbage", "value": "not json"},
        {"store": "default", "op": "get", "key": "garbage"},
    ]
    recorded: list[dict[str, Any]] = []
    for operation in operations:
        store: RedisIdempotencyStore = stores[operation["store"]]
        step: dict[str, Any] = dict(operation)
        op: str = operation["op"]
        if op == "set":
            data: dict[str, Any] = operation["response"]
            await store.set(
                operation["key"],
                CachedResponse(
                    status_code=data["status_code"],
                    headers=[tuple(pair) for pair in data["headers"]],
                    body=bytes.fromhex(data["body_hex"]),
                    media_type=None,
                    fingerprint=data["fingerprint"],
                ),
                ttl_seconds=operation["ttl_seconds"],
            )
        elif op == "raw_set":
            raw_set(operation["key"], operation["value"])
        else:
            try:
                step["result"] = describe(await store.get(operation["key"]))
            except Exception:  # noqa: BLE001
                step["error"] = True
        step["redis"] = dump()
        recorded.append(step)
    await manager.disconnect()
    return recorded


async def record_fail_open() -> list[dict[str, Any]]:
    """Run the stores against a closed port and an unconnected manager.

    Returns:
        list[dict[str, Any]]: What each store answers, or ``error``.
    """
    closed = AsyncRedisManager(CLOSED_URL)
    await closed.connect()
    unconnected = AsyncRedisManager(redis_url())
    recorded: list[dict[str, Any]] = []
    for target, manager_proxy in (("closed", closed.client_proxy), ("unconnected", unconnected.client_proxy)):
        for fail_open in (True, False):
            store = RedisRateLimitStore(manager_proxy, fail_open=fail_open)
            step: dict[str, Any] = {"target": target, "store": "rate_limit", "fail_open": fail_open}
            try:
                step["result"] = dataclasses.asdict(await store.hit("k", 5, 60.0))
            except Exception:  # noqa: BLE001
                step["error"] = True
            recorded.append(step)
        for fail_open in (True, False):
            throttle = AttemptThrottle(manager_proxy, max_attempts=3, window_seconds=60, fail_open=fail_open)
            step = {"target": target, "store": "throttle", "fail_open": fail_open}
            try:
                step["result"] = dataclasses.asdict(await throttle.hit("k"))
            except Exception:  # noqa: BLE001
                step["error"] = True
            recorded.append(step)
        step = {"target": target, "store": "health_check"}
        step["result"] = await (closed if target == "closed" else unconnected).health_check()
        recorded.append(step)
    await closed.disconnect()
    return recorded


def record_cache() -> dict[str, Any]:
    """Record every section of ``cache.json``.

    Returns:
        dict[str, Any]: The fixture.
    """
    keys: list[dict[str, Any]] = [
        {"name": name, "args": args, "kwargs": kwargs, "key": _default_key_builder(name, tuple(args), kwargs)}
        for name, args, kwargs in KEY_CASES
    ]
    cached_scenarios: list[dict[str, Any]] = [
        {"name": name, **asyncio.run(run_cached(options, operations))} for name, options, operations in CACHED_SCENARIOS
    ]
    fixture: dict[str, Any] = {
        "keys": keys,
        "cached": cached_scenarios,
        "rate_limit": asyncio.run(record_rate_limit_store()),
        "throttle": asyncio.run(record_throttle()),
        "ban": asyncio.run(record_ban()),
        "idempotency": asyncio.run(record_idempotency_store()),
        "fail_open": asyncio.run(record_fail_open()),
    }
    flush()
    return fixture
