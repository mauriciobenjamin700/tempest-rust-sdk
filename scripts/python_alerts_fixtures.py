"""Record the Python SDK's alerts, Sentry redaction and alert settings.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/alerts.json``. Groups:

- ``constants``: the defaults and limits the two SDKs share.
- ``severity``: ``AppErrorSeverityEnum`` order and every ``at_least`` pair.
- ``fingerprints``: ``fingerprint_of`` over a set of parts.
- ``sentry``: events before and after ``make_sentry_before_send``, the
  output serialized with its key order.
- ``email``: ``EmailAlertChannel`` subject, body and the mailer call, plus
  ``AlertSchema.model_dump(mode="json")``.
- ``server_errors``: ``server_error_alert`` for a request and an exception
  that was never raised (no traceback), and the ``statuses`` filter of
  ``make_server_error_alert``.
- ``notifier``: ``AlertNotifier`` scenarios on a scripted clock; every call
  to the throttle backend, every delivery and every return value.
- ``recipients``: ``static_recipients``.
- ``settings``: ``AlertSettings`` builds, its two kwargs helpers and
  ``disabled_integrations()``.

Nothing reads the wall clock: ``occurred_at`` is fixed per alert and the
throttle backend's clock is a counter the scenario advances.
"""

import asyncio
import datetime
import json
import logging
import os
from collections.abc import Sequence
from typing import Any

from fastapi import HTTPException
from pydantic import ValidationError
from pydantic_settings import SettingsError
from starlette.requests import Request

from tempest_fastapi_sdk.alerts import (
    ALERT_SUMMARY_MAX_LENGTH,
    ALERT_TRACEBACK_MAX_FRAMES,
    DEFAULT_ALERT_MAX_PER_WINDOW,
    DEFAULT_ALERT_SUBJECT_PREFIX,
    DEFAULT_ALERT_WINDOW_SECONDS,
    SUPPRESSED_COUNT_TTL_SECONDS,
    UNMATCHED_ROUTE,
    AlertNotifier,
    AlertSchema,
    EmailAlertChannel,
    fingerprint_of,
    make_server_error_alert,
    server_error_alert,
    static_recipients,
)
from tempest_fastapi_sdk.core.alerting import AppErrorSeverityEnum
from tempest_fastapi_sdk.core.context import clear_request_id, set_request_id
from tempest_fastapi_sdk.core.redaction import RedactionPolicy
from tempest_fastapi_sdk.core.sentry import SENTRY_FILTERED, SENTRY_META_KEY, make_sentry_before_send
from tempest_fastapi_sdk.db.integrity import dotted_type_name
from tempest_fastapi_sdk.settings import AlertSettings
from tempest_fastapi_sdk.utils.throttle import InMemoryThrottleBackend

OCCURRED_AT: str = "2026-03-04T05:06:07.000890+00:00"
"""The fixed ``occurred_at`` of every recorded alert."""

FINGERPRINT_CASES: list[list[str]] = [
    ["api", "builtins.RuntimeError", "GET", "/users/{user_id}"],
    ["app", "android", "E42", "1.2.3"],
    [],
    [""],
    ["", ""],
    ["a\x1fb"],
    ["a", "b"],
    ["café", "日本", "🚀"],
]

