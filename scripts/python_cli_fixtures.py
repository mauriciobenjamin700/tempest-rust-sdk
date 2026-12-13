"""Record the Python ``tempest`` CLI for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/cli.json``. Every case runs the real
Typer app through ``CliRunner`` inside a fresh temporary working directory
and records ``stdout``, ``stderr``, the exit code and the files the command
left behind:

- ``secrets``: ``generate``, ``init``, ``rotate`` and ``vapid``, with the
  random source replaced by a counter (``tok<n>_<length>``) and a fixed VAPID
  pair, so the output is the same on every run;
- ``check_config``: a project whose ``src/core/settings.py`` composes the SDK
  mixins the built-in checks read, under several ``.env`` files, thresholds
  and tags, plus a directory with no project;
- ``doctor``: the JSON report with no project, with a SQLite database, with
  unreachable services and with the disposable Redis and RabbitMQ of the
  ``make`` targets (their URLs recorded as ``<redis>`` / ``<amqp>``, and as
  ``<redis>masked`` / ``<amqp>masked`` once the password is masked, and the
  interpreter line as ``<python>``, since it names the machine's path);
- ``compose``: ``docker_compose.generate`` and ``env_block_for`` per extras;
- ``user``: ``create``, ``list``, ``show``, ``activate``, ``deactivate``,
  ``promote``, ``revoke``, ``sessions`` and ``delete`` against a SQLite
  project, with every UUID and timestamp replaced by a marker and the table
  rows read back after each step.
"""

import contextlib
import getpass
import importlib
import json
import os
import pathlib
import re
import sqlite3
import stat
import sys
import unittest.mock
import tempfile
from collections.abc import Callable, Iterator
from typing import Any

from typer.testing import CliRunner

from tempest_fastapi_sdk.db import BaseUserModel
from tempest_fastapi_sdk.cli import docker_compose
from tempest_fastapi_sdk.cli import secrets as secrets_module
from tempest_fastapi_sdk.cli.main import app
from tempest_fastapi_sdk.utils._url import mask_url_password

TERMINAL_ENV: dict[str, str] = {"COLUMNS": "80"}
"""Environment every recorded command runs under.

Rich sizes Typer's help panels from ``COLUMNS`` or, without it, from the
terminal attached to the recorder. ``workdir`` clears ``os.environ`` per
case, so an inherited ``COLUMNS`` never reaches the command: from a 59-column
terminal ``check-config --help`` wrapped at 59 and failed ``fixtures-check``.
``CliRunner`` applies this after the clear, so the recording no longer
depends on who runs it.
"""

CHECKS_SETTINGS: str = '''\
from tempest_fastapi_sdk.settings import BaseAppSettings
from tempest_fastapi_sdk.settings.mixins import (
    CORSSettings,
    DatabaseSettings,
    JWTSettings,
    ServerSettings,
    TokenSettings,
)


class Settings(
    TokenSettings, CORSSettings, JWTSettings, DatabaseSettings, ServerSettings, BaseAppSettings
):
    """The mixins whose fields the built-in checks read."""


settings = Settings()
'''
"""``src/core/settings.py`` of the ``check-config`` and ``doctor`` project."""

DOCTOR_SETTINGS: str = '''\
from tempest_fastapi_sdk.settings import BaseAppSettings
from tempest_fastapi_sdk.settings.mixins import (
    DatabaseSettings,
    EmailSettings,
    JWTSettings,
    ServerSettings,
)


class Settings(EmailSettings, JWTSettings, DatabaseSettings, ServerSettings, BaseAppSettings):
    """A service with a database and e-mail; Redis and RabbitMQ come from the environment."""


settings = Settings()
'''
"""``src/core/settings.py`` of the ``doctor`` project."""

OWN_TABLES: tuple[str, ...] = ("users", "user_refresh_tokens")
"""Tables the ``user`` project declares: another recorder of the same run may
already hold tables of these names on the SDK's shared metadata, so they are
set aside while the project imports and put back afterwards."""

USER_MODELS: str = '''\
from tempest_fastapi_sdk.db import BaseUserModel
from tempest_fastapi_sdk.db import make_user_refresh_token_model


class UserModel(BaseUserModel):
    __tablename__ = "users"


UserRefreshTokenModel = make_user_refresh_token_model(user_table="users")
'''
"""``src/db/models/__init__.py`` of the ``user`` project."""

