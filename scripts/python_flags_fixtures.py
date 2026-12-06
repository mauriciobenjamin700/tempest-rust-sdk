"""Record the Python SDK's feature flags for the Rust ``flags`` contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/flags.json``. Needs
``TEMPEST_TEST_REDIS_URL`` (``scripts/with_redis.sh``); every Redis scenario
flushes database 0 first. Sections:

- ``coerce``: what ``coerce_flag`` answers for each raw value.
- ``scenarios``: a backend (memory, env, Redis, composite or a failing one)
  under a ``FeatureFlags`` service, and a list of operations on the backend
  or the service, each with its answer or its error. Redis scenarios also
  record the database after every operation (key, type, ``TTL``, fields).
- ``guard``: requests to a FastAPI app whose routes depend on
  ``make_flag_dependency``, with status, ``content-type`` and raw body. A
  case may send a JSON ``payload`` and toggle a flag before its request.

The Python flags module has no percentage rollout and no per-user or
per-attribute rules: a flag is a boolean per name, so the fixture records
only that.
"""

import asyncio
from typing import Any

import redis as redis_sync
from fastapi import APIRouter, Depends, FastAPI
from fastapi.testclient import TestClient
from pydantic import BaseModel

from python_cache_fixtures import dump, flush, redis_url
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.cache import AsyncRedisManager
from tempest_fastapi_sdk.flags import (
    CompositeFeatureFlagBackend,
    EnvFeatureFlagBackend,
    FeatureFlagBackend,
    FeatureFlags,
    MemoryFeatureFlagBackend,
    RedisFeatureFlagBackend,
    coerce_flag,
    make_flag_dependency,
)

COERCE_CASES: list[str] = [
    "1",
    "true",
    "TRUE",
    "True",
    "yes",
    "YES",
    "on",
    "On",
    "t",
    "T",
    "y",
    "Y",
    "  true  ",
    "\ttrue\n",
    "\x1ftrue\x1c",
    " on　",
    " yes\u0085",
    "0",
    "false",
    "no",
    "off",
    "",
    "   ",
    "1.0",
    "tru",
    "truee",
    "enabled",
    "ı",
    "İ",
    "ｔrue",
    "​true",
    "y es",
]
"""Raw values handed to ``coerce_flag``."""

ENVIRON: dict[str, str] = {
    "FEATURE_NEW_CHECKOUT": "true",
    "FEATURE_DARK_MODE": " 0 ",
    "FEATURE_BETA": "yes",
    "FEATURE_STRASSE": "on",
    "FEATURE_FIX": "1",
    "FEATURE_ΣΑΣ": "t",
    "FEATURE_İX": "y",
    "FEATURE_": "1",
    "feature_lower": "1",
    "FEATURES_X": "1",
    "APP_FEATURE_Y": "1",
    "FLAG_ONE": "true",
    "FLAG_TWO": "off",
}
"""The environment of the env backend scenarios."""

ENV_NAMES: list[str] = [
    "new_checkout",
    "NEW_CHECKOUT",
    "dark_mode",
    "beta",
    "straße",
    "ﬁx",
    "σας",
    "ΣΑΣ",
    "missing",
    "",
    "lower",
    "s_x",
]
"""Flag names read from the env backend."""


class FailingBackend:
    """A backend whose every operation raises, like a store that is down."""

    async def get(self, name: str) -> bool | None:
        """Raise.

        Args:
            name (str): The flag name.

        Raises:
            RuntimeError: Always.
        """
        raise RuntimeError("backend down")

    async def set(self, name: str, enabled: bool) -> None:
        """Raise.

        Args:
            name (str): The flag name.
            enabled (bool): The value.

        Raises:
            RuntimeError: Always.
        """
        raise RuntimeError("backend down")

    async def all(self) -> dict[str, bool]:
        """Raise.

        Raises:
            RuntimeError: Always.
        """
        raise RuntimeError("backend down")


