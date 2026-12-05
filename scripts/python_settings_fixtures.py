"""Record how the Python settings layer reads the environment, for ``#[derive(Settings)]``.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/settings.json``. Three groups:

- ``dotenv``: the ``.env`` text and process environment of each case, and
  what ``python-dotenv`` (through ``pydantic-settings``) reads from the
  file: quotes, escapes, comments, ``export``, interpolation.
- ``cases``: one settings class, a process environment, an optional
  ``.env`` and constructor keyword arguments, and the outcome: the dumped
  settings, the validation errors with ``str(error)``, or the
  ``SettingsError`` message.
- ``violations``: ``production_violations()`` of a settings object built
  outside production, sorted.

Every case runs with ``os.environ`` replaced by the case environment and
the working directory in a fresh temporary directory, so the ``.env`` read
is the case's and nothing from the machine leaks in.
"""

import contextlib
import json
import os
import pathlib
import tempfile
import warnings
from collections.abc import Iterator, Mapping
from importlib.metadata import version
from typing import Any

from dotenv import dotenv_values
from pydantic import Field, ValidationError
from pydantic_settings import SettingsError

from tempest_fastapi_sdk.settings import (
    BaseAppSettings,
    CORSSettings,
    DatabaseSettings,
    EnvironmentSettings,
    LogSettings,
    ServerSettings,
)


class FullSettings(EnvironmentSettings, ServerSettings, DatabaseSettings, CORSSettings, LogSettings, BaseAppSettings):
    """Every mixin the Rust port ships."""


def port_from_hostport(env: Mapping[str, str]) -> str | None:
    """Converter: take the port out of a legacy ``LEGACY_HOSTPORT=host:port``.

    Args:
        env (Mapping[str, str]): The merged raw environment.

    Returns:
        str | None: The port, or ``None`` when the legacy variable is absent.
    """
    raw: str | None = env.get("LEGACY_HOSTPORT")
    if raw is None:
        return None
    return raw.rsplit(":", 1)[-1]


class AliasSettings(ServerSettings, DatabaseSettings, CORSSettings, BaseAppSettings):
    """Deprecated aliases and a converter."""

    DEPRECATED_ENV_ALIASES = {"DB_URL": "DATABASE_URL", "SQL_URL": "DATABASE_URL", "ORIGINS": "CORS_ORIGINS"}
    DEPRECATED_ENV_CONVERTERS = {"SERVER_PORT": port_from_hostport}


class AppSettings(EnvironmentSettings, DatabaseSettings, BaseAppSettings):
    """A service's own fields and production rule on top of mixins."""

    APP_NAME: str
    API_KEY: str = ""
    FEATURES: dict[str, Any] = Field(default_factory=dict)
    TAGS: list[str] | None = None
    WORKERS: int = Field(default=1, ge=1, le=64)

    def production_violations(self) -> list[str]:
        """Refuse an empty ``API_KEY``.

        Returns:
            list[str]: The parent's entries plus this rule's.
        """
        violations: list[str] = super().production_violations()
        if not self.API_KEY:
            violations.append("API_KEY: empty")
        return violations


SETTINGS: dict[str, type[BaseAppSettings]] = {
    "FullSettings": FullSettings,
    "AliasSettings": AliasSettings,
    "AppSettings": AppSettings,
}

DEV: dict[str, str] = {"ENV": "development"}

DOTENV_CASES: list[tuple[str, dict[str, str]]] = [
    ("A=1\nB=2", {}),
    ("export A=1\nexport  B=2\nexport=3\nexportC=4", {}),
    ("A = 1 \nB= 2", {}),
    ('A="x y"\nB=\'x y\'', {}),
    ('A="a\\nb"\nB=\'a\\nb\'\nC=a\\nb', {}),
    ('A="a\\\\b"\nB="q\\"q"\nC=\'q\\\'q\'\nD="t\\tx\\ay\\u00e9"', {}),
    ("A=x # comment\nB=x#nocomment\nC=x\t#tab", {}),
    ('# comment\n  # indented\nA="x" # c\nB="x" junk\nC=1', {}),
    ("A\nB=\nC=''\nD=\"\"", {}),
    ('A="line1\nline2"\nB=2', {}),
    ('A="abc\nB=2', {}),
    ("'Q K'=1\n=x\nB=1", {}),
    ("A=${B}\nB=2\nC=${B}", {}),
    ("A=${MISSING:-def}\nB=${MISSING}\nC=$B\nD=${ENVVAR}\nE='${ENVVAR}'", {"ENVVAR": "from-env"}),
    ("ENVVAR=from-file\nA=${ENVVAR}", {"ENVVAR": "from-env"}),
    ("﻿A=1", {}),
    ("A=1\r\nB=2\r\n", {}),
    ("A=1\rB=2", {}),
    ("A=1\nB=0\nA=2", {}),
    ("\n\n  A=1\n\n", {}),
    ("A=\t x \t\nB=a\\tb\nC=é", {}),
    ('A="x"y\nB=2', {}),
    ('A="a" \nB=1', {}),
    ("A=x  #  c  # d\nB='x' #c", {}),
    ("A=1 2 3\nB=a=b", {}),
    ('A="{\\"k\\": [1, 2]}"\nB=\'["x", "y"]\'', {}),
]