UUID: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
"""A UUID in command output."""

GETPASS_WARNING: re.Pattern[str] = re.compile(r"[^\n]*getpass\.py:\d+: GetPassWarning[^\n]*\n[^\n]*fallback_getpass[^\n]*\n")
"""The interpreter's warning when stdin is not a terminal: it names the machine's Python path."""

TIMESTAMP: re.Pattern[str] = re.compile(r"\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(\.\d+)?(\+00:00)?")
"""A timestamp in command output."""


@contextlib.contextmanager
def workdir(env: dict[str, str] | None = None) -> Iterator[pathlib.Path]:
    """Run inside a fresh temporary directory with exactly ``env`` as the environment.

    The project modules a previous case imported (``src.*``) are dropped, so
    each case imports its own ``src/core/settings.py``.

    Args:
        env (dict[str, str] | None): The process environment of the case.

    Yields:
        pathlib.Path: The working directory.
    """
    saved_env: dict[str, str] = dict(os.environ)
    saved_cwd: str = os.getcwd()
    saved_path: list[str] = list(sys.path)
    with tempfile.TemporaryDirectory() as directory:
        os.chdir(directory)
        os.environ.clear()
        os.environ.update(env or {})
        for name in [module for module in sys.modules if module == "src" or module.startswith("src.")]:
            del sys.modules[name]
        importlib.invalidate_caches()
        try:
            yield pathlib.Path(directory)
        finally:
            os.environ.clear()
            os.environ.update(saved_env)
            os.chdir(saved_cwd)
            sys.path[:] = saved_path


def write(root: pathlib.Path, files: dict[str, str]) -> None:
    """Write ``files`` (relative path to text) under ``root``.

    Args:
        root (pathlib.Path): The directory.
        files (dict[str, str]): The files.
    """
    for relative, text in files.items():
        path: pathlib.Path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def snapshot(root: pathlib.Path, names: list[str]) -> dict[str, Any]:
    """Read back the files a command may have written.

    Args:
        root (pathlib.Path): The working directory.
        names (list[str]): The files to read.

    Returns:
        dict[str, Any]: Per name, ``None`` when absent, else its text and mode.
    """
    files: dict[str, Any] = {}
    for name in names:
        path: pathlib.Path = root / name
        if path.is_file():
            files[name] = {"text": path.read_text(encoding="utf-8"), "mode": oct(stat.S_IMODE(path.stat().st_mode))}
        else:
            files[name] = None
    return files


def invoke(args: list[str], stdin: str | None = None) -> dict[str, Any]:
    """Run ``tempest <args>`` and record what it printed.

    Args:
        args (list[str]): The arguments.
        stdin (str | None): Text piped to the command.

    Returns:
        dict[str, Any]: The arguments, ``stdout``, ``stderr`` and exit code.
    """
    patcher: contextlib.AbstractContextManager[Any] = (
        unittest.mock.patch("getpass.getpass", getpass.fallback_getpass)
        if stdin is not None
        else contextlib.nullcontext()
    )
    with patcher:
        result = CliRunner().invoke(app, args, input=stdin, env=TERMINAL_ENV)
    if result.exception is not None and not isinstance(result.exception, SystemExit):
        raise result.exception
    return {"args": args, "stdout": result.stdout, "stderr": result.stderr, "exit_code": result.exit_code}


@contextlib.contextmanager
def fake_randomness() -> Iterator[None]:
    """Replace the secret generator by a counter and the VAPID pair by a constant.

    Yields:
        None: While the fakes are installed.
    """
    counter: list[int] = [0]

    def generate(length: int) -> str:
        counter[0] += 1
        return f"tok{counter[0]}_{length}"

    saved_generate: Callable[[int], str] = secrets_module._generate
    saved_vapid: Callable[[], tuple[str, str]] = secrets_module._vapid_keypair
    secrets_module._generate = generate
    secrets_module._vapid_keypair = lambda: ("PUBLICKEY", "PRIVATEKEY")
    try:
        yield
    finally:
        secrets_module._generate = saved_generate
        secrets_module._vapid_keypair = saved_vapid


