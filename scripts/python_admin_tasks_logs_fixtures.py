"""Record the Python admin task panel and logs page for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_tasks_logs.json``.

Two scenarios over a site with no model. ``tasks_logs`` mounts the task
panel (an in-memory ``TaskQueue`` whose registry declares cron, interval,
one-shot and on-demand tasks, plus a deterministic fake ``JobStore``) and the
logs page over a directory of JSON log files, with no access policy: the
steps cover the dashboard links, the runs list (filtered, limited, unknown
status), the run detail (running, done, failed, gone, not a UUID), the
cancel action (missing and wrong CSRF, cancelled, already finished), the
logs page (sources, filter, pages, empty filter, invalid query) and the
export as markdown and JSON. ``tasks_logs_denied`` has an access policy and
a surface policy allowing only the logs page, whose directory does not
exist: the task routes answer ``403`` and the logs page its empty state.

The job rows and the log files are written into the fixture, so the Rust
test rebuilds the same store and the same directory.
"""

from __future__ import annotations

import asyncio
import datetime
import json
import pathlib
import tempfile
import uuid
from typing import Any

import bcrypt

from python_admin_fixtures import (
    BCRYPT_SALT,
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    USER_COLUMNS,
    ContractUser,
    Tables,
    _get,
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, AdminSurfaceEnum
from tempest_fastapi_sdk.admin.tasks import TaskPanelService
from tempest_fastapi_sdk.tasks import CANCELLABLE_JOB_STATUSES, JobNotFoundError, RetryPolicy, TaskQueue
from tempest_fastapi_sdk.utils.datetime import utcnow

TL_TABLES: Tables = (("admin_users", ContractUser, USER_COLUMNS),)


def _at(hour: int, minute: int = 0, second: int = 0) -> str:
    """An ISO instant on the scenario day."""
    return datetime.datetime(2026, 1, 1, hour, minute, second, tzinfo=datetime.UTC).isoformat()


JOBS: list[dict[str, Any]] = [
    {
        "id": str(uuid.UUID(int=0xC1)),
        "kind": "reports:nightly",
        "status": "running",
        "stage": "render",
        "progress": 0.42,
        "attempts": 1,
        "max_attempts": 3,
        "created_at": _at(11),
        "started_at": _at(11, 1),
        "finished_at": None,
        "result_id": None,
        "error": None,
    },
    {
        "id": str(uuid.UUID(int=0xC2)),
        "kind": "emails:digest",
        "status": "failed",
        "stage": None,
        "progress": 0.1,
        "attempts": 3,
        "max_attempts": 3,
        "created_at": _at(10),
        "started_at": _at(10, 0, 5),
        "finished_at": _at(10, 5),
        "result_id": None,
        "error": "SMTP relay refused <mx.example.com> & gave up",
    },
    {
        "id": str(uuid.UUID(int=0xC3)),
        "kind": "exports:csv",
        "status": "done",
        "stage": "upload",
        "progress": 1.0,
        "attempts": 1,
        "max_attempts": 1,
        "created_at": _at(9),
        "started_at": _at(9, 0, 1),
        "finished_at": _at(9, 2),
        "result_id": "artifact-7",
        "error": None,
    },
    {
        "id": str(uuid.UUID(int=0xC4)),
        "kind": "imports:sheet",
        "status": "queued",
        "stage": None,
        "progress": 0.0,
        "attempts": 0,
        "max_attempts": 3,
        "created_at": _at(11, 30),
        "started_at": None,
        "finished_at": None,
        "result_id": None,
        "error": None,
    },
]
"""The job rows the fake store starts from."""


class FakeJob:
    """A job row with the attributes the panel reads."""

    def __init__(self, row: dict[str, Any]) -> None:
        """Build the row from its JSON form."""
        self.id: uuid.UUID = uuid.UUID(row["id"])
        self.kind: str = row["kind"]
        self.status: str = row["status"]
        self.stage: str | None = row["stage"]
        self.progress: float = row["progress"]
        self.attempts: int = row["attempts"]
        self.max_attempts: int = row["max_attempts"]
        self.created_at: datetime.datetime = datetime.datetime.fromisoformat(row["created_at"])
        self.started_at: datetime.datetime | None = _instant(row["started_at"])
        self.finished_at: datetime.datetime | None = _instant(row["finished_at"])
        self.result_id: str | None = row["result_id"]
        self.error: str | None = row["error"]


def _instant(value: str | None) -> datetime.datetime | None:
    """Parse an optional ISO instant."""
    return datetime.datetime.fromisoformat(value) if value is not None else None


class FakeJobStore:
    """The three ``JobStore`` methods the panel calls, over a dict.

    ``cancel`` behaves as the real store: only a queued or running row
    moves to ``cancelled``, with ``error`` set to the reason and
    ``finished_at`` to the (patched) clock.
    """

    def __init__(self, rows: list[dict[str, Any]]) -> None:
        """Load the rows."""
        self._jobs: dict[uuid.UUID, FakeJob] = {job.id: job for job in map(FakeJob, rows)}

    async def list_recent(self, *, status: str | None = None, limit: int = 20) -> list[FakeJob]:
        """The rows with ``status``, newest first, at most ``limit``."""
        rows = [job for job in self._jobs.values() if status is None or job.status == str(status)]
        return sorted(rows, key=lambda job: job.created_at, reverse=True)[:limit]

    async def get(self, job_id: uuid.UUID) -> FakeJob:
        """The row ``job_id``, or ``JobNotFoundError``."""
        try:
            return self._jobs[job_id]
        except KeyError:
            raise JobNotFoundError(str(job_id)) from None

    async def cancel(self, job_id: uuid.UUID, *, reason: str | None = None) -> FakeJob | None:
        """Cancel a queued or running row; ``None`` when there is nothing to stop."""
        job = self._jobs.get(job_id)
        if job is None or job.status not in CANCELLABLE_JOB_STATUSES:
            return None
        job.status = "cancelled"
        job.error = reason
        job.finished_at = utcnow()
        return job


def _queue() -> TaskQueue:
    """An in-memory queue declaring every kind of trigger."""
    tq = TaskQueue.memory()

    async def noop() -> None:
        """Do nothing."""

    tq.cron("0 3 * * *", cron_offset=datetime.timedelta(hours=-3), name="reports:nightly", **RetryPolicy(max_retries=5).as_labels())(noop)
    tq.interval(900, name="metrics:flush")(noop)
    tq.task(name="cleanup:once", schedule=[{"time": datetime.datetime(2026, 2, 1, 8, 0, tzinfo=datetime.UTC)}])(noop)
    tq.task(name="sync:multi", schedule=[{"cron": "*/5 * * * *"}, {"interval": datetime.timedelta(seconds=60)}])(noop)
    tq.task(name="emails:send", retry=RetryPolicy(max_retries=4))(noop)
    tq.task(name="audit:rebuild", retry_on_error=True)(noop)
    tq.task(name="cache:clear")(noop)
    return tq


def _record(timestamp: str, level: str, message: str, **fields: Any) -> dict[str, Any]:
    """One structured log record."""
    return {"timestamp": timestamp, "level": level, "logger": "app", "message": message, **fields}


TRACEBACK: str = 'Traceback (most recent call last):\n  File "app/orders.py", line 12, in create\nValueError: boom <x> & y'

ERROR_RECORD: dict[str, Any] = _record(
    "2026-01-01T11:20:00.000000+00:00",
    "ERROR",
    "Unhandled error in POST /api/orders",
    logger="app.api",
    path="/api/orders",
    method="POST",
    status_code=500,
    request_id="req-9",
    exception=TRACEBACK,
)


def _lines(records: list[dict[str, Any]]) -> str:
    """Records as JSON lines."""
    return "".join(json.dumps(record) + "\n" for record in records)


def _log_files() -> dict[str, str]:
    """The log directory: file name to its JSON-lines content.

    ``info.log`` carries a line that is not JSON and ``warning.log`` a
    record without ``logger``: the reader skips both, as it skips any line
    ``LogEntrySchema`` refuses.
    """
    debug = [
        _record(f"2026-01-01T10:{index // 60:02d}:{index % 60:02d}.000000+00:00", "DEBUG", f"tick {index}")
        for index in range(52)
    ]
    info = [
        _record(
            "2026-01-01T11:00:00.000000+00:00",
            "INFO",
            "GET /health 200",
            logger="app.http",
            path="/health",
            method="GET",
            status_code=200,
            request_id=None,
        ),
        _record("2026-01-01T11:05:00.000000+00:00", "INFO", "Cache warmed <42 keys> & ready", logger="app.cache"),
    ]
    warning = [
        {
            "timestamp": "2026-01-01T11:10:00.000000+00:00",
            "level": "WARNING",
            "name": "app.jobs",
            "message": "Job slow: 12.5s",
        }
    ]
    return {
        "debug.log": _lines(debug),
        "info.log": _lines(info[:1]) + "not json\n" + _lines(info[1:]),
        "warning.log": _lines(warning),
        "error.log": _lines([ERROR_RECORD]),
        "500.log": _lines([ERROR_RECORD]),
    }


def _policy(_principal: Any, _admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow every model action."""
    return True


def _logs_only(_principal: Any, surface: AdminSurfaceEnum) -> bool:
    """Open the logs page and nothing else."""
    return surface is AdminSurfaceEnum.LOGS


def _empty_site(scenario: dict[str, Any]) -> AdminSite:
    """A site with no model: the pages under test are not about one."""
    return AdminSite(**scenario["site"])


def _users_only(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed only the accounts."""
    return {"admin_users": _seed(hashed)["admin_users"]}


RUNNING: str = f"/admin/tasks/{uuid.UUID(int=0xC1)}"
FAILED: str = f"/admin/tasks/{uuid.UUID(int=0xC2)}"
DONE: str = f"/admin/tasks/{uuid.UUID(int=0xC3)}"
GONE: str = f"/admin/tasks/{uuid.UUID(int=0xFF)}"
CSRF: list[list[str]] = [["csrf_token", "{csrf}"]]

TL_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("tasks", "/admin/tasks"),
    _get("tasks_failed", "/admin/tasks?status=failed"),
    _get("tasks_unknown_status", "/admin/tasks?status=bogus"),
    _get("detail_running", RUNNING, save={"csrf": "csrf_token"}),
    _get("detail_failed", FAILED),
    _get("detail_done", DONE),
    _get("detail_gone", GONE),
    _get("detail_not_uuid", "/admin/tasks/not-a-uuid"),
    _post("cancel_no_csrf", f"{RUNNING}/cancel", []),
    _post("cancel_bad_csrf", f"{RUNNING}/cancel", [["csrf_token", "wrong"]]),
    _post("cancel_running", f"{RUNNING}/cancel", CSRF),
    _get("detail_cancelled", RUNNING),
    _post("cancel_done", f"{DONE}/cancel", CSRF),
    _post("cancel_gone", f"{GONE}/cancel", CSRF),
    _get("tasks_after", "/admin/tasks"),
    _get("logs", "/admin/logs"),
    _get("logs_page_2", "/admin/logs?page=2"),
    _get("logs_page_past", "/admin/logs?page=9"),
    _get("logs_error", "/admin/logs?source=error"),
    _get("logs_500", "/admin/logs?source=500"),
    _get("logs_query", "/admin/logs?source=all&q=CACHE"),
    _get("logs_no_match", "/admin/logs?q=nothing+here"),
    _get("logs_bad_source", "/admin/logs?source=bogus"),
    _get("logs_bad_page", "/admin/logs?page=0"),
    _get("logs_export_md", "/admin/logs/export?source=all&format=md"),
    _get("logs_export_json", "/admin/logs/export?source=error&format=json"),
    _get("logs_export_query", "/admin/logs/export?q=cache"),
    _get("logs_export_bad_format", "/admin/logs/export?format=xml"),
]

DENIED_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("tasks", "/admin/tasks"),
    _get("detail", RUNNING),
    _post("cancel", f"{RUNNING}/cancel", CSRF),
    _get("logs", "/admin/logs"),
    _get("logs_export", "/admin/logs/export"),
]

