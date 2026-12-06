"""Record the broker-free half of ``tempest_fastapi_sdk.tasks`` for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/tasks.json``. Everything here runs
without a broker, so it is deterministic by construction:

- ``labels``: what TaskIQ's ``prepare_label`` writes for each label value and
  what ``parse_label`` reads back.
- ``messages``: the exact bytes the broker's default formatter (``json.dumps``
  of the message, ASCII-escaped) puts on the broker for a call to tasks registered the way ``TaskQueue`` registers them.
- ``decode``: how a worker parses a message body, labels included.
- ``cron``: the builders, ``normalize_cron_offset``, ``pycron.is_now`` over a
  grid of instants, ``is_cron_task_now`` and the next runs from a fixed clock.
- ``scheduler``: which schedules ``SchedulerLoop`` sends on each tick of a
  scripted clock.
- ``results``: the JSON a Redis result backend stores for a result.
- ``retry``: the dead-letter decision of ``_is_terminal_failure``.
- ``progress``: ``PhasePlan`` bounds, expectations and fractions.
- ``heartbeat``: the file ``write_heartbeat`` writes and what
  ``read_heartbeat`` / ``is_heartbeat_fresh`` make of a file.
"""

import base64
import json
import pathlib
import tempfile
from datetime import UTC, datetime, timedelta
from typing import Any

import pycron
from taskiq.cli.scheduler.run import SchedulerLoop, is_cron_task_now
from taskiq.compat import model_dump
from taskiq.exceptions import NoResultError
from taskiq.kicker import AsyncKicker
from taskiq.labels import parse_label, prepare_label
from taskiq.result import TaskiqResult
from taskiq.scheduler.scheduled_task import ScheduledTask
from taskiq.serializers import JSONSerializer

from tempest_fastapi_sdk.tasks import (
    CronOffsetEnum,
    Phase,
    PhasePlan,
    RetryPolicy,
    TaskQueue,
    daily,
    every_minute,
    every_n_minutes,
    hourly,
    is_heartbeat_fresh,
    monthly,
    normalize_cron_offset,
    normalize_schedule,
    read_heartbeat,
    weekdays,
    weekends,
    weekly,
    write_heartbeat,
)
from tempest_fastapi_sdk.tasks.observability import _is_terminal_failure

LABEL_VALUES: list[tuple[str, Any]] = [
    ("int", 5),
    ("negative", -3),
    ("str", "queue-a"),
    ("empty", ""),
    ("unicode", "café"),
    ("float", 2.5),
    ("whole_float", 30.0),
    ("big_float", 1e16),
    ("true", True),
    ("false", False),
    ("bytes", b"\x00ab"),
    ("none", None),
    ("list", [1, "a"]),
    ("dict", {"a": 1}),
]
"""Label values of every Python type TaskIQ distinguishes."""

PARSE_CASES: list[tuple[str, int]] = [
    ("5", 2),
    ("-3", 2),
    (" 7 ", 2),
    ("x", 2),
    ("2.5", 4),
    ("30", 4),
    ("1e3", 4),
    ("nope", 4),
    ("True", 5),
    ("true", 5),
    ("yes", 5),
    ("AGFi", 6),
    ("queue", 3),
    ("[1, 'a']", 1),
]
"""``(text, type)`` pairs a worker parses."""


def label_case(value: Any) -> dict[str, Any]:
    """Describe what ``prepare_label`` writes for ``value``.

    Args:
        value (Any): The label value.

    Returns:
        dict[str, Any]: The text and the type number.
    """
    text, kind = prepare_label(value)
    return {"text": text, "type": kind}


def parsed(value: Any) -> Any:
    """Render a parsed label as JSON.

    Args:
        value (Any): What ``parse_label`` returned.

    Returns:
        Any: Bytes become ``{"bytes": [...]}``, everything else stays.
    """
    if isinstance(value, bytes):
        return {"bytes": list(value)}
    return value