CASES: list[tuple[str, dict[str, str], str | None, dict[str, Any]]] = [
    ("FullSettings", {}, None, {}),
    ("FullSettings", DEV, None, {}),
    ("FullSettings", {}, "ENV=development\nSERVER_PORT=9000\nFOO=bar\nEMPTY=", {}),
    ("FullSettings", {"SERVER_PORT": "1"}, "ENV=development\nSERVER_PORT=2", {}),
    ("FullSettings", {"ENV": "test"}, "SERVER_PORT=abc\nDATABASE_URL=postgresql://real", {}),
    ("FullSettings", {}, "ENV=test\nSERVER_PORT=abc", {}),
    ("FullSettings", {}, "SERVER_PORT=abc", {"ENV": "test"}),
    ("FullSettings", {"ENV": " test "}, "SERVER_PORT=abc", {}),
    ("FullSettings", {"ENV": "development"}, "SERVER_PORT=abc", {"ENV": "test"}),
    ("FullSettings", {}, "FOO=bar\nSERVER_HOST=0.0.0.0\nZED=1", {}),
    ("FullSettings", {"SERVER_DEBUG": "1"}, "FOO=bar\nSERVER_HOST=0.0.0.0", {"LOG_DIR": "x", "UNKNOWN": 1}),
    ("FullSettings", {"ENV": "production"}, "SERVER_DEBUG=true\nFOO=bar", {}),
    ("FullSettings", {"ENV": "development", "CORS_ORIGINS": ""}, None, {}),
    ("FullSettings", {"ENV": "development"}, "CORS_ORIGINS=a,b", {}),
    ("FullSettings", {"ENV": "development", "CORS_ORIGINS": "a,b", "SERVER_PORT": "x"}, None, {}),
    ("FullSettings", {"ENV": "development", "CORS_ORIGINS": '[" a ", "b"]', "CORS_ALLOW_METHODS": '"GET"'}, None, {}),
    ("FullSettings", {"ENV": "development", "CORS_ORIGINS": '[" a ", 1, null]', "CORS_EXPOSE_HEADERS": "{}"}, None, {}),
    ("FullSettings", {"ENV": "development", "CORS_ORIGINS": "[]", "CORS_ALLOW_HEADERS": ' ["X"] '}, None, {}),
    ("FullSettings", {"ENV": "development", "CORS_ORIGINS": '[" a ", "\\u00e9"]', "SERVER_HOST": " h "}, None, {}),
    (
        "FullSettings",
        {"ENV": "development", "SERVER_DEBUG": "TRUE", "SERVER_RELOAD": " yes ", "LOG_JSON": "2", "LOG_REDACT": "off"},
        None,
        {},
    ),
    ("FullSettings", {"ENV": "development", "DATABASE_SQLITE_BUSY_TIMEOUT": "inf", "DATABASE_ECHO": ""}, None, {}),
    ("FullSettings", {"ENV": "development", "DATABASE_SQLITE_BUSY_TIMEOUT": "-1"}, None, {}),
    ("FullSettings", {"ENV": "development", "DATABASE_SQLITE_BUSY_TIMEOUT": " 1e3 "}, None, {}),
    ("FullSettings", {"ENV": "development", "SERVER_PORT": "0", "DATABASE_POOL_SIZE": "0"}, None, {}),
    ("FullSettings", {"ENV": "development", "SERVER_PORT": "65536", "DATABASE_MAX_OVERFLOW": "-1"}, None, {}),
    ("FullSettings", {"ENV": "development", "SERVER_PORT": "8_000", "CORS_MAX_AGE": "60.0"}, None, {}),
    ("FullSettings", {"ENV": "development", "SERVER_PORT": "1e3", "LOG_MAX_BYTES": "-1"}, None, {}),
    ("FullSettings", {"ENV": "development", "SERVER_PORT": "", "LOG_ROTATE_INTERVAL": "0"}, None, {}),
    ("FullSettings", {"ENV": " production "}, None, {}),
    ("FullSettings", {"ENV": "Production"}, None, {}),
    ("FullSettings", {"ENV": "staging", "SERVER_PUBLIC_SCHEME": "ftp"}, None, {}),
    ("FullSettings", {"ENV": "development", "SERVER_PUBLIC_SCHEME": " https "}, None, {}),
    ("FullSettings", {"ENV": "development", "TRUSTED_IP_HEADER": ""}, None, {}),
    ("FullSettings", {"ENV": "development", "TRUSTED_IP_HEADER": "  "}, None, {}),
    ("FullSettings", {"ENV": "development", "TRUSTED_IP_HEADER": " CF-Connecting-IP "}, None, {}),
    ("FullSettings", {"ENV": "development", "TRUSTED_IP_HEADER": "Forwarded"}, None, {}),
    ("FullSettings", {"ENV": "development", "TRUSTED_IP_HEADER": " X-Forwarded-For "}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": "PT"}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": " pt_br "}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": "pt-PT"}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": "en_gb"}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": "xx"}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": ""}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": "es-MX"}, None, {}),
    ("FullSettings", {"ENV": "development", "API_DOCS_LOCALE": "EN"}, None, {}),
    ("FullSettings", {"ENV": "development", "LOG_ROTATE_WHEN": "w0", "LOG_LEVEL": " debug "}, None, {}),
    ("FullSettings", {"ENV": "development", "LOG_ROTATE_WHEN": "W7"}, None, {}),
    ("FullSettings", {"ENV": "development", "LOG_ROTATE_WHEN": "  "}, None, {}),
    ("FullSettings", {"ENV": "development", "LOG_ROTATE_WHEN": " Midnight "}, None, {}),
    ("FullSettings", {"env": "development", "server_port": "1"}, None, {}),
    ("FullSettings", {}, "env=development", {}),
    ("FullSettings", {"ENV": "development"}, "SERVER_PORT\nLOG_DIR", {}),
    ("FullSettings", {"ENV": "production"}, None, {}),
    ("FullSettings", {"ENV": "production", "DATABASE_URL": "postgresql+asyncpg://db/app", "CORS_ORIGINS": '["https://a.com"]'}, None, {}),
    ("FullSettings", {"ENV": "production", "DATABASE_URL": " SQLite:///x "}, None, {}),
    (
        "FullSettings",
        {
            "ENV": "production",
            "CORS_ORIGINS": '["*", "null"]',
            "CORS_ALLOW_CREDENTIALS": "true",
            "CORS_ORIGIN_REGEX": "https://.*",
            "SERVER_DEBUG": "1",
            "SERVER_RELOAD": "yes",
        },
        None,
        {},
    ),
    (
        "FullSettings",
        {
            "ENV": "production",
            "DATABASE_URL": "postgresql://db",
            "CORS_ORIGINS": '["https://a.com", "null"]',
            "CORS_ALLOW_CREDENTIALS": "true",
            "CORS_ORIGIN_REGEX": r"https://.*\.example\.com",
        },
        None,
        {},
    ),
    (
        "FullSettings",
        {
            "ENV": "production",
            "DATABASE_URL": "postgresql://db",
            "CORS_ORIGINS": '["https://a.com"]',
            "CORS_ALLOW_CREDENTIALS": "true",
            "CORS_ORIGIN_REGEX": "(",
        },
        None,
        {},
    ),
    (
        "FullSettings",
        {
            "ENV": "production",
            "DATABASE_URL": "postgresql://db",
            "CORS_ORIGINS": '["https://a.com"]',
            "CORS_ALLOW_CREDENTIALS": "true",
            "CORS_ORIGIN_REGEX": "http.*",
        },
        None,
        {},
    ),
    (
        "FullSettings",
        {
            "ENV": "production",
            "DATABASE_URL": "postgresql://db",
            "CORS_ORIGINS": '["https://a.com", "null"]',
            "CORS_ORIGIN_REGEX": ".*",
        },
        None,
        {},
    ),
    ("FullSettings", {}, None, {"ENV": "development", "SERVER_PORT": 9000, "CORS_ORIGINS": ["a"], "SERVER_DEBUG": True}),
    ("FullSettings", {}, None, {"ENV": "development", "SERVER_PORT": "x", "CORS_ORIGINS": "a"}),
    ("AliasSettings", {"DB_URL": "postgresql://old"}, None, {}),
    ("AliasSettings", {"DB_URL": "postgresql://same", "DATABASE_URL": "postgresql://same"}, None, {}),
    ("AliasSettings", {"DB_URL": "postgresql://old", "DATABASE_URL": "postgresql://new"}, None, {}),
    ("AliasSettings", {"DATABASE_URL": "postgresql://new"}, "DB_URL=postgresql://old", {}),
    ("AliasSettings", {"DB_URL": "postgresql://a", "SQL_URL": "postgresql://b"}, None, {}),
    ("AliasSettings", {"DB_URL": "postgresql://a", "SQL_URL": "postgresql://a"}, None, {}),
    ("AliasSettings", {}, "DB_URL=postgresql://from-file", {}),
    ("AliasSettings", {}, "DB_URL=postgresql://from-file", {"DATABASE_URL": "postgresql://init"}),
    ("AliasSettings", {"DB_URL": "postgresql://old", "ENV_ALIASES_STRICT": "1"}, None, {}),
    ("AliasSettings", {"DB_URL": "postgresql://old", "ENV_ALIASES_STRICT": " Yes "}, None, {}),
    ("AliasSettings", {"DB_URL": "postgresql://old", "ENV_ALIASES_STRICT": "0"}, None, {}),
    ("AliasSettings", {"DB_URL": "postgresql://old"}, "ENV_ALIASES_STRICT=on", {}),
    ("AliasSettings", {"ORIGINS": '["https://a"]'}, None, {}),
    ("AliasSettings", {"ORIGINS": "bad"}, None, {}),
    ("AliasSettings", {"LEGACY_HOSTPORT": "host:9000"}, None, {}),
    ("AliasSettings", {"LEGACY_HOSTPORT": "host:9000", "SERVER_PORT": "9000"}, None, {}),
    ("AliasSettings", {"LEGACY_HOSTPORT": "host:9000", "SERVER_PORT": "8000"}, None, {}),
    ("AliasSettings", {"LEGACY_HOSTPORT": "host:abc"}, None, {}),
    (
        "AliasSettings",
        {"LEGACY_HOSTPORT": "host:9000", "DB_URL": "x", "ORIGINS": "[]", "ENV_ALIASES_STRICT": "true"},
        None,
        {},
    ),
    ("AliasSettings", {"DB_URL": "a", "SQL_URL": "b", "DATABASE_URL": "c"}, None, {}),
    ("AppSettings", {"ENV": "development"}, None, {}),
    ("AppSettings", {"ENV": "development", "APP_NAME": " shop ", "FEATURES": '{"a": 1}', "TAGS": '["x"]'}, None, {}),
    ("AppSettings", {"ENV": "development", "APP_NAME": "shop", "FEATURES": "nope"}, None, {}),
    ("AppSettings", {"ENV": "development", "APP_NAME": "shop", "TAGS": "a,b"}, None, {}),
    ("AppSettings", {"ENV": "development", "APP_NAME": "shop", "TAGS": "", "WORKERS": "0"}, None, {}),
    ("AppSettings", {"ENV": "development", "APP_NAME": "shop", "FEATURES": "[1]", "WORKERS": "65"}, None, {}),
    (
        "AppSettings",
        {"ENV": "development", "APP_NAME": "shop", "FEATURES": '{"b": {"y": 2}, "c": 3}'},
        'FEATURES={"a": 1, "b": {"x": 1}}',
        {},
    ),
    ("AppSettings", {"ENV": "production", "APP_NAME": "shop", "DATABASE_URL": "postgresql://db"}, None, {}),
    ("AppSettings", {"ENV": "production", "APP_NAME": "shop", "API_KEY": "k"}, None, {}),
    ("AppSettings", {"ENV": "production"}, None, {}),
]