def _ops_service(name: str) -> list[dict[str, Any]]:
    """Return the service operations every writable scenario runs.

    Args:
        name (str): A flag name the scenario does not seed.

    Returns:
        list[dict[str, Any]]: The operations.
    """
    return [
        {"op": "is_enabled", "name": name},
        {"op": "is_enabled", "name": name, "default": True},
        {"op": "is_enabled", "name": name, "default": False},
        {"op": "enable", "name": name},
        {"op": "is_enabled", "name": name, "default": False},
        {"op": "disable", "name": name},
        {"op": "is_enabled", "name": name, "default": True},
        {"op": "set", "name": name, "enabled": True},
        {"op": "get", "name": name},
        {"op": "backend_set", "name": name, "enabled": False},
        {"op": "get", "name": name},
        {"op": "all"},
    ]


SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "memory",
        "backend": {"kind": "memory", "initial": {"on": True, "off": False}},
        "default": False,
        "ops": [
            {"op": "get", "name": "on"},
            {"op": "get", "name": "off"},
            {"op": "get", "name": "missing"},
            {"op": "is_enabled", "name": "off", "default": True},
            {"op": "all"},
            *_ops_service("new"),
        ],
    },
    {
        "name": "memory default on",
        "backend": {"kind": "memory", "initial": {}},
        "default": True,
        "ops": [
            {"op": "all"},
            {"op": "is_enabled", "name": "x"},
            {"op": "is_enabled", "name": "x", "default": False},
            {"op": "disable", "name": "x"},
            {"op": "is_enabled", "name": "x"},
            {"op": "all"},
        ],
    },
    {
        "name": "env",
        "backend": {"kind": "env", "environ": ENVIRON},
        "default": False,
        "ops": [
            *({"op": "get", "name": name} for name in ENV_NAMES),
            {"op": "is_enabled", "name": "dark_mode", "default": True},
            {"op": "is_enabled", "name": "missing", "default": True},
            {"op": "all"},
            {"op": "set", "name": "beta", "enabled": False},
            {"op": "enable", "name": "x"},
            {"op": "backend_set", "name": "x", "enabled": True},
        ],
    },
    {
        "name": "env custom prefix",
        "backend": {"kind": "env", "environ": ENVIRON, "prefix": "FLAG_"},
        "default": False,
        "ops": [
            {"op": "get", "name": "one"},
            {"op": "get", "name": "two"},
            {"op": "get", "name": "new_checkout"},
            {"op": "all"},
        ],
    },
    {
        "name": "env empty prefix",
        "backend": {"kind": "env", "environ": {"A": "1", "B_C": "no"}, "prefix": ""},
        "default": False,
        "ops": [{"op": "get", "name": "a"}, {"op": "get", "name": "b_c"}, {"op": "all"}],
    },
    {
        "name": "composite memory over env",
        "backend": {
            "kind": "composite",
            "layers": [
                {"kind": "memory", "initial": {"beta": False, "only_memory": True}},
                {"kind": "env", "environ": ENVIRON},
            ],
        },
        "default": False,
        "ops": [
            {"op": "get", "name": "beta"},
            {"op": "get", "name": "new_checkout"},
            {"op": "get", "name": "only_memory"},
            {"op": "get", "name": "missing"},
            {"op": "all"},
            {"op": "disable", "name": "new_checkout"},
            {"op": "get", "name": "new_checkout"},
            {"op": "all"},
        ],
    },
    {
        "name": "composite env over memory",
        "backend": {
            "kind": "composite",
            "layers": [
                {"kind": "env", "environ": ENVIRON},
                {"kind": "memory", "initial": {"beta": False, "dark_mode": True}},
            ],
        },
        "default": False,
        "ops": [
            {"op": "get", "name": "beta"},
            {"op": "get", "name": "dark_mode"},
            {"op": "enable", "name": "beta"},
            {"op": "get", "name": "beta"},
            {"op": "all"},
        ],
    },
    {
        "name": "composite read-only",
        "backend": {
            "kind": "composite",
            "layers": [{"kind": "env", "environ": ENVIRON}, {"kind": "env", "environ": {"FEATURE_Z": "1"}}],
        },
        "default": False,
        "ops": [{"op": "get", "name": "z"}, {"op": "enable", "name": "z"}, {"op": "all"}],
    },
    {
        "name": "composite empty",
        "backend": {"kind": "composite", "layers": []},
        "default": True,
        "ops": [
            {"op": "get", "name": "x"},
            {"op": "is_enabled", "name": "x"},
            {"op": "all"},
            {"op": "enable", "name": "x"},
        ],
    },
    {
        "name": "composite over failing",
        "backend": {
            "kind": "composite",
            "layers": [{"kind": "memory", "initial": {"a": True}}, {"kind": "failing"}],
        },
        "default": False,
        "ops": [
            {"op": "get", "name": "a"},
            {"op": "get", "name": "b"},
            {"op": "enable", "name": "b"},
            {"op": "all"},
        ],
    },
    {
        "name": "composite read-only then failing",
        "backend": {
            "kind": "composite",
            "layers": [{"kind": "env", "environ": {}}, {"kind": "failing"}, {"kind": "memory", "initial": {}}],
        },
        "default": False,
        "ops": [{"op": "enable", "name": "a"}],
    },
    {
        "name": "redis",
        "backend": {"kind": "redis"},
        "default": False,
        "ops": [
            {"op": "all"},
            {"op": "get", "name": "x"},
            *_ops_service("new_checkout"),
            {"op": "enable", "name": "beta"},
            {"op": "all"},
        ],
    },
    {
        "name": "redis custom key",
        "backend": {"kind": "redis", "key": "app:flags"},
        "default": False,
        "ops": [
            {"op": "enable", "name": "a"},
            {"op": "disable", "name": "b"},
            {"op": "enable", "name": "ü ñ"},
            {"op": "all"},
        ],
    },
    {
        "name": "redis written by hand",
        "backend": {"kind": "redis"},
        "default": False,
        "ops": [
            {"op": "raw_hset", "field": "yes", "value": " YES "},
            {"op": "raw_hset", "field": "garbage", "value": "maybe"},
            {"op": "raw_hset", "field": "empty", "value": ""},
            {"op": "raw_hset", "field": "space", "value": " on"},
            {"op": "get", "name": "yes"},
            {"op": "get", "name": "garbage"},
            {"op": "get", "name": "empty"},
            {"op": "get", "name": "space"},
            {"op": "is_enabled", "name": "empty", "default": True},
            {"op": "all"},
        ],
    },
    {
        "name": "redis over env",
        "backend": {"kind": "composite", "layers": [{"kind": "redis"}, {"kind": "env", "environ": ENVIRON}]},
        "default": False,
        "ops": [
            {"op": "get", "name": "new_checkout"},
            {"op": "disable", "name": "new_checkout"},
            {"op": "get", "name": "new_checkout"},
            {"op": "all"},
        ],
    },
    {
        "name": "redis unconnected",
        "backend": {"kind": "unconnected"},
        "default": False,
        "ops": [
            {"op": "get", "name": "x"},
            {"op": "is_enabled", "name": "x"},
            {"op": "enable", "name": "x"},
            {"op": "all"},
        ],
    },
    {
        "name": "failing",
        "backend": {"kind": "failing"},
        "default": True,
        "ops": [{"op": "is_enabled", "name": "x"}, {"op": "enable", "name": "x"}, {"op": "all"}],
    },
]
"""Every backend scenario."""