def record_labels() -> dict[str, Any]:
    """Record ``prepare_label`` and ``parse_label``.

    Returns:
        dict[str, Any]: The ``prepare`` and ``parse`` cases.
    """
    parse: list[dict[str, Any]] = []
    for text, kind in PARSE_CASES:
        try:
            parse.append({"text": text, "type": kind, "value": parsed(parse_label(text, kind))})
        except (ValueError, base64.binascii.Error) as exc:
            parse.append({"text": text, "type": kind, "error": type(exc).__name__})
    return {
        "prepare": [{"name": name, **label_case(value)} for name, value in LABEL_VALUES],
        "parse": parse,
    }


def registered_queue() -> TaskQueue:
    """Register the tasks the message cases call, as a service would.

    Returns:
        TaskQueue: An in-memory queue holding them.
    """
    queue: TaskQueue = TaskQueue.memory()

    @queue.task(name="emails:send")
    async def plain(*args: Any, **kwargs: Any) -> None:
        """A task with no options."""

    @queue.task(name="reports:nightly", retry=RetryPolicy(max_retries=5), timeout=2.5)
    async def retried(*args: Any, **kwargs: Any) -> None:
        """A retrying task with a timeout."""

    @queue.task(name="ack:received", ack_type="when_received", priority=3, queue_name="fast")
    async def labelled(*args: Any, **kwargs: Any) -> None:
        """A task with string and integer labels."""

    @queue.cron("*/5 * * * *", cron_offset=CronOffsetEnum.BRASILIA, name="sweep:cron")
    async def cron(*args: Any, **kwargs: Any) -> None:
        """A cron task with an offset."""

    @queue.cron("0 9 * * MON-FRI", name="digest:cron")
    async def cron_plain(*args: Any, **kwargs: Any) -> None:
        """A cron task without an offset."""

    @queue.interval(30, name="poll:interval")
    async def interval(*args: Any, **kwargs: Any) -> None:
        """An interval task."""

    @queue.interval(timedelta(minutes=90, milliseconds=500), name="poll:long")
    async def interval_long(*args: Any, **kwargs: Any) -> None:
        """An interval task over a day boundary of the repr."""

    @queue.cron("0 0 * * *", cron_offset=timedelta(hours=5, minutes=30), name="india:cron")
    async def cron_positive(*args: Any, **kwargs: Any) -> None:
        """A cron task with a positive offset."""

    return queue


MESSAGE_CALLS: list[tuple[str, list[Any], dict[str, Any]]] = [
    ("emails:send", [], {}),
    ("emails:send", ["a@b.c", "Ana"], {}),
    ("emails:send", [], {"to": "a@b.c", "name": "José"}),
    ("emails:send", [1, -2, 1.5, 1e16, 1e-5, 1e-7, 100.0, True, None], {"nested": {"z": [1, {"y": None}]}}),
    ("emails:send", ["tab\tnew\nline \"q\" \\ \u0001 \u007f / 🎉"], {}),
    ("reports:nightly", [42], {"day": "2026-01-01"}),
    ("ack:received", [], {"x": 1}),
    ("sweep:cron", [], {}),
    ("digest:cron", [], {}),
    ("poll:interval", [], {}),
    ("poll:long", [], {}),
    ("india:cron", [], {}),
]
"""``(task, args, kwargs)`` of every message case."""


def record_messages() -> list[dict[str, Any]]:
    """Record the bytes ``Task.enqueue`` and ``enqueue_by_name`` put on the broker.

    Returns:
        list[dict[str, Any]]: Per case, the labels and the body.
    """
    queue: TaskQueue = registered_queue()
    cases: list[dict[str, Any]] = []
    for index, (name, args, kwargs) in enumerate(MESSAGE_CALLS):
        for by_name in (False, True):
            labels: dict[str, Any] = {} if by_name else dict(queue.broker.find_task(name).labels)
            kicker: AsyncKicker[Any, Any] = AsyncKicker(name, queue.broker, labels).with_task_id(
                f"{index:032x}"
            )
            message = kicker._prepare_message(*args, **kwargs)
            broker_message = queue.broker.formatter.dumps(message)
            cases.append(
                {
                    "task_name": name,
                    "by_name": by_name,
                    "task_id": message.task_id,
                    "args": args,
                    "kwargs": kwargs,
                    "labels": broker_message.labels,
                    "body": broker_message.message.decode(),
                }
            )
    return cases