SECRETS_CASES: list[dict[str, Any]] = [
    {"files": {}, "args": ["secrets", "generate"]},
    {"files": {}, "args": ["secrets", "generate", "--count", "3", "--length", "16"]},
    {"files": {}, "args": ["secrets", "generate", "--json", "-c", "2"]},
    {"files": {}, "args": ["secrets", "generate", "--keys", "A, B,,C"]},
    {"files": {}, "args": ["secrets", "generate", "--keys", "A,B", "--json"]},
    {"files": {}, "args": ["secrets", "generate", "--keys", "A", "--count", "2"]},
    {"files": {}, "args": ["secrets", "generate", "--keys", "A,A"]},
    {"files": {}, "args": ["secrets", "generate", "--keys", " , "]},
    {"files": {}, "args": ["secrets", "init"]},
    {
        "files": {".env": "# app\nJWT_SECRET=change-me-change-me-change-me-32\nTOKEN_SECRET=\nOTHER=1\n"},
        "args": ["secrets", "init"],
    },
    {"files": {".env": "JWT_SECRET=real-secret-value\nTOKEN_SECRET=also-real\n"}, "args": ["secrets", "init"]},
    {
        "files": {".env": "JWT_SECRET=real-secret-value\nTOKEN_SECRET=TODO\n"},
        "args": ["secrets", "init", "--force", "-l", "20"],
    },
    {"files": {".env": "JWT_SECRET=\n"}, "args": ["secrets", "init", "--force"]},
    {"files": {".env": "JWT_SECRET=ToDo-fill-me\nTOKEN_SECRET=Your-Secret\n"}, "args": ["secrets", "init"]},
    {"files": {"conf/app.env": "  X=1\nexport Y=2\n"}, "args": ["secrets", "init", "-k", "X,Y,Z", "-e", "conf/app.env"]},
    {"files": {".env": "A=placeholder-value\n"}, "args": ["secrets", "init", "--keys", ","]},
    {"files": {".env": "JWT_SECRET=old\nKEEP=1\n"}, "args": ["secrets", "rotate"]},
    {"files": {".env": "JWT_SECRET=old\n"}, "args": ["secrets", "rotate", "--no-backup", "-k", "JWT_SECRET,NEW"]},
    {"files": {".env": "JWT_SECRET=old\n"}, "args": ["secrets", "rotate", "--print"]},
    {"files": {}, "args": ["secrets", "rotate", "-e", "fresh.env"]},
    {"files": {}, "args": ["secrets", "vapid", "--print", "--subject", "mailto:a@b.c"]},
    {"files": {}, "args": ["secrets", "vapid"]},
    {"files": {".env": "VAPID_PUBLIC_KEY=abc\nVAPID_PRIVATE_KEY=\n"}, "args": ["secrets", "vapid"]},
    {"files": {".env": "VAPID_PUBLIC_KEY=abc\nVAPID_PRIVATE_KEY=def\n"}, "args": ["secrets", "vapid", "--force", "-s", "https://x"]},
    {"files": {".env": "VAPID_PUBLIC_KEY=change-me\n"}, "args": ["secrets", "vapid"]},
]
"""Each ``secrets`` case: the files present before and the arguments."""

SECRETS_FILES: list[str] = [".env", ".env.bak", "conf/app.env", "conf/app.env.bak", "fresh.env", "fresh.env.bak"]
"""Every file a ``secrets`` case may write."""


def record_secrets() -> list[dict[str, Any]]:
    """Run every ``secrets`` case.

    Returns:
        list[dict[str, Any]]: The cases with their output and files.
    """
    cases: list[dict[str, Any]] = []
    for case in SECRETS_CASES:
        with workdir() as root, fake_randomness():
            write(root, case["files"])
            outcome: dict[str, Any] = invoke(case["args"])
            cases.append({"files_before": case["files"], **outcome, "files_after": snapshot(root, SECRETS_FILES)})
    return cases