def _build(spec: dict[str, Any], manager: AsyncRedisManager, unconnected: AsyncRedisManager) -> FeatureFlagBackend:
    """Build the backend a scenario describes.

    Args:
        spec (dict[str, Any]): The backend description.
        manager (AsyncRedisManager): The connected manager.
        unconnected (AsyncRedisManager): A manager never connected.

    Returns:
        FeatureFlagBackend: The backend.
    """
    kind: str = spec["kind"]
    if kind == "memory":
        return MemoryFeatureFlagBackend(spec["initial"])
    if kind == "env":
        return EnvFeatureFlagBackend(environ=spec["environ"], prefix=spec.get("prefix", "FEATURE_"))
    if kind == "redis":
        return RedisFeatureFlagBackend(manager.client_proxy, key=spec.get("key", "feature_flags"))
    if kind == "unconnected":
        return RedisFeatureFlagBackend(unconnected.client_proxy)
    if kind == "failing":
        return FailingBackend()
    return CompositeFeatureFlagBackend([_build(layer, manager, unconnected) for layer in spec["layers"]])


def _uses_redis(spec: dict[str, Any]) -> bool:
    """Return whether a backend description stores in the live Redis.

    Args:
        spec (dict[str, Any]): The backend description.

    Returns:
        bool: ``True`` for a Redis backend at any depth.
    """
    if spec["kind"] == "composite":
        return any(_uses_redis(layer) for layer in spec["layers"])
    return spec["kind"] == "redis"


