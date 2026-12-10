"""Record the Python ``DatabaseBackup`` against fake client tools.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/backup.json``.

Every step of :data:`STEPS` runs in a fresh temporary directory (the
working directory during the step) with ``PATH`` holding only fake
``pg_dump`` / ``pg_restore`` / ``psql`` / ``docker`` scripts
(:data:`FAKE_TOOL`). A fake logs its name, arguments, ``PGPASSWORD`` and
whether stdin is a file, writes ``DUMP`` where a dump goes, and
fails with ``boom`` when ``FAKE_FAIL`` is set. Per step the fixture keeps:

- ``input``: the step as :data:`STEPS` gives it, which the Rust test
  replays;
- ``result``: the returned path, ``null``, or ``{"error", "message"}``;
- ``calls``: the logged tool invocations;
- ``files``: every file under the directory, with content and mode.

Paths are relative to the directory; the fake bin directory reads
``<bin>`` and a ``%Y%m%d-%H%M%S`` stamp reads ``<stamp>``.
"""

from __future__ import annotations

import os
import re
import stat
import tempfile
from pathlib import Path
from typing import Any

from tempest_fastapi_sdk.db.backup import DatabaseBackup

FAKE_TOOL: str = r"""#!/bin/sh
name="${0##*/}"
if [ -f /dev/stdin ]; then stdin=file; else stdin=none; fi
{
  printf '%s' "$name"
  for arg in "$@"; do printf '\t%s' "$arg"; done
  printf '\n%s\n%s\n' "${PGPASSWORD-unset}" "$stdin"
} >> "$FAKE_LOG"
if [ -n "$FAKE_FAIL" ]; then echo boom >&2; exit 3; fi
previous=""
for arg in "$@"; do
  if [ "$previous" = "-f" ] && [ "$name" = pg_dump ]; then printf DUMP > "$arg"; fi
  previous="$arg"
done
if [ "$name" = docker ]; then case "$*" in *pg_dump*) printf DUMP ;; esac; fi
exit 0
"""
"""The fake client tool, installed under each tool name."""

PG_URL: str = "postgresql+asyncpg://alice:s%40cret@db.local:5433/shop"
"""A Postgres URL with every part and a percent-encoded password."""

STEPS: list[dict[str, Any]] = [
    {"name": "pg_backup_custom", "url": PG_URL, "op": "backup", "output": "out/db.dump"},
    {"name": "pg_backup_plain_by_suffix", "url": PG_URL, "op": "backup", "output": "out/db.sql"},
    {"name": "pg_backup_forced_plain", "url": PG_URL, "op": "backup", "output": "out/db.bak", "plain": True},
    {"name": "pg_backup_forced_custom", "url": PG_URL, "op": "backup", "output": "out/db.sql", "plain": False},
    {"name": "pg_backup_default_output", "url": PG_URL, "op": "backup"},
    {"name": "pg_backup_default_plain", "url": PG_URL, "op": "backup", "plain": True},
    {"name": "pg_backup_minimal_url", "url": "postgresql:///shop", "op": "backup", "output": "db.dump"},
    {"name": "pg_backup_fails", "url": PG_URL, "op": "backup", "output": "out/db.dump", "fail": True},
    {"name": "pg_backup_no_tool", "url": PG_URL, "op": "backup", "output": "out/db.dump", "tools": False},
    {"name": "pg_backup_docker", "url": PG_URL, "op": "backup", "output": "out/db.dump", "docker": "pg"},
    {"name": "pg_backup_docker_fails", "url": PG_URL, "op": "backup", "output": "out/db.dump", "docker": "pg", "fail": True},
    {"name": "pg_restore_dump", "url": PG_URL, "op": "restore", "source": "db.dump"},
    {"name": "pg_restore_dump_no_clean", "url": PG_URL, "op": "restore", "source": "db.dump", "clean": False},
    {"name": "pg_restore_sql", "url": PG_URL, "op": "restore", "source": "db.sql"},
    {"name": "pg_restore_sql_no_clean", "url": PG_URL, "op": "restore", "source": "db.sql", "clean": False},
    {"name": "pg_restore_docker_sql", "url": PG_URL, "op": "restore", "source": "db.sql", "docker": "pg"},
    {"name": "pg_restore_docker_dump", "url": PG_URL, "op": "restore", "source": "db.dump", "docker": "pg", "clean": False},
    {"name": "pg_restore_fails", "url": PG_URL, "op": "restore", "source": "db.dump", "fail": True},
    {"name": "restore_missing_source", "url": PG_URL, "op": "restore", "source": "nope.dump"},
    {"name": "sqlite_backup", "url": "sqlite+aiosqlite:///./app.db", "op": "backup", "output": "out/copy.sqlite"},
    {"name": "sqlite_backup_default", "url": "sqlite+aiosqlite:///./data/app.db", "op": "backup"},
    {"name": "sqlite_backup_missing", "url": "sqlite+aiosqlite:///./gone.db", "op": "backup", "output": "x.sqlite"},
    {"name": "sqlite_backup_memory", "url": "sqlite+aiosqlite:///:memory:", "op": "backup", "output": "x.sqlite"},
    {"name": "sqlite_restore", "url": "sqlite+aiosqlite:///./restored/app.db", "op": "restore", "source": "db.sqlite"},
    {"name": "mysql_backup", "url": "mysql+aiomysql://u:p@h/db", "op": "backup", "output": "x.sql"},
    {"name": "mysql_restore", "url": "mysql+aiomysql://u:p@h/db", "op": "restore", "source": "db.sql"},
]
"""The steps; the Rust test replays the same ones."""

