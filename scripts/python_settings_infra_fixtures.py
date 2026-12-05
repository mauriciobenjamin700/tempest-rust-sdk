"""Record the infrastructure settings mixins, for their Rust fragments.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/settings_infra.json``. Three groups:

- ``cases``: one settings class, a process environment, an optional ``.env``
  and constructor keyword arguments, and the outcome: the dumped settings,
  the validation errors with ``str(error)``, or the ``SettingsError``
  message. ``set[str]`` fields are dumped sorted: a Python set has no
  order (string hashes are salted per process), so the sorted list is the
  only deterministic one, and it is the Rust ``BTreeSet`` order.
- ``violations``: ``production_violations()`` of a settings object built
  outside production, sorted.
- ``kwargs``: ``session_cookie_kwargs()``, ``session_cookie_delete_kwargs()``
  and ``jwt_kwargs()`` (``default_ttl`` in seconds).

Each case reuses the isolation of ``python_settings_fixtures``: the process
environment is replaced by the case's and the working directory is a fresh
temporary one.
"""

import json
import warnings
from typing import Any, Self

from pydantic import ValidationError, model_validator
from pydantic_settings import SettingsError

from tempest_fastapi_sdk.settings import BaseAppSettings
from tempest_fastapi_sdk.settings.mixins import (
    EnvironmentSettings,
    JWTSettings,
    KafkaSettings,
    RabbitMQSettings,
    RedisSettings,
    SessionSettings,
    TaskIQSettings,
    TokenSettings,
    UploadSettings,
    WebSocketSettings,
)

from python_settings_fixtures import _environment


class InfraSettings(
    EnvironmentSettings,
    WebSocketSettings,
    SessionSettings,
    TaskIQSettings,
    KafkaSettings,
    TokenSettings,
    UploadSettings,
    JWTSettings,
    RabbitMQSettings,
    RedisSettings,
    BaseAppSettings,
):
    """Every infrastructure mixin, the environment guard most derived."""


class GuardFirstSettings(KafkaSettings, EnvironmentSettings, BaseAppSettings):
    """Kafka more derived than the guard, so the guard validates first."""


class OwnValidatorSettings(EnvironmentSettings, KafkaSettings, BaseAppSettings):
    """A service's own ``mode="after"`` validator on top of the mixins."""

    @model_validator(mode="after")
    def _refuse_reserved_client_id(self) -> Self:
        """Refuse the client id ``reserved``.

        Returns:
            Self: The settings, unchanged.

        Raises:
            ValueError: When ``KAFKA_CLIENT_ID`` is ``reserved``.
        """
        if self.KAFKA_CLIENT_ID == "reserved":
            raise ValueError("KAFKA_CLIENT_ID: reserved")
        return self


SETTINGS: dict[str, type[BaseAppSettings]] = {
    "InfraSettings": InfraSettings,
    "GuardFirstSettings": GuardFirstSettings,
    "OwnValidatorSettings": OwnValidatorSettings,
}

SET_FIELDS: tuple[str, ...] = ("UPLOAD_ALLOWED_EXTENSIONS", "UPLOAD_ALLOWED_MIMETYPES")

DEV: dict[str, str] = {"ENV": "development"}

PROD_OK: dict[str, str] = {
    "ENV": "production",
    "JWT_SECRET": "a-real-secret-of-at-least-32-chars!!",
    "TOKEN_SECRET": "internal",
}

SASL: dict[str, str] = {"KAFKA_SECURITY_PROTOCOL": "SASL_SSL", "KAFKA_SASL_USERNAME": "svc"}