async def _run(operation: dict[str, Any], backend: FeatureFlagBackend, flags: FeatureFlags) -> Any:
    """Run one operation.

    Args:
        operation (dict[str, Any]): The operation.
        backend (FeatureFlagBackend): The scenario backend.
        flags (FeatureFlags): The service over it.

    Returns:
        Any: The answer, ``None`` for writes.
    """
    op: str = operation["op"]
    if op == "get":
        return await backend.get(operation["name"])
    if op == "backend_set":
        return await backend.set(operation["name"], operation["enabled"])
    if op == "is_enabled":
        return await flags.is_enabled(operation["name"], default=operation.get("default"))
    if op == "enable":
        return await flags.enable(operation["name"])
    if op == "disable":
        return await flags.disable(operation["name"])
    if op == "set":
        return await flags.set(operation["name"], operation["enabled"])
    if op == "raw_hset":
        redis_sync.Redis.from_url(redis_url()).hset("feature_flags", operation["field"], operation["value"])
        return None
    return await flags.all()


async def run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run every operation of a scenario.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario with each operation's answer, error and
        (for Redis) dump.
    """
    flush()
    manager = AsyncRedisManager(redis_url())
    await manager.connect()
    unconnected = AsyncRedisManager(redis_url())
    backend: FeatureFlagBackend = _build(scenario["backend"], manager, unconnected)
    flags = FeatureFlags(backend, default=scenario["default"])
    with_redis: bool = _uses_redis(scenario["backend"])
    steps: list[dict[str, Any]] = []
    for operation in scenario["ops"]:
        step: dict[str, Any] = dict(operation)
        try:
            step["result"] = await _run(operation, backend, flags)
        except NotImplementedError as error:
            step["error"] = {"type": "NotImplementedError", "message": str(error)}
        except Exception as error:  # noqa: BLE001
            step["error"] = {"type": "backend", "message": type(error).__name__}
        if with_redis:
            step["redis"] = dump()
        steps.append(step)
    await manager.disconnect()
    return {**scenario, "ops": steps}


class Item(BaseModel):
    """A body for the gated ``POST`` route."""

    name: str


GUARD_CASES: list[dict[str, Any]] = [
    {"method": "GET", "path": "/on"},
    {"method": "GET", "path": "/off"},
    {"method": "GET", "path": "/unknown"},
    {"method": "GET", "path": "/kill"},
    {"method": "GET", "path": "/kill-on"},
    {"method": "GET", "path": "/forbidden"},
    {"method": "GET", "path": "/teapot"},
    {"method": "GET", "path": "/empty-detail"},
    {"method": "GET", "path": "/default-on"},
    {"method": "GET", "path": "/broken"},
    {"method": "GET", "path": "/router/a"},
    {"method": "GET", "path": "/router/b"},
    {"method": "POST", "path": "/body", "payload": "{not json"},
    {"method": "POST", "path": "/body", "payload": "{}"},
    {"method": "POST", "path": "/body", "payload": '{"name": "x"}'},
    {"method": "GET", "path": "/toggle"},
    {"method": "GET", "path": "/toggle", "before": {"op": "enable", "name": "toggle"}},
    {"method": "GET", "path": "/router/a", "before": {"op": "enable", "name": "router"}},
    {"method": "GET", "path": "/toggle", "before": {"op": "disable", "name": "toggle"}},
]
"""Requests to the gated app, in order; ``before`` toggles a flag first."""


def guard_app(flags: FeatureFlags, default_on: FeatureFlags, broken: FeatureFlags) -> FastAPI:
    """Build the FastAPI app of the guard cases.

    Args:
        flags (FeatureFlags): The service most routes gate on.
        default_on (FeatureFlags): A service whose unset flags are on.
        broken (FeatureFlags): A service over a failing backend.

    Returns:
        FastAPI: The app.
    """
    app = FastAPI()
    register_exception_handlers(app)

    def ok() -> dict[str, bool]:
        return {"ok": True}

    gates: list[tuple[str, Any]] = [
        ("/on", make_flag_dependency(flags, "on")),
        ("/off", make_flag_dependency(flags, "off")),
        ("/unknown", make_flag_dependency(flags, "missing")),
        ("/kill", make_flag_dependency(flags, "off", enabled=False)),
        ("/kill-on", make_flag_dependency(flags, "on", enabled=False)),
        ("/forbidden", make_flag_dependency(flags, "off", status_code=403, detail="Nope", code="NOPE")),
        ("/teapot", make_flag_dependency(flags, "off", status_code=418, detail="Short and stout")),
        ("/empty-detail", make_flag_dependency(flags, "off", detail="")),
        ("/default-on", make_flag_dependency(default_on, "missing")),
        ("/broken", make_flag_dependency(broken, "x")),
        ("/toggle", make_flag_dependency(flags, "toggle")),
    ]
    for path, gate in gates:
        app.add_api_route(path, ok, methods=["GET"], dependencies=[Depends(gate)])

    async def create(item: Item) -> dict[str, str]:
        return {"name": item.name}

    app.add_api_route("/body", create, methods=["POST"], dependencies=[Depends(make_flag_dependency(flags, "off"))])
    router = APIRouter(prefix="/router", dependencies=[Depends(make_flag_dependency(flags, "router"))])
    router.add_api_route("/a", ok, methods=["GET"])
    router.add_api_route("/b", ok, methods=["GET"])
    app.include_router(router)
    return app


def record_guard() -> list[dict[str, Any]]:
    """Send every guard case to the gated app.

    Returns:
        list[dict[str, Any]]: Each case with status, ``content-type`` and
        raw body.
    """
    flags = FeatureFlags(MemoryFeatureFlagBackend({"on": True, "off": False}))
    default_on = FeatureFlags(MemoryFeatureFlagBackend(), default=True)
    broken = FeatureFlags(FailingBackend())
    client = TestClient(guard_app(flags, default_on, broken), raise_server_exceptions=False)
    recorded: list[dict[str, Any]] = []
    for case in GUARD_CASES:
        before: dict[str, Any] | None = case.get("before")
        if before is not None:
            asyncio.run(flags.set(before["name"], before["op"] == "enable"))
        headers: dict[str, str] = {"content-type": "application/json"} if "payload" in case else {}
        response = client.request(case["method"], case["path"], content=case.get("payload"), headers=headers)
        recorded.append(
            {
                **case,
                "status": response.status_code,
                "content_type": response.headers.get("content-type"),
                "body": response.text,
            }
        )
    return recorded


def record_flags() -> dict[str, Any]:
    """Record every section of ``flags.json``.

    Returns:
        dict[str, Any]: The fixture.
    """
    fixture: dict[str, Any] = {
        "coerce": [{"value": value, "expected": coerce_flag(value)} for value in COERCE_CASES],
        "scenarios": [asyncio.run(run_scenario(scenario)) for scenario in SCENARIOS],
        "guard": record_guard(),
    }
    flush()
    return fixture