DECODE_BODIES: list[str] = [
    '{"task_id":"a","task_name":"t","labels":{"retry_on_error":"True","max_retries":"5","timeout":"2.5"},'
    '"labels_types":{"retry_on_error":5,"max_retries":2,"timeout":4},"args":[1],"kwargs":{"k":"v"}}',
    '{"task_id":"a","task_name":"t","labels":{"x":"1"},"args":[],"kwargs":{}}',
    '{"task_id":"a","task_name":"t","labels":{"x":"1"},"labels_types":null,"args":[],"kwargs":{}}',
    '{"task_id":"a","task_name":"t","labels":{"x":7},"labels_types":{"x":3,"gone":2},"args":[],"kwargs":{}}',
    '{"task_id":"a","task_name":"t","labels":{"b":"AGFi"},"labels_types":{"b":6},"args":[],"kwargs":{}}',
    '{"task_id":"a","task_name":"t","labels":{"n":"x"},"labels_types":{"n":2},"args":[],"kwargs":{}}',
    '{"task_id":"a","task_name":"t","labels":{},"args":[],"kwargs":{},"extra":1}',
    '{"task_id":"a","task_name":"t","labels":{},"args":[]}',
    '{"task_id":1,"task_name":"t","labels":{},"args":[],"kwargs":{}}',
    "not json",
    "[]",
]
"""Message bodies a worker receives, some broken."""


def record_decode() -> list[dict[str, Any]]:
    """Record how a worker parses each body.

    Returns:
        list[dict[str, Any]]: The parsed message, or that it was skipped.
    """
    formatter: Any = TaskQueue.memory().broker.formatter
    cases: list[dict[str, Any]] = []
    for body in DECODE_BODIES:
        try:
            message = formatter.loads(body.encode())
            message.parse_labels()
        except Exception:
            cases.append({"body": body, "skipped": True})
            continue
        cases.append(
            {
                "body": body,
                "skipped": False,
                "task_id": message.task_id,
                "task_name": message.task_name,
                "labels": {key: parsed(value) for key, value in message.labels.items()},
                "args": message.args,
                "kwargs": message.kwargs,
            }
        )
    return cases


def attempt(call: Any) -> dict[str, Any]:
    """Run a builder call and describe its outcome.

    Args:
        call (Any): A zero-argument callable.

    Returns:
        dict[str, Any]: ``{"value": ...}`` or ``{"error": message}``.
    """
    try:
        value: Any = call()
    except ValueError as exc:
        return {"error": str(exc)}
    if isinstance(value, timedelta):
        return {"seconds": value.total_seconds()}
    return {"value": value}


BUILDER_CASES: list[tuple[str, list[Any]]] = [
    ("every_minute", []),
    ("every_n_minutes", [5]),
    ("every_n_minutes", [1]),
    ("every_n_minutes", [59]),
    ("every_n_minutes", [0]),
    ("every_n_minutes", [60]),
    ("hourly", []),
    ("hourly", [30]),
    ("hourly", [60]),
    ("daily", []),
    ("daily", [9]),
    ("daily", [23, 59]),
    ("daily", [24, 0]),
    ("daily", [9, -1]),
    ("weekly", ["MON"]),
    ("weekly", ["FRI", 18, 30]),
    ("weekly", ["MON-FRI", 25]),
    ("weekdays", [9]),
    ("weekdays", [9, 60]),
    ("weekends", [10, 15]),
    ("monthly", []),
    ("monthly", [15, 6, 45]),
    ("monthly", [0]),
    ("monthly", [32]),
]
"""``(builder, args)`` pairs."""