SENTRY_CASES: list[dict[str, Any]] = [
    {"policy": None, "event": {"message": "Authorization: Bearer abc123"}},
    {
        "policy": None,
        "event": {
            "event_id": "e1",
            "level": "error",
            "_meta": {"exception": {"values": {"0": {"stacktrace": {"frames": {"1": {"vars": {"token": {"": {"rem": [["!limit", "x", 0, 10]]}}}}}}}}}},
            "exception": {
                "values": [
                    {
                        "type": "RuntimeError",
                        "value": "login ana@example.com failed with password=hunter2",
                        "stacktrace": {
                            "frames": [
                                {"function": "f", "lineno": 3, "vars": {"scope": {"headers": [["b'authorization'", "b'Bearer eyJ0eXAi.eyJzdWIi.c2ln'"], ["b'host'", "b'api'"]]}}},
                                {"function": "g", "vars": {"token": "abc", "count": 2, "ok": True, "none": None, "ratio": 1.5}},
                            ]
                        },
                    }
                ]
            },
            "breadcrumbs": {"values": [{"message": "charge sk_live_abcdefgh1234 ok", "category": "http"}]},
            "request": {"url": "https://api/auth/password-reset/tok123?x=1", "headers": {"Cookie": "s=1", "X-Api-Key": "k"}, "query_string": "signature=abc&next=1"},
            "user": {"email": "ana@example.com", "id": "u1"},
            "tags": {"rk_test_ZZZZZZZZ": "v"},
        },
    },
    {"policy": None, "event": {"_meta": "kept as is token=abc", "deep": [[[[[[[[[[{"password": "p", "text": "Bearer xyz"}]]]]]]]]]]}},
    {"policy": None, "event": {"a": 1, "_meta": {"password": "p"}, "z": "token=1"}},
    {"policy": None, "event": {"no_meta": "Bearer q"}},
    {"policy": None, "event": {"_meta": None, "x": "token=1"}},
    {"policy": None, "event": "Bearer abc and sk_live_abcdefgh1234"},
    {"policy": None, "event": ["token=1", {"secret": "s"}]},
    {"policy": None, "event": {"value": "[Filtered] password=[Filtered] token=[REDACTED]"}},
    {"policy": {"extra_keys": ["cpf"], "exact_keys": ["code"], "replacement": "***"}, "event": {"cpf": "1", "code": "9", "status_code": 500, "message": "Bearer x cpf=123 sk_live_abcdefgh1234", "_meta": {"cpf": 1}}},
    {"policy": {"keys": [], "patterns": []}, "event": {"password": "p", "message": "Bearer x"}},
]

ALERTS: list[dict[str, Any]] = [
    {"source": "api_server_error", "fingerprint": "abc", "title": "500 GET /x: RuntimeError", "summary": "boom"},
    {
        "source": "app_error",
        "fingerprint": "f1",
        "title": "App fatal on android 1.0: E1",
        "summary": "crash\nsecond line",
        "details": {"report_id": "r1", "code": "E1", "severity": "fatal"},
        "traceback": ["a.py:1 in f", "b.py:2 in g"],
        "environment": "production",
        "suppressed": 3,
    },
    {"source": "api_server_error", "fingerprint": "f2", "title": "multi\nline title", "summary": "", "environment": "staging\nx", "suppressed": 1},
    {"source": "api_server_error", "fingerprint": "f3", "title": "", "summary": "s", "environment": ""},
    {"source": "app_error", "fingerprint": "f4", "title": "App error on web -: E\r\nBcc: x@evil.com", "summary": "s", "details": {"a": ""}},
]

CHANNEL_PREFIXES: list[str] = [DEFAULT_ALERT_SUBJECT_PREFIX, "", "[ALERTA]\n"]


class _Route:
    """A matched route as Starlette stores it in the scope."""

    def __init__(self, path: str) -> None:
        """Keep the template.

        Args:
            path (str): The route template.
        """
        self.path: str = path


class PaymentGatewayError(Exception):
    """An exception of a service's own module."""


class StatusError(Exception):
    """An exception carrying ``status_code``, as ``AppException`` does."""

    def __init__(self, message: str, status_code: object) -> None:
        """Keep the status.

        Args:
            message (str): The message.
            status_code (object): The status, not always an ``int``.
        """
        super().__init__(message)
        self.status_code: object = status_code


def _exception(spec: dict[str, Any]) -> Exception:
    """Build the exception a server-error case describes.

    Args:
        spec (dict[str, Any]): ``kind`` and its arguments.

    Returns:
        Exception: The exception, never raised.
    """
    kind: str = spec["kind"]
    if kind == "runtime":
        return RuntimeError(spec["message"])
    if kind == "http":
        return HTTPException(status_code=spec["status"], detail=spec.get("detail"))
    if kind == "status":
        return StatusError(spec["message"], spec["status"])
    return PaymentGatewayError(spec["message"])