CASES: list[tuple[str, dict[str, str], str | None, dict[str, Any]]] = [
    ("InfraSettings", DEV, None, {}),
    ("InfraSettings", {"ENV": "production"}, None, {}),
    ("InfraSettings", PROD_OK, None, {}),
    ("InfraSettings", {**PROD_OK, "TOKEN_SECRET": " ", "TASKIQ_BROKER_URL": "  "}, None, {}),
    ("InfraSettings", {**PROD_OK, "JWT_SECRET": "change-me-change-me-change-me-32"}, None, {}),
    ("InfraSettings", {**PROD_OK, "JWT_SECRET": " change-me-change-me-change-me-32 "}, None, {}),
    ("InfraSettings", {**DEV, "REDIS_URL": " rediss://r:6380/1 ", "REDIS_DECODE_RESPONSES": "no"}, None, {}),
    ("InfraSettings", {**DEV, "RABBITMQ_PREFETCH_COUNT": "0", "REDIS_DECODE_RESPONSES": "maybe"}, None, {}),
    ("InfraSettings", {**DEV, "RABBITMQ_PREFETCH_COUNT": " 50 ", "RABBITMQ_URL": "amqps://x"}, None, {}),
    ("InfraSettings", {**DEV, "JWT_SECRET": "short", "JWT_ACCESS_TTL_SECONDS": "0", "JWT_REFRESH_TTL_SECONDS": "x"}, None, {}),
    ("InfraSettings", {**DEV, "JWT_SECRET": "é" * 32, "JWT_ISSUER": " tempest ", "JWT_ALGORITHM": "HS512"}, None, {}),
    ("InfraSettings", {**DEV, "JWT_SECRET": "é" * 31, "JWT_ISSUER": ""}, None, {}),
    ("InfraSettings", {**DEV, "JWT_SECRET": " " + "x" * 31 + " "}, None, {}),
    ("InfraSettings", {**DEV, "UPLOAD_ALLOWED_EXTENSIONS": '["png", " jpg ", "png", "jpg"]', "UPLOAD_DIR": "/data"}, None, {}),
    ("InfraSettings", {**DEV, "UPLOAD_ALLOWED_EXTENSIONS": '"png"', "UPLOAD_ALLOWED_MIMETYPES": "{}"}, None, {}),
    ("InfraSettings", {**DEV, "UPLOAD_ALLOWED_EXTENSIONS": '["a", 1, null]', "UPLOAD_MAX_SIZE_BYTES": "-1"}, None, {}),
    ("InfraSettings", {**DEV, "UPLOAD_ALLOWED_MIMETYPES": "image/png"}, None, {}),
    ("InfraSettings", {**DEV, "UPLOAD_ALLOWED_MIMETYPES": ""}, None, {}),
    ("InfraSettings", {**DEV, "UPLOAD_MAX_SIZE_BYTES": "0"}, "UPLOAD_ALLOWED_EXTENSIONS=[\"b\", \"a\"]", {}),
    ("InfraSettings", DEV, None, {"UPLOAD_ALLOWED_EXTENSIONS": ["z", "a", "z"], "UPLOAD_ALLOWED_MIMETYPES": "x"}),
    ("InfraSettings", {**DEV, "TOKEN_SECRET": " s3cret "}, None, {}),
    ("InfraSettings", {**DEV, **SASL}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SECURITY_PROTOCOL": "SASL_SSL"}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SECURITY_PROTOCOL": "SASL_PLAINTEXT", "KAFKA_SASL_USERNAME": "  "}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SECURITY_PROTOCOL": "SSL", "KAFKA_SSL_CAFILE": "/ca.pem"}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SSL_CAFILE": ""}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SSL_CAFILE": "/ca.pem", "KAFKA_SSL_KEYFILE": "/k.pem"}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SECURITY_PROTOCOL": "SSL", "KAFKA_SSL_KEYFILE": "/k.pem"}, None, {}),
    (
        "InfraSettings",
        {**DEV, "KAFKA_SECURITY_PROTOCOL": "SSL", "KAFKA_SSL_KEYFILE": "/k.pem", "KAFKA_SSL_CERTFILE": "/c.pem", "KAFKA_SSL_KEY_PASSWORD": " pw "},
        None,
        {},
    ),
    (
        "InfraSettings",
        {**DEV, "KAFKA_SECURITY_PROTOCOL": "SASL_PLAINTEXT", "KAFKA_SASL_USERNAME": "u", "KAFKA_SSL_CERTFILE": "/c.pem"},
        None,
        {},
    ),
    ("InfraSettings", {**DEV, "KAFKA_SECURITY_PROTOCOL": " SSL ", "KAFKA_SASL_MECHANISM": "scram-sha-256"}, None, {}),
    ("InfraSettings", {**DEV, **SASL, "KAFKA_SASL_MECHANISM": "SCRAM-SHA-512", "KAFKA_SASL_PASSWORD": " pw "}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_BOOTSTRAP_SERVERS": "[]", "KAFKA_CLIENT_ID": " billing "}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_BOOTSTRAP_SERVERS": '"k:9092"'}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_BOOTSTRAP_SERVERS": "k1:9092,k2:9092"}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_BOOTSTRAP_SERVERS": '[" k1:9092 ", "k2:9092"]', "KAFKA_CLIENT_ID": ""}, None, {}),
    ("InfraSettings", {**DEV, "KAFKA_SECURITY_PROTOCOL": "SASL_SSL", "RABBITMQ_PREFETCH_COUNT": "0"}, None, {}),
    ("InfraSettings", {**PROD_OK, "KAFKA_SECURITY_PROTOCOL": "SASL_SSL"}, None, {}),
    ("InfraSettings", {"ENV": "production", "KAFKA_SECURITY_PROTOCOL": "SASL_PLAINTEXT", "KAFKA_SASL_USERNAME": "u"}, None, {}),
    ("InfraSettings", {**PROD_OK, **SASL, "KAFKA_SASL_PASSWORD": "pw"}, None, {}),
    ("InfraSettings", DEV, None, {"KAFKA_SASL_PASSWORD": 5, "KAFKA_SECURITY_PROTOCOL": 1, "SESSION_COOKIE_SAMESITE": 5}),
    ("InfraSettings", {**DEV, "SESSION_COOKIE_SAMESITE": " none ", "SESSION_COOKIE_DOMAIN": ".example.com"}, None, {}),
    ("InfraSettings", {**DEV, "SESSION_COOKIE_SAMESITE": "Lax", "SESSION_TTL_SECONDS": "59"}, None, {}),
    ("InfraSettings", {**DEV, "SESSION_COOKIE_SAMESITE": "", "SESSION_COOKIE_DOMAIN": ""}, None, {}),
    ("InfraSettings", {**DEV, "SESSION_COOKIE_SAMESITE": "\tstrict\n", "SESSION_TTL_SECONDS": "60"}, None, {}),
    ("InfraSettings", {**DEV, "SESSION_COOKIE_SECURE": "false", "SESSION_SLIDING": "0", "SESSION_COOKIE_PATH": " /app "}, None, {}),
    ("InfraSettings", {**DEV, "WS_HEARTBEAT_SECONDS": "0", "WS_MAX_MESSAGE_BYTES": "0", "WS_MAX_CONNECTIONS_PER_USER": "x"}, None, {}),
    ("InfraSettings", {**DEV, "WS_HEARTBEAT_TIMEOUT_SECONDS": "120", "WS_MAX_MESSAGE_BYTES": "1_024"}, None, {}),
    ("InfraSettings", {**DEV, "TASKIQ_RESULT_TTL_SECONDS": "-1", "TASKIQ_HEARTBEAT_SECONDS": "0"}, None, {}),
    (
        "InfraSettings",
        {**DEV, "TASKIQ_RESULT_BACKEND_URL": "redis://r/3", "TASKIQ_STORE_RESULTS": "off", "TASKIQ_WORKER_HEARTBEAT_FILE": " /tmp/w "},
        None,
        {},
    ),
    ("GuardFirstSettings", {"ENV": "production", "KAFKA_SECURITY_PROTOCOL": "SASL_SSL"}, None, {}),
    ("GuardFirstSettings", {"ENV": "development", "KAFKA_SECURITY_PROTOCOL": "SASL_SSL"}, None, {}),
    ("GuardFirstSettings", {"ENV": "production", **SASL, "KAFKA_SASL_PASSWORD": "pw"}, None, {}),
    ("OwnValidatorSettings", {"ENV": "development", "KAFKA_CLIENT_ID": "reserved"}, None, {}),
    ("OwnValidatorSettings", {"ENV": "development", "KAFKA_CLIENT_ID": "reserved", "KAFKA_SECURITY_PROTOCOL": "SASL_SSL"}, None, {}),
    ("OwnValidatorSettings", {"ENV": "production", "KAFKA_CLIENT_ID": "reserved", "KAFKA_SECURITY_PROTOCOL": "SASL_PLAINTEXT", "KAFKA_SASL_USERNAME": "u"}, None, {}),
    ("OwnValidatorSettings", {"ENV": "production", "KAFKA_CLIENT_ID": "reserved"}, None, {}),
]

