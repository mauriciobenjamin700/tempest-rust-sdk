"""Record ``TimedRotatingFileHandler`` (UTC) for the Rust time rotation.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/rotation_time.json``. Each scenario
pre-creates files with fixed modification times, builds the handler the way
``configure_logging`` does (``utc=True``) under a scripted clock, emits one
message per step and records the directory: every file and its content.
"""

import logging
import os
import tempfile
from logging.handlers import TimedRotatingFileHandler
from pathlib import Path
from typing import Any
from unittest import mock

T0: int = 1_700_000_000
"""2023-11-14T22:13:20Z, a Tuesday."""

SCENARIOS: list[dict[str, Any]] = [
    {"name": "seconds", "when": "S", "interval": 1, "backup_count": 2, "files": {"app.log": T0}, "steps": [T0, T0 + 1, T0 + 1, T0 + 3, T0 + 4, T0 + 10]},
    {"name": "minutes every 2", "when": "m", "interval": 2, "backup_count": 0, "files": {"app.log": T0}, "steps": [T0 + 30, T0 + 119, T0 + 120, T0 + 400]},
    {"name": "hours", "when": "H", "interval": 1, "backup_count": 1, "files": {"app.log": T0}, "steps": [T0 + 3599, T0 + 3600, T0 + 7300, T0 + 20000]},
    {"name": "days", "when": "D", "interval": 1, "backup_count": 3, "files": {"app.log": T0}, "steps": [T0 + 86400, T0 + 2 * 86400 + 5]},
    {"name": "midnight", "when": "midnight", "interval": 1, "backup_count": 2, "files": {"app.log": T0}, "steps": [T0 + 6399, T0 + 6400, T0 + 6400 + 86400, T0 + 6400 + 3 * 86400]},
    {"name": "midnight every 2", "when": "MIDNIGHT", "interval": 2, "backup_count": 5, "files": {"app.log": T0}, "steps": [T0 + 6400, T0 + 6400 + 86400, T0 + 6400 + 2 * 86400]},
    {"name": "weekly on wednesday", "when": "W2", "interval": 1, "backup_count": 2, "files": {"app.log": T0}, "steps": [T0 + 6399, T0 + 6400, T0 + 6400 + 86400, T0 + 6400 + 7 * 86400]},
    {"name": "weekly on monday", "when": "W0", "interval": 2, "backup_count": 2, "files": {"app.log": T0}, "steps": [T0 + 6 * 86400, T0 + 20 * 86400]},
    {"name": "destination exists", "when": "S", "interval": 1, "backup_count": 0, "files": {"app.log": T0, "app.log.2023-11-14_22-13-20": T0}, "steps": [T0 + 1, T0 + 2, T0 + 3]},
    {"name": "backups and unrelated files", "when": "S", "interval": 1, "backup_count": 2, "files": {"app.log": T0, "app.log.2023-01-01_00-00-00": T0, "app.log.bak": T0, "app.log.2023-01-01_00-00-001": T0, "other.log.2023-01-01_00-00-00": T0}, "steps": [T0 + 1, T0 + 2, T0 + 3]},
]
"""Every rotation scenario."""


def _run(scenario: dict[str, Any]) -> dict[str, str]:
    """Play one scenario and return the directory contents.

    Args:
        scenario (dict[str, Any]): An entry of :data:`SCENARIOS`.

    Returns:
        dict[str, str]: File name to content.
    """
    with tempfile.TemporaryDirectory() as directory:
        root: Path = Path(directory)
        for name, mtime in scenario["files"].items():
            (root / name).write_text(f"{name}\n")
            os.utime(root / name, (mtime, mtime))
        clock: dict[str, int] = {"now": T0}
        with mock.patch("logging.handlers.time.time", lambda: clock["now"]):
            handler: TimedRotatingFileHandler = TimedRotatingFileHandler(
                root / "app.log",
                when=scenario["when"],
                interval=scenario["interval"],
                backupCount=scenario["backup_count"],
                encoding="utf-8",
                utc=True,
            )
            handler.setFormatter(logging.Formatter("%(message)s"))
            for index, now in enumerate(scenario["steps"]):
                clock["now"] = now
                handler.emit(logging.LogRecord("a", logging.INFO, __file__, 1, f"line {index} at {now}", None, None))
            handler.close()
        return {path.name: path.read_text() for path in sorted(root.iterdir())}


def record_rotation_time() -> dict[str, Any]:
    """Play every scenario.

    Returns:
        dict[str, Any]: The scenarios with the resulting directories.
    """
    return {"scenarios": [{**scenario, "result": _run(scenario)} for scenario in SCENARIOS]}