BUILDERS: dict[str, Any] = {
    "every_minute": every_minute,
    "every_n_minutes": every_n_minutes,
    "hourly": hourly,
    "daily": daily,
    "weekly": weekly,
    "weekdays": weekdays,
    "weekends": weekends,
    "monthly": monthly,
}
"""The builder functions by name."""

OFFSETS: list[str] = [
    "-03:00",
    "+05:30",
    "+00:00",
    "-00:00",
    "-12:00",
    "+14:00",
    "-3:00",
    "-03:00 ",
    "03:00",
    "UTC",
    "America/Sao_Paulo",
    "Not/AZone",
    "",
]
"""``cron_offset`` strings: numeric, IANA keys and garbage."""

CRON_EXPRESSIONS: list[str] = [
    "* * * * *",
    "*/5 * * * *",
    "*/15 */2 * * *",
    "30 * * * *",
    "0 12 * * *",
    "0 9 * * MON-FRI",
    "0 9 * * mon-fri",
    "0 0 * * SAT,SUN",
    "0 0 * * MON",
    "0 0 * * Sunday",
    "0 0 * * 0",
    "0 0 * * 7",
    "0 0 * * 5-1",
    "0 0 * * FRI-MON",
    "0 0 1 * *",
    "0 0 13 * FRI",
    "10-50/10 * * * *",
    "1,2,,3 * * * *",
    "a * * * *",
    "0 0 * 2 *",
    "0-5 0 * * *",
    "*/7 * * * *",
    "5/10 * * * *",
]
"""Expressions ``pycron.is_now`` is asked about."""

BROKEN_EXPRESSIONS: list[str] = ["* * * *", "* * * * * *", " * * * * *", "*/0 * * * *"]
"""Expressions ``pycron.is_now`` raises on."""

INSTANTS: list[datetime] = [
    datetime(2026, 1, 1, 0, 0, tzinfo=UTC),
    datetime(2026, 1, 2, 9, 0, tzinfo=UTC),
    datetime(2026, 1, 3, 0, 0, tzinfo=UTC),
    datetime(2026, 1, 4, 0, 0, tzinfo=UTC),
    datetime(2026, 1, 5, 0, 0, tzinfo=UTC),
    datetime(2026, 1, 5, 9, 0, tzinfo=UTC),
    datetime(2026, 2, 13, 0, 0, tzinfo=UTC),
    datetime(2026, 3, 13, 0, 0, tzinfo=UTC),
    datetime(2026, 2, 1, 0, 30, tzinfo=UTC),
    datetime(2026, 2, 1, 2, 2, tzinfo=UTC),
    datetime(2026, 6, 15, 12, 0, tzinfo=UTC),
    datetime(2026, 6, 15, 14, 45, tzinfo=UTC),
    datetime(2026, 6, 15, 12, 20, tzinfo=UTC),
    datetime(2026, 6, 15, 12, 55, tzinfo=UTC),
    datetime(2026, 6, 15, 12, 3, tzinfo=UTC),
    datetime(2026, 6, 15, 12, 35, tzinfo=UTC),
    datetime(2026, 6, 15, 12, 14, tzinfo=UTC),
]
"""Instants spread over weekdays, month days and minutes."""

NEXT_RUN_CASES: list[tuple[str, str | None]] = [
    ("* * * * *", None),
    ("*/5 * * * *", "-03:00"),
    ("0 9 * * MON-FRI", "-03:00"),
    ("0 9 * * MON-FRI", None),
    ("0 0 1 * *", "+05:30"),
    ("0 0 13 * FRI", None),
    ("0 0 29 2 *", None),
    ("30 23 * * SUN", "-05:00"),
]
"""``(expression, offset)`` pairs whose next runs are recorded."""

NEXT_RUN_START: datetime = datetime(2026, 1, 1, 0, 0, 30, tzinfo=UTC)
"""The fixed clock the next runs count from."""