VIOLATION_CASES: list[dict[str, str]] = [
    DEV,
    {**DEV, "TOKEN_SECRET": "x", "JWT_SECRET": "y" * 32},
    {**DEV, "TASKIQ_BROKER_URL": "", "TOKEN_SECRET": "\u3000"},
    {**DEV, "TASKIQ_BROKER_URL": "\x1c", "TOKEN_SECRET": "\x1f", "JWT_SECRET": "z" * 32},
    {**DEV, "KAFKA_SECURITY_PROTOCOL": "SASL_PLAINTEXT", "KAFKA_SASL_USERNAME": "u"},
    {**DEV, "KAFKA_SECURITY_PROTOCOL": "SASL_PLAINTEXT", "KAFKA_SASL_USERNAME": "u", "KAFKA_SASL_MECHANISM": "SCRAM-SHA-256", "KAFKA_SASL_PASSWORD": "p"},
    {**DEV, **SASL},
    {**DEV, **SASL, "KAFKA_SASL_PASSWORD": "p"},
    {**DEV, "KAFKA_SECURITY_PROTOCOL": "SSL", "KAFKA_SASL_MECHANISM": "PLAIN"},
]

KWARGS_CASES: list[dict[str, str]] = [
    DEV,
    {
        **DEV,
        "SESSION_COOKIE_NAME": "sid",
        "SESSION_TTL_SECONDS": "3600",
        "SESSION_COOKIE_DOMAIN": ".example.com",
        "SESSION_COOKIE_PATH": "/app",
        "SESSION_COOKIE_SECURE": "0",
        "SESSION_COOKIE_HTTPONLY": "false",
        "SESSION_COOKIE_SAMESITE": "strict",
        "JWT_SECRET": "s" * 40,
        "JWT_ALGORITHM": "HS384",
        "JWT_ACCESS_TTL_SECONDS": "900",
        "JWT_ISSUER": "https://auth.example.com",
    },
    {**DEV, "SESSION_COOKIE_SAMESITE": "none", "JWT_ISSUER": ""},
]