CHECK_CONFIG_CASES: list[dict[str, Any]] = [
    {"project": False, "dotenv": None, "args": ["check-config"]},
    {"project": True, "dotenv": "JWT_SECRET=" + "y" * 40 + "\nTOKEN_SECRET=" + "z" * 40 + "\n", "args": ["check-config"]},
    {"project": True, "dotenv": None, "args": ["check-config"]},
    {
        "project": True,
        "dotenv": "SERVER_DEBUG=true\nSERVER_HOST=0.0.0.0\nJWT_SECRET=" + "y" * 40 + "\nTOKEN_SECRET=short\n"
        'CORS_ORIGINS=["*"]\nCORS_ALLOW_CREDENTIALS=true\n',
        "args": ["check-config"],
    },
    {"project": True, "dotenv": None, "args": ["check-config", "--fail-level", "warning"]},
    {"project": True, "dotenv": None, "args": ["check-config", "--fail-level", "CRITICAL"]},
    {"project": True, "dotenv": None, "args": ["check-config", "--fail-level", "loud"]},
    {"project": True, "dotenv": None, "args": ["check-config", "-t", "deployment", "--tag", "database"]},
    {"project": True, "dotenv": "SERVER_HOST=0.0.0.0\n", "args": ["check-config", "--tag", "deployment", "--fail-level", "info"]},
    {"project": True, "dotenv": "DATABASE_URL=postgresql+asyncpg://db/app\nTOKEN_SECRET=" + "z" * 32 + "\nJWT_SECRET=" + "w" * 32 + "\n", "args": ["check-config", "--fail-level", "debug"]},
]
"""Each ``check-config`` case: whether the project exists, its ``.env`` and the arguments."""


def record_check_config() -> list[dict[str, Any]]:
    """Run every ``check-config`` case.

    Returns:
        list[dict[str, Any]]: The cases with their output.
    """
    cases: list[dict[str, Any]] = []
    for case in CHECK_CONFIG_CASES:
        with workdir() as root:
            if case["project"]:
                write(root, {"src/__init__.py": "", "src/core/__init__.py": "", "src/core/settings.py": CHECKS_SETTINGS})
            if case["dotenv"] is not None:
                write(root, {".env": case["dotenv"]})
            cases.append({"project": case["project"], "dotenv": case["dotenv"], **invoke(case["args"])})
    return cases


def doctor_cases() -> list[dict[str, Any]]:
    """The ``doctor`` cases, the disposable services' URLs included.

    Returns:
        list[dict[str, Any]]: Per case, the project, its ``.env`` and the process environment.
    """
    redis: str = os.environ["TEMPEST_TEST_REDIS_URL"] + "/0"
    amqp: str = os.environ["TEMPEST_TEST_AMQP_URL"] + "/"
    return [
        {"project": False, "dotenv": None, "env": {}},
        {"project": False, "dotenv": None, "env": {"DATABASE_URL": "sqlite+aiosqlite:///./app.db"}},
        {"project": True, "dotenv": None, "env": {}},
        {"project": True, "dotenv": "DATABASE_URL=sqlite+aiosqlite:///./app.db\nSMTP_HOST=localhost\n", "env": {}},
        {"project": True, "dotenv": "EMAIL_ENABLED=false\n", "env": {"REDIS_URL": redis}},
        {"project": True, "dotenv": "SMTP_HOST=127.0.0.1\nSMTP_PORT=1\n", "env": {"RABBITMQ_URL": amqp}},
        {
            "project": True,
            "dotenv": "DATABASE_URL=postgresql+asyncpg://u:secret@127.0.0.1:1/app\n",
            "env": {"REDIS_URL": "redis://:pw@127.0.0.1:1/0", "RABBITMQ_URL": "amqp://g:pw@127.0.0.1:1/"},
        },
        {"project": True, "dotenv": "JWT_SECRET=\nSERVER_DEBUG=true\n", "env": {}},
        {"project": "broken", "dotenv": None, "env": {}},
    ]


def mask_urls(text: str, urls: dict[str, str]) -> str:
    """Replace the disposable services' URLs by markers.

    Args:
        text (str): Command output.
        urls (dict[str, str]): Marker to URL.

    Returns:
        str: The output with ``<redis>`` and ``<amqp>``.
    """
    for marker, url in urls.items():
        text = text.replace(url, marker).replace(mask_url_password(url), marker + "masked")
    return text