def iso(moment: datetime) -> str:
    """Write an aware instant in UTC with ``Z``.

    Args:
        moment (datetime): The instant.

    Returns:
        str: ``YYYY-MM-DDTHH:MM:SS[.ffffff]Z``.
    """
    return moment.astimezone(UTC).isoformat().replace("+00:00", "Z")


def next_runs(expression: str, offset: str | None) -> list[str]:
    """List the next five firing instants, minute by minute, as the loop sends them.

    Args:
        expression (str): The cron expression.
        offset (str | None): A numeric ``cron_offset`` or ``None``.

    Returns:
        list[str]: Up to five instants within 1500 days of the start.
    """
    normalized: Any = None if offset is None else normalize_cron_offset(offset)
    runs: list[str] = []
    last: datetime | None = None
    moment: datetime = NEXT_RUN_START
    limit: datetime = NEXT_RUN_START + timedelta(days=1500)
    while len(runs) < 5 and moment < limit:
        if is_cron_task_now(expression, moment, offset=normalized, last_run=last):
            runs.append(iso(moment))
            last = moment
        moment += timedelta(minutes=1)
    return runs


def record_cron() -> dict[str, Any]:
    """Record the builders, the offsets and the cron matcher.

    Returns:
        dict[str, Any]: The cron cases.
    """
    is_now: list[dict[str, Any]] = []
    for expression in CRON_EXPRESSIONS:
        for moment in INSTANTS:
            is_now.append({"cron": expression, "at": iso(moment), "matches": pycron.is_now(expression, moment)})
    broken: list[dict[str, Any]] = []
    for expression in BROKEN_EXPRESSIONS:
        try:
            pycron.is_now(expression, INSTANTS[0])
        except Exception as exc:
            broken.append({"cron": expression, "error": type(exc).__name__})
    task_now: list[dict[str, Any]] = []
    for expression, offset, now, last in [
        ("0 9 * * *", "-03:00", datetime(2026, 1, 1, 12, 0, tzinfo=UTC), None),
        ("0 9 * * *", "-03:00", datetime(2026, 1, 1, 9, 0, tzinfo=UTC), None),
        ("* * * * *", None, datetime(2026, 1, 1, 9, 0, 40, tzinfo=UTC), datetime(2026, 1, 1, 9, 0, 0, tzinfo=UTC)),
        ("* * * * *", None, datetime(2026, 1, 1, 9, 0, 59, 600000, tzinfo=UTC), datetime(2026, 1, 1, 9, 0, 0, tzinfo=UTC)),
        ("* * * * *", None, datetime(2026, 1, 1, 9, 0, 59, 400000, tzinfo=UTC), datetime(2026, 1, 1, 9, 0, 0, tzinfo=UTC)),
        ("0 0 * * MON", "+05:30", datetime(2026, 1, 4, 18, 30, tzinfo=UTC), None),
    ]:
        task_now.append(
            {
                "cron": expression,
                "offset": offset,
                "now": iso(now),
                "last_run": None if last is None else iso(last),
                "ready": is_cron_task_now(
                    expression,
                    now,
                    offset=None if offset is None else normalize_cron_offset(offset),
                    last_run=last,
                ),
            }
        )
    return {
        "builders": [
            {"builder": name, "args": args, **attempt(lambda name=name, args=args: BUILDERS[name](*args))}
            for name, args in BUILDER_CASES
        ],
        "offsets": [{"offset": offset, **attempt(lambda offset=offset: normalize_cron_offset(offset))} for offset in OFFSETS],
        "is_now": is_now,
        "broken": broken,
        "task_now": task_now,
        "next_runs": [
            {"cron": expression, "offset": offset, "runs": next_runs(expression, offset)}
            for expression, offset in NEXT_RUN_CASES
        ],
        "normalize_schedule": [
            {
                "spec": spec,
                "result": [
                    {
                        key: (value.total_seconds() if isinstance(value, timedelta) else value)
                        for key, value in entry.items()
                    }
                    for entry in normalize_schedule(spec)
                ],
            }
            for spec in [
                [{"cron": "* * * * *"}],
                [{"cron": "0 9 * * *", "cron_offset": "-03:00"}, {"interval": 30}],
                [{"cron": "0 9 * * *", "cron_offset": "+05:30", "labels": {"a": 1}}],
            ]
        ],
    }