SERVER_ERROR_CASES: list[dict[str, Any]] = [
    {"method": "GET", "route": "/users/{user_id}", "exception": {"kind": "runtime", "message": "boom"}, "request_id": None, "policy": None},
    {"method": "POST", "route": None, "exception": {"kind": "runtime", "message": ""}, "request_id": "req-1", "policy": None},
    {"method": "DELETE", "route": "", "exception": {"kind": "custom", "message": "card 4111 for ana@example.com token=abc Bearer xyz"}, "request_id": "", "policy": None},
    {"method": "GET", "route": "/a", "exception": {"kind": "http", "status": 503, "detail": "Down"}, "request_id": None, "policy": None},
    {"method": "GET", "route": "/a", "exception": {"kind": "http", "status": 502}, "request_id": None, "policy": None},
    {"method": "PUT", "route": "/b", "exception": {"kind": "status", "message": "teapot", "status": 504}, "request_id": None, "policy": None},
    {"method": "PUT", "route": "/b", "exception": {"kind": "status", "message": "odd", "status": "504"}, "request_id": None, "policy": None},
    {"method": "GET", "route": "/long", "exception": {"kind": "runtime", "message": "é" * (ALERT_SUMMARY_MAX_LENGTH + 5)}, "request_id": None, "policy": None},
    {"method": "GET", "route": "/exact", "exception": {"kind": "runtime", "message": "x" * ALERT_SUMMARY_MAX_LENGTH}, "request_id": None, "policy": None},
    {"method": "GET", "route": "/p", "exception": {"kind": "runtime", "message": "cpf=1 Bearer abc"}, "request_id": None, "policy": {"extra_keys": ["cpf"], "replacement": "<x>"}},
]


def _request(method: str, route: str | None) -> Request:
    """Build the request a server-error case fails on.

    Args:
        method (str): The HTTP method.
        route (str | None): The matched template, or ``None`` for no route.

    Returns:
        Request: The request.
    """
    scope: dict[str, Any] = {"type": "http", "method": method, "path": "/concrete/42", "headers": [], "query_string": b""}
    if route is not None:
        scope["route"] = _Route(route)
    return Request(scope)


def _policy(options: dict[str, Any] | None) -> RedactionPolicy | None:
    """Build the policy a case names.

    Args:
        options (dict[str, Any] | None): ``RedactionPolicy`` keyword arguments.

    Returns:
        RedactionPolicy | None: The policy, or ``None`` for the default.
    """
    return None if options is None else RedactionPolicy(**options)


def _alert(fields: dict[str, Any]) -> AlertSchema:
    """Build an alert at the fixed instant.

    Args:
        fields (dict[str, Any]): The alert fields.

    Returns:
        AlertSchema: The alert.
    """
    return AlertSchema(occurred_at=datetime.datetime.fromisoformat(OCCURRED_AT), **fields)


class FakeMailer:
    """An ``AdminMailer`` that keeps every call."""

    def __init__(self) -> None:
        """Start with no call."""
        self.calls: list[dict[str, Any]] = []

    async def send(self, to: list[str], subject: str, body: str, /) -> None:
        """Keep the call.

        Args:
            to (list[str]): Recipients.
            subject (str): Subject.
            body (str): Body.
        """
        self.calls.append({"to": to, "subject": subject, "body": body})


def record_email() -> list[dict[str, Any]]:
    """Render every alert through every prefix.

    Returns:
        list[dict[str, Any]]: Subject, body, mailer call and dump per pair.
    """
    cases: list[dict[str, Any]] = []
    for fields in ALERTS:
        alert: AlertSchema = _alert(fields)
        for prefix in CHANNEL_PREFIXES:
            mailer: FakeMailer = FakeMailer()
            channel: EmailAlertChannel = EmailAlertChannel(mailer, subject_prefix=prefix)
            asyncio.run(channel.send(alert, ("ops@example.com", "b@example.com")))
            cases.append(
                {
                    "alert": fields,
                    "subject_prefix": prefix,
                    "subject": channel.subject(alert),
                    "body": channel.body(alert),
                    "call": mailer.calls[0],
                    "dump": alert.model_dump(mode="json"),
                }
            )
    return cases


def _alert_fields(alert: AlertSchema) -> dict[str, Any]:
    """Dump an alert without ``occurred_at``, the one field built from the clock.

    Args:
        alert (AlertSchema): The alert.

    Returns:
        dict[str, Any]: The other fields, JSON-ready.
    """
    dumped: dict[str, Any] = alert.model_dump(mode="json")
    dumped.pop("occurred_at")
    return dumped


class RecordingChannel:
    """An ``AlertChannel`` that keeps every delivery, or fails."""

    def __init__(self, fail: bool = False) -> None:
        """Start with no delivery.

        Args:
            fail (bool): Raise on every send.
        """
        self.fail: bool = fail
        self.deliveries: list[dict[str, Any]] = []

    async def send(self, alert: AlertSchema, recipients: Sequence[str], /) -> None:
        """Keep the delivery.

        Args:
            alert (AlertSchema): The alert.
            recipients (Sequence[str]): Who.

        Raises:
            RuntimeError: When built with ``fail``.
        """
        if self.fail:
            raise RuntimeError("smtp down")
        self.deliveries.append({"recipients": list(recipients), "alert": _alert_fields(alert)})