def record_doctor() -> list[dict[str, Any]]:
    """Run every ``doctor`` case, as JSON and as a table.

    Returns:
        list[dict[str, Any]]: The cases with their output.
    """
    cases: list[dict[str, Any]] = []
    urls: dict[str, str] = {
        "<redis>": os.environ["TEMPEST_TEST_REDIS_URL"],
        "<amqp>": os.environ["TEMPEST_TEST_AMQP_URL"],
    }
    for case in doctor_cases():
        with workdir(case["env"]) as root:
            if case["project"] == "broken":
                write(root, {"src/__init__.py": "", "src/core/__init__.py": "", "src/core/settings.py": "raise RuntimeError('boom')\n"})
            elif case["project"]:
                write(root, {"src/__init__.py": "", "src/core/__init__.py": "", "src/core/settings.py": DOCTOR_SETTINGS})
            if case["dotenv"] is not None:
                write(root, {".env": case["dotenv"]})
            outcome: dict[str, Any] = invoke(["doctor", "--json", "--timeout", "2"])
            report: list[dict[str, str]] = json.loads(outcome["stdout"])
            cases.append(
                {
                    "project": case["project"],
                    "dotenv": case["dotenv"],
                    "env": {name: mask_urls(value, urls) for name, value in case["env"].items()},
                    "report": [
                        {**line, "detail": "<python>" if line["name"] == "python" else mask_urls(line["detail"], urls)}
                        for line in report
                    ],
                    "stderr": outcome["stderr"],
                    "exit_code": outcome["exit_code"],
                }
            )
    return cases


COMPOSE_EXTRAS: list[str] = [
    "",
    "cache",
    "queue,email",
    "s3",
    "minio",
    "cache,queue,s3,email",
    "cache,queue,minio,email",
    " Cache , tasks-redis ",
    "tasks",
    "tasks-redis",
]
"""Extras ``docker_compose.generate`` is recorded with."""


def record_compose() -> list[dict[str, Any]]:
    """Render the compose file and the ``.env.example`` block per extras.

    Returns:
        list[dict[str, Any]]: The renders.
    """
    return [
        {
            "name": name,
            "extras": extras,
            "port": port,
            "compose": docker_compose.generate(name, extras, port=port),
            "env_block": docker_compose.env_block_for(extras),
        }
        for name, port in [("shop", 8000), ("my-api", 9100)]
        for extras in COMPOSE_EXTRAS
    ]


def mask(text: str) -> str:
    """Replace UUIDs and timestamps by markers and drop the ``getpass`` warning.

    Args:
        text (str): Command output.

    Returns:
        str: The output with ``<uuid>`` and ``<timestamp>``.
    """
    return TIMESTAMP.sub("<timestamp>", UUID.sub("<uuid>", GETPASS_WARNING.sub("", text)))


def table_rows(database: pathlib.Path) -> dict[str, Any]:
    """Read the user and refresh-token tables back.

    Args:
        database (pathlib.Path): The SQLite file.

    Returns:
        dict[str, Any]: The rows that matter, ordered by email / token hash.
    """
    with contextlib.closing(sqlite3.connect(database)) as connection:
        users = connection.execute(
            "SELECT email, is_admin, is_active, hashed_password LIKE '$2b$%' FROM users ORDER BY email"
        ).fetchall()
        tokens = connection.execute(
            "SELECT token_hash, revoked_at IS NOT NULL FROM user_refresh_tokens ORDER BY token_hash"
        ).fetchall()
    return {
        "users": [{"email": e, "is_admin": bool(a), "is_active": bool(s), "bcrypt": bool(b)} for e, a, s, b in users],
        "tokens": [{"token_hash": h, "revoked": bool(r)} for h, r in tokens],
    }