VIOLATION_CASES: list[tuple[str, dict[str, str]]] = [
    ("FullSettings", DEV),
    ("FullSettings", {**DEV, "SERVER_DEBUG": "1", "SERVER_RELOAD": "1", "CORS_ALLOW_CREDENTIALS": "1"}),
    ("FullSettings", {**DEV, "CORS_ORIGINS": '["https://a.com", "null"]', "CORS_ALLOW_CREDENTIALS": "1"}),
    ("FullSettings", {**DEV, "DATABASE_URL": "postgresql://db", "CORS_ORIGINS": '["https://a"]'}),
    ("FullSettings", {**DEV, "CORS_ORIGINS": '["https://a"]', "CORS_ALLOW_CREDENTIALS": "1", "CORS_ORIGIN_REGEX": "https?://.*"}),
    ("FullSettings", {**DEV, "CORS_ORIGINS": '["https://a"]', "CORS_ALLOW_CREDENTIALS": "1", "CORS_ORIGIN_REGEX": "https://tempest"}),
    ("FullSettings", {**DEV, "CORS_ORIGINS": '["https://a"]', "CORS_ALLOW_CREDENTIALS": "1", "CORS_ORIGIN_REGEX": "[a-z]+://.+"}),
    ("FullSettings", {**DEV, "CORS_ORIGINS": '["https://a"]', "CORS_ALLOW_CREDENTIALS": "1", "CORS_ORIGIN_REGEX": "[z-a]"}),
    ("FullSettings", {**DEV, "CORS_ORIGINS": '["https://a"]', "CORS_ALLOW_CREDENTIALS": "1", "CORS_ORIGIN_REGEX": r"https://\w+-cors-probe\.invalid"}),
    ("AppSettings", {**DEV, "APP_NAME": "x"}),
]


