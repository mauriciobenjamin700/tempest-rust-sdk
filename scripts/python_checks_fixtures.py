"""Record the Python system checks for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/checks.json``:

- ``contexts``: every built-in check, the default registry by tag and
  ``run_system_checks`` at two thresholds, against plain objects
  (``SimpleNamespace``, recorded as their attributes) and against a
  settings class composed of the SDK mixins (recorded as its environment);
- ``registry``: a registry of hand-written checks run by tag and with
  every ``fail_level``.
"""

from types import SimpleNamespace
from typing import Any

from tempest_fastapi_sdk.checks import (
    CheckLevelEnum,
    CheckMessage,
    CheckRegistry,
    SystemCheckError,
    critical,
    debug,
    error,
    info,
    run_checks,
    run_system_checks,
    warning,
)
from tempest_fastapi_sdk.checks.builtins import (
    check_bind_host,
    check_cors,
    check_database,
    check_debug,
    check_secrets,
)
from tempest_fastapi_sdk.settings import BaseAppSettings
from tempest_fastapi_sdk.settings.mixins import (
    CORSSettings,
    DatabaseSettings,
    JWTSettings,
    ServerSettings,
    TokenSettings,
)

from python_settings_fixtures import _environment


class ChecksSettings(
    TokenSettings, CORSSettings, JWTSettings, DatabaseSettings, ServerSettings, BaseAppSettings
):
    """The mixins whose fields the built-in checks read."""


NAMESPACES: list[dict[str, Any] | None] = [
    None,
    {},
    {"JWT_SECRET": "", "SECRET_KEY": "short", "TOKEN_SECRET": "x" * 32, "JWT_SECRET_KEY": 12345},
    {"JWT_SECRET": "ç" * 31, "SECRET_KEY": ["a"], "TOKEN_SECRET": None},
    {"DEBUG": True, "SERVER_DEBUG": None},
    {"SERVER_DEBUG": False, "DEBUG": True},
    {"DEBUG": 1, "DATABASE_URL": "sqlite:///x.db"},
    {"DB_URL": "sqlite+aiosqlite:///./app.db"},
    {"database_url": "postgresql://db/app", "DEBUG": False},
    {"CORS_ORIGINS": "*", "ALLOW_CREDENTIALS": "yes"},
    {"ALLOW_ORIGINS": ["https://a.example", "*"], "CORS_ALLOW_CREDENTIALS": True},
    {"CORS_ORIGINS": ["https://a.example"], "CORS_ALLOW_CREDENTIALS": True},
    {"CORS_ORIGINS": "*", "CORS_ALLOW_CREDENTIALS": 0},
    {"HOST": "0.0.0.0"},
    {"SERVER_HOST": "127.0.0.1", "HOST": "0.0.0.0"},
]
"""Plain objects: ``None`` is the missing context."""

SETTINGS_ENVS: list[dict[str, str]] = [
    {},
    {
        "SERVER_DEBUG": "true",
        "SERVER_HOST": "0.0.0.0",
        "JWT_SECRET": "y" * 40,
        "TOKEN_SECRET": "short",
        "CORS_ORIGINS": '["*"]',
        "CORS_ALLOW_CREDENTIALS": "true",
    },
    {"DATABASE_URL": "postgresql+asyncpg://db/app", "TOKEN_SECRET": "z" * 32, "JWT_SECRET": "w" * 32},
]
"""Environments of :class:`ChecksSettings`."""

BUILTINS: dict[str, Any] = {
    "check_secrets": check_secrets,
    "check_debug": check_debug,
    "check_cors": check_cors,
    "check_database": check_database,
    "check_bind_host": check_bind_host,
}

TAG_SETS: list[list[str] | None] = [None, ["security"], ["deployment", "database"], []]


def dump(message: CheckMessage) -> dict[str, Any]:
    """One message as JSON.

    Args:
        message (CheckMessage): The message.

    Returns:
        dict[str, Any]: Its fields and its ``str()``.
    """
    return {
        "level": int(message.level),
        "name": message.level.name,
        "message": message.message,
        "hint": message.hint,
        "id": message.id,
        "text": str(message),
    }


def system(context: object, fail_level: CheckLevelEnum, registry: CheckRegistry | None = None) -> dict[str, Any]:
    """Run ``run_system_checks`` and record the outcome.

    Args:
        context (object): The context.
        fail_level (CheckLevelEnum): The threshold.
        registry (CheckRegistry | None): The registry, default when ``None``.

    Returns:
        dict[str, Any]: The messages, or the error text and its messages.
    """
    try:
        messages = run_system_checks(context, fail_level=fail_level, registry=registry)
    except SystemCheckError as failure:
        return {"error": str(failure), "messages": [dump(m) for m in failure.messages]}
    return {"messages": [dump(m) for m in messages]}


def record_context(context: object) -> dict[str, Any]:
    """Every check of one context.

    Args:
        context (object): The context.

    Returns:
        dict[str, Any]: Per built-in, per tag set and per threshold.
    """
    return {
        "builtins": {name: [dump(m) for m in check(context)] for name, check in BUILTINS.items()},
        "by_tags": [
            {"tags": tags, "messages": [dump(m) for m in run_checks(context, tags=tags)]}
            for tags in TAG_SETS
        ],
        "system": {
            "WARNING": system(context, CheckLevelEnum.WARNING),
            "ERROR": system(context, CheckLevelEnum.ERROR),
        },
    }


def record_registry() -> dict[str, Any]:
    """A registry of hand-written checks.

    Returns:
        dict[str, Any]: Runs by tag and by threshold.
    """
    registry = CheckRegistry()
    registry.register(lambda _: [error("boom", hint="restart it", id="custom.E001")], "a")
    registry.register(lambda _: [critical("bad"), debug("noise", id="")], "b", "c")
    registry.register(lambda _: [info("plain", hint="")])
    registry.register(lambda _: [warning("careful", id="custom.W001")], "a", "c")
    return {
        "by_tags": [
            {"tags": tags, "messages": [dump(m) for m in registry.run(None, tags=tags)]}
            for tags in [None, ["a"], ["b", "c"], ["c"], [], ["missing"]]
        ],
        "system": {
            level.name: system(None, level, registry) for level in CheckLevelEnum
        },
    }


def record_checks() -> dict[str, Any]:
    """Record every context and the custom registry.

    Returns:
        dict[str, Any]: The fixture.
    """
    contexts: list[dict[str, Any]] = []
    for attributes in NAMESPACES:
        context = None if attributes is None else SimpleNamespace(**attributes)
        contexts.append({"kind": "namespace", "attributes": attributes, **record_context(context)})
    for env in SETTINGS_ENVS:
        with _environment(env, None):
            settings = ChecksSettings()
            contexts.append({"kind": "settings", "env": env, **record_context(settings)})
    return {"contexts": contexts, "registry": record_registry()}