def record_server_errors() -> dict[str, Any]:
    """Build the alert of every server-error case and run the status filter.

    Returns:
        dict[str, Any]: ``cases`` and ``filter``.
    """
    cases: list[dict[str, Any]] = []
    for case in SERVER_ERROR_CASES:
        exc: Exception = _exception(case["exception"])
        request: Request = _request(case["method"], case["route"])
        token = set_request_id(case["request_id"])
        try:
            alert: AlertSchema = server_error_alert(request, exc, policy=_policy(case["policy"]))
        finally:
            clear_request_id(token)
        status: object = getattr(exc, "status_code", None)
        cases.append(
            {
                **case,
                "kind": dotted_type_name(exc),
                "status": status if isinstance(status, int) else 500,
                "message": str(exc),
                "expected": _alert_fields(alert),
            }
        )

    async def run_filter() -> list[dict[str, Any]]:
        """Report one exception per status through a filtered callback.

        Returns:
            list[dict[str, Any]]: Status and whether a delivery happened.
        """
        results: list[dict[str, Any]] = []
        for statuses in (None, [503], []):
            for status in (500, 503):
                channel: RecordingChannel = RecordingChannel()
                notifier: AlertNotifier = AlertNotifier(channel, static_recipients(["ops@example.com"]))
                callback = make_server_error_alert(notifier, statuses=statuses)
                await callback(_request("GET", "/f"), StatusError("x", status))
                results.append({"statuses": statuses, "status": status, "delivered": len(channel.deliveries)})
        return results

    return {"cases": cases, "filter": asyncio.run(run_filter())}


class ScriptedClock:
    """A clock the scenario moves by hand."""

    def __init__(self) -> None:
        """Start at 1000 seconds."""
        self.now: float = 1000.0

    def __call__(self) -> float:
        """Read the clock.

        Returns:
            float: The current reading.
        """
        return self.now


class RecordingBackend:
    """A throttle backend that logs every verb, over memory or always failing."""

    def __init__(self, clock: ScriptedClock, fail: bool) -> None:
        """Wrap an in-memory backend.

        Args:
            clock (ScriptedClock): The scenario clock.
            fail (bool): Raise on every verb.
        """
        self.inner: InMemoryThrottleBackend = InMemoryThrottleBackend(clock=clock)
        self.fail: bool = fail
        self.calls: list[list[Any]] = []

    def _log(self, *call: Any) -> None:
        """Keep one call, then fail when asked.

        Args:
            *call (Any): Verb and arguments.

        Raises:
            ConnectionError: When built with ``fail``.
        """
        self.calls.append(list(call))
        if self.fail:
            raise ConnectionError("redis down")

    async def incr(self, name: str) -> int:
        """Log and forward ``incr``.

        Args:
            name (str): Key.

        Returns:
            int: The new value.
        """
        self._log("incr", name)
        return await self.inner.incr(name)

    async def expire(self, name: str, seconds: int) -> None:
        """Log and forward ``expire``.

        Args:
            name (str): Key.
            seconds (int): TTL.
        """
        self._log("expire", name, seconds)
        await self.inner.expire(name, seconds)

    async def ttl(self, name: str) -> int:
        """Log and forward ``ttl``.

        Args:
            name (str): Key.

        Returns:
            int: Seconds left.
        """
        self._log("ttl", name)
        return await self.inner.ttl(name)

    async def get(self, name: str) -> str | None:
        """Log and forward ``get``.

        Args:
            name (str): Key.

        Returns:
            str | None: The value.
        """
        self._log("get", name)
        raw: object = await self.inner.get(name)
        return None if raw is None else str(raw)

    async def delete(self, name: str) -> None:
        """Log and forward ``delete``.

        Args:
            name (str): Key.
        """
        self._log("delete", name)
        await self.inner.delete(name)


def _scenario_alert(fingerprint: str, source: str = "api_server_error", environment: str | None = None) -> dict[str, Any]:
    """Describe a scenario alert.

    Args:
        fingerprint (str): Key.
        source (str): Source value.
        environment (str | None): Environment carried by the alert.

    Returns:
        dict[str, Any]: The alert fields.
    """
    fields: dict[str, Any] = {"source": source, "fingerprint": fingerprint, "title": f"t-{fingerprint}", "summary": "s"}
    if environment is not None:
        fields["environment"] = environment
    return fields