@contextlib.contextmanager
def _environment(env: dict[str, str], dotenv: str | None) -> Iterator[None]:
    """Run with exactly ``env`` as ``os.environ`` and ``dotenv`` as ``./.env``.

    Args:
        env (dict[str, str]): The process environment of the case.
        dotenv (str | None): The ``.env`` text, or ``None`` for no file.

    Yields:
        None: Inside a temporary working directory.
    """
    saved_env: dict[str, str] = dict(os.environ)
    saved_cwd: str = os.getcwd()
    with tempfile.TemporaryDirectory() as directory:
        os.chdir(directory)
        os.environ.clear()
        os.environ.update(env)
        if dotenv is not None:
            pathlib.Path(directory, ".env").write_bytes(dotenv.encode("utf-8"))
        try:
            yield
        finally:
            os.environ.clear()
            os.environ.update(saved_env)
            os.chdir(saved_cwd)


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
            outcome: dict[str, Any] = {"ok": SETTINGS[name](**init).model_dump(mode="json")}
        except ValidationError as error:
            outcome = {"errors": json.loads(error.json(include_url=False)), "str": str(error)}
        except SettingsError as error:
            outcome = {"settings_error": str(error)}
    outcome["warnings"] = [str(item.message) for item in caught if issubclass(item.category, DeprecationWarning)]
    return outcome


def _read_dotenv(text: str, env: dict[str, str]) -> dict[str, str | None]:
    """Read ``text`` as a ``.env`` file the way ``pydantic-settings`` does.

    Args:
        text (str): The file content.
        env (dict[str, str]): The process environment (interpolation reads it).

    Returns:
        dict[str, str | None]: The parsed variables, in file order.
    """
    with _environment(env, text):
        return dict(dotenv_values(".env", encoding="utf8"))


def record_settings() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: Versions, ``dotenv``, ``cases`` and ``violations``.
    """
    violations: list[dict[str, Any]] = []
    for name, env in VIOLATION_CASES:
        with _environment(env, None):
            built: BaseAppSettings = SETTINGS[name]()
        violations.append({"settings": name, "env": env, "expected": sorted(built.production_violations())})
    return {
        "pydantic_settings_version": version("pydantic-settings"),
        "python_dotenv_version": version("python-dotenv"),
        "dotenv": [{"text": text, "env": env, "expected": _read_dotenv(text, env)} for text, env in DOTENV_CASES],
        "cases": [
            {"settings": name, "env": env, "dotenv": dotenv, "init": init, **_build(name, env, dotenv, init)}
            for name, env, dotenv, init in CASES
        ],
        "violations": violations,
    }