SCHEDULE_START: datetime = datetime(2026, 1, 1, 0, 0, 58, 400000, tzinfo=UTC)
"""The first tick of the scripted scheduler clock."""


def record_scheduler() -> list[dict[str, Any]]:
    """Run ``SchedulerLoop``'s decision over 200 one-second ticks.

    Returns:
        list[dict[str, Any]]: Per tick, the schedule ids sent.
    """
    loop: SchedulerLoop = SchedulerLoop.__new__(SchedulerLoop)
    loop.cron_tasks_last_run = {}
    loop.interval_tasks_last_run = {}
    loop.time_tasks_last_run = {}
    tasks: list[ScheduledTask] = [
        ScheduledTask(task_name="t", labels={}, args=[], kwargs={}, schedule_id="every-minute", cron="* * * * *"),
        ScheduledTask(task_name="t", labels={}, args=[], kwargs={}, schedule_id="every-2", cron="*/2 * * * *"),
        ScheduledTask(
            task_name="t",
            labels={},
            args=[],
            kwargs={},
            schedule_id="offset",
            cron="1 21 * * *",
            cron_offset=timedelta(hours=-3),
        ),
        ScheduledTask(task_name="t", labels={}, args=[], kwargs={}, schedule_id="interval-30", interval=30),
        ScheduledTask(
            task_name="t", labels={}, args=[], kwargs={}, schedule_id="interval-td", interval=timedelta(seconds=45)
        ),
        ScheduledTask(
            task_name="t",
            labels={},
            args=[],
            kwargs={},
            schedule_id="at-time",
            time=datetime(2026, 1, 1, 0, 1, 30, tzinfo=UTC),
        ),
        ScheduledTask(
            task_name="t",
            labels={},
            args=[],
            kwargs={},
            schedule_id="cron-and-interval",
            cron="3 * * * *",
            interval=100,
        ),
    ]
    ticks: list[dict[str, Any]] = []
    for second in range(200):
        now: datetime = SCHEDULE_START + timedelta(seconds=second)
        sent: list[str] = [task.schedule_id for task in tasks if loop._is_schedule_ready_to_send(task, now)]
        if sent:
            ticks.append({"now": iso(now), "sent": sent})
    return ticks


class PaymentError(Exception):
    """An application exception from a module of its own."""


PaymentError.__module__ = "app.errors"


def record_results() -> list[dict[str, Any]]:
    """Record the JSON a Redis result backend stores.

    Returns:
        list[dict[str, Any]]: The result and its stored bytes.
    """
    serializer: JSONSerializer = JSONSerializer()
    cases: list[tuple[str, Any, Any, float, dict[str, Any]]] = [
        ("none", None, None, 0.0, {}),
        ("int", 42, None, 0.12, {"retry_on_error": True, "max_retries": 5}),
        ("unicode", {"name": "José", "emoji": "🎉", "list": [1, 2.5, None]}, None, 1.5, {"queue_name": "fast"}),
        ("value_error", None, ValueError("boom"), 0.01, {}),
        ("args", None, ValueError(1, "x", None), 0.0, {}),
        ("timeout", None, TimeoutError(), 2.5, {"timeout": 2.5}),
        ("custom", None, PaymentError("card declined"), 0.3, {}),
        ("unicode_error", None, RuntimeError("não"), 0.0, {}),
    ]
    recorded: list[dict[str, Any]] = []
    for name, value, error, seconds, labels in cases:
        result: TaskiqResult[Any] = TaskiqResult(
            is_err=error is not None,
            log=None,
            return_value=value,
            execution_time=seconds,
            error=error,
            labels=labels,
        )
        recorded.append({"case": name, "stored": serializer.dumpb(model_dump(result)).decode()})
    no_result: TaskiqResult[Any] = TaskiqResult(
        is_err=True, return_value=None, execution_time=0.0, error=NoResultError()
    )
    recorded.append({"case": "no_result", "stored": serializer.dumpb(model_dump(no_result)).decode()})
    return recorded