SITE: dict[str, Any] = {"title": "Contract Admin", "locale": "en", "theme": None}

TL_SCENARIOS: list[dict[str, Any]] = [
    {"name": "tasks_logs", "locale": "en", "cookie_secure": False, "policy": False, "site": SITE, "steps": TL_STEPS},
    {
        "name": "tasks_logs_denied",
        "locale": "en",
        "cookie_secure": False,
        "policy": True,
        "site": SITE,
        "steps": DENIED_STEPS,
    },
]


async def _record_scenario(scenario: dict[str, Any], hashed: str, log_dir: pathlib.Path) -> dict[str, Any]:
    """Run one scenario with its task panel and log directory."""
    denied = scenario["name"] == "tasks_logs_denied"
    panel = (
        TaskPanelService(job_store=FakeJobStore(JOBS))
        if denied
        else TaskPanelService(queue=_queue(), job_store=FakeJobStore(JOBS), recent_limit=3)
    )
    extra: dict[str, Any] = {
        "tasks": panel,
        "show_logs": True,
        "log_dir": log_dir / "missing" if denied else log_dir,
    }
    if denied:
        extra["surface_policy"] = _logs_only
    built = {**scenario, "site": _site_arguments(scenario["site"])}
    return await _run_scenario(
        built,
        hashed,
        tables=TL_TABLES,
        seed_rows=_users_only,
        build_site=_empty_site,
        policy=_policy,
        router_extra=extra,
    )


def record_admin_tasks_logs() -> dict[str, Any]:
    """Record the task panel and logs scenarios."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    files = _log_files()
    scenarios: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory() as directory:
        log_dir = pathlib.Path(directory)
        for name, content in files.items():
            (log_dir / name).write_text(content)
        for scenario in TL_SCENARIOS:
            result = asyncio.run(_record_scenario(scenario, hashed, log_dir))
            result["site"] = scenario["site"]
            result["jobs"] = JOBS
            result["log_files"] = {} if scenario["name"] == "tasks_logs_denied" else files
            scenarios.append(result)
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": scenarios,
    }