def _dump(settings: BaseAppSettings) -> dict[str, Any]:
    """Dump settings as JSON values, with the sets sorted.

    Args:
        settings (BaseAppSettings): The built settings.

    Returns:
        dict[str, Any]: ``model_dump(mode="json")`` with every
        :data:`SET_FIELDS` entry sorted.
    """
    dumped: dict[str, Any] = settings.model_dump(mode="json")
    for name in SET_FIELDS:
        if name in dumped:
            dumped[name] = sorted(dumped[name])
    return dumped


def _build(name: str, env: dict[str, str], dotenv: str | None, init: dict[str, Any]) -> dict[str, Any]:
    """Build one settings class and record the outcome.

    Args:
        name (str): Key of :data:`SETTINGS`.
        env (dict[str, str]): The process environment.
        dotenv (str | None): The ``.env`` text.
        init (dict[str, Any]): Constructor keyword arguments.

    Returns:
        dict[str, Any]: ``ok`` with the dump, ``errors`` with ``str``, or
        ``settings_error``; plus the deprecation ``warnings``.
    """
    with _environment(env, dotenv), warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            outcome: dict[str, Any] = {"ok": _dump(SETTINGS[name](**init))}
        except ValidationError as error:
            outcome = {"errors": json.loads(error.json(include_url=False)), "str": str(error)}
        except SettingsError as error:
            outcome = {"settings_error": str(error)}
    outcome["warnings"] = [str(item.message) for item in caught if issubclass(item.category, DeprecationWarning)]
    return outcome


def _kwargs(env: dict[str, str]) -> dict[str, Any]:
    """Record the mapping methods of the infrastructure mixins.

    Args:
        env (dict[str, str]): The process environment.

    Returns:
        dict[str, Any]: The environment and the three mappings, the JWT
        ``default_ttl`` in whole seconds.
    """
    with _environment(env, None):
        settings: InfraSettings = InfraSettings()
    jwt: dict[str, Any] = dict(settings.jwt_kwargs())
    jwt["default_ttl"] = int(jwt["default_ttl"].total_seconds())
    return {
        "env": env,
        "session_cookie_kwargs": dict(settings.session_cookie_kwargs()),
        "session_cookie_delete_kwargs": dict(settings.session_cookie_delete_kwargs()),
        "jwt_kwargs": jwt,
    }


def record_settings_infra() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: ``cases``, ``violations`` and ``kwargs``.
    """
    violations: list[dict[str, Any]] = []
    for env in VIOLATION_CASES:
        with _environment(env, None):
            built: InfraSettings = InfraSettings()
        violations.append({"env": env, "expected": sorted(built.production_violations())})
    return {
        "cases": [
            {"settings": name, "env": env, "dotenv": dotenv, "init": init, **_build(name, env, dotenv, init)}
            for name, env, dotenv, init in CASES
        ],
        "violations": violations,
        "kwargs": [_kwargs(env) for env in KWARGS_CASES],
    }