def record_retry() -> dict[str, Any]:
    """Record the retry labels and the dead-letter decision.

    Returns:
        dict[str, Any]: ``RetryPolicy`` labels and ``_is_terminal_failure`` cases.
    """
    terminal: list[dict[str, Any]] = []
    for labels, default in [
        ({}, 3),
        ({"retry_on_error": False}, 3),
        ({"retry_on_error": "False"}, 3),
        ({"retry_on_error": "true"}, 3),
        ({"retry_on_error": True}, 3),
        ({"retry_on_error": True, "_retries": 1}, 3),
        ({"retry_on_error": True, "_retries": 2}, 3),
        ({"retry_on_error": True, "_retries": "1", "max_retries": "2"}, 3),
        ({"retry_on_error": True, "max_retries": 1}, 3),
        ({"retry_on_error": True, "_retries": 4}, 10),
        ({"retry_on_error": True, "max_retries": 0}, 3),
    ]:
        terminal.append({"labels": labels, "default_max_retries": default, "terminal": _is_terminal_failure(labels, default)})
    return {
        "policies": [
            {"max_retries": policy.max_retries, "on_error": policy.on_error, "labels": policy.as_labels()}
            for policy in [RetryPolicy(), RetryPolicy(max_retries=7), RetryPolicy(on_error=False)]
        ],
        "terminal": terminal,
    }


def record_progress() -> dict[str, Any]:
    """Record ``PhasePlan`` geometry and the fractions it writes.

    Returns:
        dict[str, Any]: The plan cases and the refused plans.
    """
    plan: PhasePlan = PhasePlan(
        [
            Phase("pdf", weight=0.3, seconds=0.5),
            Phase("table", weight=30.0, seconds=18.0, seconds_per_kilochar=0.3),
            Phase("reading", weight=20.0, seconds=20.0, seconds_per_kilochar=0.2),
            Phase("save", weight=1.0),
        ],
    )
    fractions: list[dict[str, Any]] = []
    for phase, elapsed, size, done in [
        ("pdf", 0.0, None, None),
        ("pdf", 0.25, None, None),
        ("pdf", 5.0, None, None),
        ("table", 9.0, None, None),
        ("table", 9.0, 40000.0, None),
        ("table", 100.0, 40000.0, None),
        ("table", -1.0, None, None),
        ("reading", 0.0, None, 0.5),
        ("reading", 3.0, None, 1.5),
        ("reading", 3.0, None, -0.5),
        ("save", 10.0, None, None),
        ("save", 10.0, None, 1.0),
    ]:
        fractions.append(
            {
                "phase": phase,
                "elapsed": elapsed,
                "size": size,
                "done": done,
                "fraction": plan.fraction(phase, elapsed=elapsed, size=size, done=done),
            }
        )
    refused: list[dict[str, Any]] = []
    for phases, margin in [
        ([], 0.95),
        ([("a", 1.0), ("a", 2.0)], 0.95),
        ([("a", 0.0)], 0.95),
        ([("a", -1.0)], 0.95),
        ([("a", 1.0)], 0.0),
        ([("a", 1.0)], 1.5),
    ]:
        try:
            PhasePlan([Phase(name, weight=weight) for name, weight in phases], ceiling_margin=margin)
        except ValueError as exc:
            refused.append({"phases": phases, "ceiling_margin": margin, "error": str(exc)})
    seconds: PhasePlan = PhasePlan.from_seconds({"a": 2.0, "b": 6.0}, per_kilochar={"b": 0.5}, ceiling_margin=0.8)
    return {
        "names": list(plan.names),
        "bounds": {name: list(plan.bounds(name)) for name in plan.names},
        "expected": [
            {"phase": phase, "size": size, "seconds": plan.expected(phase, size=size)}
            for phase, size in [("pdf", None), ("pdf", 1000.0), ("table", None), ("table", 4000.0), ("save", None)]
        ],
        "fractions": fractions,
        "refused": refused,
        "from_seconds": {
            "bounds": {name: list(seconds.bounds(name)) for name in seconds.names},
            "fraction": seconds.fraction("b", elapsed=4.0, size=2000.0),
        },
    }