USER_STEPS: list[dict[str, Any]] = [
    {"args": ["user", "list"]},
    {"args": ["user", "create", "--email", "Ana@Example.com", "--password", "Sup3r-secret", "--admin"]},
    {"args": ["user", "create", "-e", "bob@example.com", "-p", "Sup3r-secret"]},
    {"args": ["user", "create", "-e", "carl@example.com", "-p", "short"]},
    {"args": ["user", "create", "-e", "carl@example.com"], "stdin": "Sup3r-secret\nSup3r-secret\n"},
    {"args": ["user", "create", "-e", "dan@example.com"], "stdin": "Sup3r-secret\nother-secret1\n"},
    {"args": ["user", "create", "-e", "ana@example.com", "-p", "Sup3r-secret"]},
    {"args": ["user", "create", "-e", "x@example.com", "-p", "Sup3r-secret", "--event", "x"]},
    {"args": ["user", "list"]},
    {"args": ["user", "list", "--admin"]},
    {"args": ["user", "promote", "-e", "BOB@example.com"]},
    {"args": ["user", "revoke", "--email", "ana@example.com"]},
    {"args": ["user", "promote", "-e", "nobody@example.com"]},
    {"args": ["user", "show", "-e", "bob@example.com", "--json"]},
    {"args": ["user", "show", "-e", "bob@example.com"]},
    {"args": ["user", "show", "-e", "nobody@example.com"]},
    {"args": ["user", "sessions", "-e", "carl@example.com"]},
    {"args": ["user", "deactivate", "-e", "carl@example.com"]},
    {"args": ["user", "sessions", "-e", "carl@example.com"]},
    {"args": ["user", "sessions", "-e", "carl@example.com", "--revoke"]},
    {"args": ["user", "activate", "-e", "Carl@example.com"]},
    {"args": ["user", "deactivate", "-e", "nobody@example.com"]},
    {"args": ["user", "sessions", "-e", "nobody@example.com"]},
    {"args": ["user", "delete", "-e", "carl@example.com"]},
    {"args": ["user", "delete", "-e", "carl@example.com", "--yes"]},
    {"args": ["user", "delete", "-e", "carl@example.com", "-y"]},
    {"args": ["user", "list"]},
]
"""The ``user`` scenario, run in order against one database."""

SEED_TOKENS: str = """
INSERT INTO user_refresh_tokens
    (id, user_id, token_hash, family_id, expires_at, used_at, revoked_at, amr, is_active, created_at, updated_at)
SELECT '00000000-0000-0000-0000-00000000000' || n, u.id, 'hash-' || n, '11111111-1111-1111-1111-111111111111',
       '2030-01-0' || n || ' 00:00:00.000000', NULL, CASE WHEN n = 3 THEN '2026-01-01 00:00:00.000000' END, NULL, 1,
       '2026-01-0' || n || ' 00:00:00.000000', '2026-01-0' || n || ' 00:00:00.000000'
FROM users u, (SELECT 1 AS n UNION SELECT 2 UNION SELECT 3) WHERE u.email = 'carl@example.com'
"""
"""Three refresh tokens of ``carl``, the third already revoked."""


def record_user() -> list[dict[str, Any]]:
    """Run the ``user`` scenario against a SQLite project.

    Returns:
        list[dict[str, Any]]: Every step with its masked output and the rows after it.
    """
    from sqlalchemy import create_engine

    steps: list[dict[str, Any]] = []
    with workdir({}) as root:
        write(root, {"src/__init__.py": "", "src/db/__init__.py": "", "src/db/models/__init__.py": USER_MODELS})
        database: pathlib.Path = root / "app.db"
        write(root, {".env": "DATABASE_URL=sqlite+aiosqlite:///./app.db\n"})
        sys.path.insert(0, str(root))
        metadata = BaseUserModel.metadata
        saved = {name: metadata.tables[name] for name in OWN_TABLES if name in metadata.tables}
        for table in saved.values():
            metadata.remove(table)
        models = importlib.import_module("src.db.models")
        engine = create_engine("sqlite:///" + str(database))
        models.UserModel.metadata.create_all(engine)
        engine.dispose()
        for step in USER_STEPS:
            outcome: dict[str, Any] = invoke(step["args"], step.get("stdin"))
            steps.append(
                {
                    "args": step["args"],
                    "stdin": step.get("stdin"),
                    "stdout": mask(outcome["stdout"]),
                    "stderr": mask(outcome["stderr"]),
                    "exit_code": outcome["exit_code"],
                    "rows": table_rows(database),
                }
            )
            if step["args"][:3] == ["user", "create", "-e"] and step["args"][3] == "carl@example.com":
                with contextlib.closing(sqlite3.connect(database)) as connection:
                    connection.execute(SEED_TOKENS)
                    connection.commit()
                steps[-1]["rows"] = table_rows(database)
        for name in OWN_TABLES:
            if name in metadata.tables:
                metadata.remove(metadata.tables[name])
        for table in saved.values():
            metadata._add_table(table.name, table.schema, table)
    return steps


def record_cli() -> dict[str, Any]:
    """Record every CLI case.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "secrets": record_secrets(),
        "check_config": record_check_config(),
        "doctor": record_doctor(),
        "compose": record_compose(),
        "user": record_user(),
    }