SEED_FILES: dict[str, str] = {
    "app.db": "SQLITE-APP",
    "data/app.db": "SQLITE-DATA",
    "db.dump": "PGDMP-BYTES",
    "db.sql": "CREATE TABLE t();",
    "db.sqlite": "SQLITE-BACKUP",
}
"""Files present in the directory before every step."""

STAMP: re.Pattern[str] = re.compile(r"\d{8}-\d{6}")


def _calls(log: Path, bin_dir: Path) -> list[dict[str, Any]]:
    """Parse the fake tools' log.

    Args:
        log (Path): The log file.
        bin_dir (Path): The fake bin directory, shown as ``<bin>``.

    Returns:
        list[dict[str, Any]]: One entry per invocation.
    """
    if not log.exists():
        return []
    lines = STAMP.sub("<stamp>", log.read_text().replace(str(bin_dir), "<bin>")).split("\n")
    calls: list[dict[str, Any]] = []
    for index in range(0, len(lines) - 2, 3):
        argv = lines[index].split("\t")
        calls.append({"argv": argv, "pgpassword": lines[index + 1], "stdin": lines[index + 2]})
    return calls


def _files(root: Path) -> dict[str, Any]:
    """Every file under ``root`` with content and mode.

    Args:
        root (Path): The step directory.

    Returns:
        dict[str, Any]: Relative path to ``{"content", "mode"}``.
    """
    found: dict[str, Any] = {}
    for path in sorted(root.rglob("*")):
        if path.is_file() and path.name != "fake.log":
            relative = STAMP.sub("<stamp>", str(path.relative_to(root)))
            found[relative] = {"content": path.read_text(), "mode": oct(stat.S_IMODE(path.stat().st_mode))}
    for path in sorted(root.rglob("*")):
        if path.is_dir() and path.name in {"backups", "out"}:
            found[f"{path.relative_to(root)}/"] = {"mode": oct(stat.S_IMODE(path.stat().st_mode))}
    return found


def _step(step: dict[str, Any], bin_dir: Path) -> dict[str, Any]:
    """Run one step in a fresh directory.

    Args:
        step (dict[str, Any]): The step.
        bin_dir (Path): The fake bin directory.

    Returns:
        dict[str, Any]: The recorded step.
    """
    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        for name, content in SEED_FILES.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(content)
            (root / name).chmod(0o644)
        log = root / "fake.log"
        previous = os.getcwd()
        saved = {key: os.environ.get(key) for key in ("PATH", "FAKE_LOG", "FAKE_FAIL", "PGPASSWORD")}
        os.environ["PATH"] = str(bin_dir) if step.get("tools", True) else str(root / "empty")
        os.environ["FAKE_LOG"] = str(log)
        os.environ.pop("PGPASSWORD", None)
        if step.get("fail"):
            os.environ["FAKE_FAIL"] = "1"
        else:
            os.environ.pop("FAKE_FAIL", None)
        os.chdir(root)
        try:
            backup = DatabaseBackup(step["url"], docker_container=step.get("docker"))
            if step["op"] == "backup":
                output = Path(step["output"]) if "output" in step else None
                written = backup.backup(output, plain=step.get("plain"))
                result: Any = STAMP.sub("<stamp>", str(written))
            else:
                backup.restore(Path(step["source"]), clean=step.get("clean", True))
                result = None
        except Exception as error:
            result = {"error": type(error).__name__, "message": str(error).replace(str(bin_dir), "<bin>")}
        finally:
            os.chdir(previous)
            for key, value in saved.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value
        return {"name": step["name"], "input": step, "result": result, "calls": _calls(log, bin_dir), "files": _files(root)}


def record_backup() -> dict[str, Any]:
    """Run every step.

    Returns:
        dict[str, Any]: The fixture document.
    """
    previous_umask = os.umask(0o022)
    try:
        with tempfile.TemporaryDirectory() as raw:
            bin_dir = Path(raw)
            for tool in ("pg_dump", "pg_restore", "psql", "docker"):
                (bin_dir / tool).write_text(FAKE_TOOL)
                (bin_dir / tool).chmod(0o755)
            return {"fake_tool": FAKE_TOOL, "seed_files": SEED_FILES, "steps": [_step(step, bin_dir) for step in STEPS]}
    finally:
        os.umask(previous_umask)