NOTIFY = "notify"
ADVANCE = "advance"

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "dedup and held count",
        "config": {"window_seconds": 60, "max_per_window": 5, "environment": "prod"},
        "steps": [
            [NOTIFY, _scenario_alert("a")],
            [NOTIFY, _scenario_alert("a")],
            [NOTIFY, _scenario_alert("a")],
            [NOTIFY, _scenario_alert("b", environment="own")],
            [ADVANCE, 61],
            [NOTIFY, _scenario_alert("a")],
            [NOTIFY, _scenario_alert("a")],
        ],
    },
    {
        "name": "ceiling per source",
        "config": {"window_seconds": 100, "max_per_window": 2, "namespace": "svc"},
        "steps": [
            [NOTIFY, _scenario_alert("a")],
            [NOTIFY, _scenario_alert("b")],
            [NOTIFY, _scenario_alert("c")],
            [NOTIFY, _scenario_alert("x", source="app_error")],
            [NOTIFY, _scenario_alert("c")],
            [ADVANCE, 101],
            [NOTIFY, _scenario_alert("c")],
            [NOTIFY, _scenario_alert("d")],
        ],
    },
    {
        "name": "held count outlives a long window",
        "config": {"window_seconds": 50000, "max_per_window": 1},
        "steps": [
            [NOTIFY, _scenario_alert("a")],
            [NOTIFY, _scenario_alert("a")],
            [ADVANCE, 50001],
            [NOTIFY, _scenario_alert("a")],
        ],
    },
    {"name": "disabled", "config": {"enabled": False}, "steps": [[NOTIFY, _scenario_alert("a")]]},
    {"name": "no recipients", "config": {}, "recipients": [" ", ""], "steps": [[NOTIFY, _scenario_alert("a")], [NOTIFY, _scenario_alert("a")]]},
    {"name": "channel fails", "config": {}, "channel_fails": True, "steps": [[NOTIFY, _scenario_alert("a")], [NOTIFY, _scenario_alert("a")]]},
    {"name": "backend fails", "config": {}, "backend_fails": True, "steps": [[NOTIFY, _scenario_alert("a")], [NOTIFY, _scenario_alert("a")], [NOTIFY, _scenario_alert("b")]]},
]


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Play one notifier scenario.

    Args:
        scenario (dict[str, Any]): Config and steps.

    Returns:
        dict[str, Any]: The scenario plus ``results``, ``deliveries`` and ``calls``.
    """
    clock: ScriptedClock = ScriptedClock()
    backend: RecordingBackend = RecordingBackend(clock, scenario.get("backend_fails", False))
    channel: RecordingChannel = RecordingChannel(scenario.get("channel_fails", False))
    recipients: list[str] = scenario.get("recipients", ["ops@example.com", "ops@example.com", " dev@example.com "])
    notifier: AlertNotifier = AlertNotifier(channel, static_recipients(recipients), backend=backend, **scenario["config"])
    results: list[bool | None] = []
    for op, argument in scenario["steps"]:
        if op == ADVANCE:
            clock.now += argument
            results.append(None)
        else:
            results.append(await notifier.notify(_alert(argument)))
    return {**scenario, "results": results, "deliveries": channel.deliveries, "calls": backend.calls}


def record_notifier() -> dict[str, Any]:
    """Play every scenario and the constructor checks.

    Returns:
        dict[str, Any]: ``scenarios`` and ``invalid``.
    """
    invalid: list[dict[str, Any]] = []
    for config in ({"window_seconds": 0}, {"window_seconds": -1}, {"max_per_window": 0}, {"window_seconds": 0, "max_per_window": 0}):
        try:
            AlertNotifier(RecordingChannel(), static_recipients([]), **config)
            error: str | None = None
        except ValueError as exc:
            error = str(exc)
        invalid.append({"config": config, "error": error})
    return {"scenarios": [asyncio.run(_run_scenario(scenario)) for scenario in SCENARIOS], "invalid": invalid}


RECIPIENT_CASES: list[list[str]] = [
    [],
    ["a@x.com"],
    [" a@x.com ", "a@x.com", "", "  ", "b@x.com", "A@x.com", "b@x.com"],
    ["\ta@x.com\n", "a@x.com"],
]

SETTINGS_CASES: list[dict[str, str]] = [
    {},
    {"ALERT_ENABLED": "true", "ALERT_EMAILS": '["ops@example.com", "oncall@example.com"]'},
    {"ALERT_EMAILS": "ops@example.com"},
    {"ALERT_EMAILS": "[1]"},
    {"ALERT_WINDOW_SECONDS": "0", "ALERT_MAX_PER_WINDOW": "0"},
    {"ALERT_WINDOW_SECONDS": "3600", "ALERT_MAX_PER_WINDOW": "1", "ALERT_SUBJECT_PREFIX": "[ALERTA]"},
    {"ALERT_WINDOW_SECONDS": "-5", "ALERT_MAX_PER_WINDOW": "x"},
    {"ALERT_APP_MIN_SEVERITY": "error"},
    {"ALERT_APP_MIN_SEVERITY": "FATAL"},
    {"ALERT_APP_MIN_SEVERITY": " fatal"},
    {"ALERT_APP_MIN_SEVERITY": "critical"},
    {"ALERT_ENABLED": "no", "ALERT_SUBJECT_PREFIX": ""},
    {"ALERT_ENABLED": "maybe"},
]


def record_settings_cases() -> list[dict[str, Any]]:
    """Build ``AlertSettings`` from each environment.

    Returns:
        list[dict[str, Any]]: The outcome per case.
    """
    cases: list[dict[str, Any]] = []
    saved: dict[str, str] = dict(os.environ)
    for env in SETTINGS_CASES:
        os.environ.clear()
        os.environ.update(env)
        try:
            settings: AlertSettings = AlertSettings(_env_file=None)
            outcome: dict[str, Any] = {
                "ok": settings.model_dump(mode="json"),
                "alert_kwargs": settings.alert_kwargs(),
                "email_alert_kwargs": settings.email_alert_kwargs(),
                "disabled_integrations": settings.disabled_integrations(),
            }
        except ValidationError as error:
            outcome = {"errors": json.loads(error.json(include_url=False)), "str": str(error)}
        except SettingsError as error:
            outcome = {"settings_error": str(error)}
        finally:
            os.environ.clear()
            os.environ.update(saved)
        cases.append({"env": env, **outcome})
    return cases


def record_alerts() -> dict[str, Any]:
    """Record every group.

    Returns:
        dict[str, Any]: The fixture.
    """
    order: list[AppErrorSeverityEnum] = list(AppErrorSeverityEnum)
    logging.getLogger("tempest_fastapi_sdk.alerts").disabled = True
    return {
        "constants": {
            "DEFAULT_ALERT_WINDOW_SECONDS": DEFAULT_ALERT_WINDOW_SECONDS,
            "DEFAULT_ALERT_MAX_PER_WINDOW": DEFAULT_ALERT_MAX_PER_WINDOW,
            "DEFAULT_ALERT_SUBJECT_PREFIX": DEFAULT_ALERT_SUBJECT_PREFIX,
            "ALERT_SUMMARY_MAX_LENGTH": ALERT_SUMMARY_MAX_LENGTH,
            "ALERT_TRACEBACK_MAX_FRAMES": ALERT_TRACEBACK_MAX_FRAMES,
            "UNMATCHED_ROUTE": UNMATCHED_ROUTE,
            "SUPPRESSED_COUNT_TTL_SECONDS": SUPPRESSED_COUNT_TTL_SECONDS,
            "SENTRY_FILTERED": SENTRY_FILTERED,
            "SENTRY_META_KEY": SENTRY_META_KEY,
        },
        "severity": {
            "order": [member.value for member in order],
            "at_least": [
                {"value": value.value, "minimum": minimum.value, "expected": value.at_least(minimum)}
                for value in order
                for minimum in order
            ],
        },
        "fingerprints": [{"parts": parts, "expected": fingerprint_of(*parts)} for parts in FINGERPRINT_CASES],
        "sentry": [
            {
                "policy": case["policy"],
                "event": case["event"],
                "expected": json.dumps(
                    make_sentry_before_send(_policy(case["policy"]))(json.loads(json.dumps(case["event"])), {}),
                    ensure_ascii=False,
                ),
            }
            for case in SENTRY_CASES
        ],
        "email": record_email(),
        "server_errors": record_server_errors(),
        "notifier": record_notifier(),
        "recipients": [
            {"emails": emails, "expected": list(asyncio.run(static_recipients(emails)()))} for emails in RECIPIENT_CASES
        ],
        "settings": record_settings_cases(),
    }