HEARTBEAT_NOW: datetime = datetime(2026, 1, 1, 12, 0, 0, tzinfo=UTC)
"""The reference instant of the heartbeat cases."""


def record_heartbeat() -> dict[str, Any]:
    """Record the heartbeat file format and how it is read.

    Returns:
        dict[str, Any]: Written payloads, read cases and freshness cases.
    """
    written: list[dict[str, Any]] = []
    reads: list[dict[str, Any]] = []
    fresh: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory() as directory:
        path: pathlib.Path = pathlib.Path(directory) / "beat"
        for moment in [
            HEARTBEAT_NOW,
            datetime(2026, 1, 1, 12, 0, 0, 123456, tzinfo=UTC),
            datetime(2026, 1, 1, 9, 0, 0, tzinfo=UTC) - timedelta(hours=-3),
        ]:
            write_heartbeat(path, now=moment)
            written.append({"now": iso(moment), "payload": path.read_text(), "mode": oct(path.stat().st_mode & 0o777)})
        for text in [
            "2026-01-01T12:00:00Z\n",
            "2026-01-01T12:00:00.5Z",
            "2026-01-01T12:00:00+00:00",
            "2026-01-01T09:00:00-03:00",
            "2026-01-01T12:00:00",
            "  2026-01-01T11:59:00Z  \n",
            "2026-01-01 11:58:00Z",
            "garbage",
            "",
        ]:
            path.write_text(text)
            moment: datetime | None = read_heartbeat(path)
            reads.append({"text": text, "read": None if moment is None else iso(moment)})
        for text, max_age in [
            ("2026-01-01T11:59:00Z", 90.0),
            ("2026-01-01T11:58:00Z", 90.0),
            ("2026-01-01T12:00:05Z", 90.0),
            ("2026-01-01T12:00:06Z", 90.0),
            ("2026-01-01T11:58:30Z", 90.0),
            ("garbage", 90.0),
        ]:
            path.write_text(text)
            fresh.append({"text": text, "max_age": max_age, "fresh": is_heartbeat_fresh(path, max_age, now=HEARTBEAT_NOW)})
        missing: bool = is_heartbeat_fresh(pathlib.Path(directory) / "missing", 90.0, now=HEARTBEAT_NOW)
    refused: list[dict[str, Any]] = []
    for max_age in [0.0, -1.0, float("inf"), float("nan")]:
        try:
            is_heartbeat_fresh("/nonexistent", max_age)
        except ValueError as exc:
            refused.append({"max_age": repr(max_age), "error": str(exc)})
    return {"now": iso(HEARTBEAT_NOW), "written": written, "reads": reads, "fresh": fresh, "missing": missing, "refused": refused}


def record_tasks() -> dict[str, Any]:
    """Record every broker-free task case.

    Returns:
        dict[str, Any]: The ``tasks.json`` document.
    """
    return {
        "labels": record_labels(),
        "messages": record_messages(),
        "decode": record_decode(),
        "cron": record_cron(),
        "scheduler": record_scheduler(),
        "results": record_results(),
        "retry": record_retry(),
        "progress": record_progress(),
        "heartbeat": record_heartbeat(),
    }


if __name__ == "__main__":
    print(json.dumps(record_tasks(), ensure_ascii=False, indent=2))
