"""Record the Python SDK's ``core`` layer as fixtures for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/core.json``. Covers
``core/redaction.py``, the ``JSONFormatter`` of ``core/logging.py``, the
size rotation ``configure_logging`` installs, ``utils/client_ip.py`` and one
access-log line per request through ``AccessLogMiddleware``.
"""

import io
import logging
import re
import tempfile
from pathlib import Path
from typing import Any

from fastapi import FastAPI, HTTPException
from fastapi.testclient import TestClient

from tempest_fastapi_sdk.api import AccessLogMiddleware, RequestIDMiddleware
from tempest_fastapi_sdk.core import (
    SECRET_KEY_PATTERN,
    JSONFormatter,
    RedactionFilter,
    RedactionPolicy,
    configure_logging,
    redact_capability_url,
)
from tempest_fastapi_sdk.core.context import clear_request_id, set_request_id
from tempest_fastapi_sdk.utils.client_ip import get_client_ip_from_scope, parse_client_ip

PEER: tuple[str, int] = ("203.0.113.9", 50000)
"""The transport peer every access-log request comes from."""

POLICIES: dict[str, dict[str, Any]] = {
    "default": {},
    "exact_code": {"exact_keys": ["code", "PIN"]},
    "domain": {"extra_keys": ["cpf"], "extra_patterns": [r"\d{3}\.\d{3}\.\d{3}-\d{2}"]},
    "stars": {"replacement": "***"},
    "no_keys": {"keys": []},
    "only_email": {"keys": [], "patterns": [r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"]},
    "secret_keys": {"extra_patterns": [SECRET_KEY_PATTERN.pattern]},
}
"""Named ``RedactionPolicy`` options; the Rust tests build the same ones."""

CAPABILITY_CASES: list[tuple[str, str | None]] = [
    ("/auth/password-reset/abc123", None),
    ("/auth/activate/abc123/extra", None),
    ("/activate/activate/x", None),
    ("/auth/password-reset/request", None),
    ("/auth/password-reset/request/abc", None),
    ("/auth/email-change/confirm", None),
    ("/auth/email-change/confirmed", None),
    ("/auth/email-change/Confirm", None),
    ("/auth/email-verify/tok?x=1", None),
    ("/auth/password-reset/", None),
    ("/auth/password-reset/a\"b", None),
    ("/auth/password-reset/a b", None),
    ("/xactivate/abc", None),
    ("/users/42", None),
    ("expires=60&signature=deadbeef", None),
    ("token=abc&q=1", None),
    ("access_token=a&refresh-token=b&q=1", None),
    ("q=1&Token=x#frag", None),
    ("q=1&mytoken=x&a.b-token=y", None),
    ("tokens=1&notatoken=2", None),
    ("a=1?token=2", None),
    ("signature=", None),
    ("/auth/password-reset/abc123", "<hidden>"),
    ("token=abc", "$0"),
]

TEXT_CASES: list[str] = [
    "plain message",
    "user a.b+c@example.com.br logged in",
    "Authorization: Bearer abc.def-ghi~jkl/mno+pqr==",
    "authorization=bearer abc123",
    "header bearer   tok",
    "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_value-1 end",
    "alg none eyJhbGciOiJub25lIn0.eyJzdWIiOiIxIn0. tail",
    "xeyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig",
    "password=hunter2 status_code=200",
    "password: hunter2, user: bob",
    "{'password': 'x', 'n': 1}",
    '{"api_key": "abc", "ok": true}',
    "X-API-Key: k1; Set-Cookie: s=1",
    "client_secret=abc&grant_type=x",
    "token=[REDACTED]",
    "token=[REDACTED]supersecret",
    "token=***",
    "password=***hunter2",
    "[token=abc]",
    "code=123 status_code=200 country_code=BR Code=9 pin=4321",
    "cpf 123.456.789-01 and cpf=12345678901",
    "keys sk_live_abcdefgh12 rk_test_12345678 sk_short",
    "GET /auth/password-reset/abc123 200",
    "otp 123456 otp=123456 verification_code=999",
    "emailverified=true email_verified: false",
    "token = 'abc'",
    'token="abc def"',
    "token:digest abc",
    "token=Basic Zm9vOmJhcg==",
    "my-token=abc-def_ghi",
    "não=1 senha=2 tokén=3",
    "ação password=çã",
    "sem igual nem dois pontos a@b.co",
    "password=\x1cx",
]

KEY_CASES: list[str] = [
    "password",
    "Password",
    "X-API-Key",
    "access_token",
    "token_type",
    "email_verified",
    "Set-Cookie",
    "status_code",
    "code",
    "Code",
    "pin",
    "PIN",
    "user",
    "OTP",
    "private-key",
    "apikey",
]

VALUE_CASES: list[Any] = [
    None,
    True,
    3,
    1.5,
    "mail a@b.com",
    {"password": "x", "user": {"email": "a@b.com", "id": 1}, "list": ["a@b.com", 2, None]},
    {"token": {"nested": 1}, "ok": [1, [2, {"secret": 3}]]},
    [{"a": "password=1"}, ("tuple", "a@b.com")],
    {"d1": {"d2": {"d3": {"d4": {"d5": {"d6": {"d7": {"d8": {"d9": "a@b.com", "password": 1}}}}}}}}},
    [[[[[[[[["deep", 1.5, None, True, {"password": "x"}]]]]]]]]],
    {"l1": [{"l2": [{"l3": [{"l4": {"x": "it's \"q\" a@b.com", "f": 1e-05, "g": 1e16}}]}]}]},
]

TIMESTAMP_CASES: list[float] = [1_700_000_000.0, 1_700_000_000.5, 1_700_000_000.25, 0.0, 1_700_000_000.000001]

LINE_CASES: list[dict[str, Any]] = [
    {"name": "svc.orders", "level": logging.INFO, "msg": "hello", "extra": {}},
    {"name": "svc.orders", "level": logging.WARNING, "msg": "warn", "extra": {"order_id": 7}},
    {"name": "root", "level": logging.ERROR, "msg": "x", "extra": {"price": 1e-05, "big": 1e16, "f": 2.0, "g": 0.1}},
    {"name": "a", "level": logging.DEBUG, "msg": "ação ✓", "extra": {"text": "tab\tnl\nq\"bs\\ctl\x01\x7f "}},
    {"name": "a", "level": logging.CRITICAL, "msg": "c", "extra": {"nested": {"k": [1, None, True, "s"]}, "_private": 1}},
    {"name": "a", "level": logging.INFO, "msg": "r", "extra": {"user": "u"}, "request_id": "req-1"},
    {"name": "a", "level": logging.INFO, "msg": "r", "extra": {"user": "u", "request_id": "extra-id"}, "request_id": "req-1"},
    {"name": "a", "level": logging.INFO, "msg": "r", "extra": {"user": "u", "request_id": "extra-id"}},
    {"name": "a", "level": logging.INFO, "msg": "o", "extra": {"logger": "override", "level": "custom"}},
    {"name": "a", "level": logging.INFO, "msg": "neg", "extra": {"n": -5, "z": 0, "big_int": 12345678901234567890}},
]

FILTER_CASES: list[dict[str, Any]] = [
    {"msg": "login %s", "args": ("a@b.com",), "extra": {"user_email": "a@b.com", "count": 2}},
    {"msg": "token=%s ok", "args": ("abc",), "extra": {"headers": {"Authorization": "Bearer x", "accept": "*/*"}}},
    {"msg": "plain", "args": (), "extra": {"note": "password=1", "items": ["a@b.com", 1.5, None]}},
    {"msg": "jwt eyJa.eyJb.c", "args": (), "extra": {"request_id": "req-1", "secret_sauce": 1}},
]

ROTATION_RECORDS: list[str] = [f"line {index} " + "x" * 40 for index in range(12)]
"""Messages written to a size-rotated ``info.log``."""

ROTATION_SCENARIOS: list[tuple[int, int]] = [(400, 2), (50, 1), (50, 0), (0, 2)]
"""``(max_bytes, backup_count)`` pairs: two lines per file, a line longer
than the limit (an empty file never rotates), no backups, no rotation."""

CLIENT_IP_CASES: list[str] = [
    "1.2.3.4",
    " 1.2.3.4 ",
    "\t10.0.0.1\n",
    "2001:0db8::1",
    "2001:DB8:0:0:0:0:0:1",
    "::ffff:1.2.3.4",
    "::ffff:0102:0304",
    "::1.2.3.4",
    "fe80::1%eth0",
    "fe80::1%",
    "fe80::1%a%b",
    "1.2.3.4%eth0",
    "01.2.3.4",
    "1.2.3.4:80",
    "[::1]",
    "1.2.3.4, 5.6.7.8",
    "localhost",
    "",
    "256.1.1.1",
    "::",
    "0.0.0.0",
]

SCOPE_CASES: list[dict[str, Any]] = [
    {"headers": [], "client": ["10.1.1.1", 1], "trusted": None},
    {"headers": [["x-real-ip", "9.9.9.9"]], "client": ["10.1.1.1", 1], "trusted": None},
    {"headers": [["X-Real-IP", "9.9.9.9"]], "client": ["10.1.1.1", 1], "trusted": "x-real-ip"},
    {"headers": [["x-real-ip", "nope"]], "client": ["10.1.1.1", 1], "trusted": "X-Real-IP"},
    {"headers": [["x-real-ip", ""], ["x-real-ip", "8.8.8.8"]], "client": ["10.1.1.1", 1], "trusted": "x-real-ip"},
    {"headers": [["x-real-ip", "bad"], ["x-real-ip", "8.8.8.8"]], "client": ["10.1.1.1", 1], "trusted": "x-real-ip"},
    {"headers": [["x-real-ip", "2001:0db8::1"]], "client": None, "trusted": "x-real-ip"},
    {"headers": [], "client": None, "trusted": "x-real-ip"},
    {"headers": [["x-forwarded-for", "1.1.1.1, 2.2.2.2"]], "client": None, "trusted": "x-forwarded-for"},
    {"headers": [["cf-connecting-ip", "\xe9"]], "client": ["10.1.1.1", 1], "trusted": "cf-connecting-ip"},
]

ACCESS_APPS: dict[str, dict[str, Any]] = {
    "inner": {"order": "inner", "options": {}},
    "outer": {"order": "outer", "options": {}},
    "custom": {
        "order": "inner",
        "options": {
            "logger_name": "custom.access",
            "level": logging.WARNING,
            "exempt_paths": ("/health",),
            "exempt_prefixes": ("/api/sse",),
            "trusted_ip_header": "x-real-ip",
        },
    },
    "no_capability": {"order": "inner", "options": {"redact_capability_urls": False}},
    "redact_digits": {"order": "inner", "options": {"redact": "digits"}},
    "correlation": {
        "order": "outer",
        "options": {"request_id_header": "X-Correlation-ID"},
        "request_id_header": "X-Correlation-ID",
    },
}
"""Access-log app variants. ``order`` says where the access log sits
relative to ``RequestIDMiddleware``; ``redact: "digits"`` stands for a
callable that replaces every ASCII digit with ``#``."""

ACCESS_REQUESTS: list[dict[str, Any]] = [
    {"app": "inner", "path": "/items/1?token=abc&q=1", "headers": {"X-Request-ID": "req-1"}},
    {"app": "inner", "path": "/items/a%20b%2Fc"},
    {"app": "inner", "path": "/auth/password-reset/abc123?signature=s1&expires=9"},
    {"app": "inner", "path": "/missing"},
    {"app": "inner", "path": "/unavailable", "headers": {"X-Request-ID": "req-2"}},
    {"app": "inner", "path": "/items/%C3%A7%FF"},
    {"app": "outer", "path": "/items/1?q=x", "headers": {"X-Request-ID": "req-3"}},
    {"app": "outer", "path": "/unavailable", "headers": {"X-Request-ID": "req-4"}},
    {"app": "custom", "path": "/health"},
    {"app": "custom", "path": "/health/deep", "headers": {"X-Request-ID": "req-5"}},
    {"app": "custom", "path": "/api/sse/stream"},
    {"app": "custom", "path": "/api/sse-legacy"},
    {"app": "custom", "path": "/items/1", "headers": {"X-Request-ID": "req-6", "X-Real-IP": "2001:0db8::1"}},
    {"app": "custom", "path": "/items/1", "headers": {"X-Request-ID": "req-7", "X-Real-IP": "spoofed"}},
    {"app": "custom", "path": "/unavailable", "headers": {"X-Request-ID": "req-8"}},
    {"app": "no_capability", "path": "/auth/activate/abc?token=t", "headers": {"X-Request-ID": "req-9"}},
    {"app": "redact_digits", "path": "/items/123?card=4111&token=99", "headers": {"X-Request-ID": "req-10"}},
    {"app": "correlation", "path": "/items/1", "headers": {"X-Correlation-ID": "corr-1"}},
]

_TIMESTAMP_RE: re.Pattern[str] = re.compile(r'"timestamp": "[^"]*"')
_DURATION_RE: re.Pattern[str] = re.compile(r'"duration_ms": [0-9.e+-]+')
_MESSAGE_MS_RE: re.Pattern[str] = re.compile(r' [0-9]+\.[0-9]ms"')
_UUID_RE: re.Pattern[str] = re.compile(r'"request_id": "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}"')


def normalize_line(line: str) -> str:
    """Replace the values that change per run with placeholders.

    The Rust test applies the same four substitutions to its own line.

    Args:
        line (str): One JSON log line.

    Returns:
        str: The line with timestamp, ``duration_ms``, the duration in the
        message and a generated UUID v4 request id replaced.
    """
    line = _UUID_RE.sub('"request_id": "<uuid4>"', line)
    line = _TIMESTAMP_RE.sub('"timestamp": "<timestamp>"', line)
    line = _DURATION_RE.sub('"duration_ms": "<duration>"', line)
    return _MESSAGE_MS_RE.sub(' <duration>ms"', line)


def _policy(name: str) -> RedactionPolicy:
    """Build the named policy of :data:`POLICIES`.

    Args:
        name (str): A key of :data:`POLICIES`.

    Returns:
        RedactionPolicy: The policy.
    """
    return RedactionPolicy(**POLICIES[name])


def _record_redaction() -> dict[str, Any]:
    """Record every redaction case.

    Returns:
        dict[str, Any]: Capability, text, key, value and filter results.
    """
    capability = [
        {
            "value": value,
            "replacement": replacement,
            "expected": redact_capability_url(value)
            if replacement is None
            else redact_capability_url(value, replacement=replacement),
        }
        for value, replacement in CAPABILITY_CASES
    ]
    text = [
        {"policy": name, "text": case, "expected": _policy(name).redact_text(case)}
        for name in POLICIES
        for case in TEXT_CASES
    ]
    keys = [
        {"policy": name, "key": key, "expected": _policy(name).is_sensitive_key(key)}
        for name in ("default", "exact_code", "no_keys", "domain")
        for key in KEY_CASES
    ]
    values = [
        {"policy": name, "value": value, "expected": _policy(name).redact_value(value)}
        for name in ("default", "stars")
        for value in VALUE_CASES
    ]
    in_place = []
    for name in ("default", "stars"):
        for value in VALUE_CASES:
            if isinstance(value, list) and value and isinstance(value[-1], tuple):
                continue
            copy = _json_copy(value)
            in_place.append({"policy": name, "value": value, "expected": _policy(name).redact_in_place(copy)})
    filtered = []
    for case in FILTER_CASES:
        record = logging.LogRecord("svc", logging.INFO, __file__, 1, case["msg"], case["args"], None)
        for key, item in case["extra"].items():
            record.__dict__[key] = item
        rendered = record.getMessage()
        RedactionFilter().filter(record)
        filtered.append(
            {
                "message": rendered,
                "extra": case["extra"],
                "expected_message": record.getMessage(),
                "expected_extra": {key: record.__dict__[key] for key in case["extra"]},
            }
        )
    return {
        "policies": POLICIES,
        "capability_url": capability,
        "text": text,
        "keys": keys,
        "values": values,
        "in_place": in_place,
        "filter": filtered,
    }


def _json_copy(value: Any) -> Any:
    """Deep-copy a JSON-shaped value (tuples become lists).

    Args:
        value (Any): The value.

    Returns:
        Any: A copy made only of dicts, lists and scalars.
    """
    if isinstance(value, dict):
        return {key: _json_copy(item) for key, item in value.items()}
    if isinstance(value, list | tuple):
        return [_json_copy(item) for item in value]
    return value


def _record_lines() -> dict[str, Any]:
    """Record ``JSONFormatter`` output byte for byte.

    Returns:
        dict[str, Any]: Timestamp renderings and full lines.
    """
    formatter = JSONFormatter()
    timestamps = []
    for created in TIMESTAMP_CASES:
        record = logging.LogRecord("a", logging.INFO, __file__, 1, "m", None, None)
        record.created = created
        line = formatter.format(record)
        timestamps.append({"created": created, "expected": line.split('"timestamp": "')[1].split('"')[0]})
    lines = []
    for case in LINE_CASES:
        record = logging.LogRecord(case["name"], case["level"], __file__, 1, case["msg"], None, None)
        record.created = 1_700_000_000.5
        for key, item in case["extra"].items():
            record.__dict__[key] = item
        token = set_request_id(case["request_id"]) if "request_id" in case else None
        try:
            line = formatter.format(record)
        finally:
            if token is not None:
                clear_request_id(token)
        lines.append(
            {
                **{key: value for key, value in case.items() if key != "extra"},
                "levelname": logging.getLevelName(case["level"]),
                "extra": list(case["extra"].items()),
                "expected": line,
            }
        )
    return {"timestamps": timestamps, "lines": lines}


def _record_rotation(max_bytes: int, backup_count: int) -> dict[str, Any]:
    """Write records through a size-rotated ``configure_logging``.

    Args:
        max_bytes (int): The rotation size.
        backup_count (int): Rotated files kept per level.

    Returns:
        dict[str, Any]: The scenario and the normalized lines of every file.
    """
    with tempfile.TemporaryDirectory() as directory:
        logger = configure_logging(
            "DEBUG",
            logger_name="rotation.probe",
            stdout=False,
            log_dir=directory,
            max_bytes=max_bytes,
            backup_count=backup_count,
        )
        for message in ROTATION_RECORDS:
            logger.info(message)
        logger.error("boom", extra={"http_500": True})
        logger.warning("careful")
        for handler in list(logger.handlers):
            handler.close()
            logger.removeHandler(handler)
        files = {
            path.name: [
                normalize_line(line) for line in path.read_text(encoding="utf-8").splitlines()
            ]
            for path in sorted(Path(directory).iterdir())
        }
    return {"max_bytes": max_bytes, "backup_count": backup_count, "messages": ROTATION_RECORDS, "files": files}


def _record_client_ip() -> dict[str, Any]:
    """Record ``parse_client_ip`` and ``get_client_ip_from_scope``.

    Returns:
        dict[str, Any]: Parse and scope cases with their results.
    """
    parsed = [{"value": value, "expected": parse_client_ip(value)} for value in CLIENT_IP_CASES]
    scopes = []
    for case in SCOPE_CASES:
        scope: dict[str, Any] = {
            "type": "http",
            "headers": [
                (name.lower().encode("latin-1"), value.encode("latin-1")) for name, value in case["headers"]
            ],
            "client": tuple(case["client"]) if case["client"] else None,
        }
        scopes.append({**case, "expected": get_client_ip_from_scope(scope, trusted_header=case["trusted"])})
    return {"parse": parsed, "scope": scopes}


def _digits(value: str) -> str:
    """Replace every ASCII digit with ``#``.

    Args:
        value (str): A path or query string.

    Returns:
        str: The value with digits hidden.
    """
    return re.sub(r"[0-9]", "#", value)


def _access_app(variant: dict[str, Any], sink: io.StringIO) -> TestClient:
    """Build the access-log app of one variant.

    Args:
        variant (dict[str, Any]): An entry of :data:`ACCESS_APPS`.
        sink (io.StringIO): Where the access lines are written.

    Returns:
        TestClient: A client whose peer is :data:`PEER`.
    """
    app = FastAPI()

    @app.get("/items/{item_id:path}")
    async def item(item_id: str) -> dict[str, str]:
        return {"id": item_id}

    @app.get("/health")
    async def health() -> dict[str, str]:
        return {"status": "ok"}

    @app.get("/api/sse/stream")
    async def stream() -> dict[str, str]:
        return {"stream": "ok"}

    @app.get("/unavailable")
    async def unavailable() -> None:
        raise HTTPException(status_code=503, detail="down")

    options = dict(variant["options"])
    if options.get("redact") == "digits":
        options["redact"] = _digits
    logger = logging.getLogger(options.get("logger_name", "tempest.access"))
    logger.handlers.clear()
    logger.propagate = False
    logger.setLevel(logging.DEBUG)
    handler = logging.StreamHandler(sink)
    handler.setFormatter(JSONFormatter())
    logger.addHandler(handler)
    header = variant.get("request_id_header", "X-Request-ID")
    if variant["order"] == "inner":
        app.add_middleware(AccessLogMiddleware, **options)
        app.add_middleware(RequestIDMiddleware, header_name=header)
    else:
        app.add_middleware(RequestIDMiddleware, header_name=header)
        app.add_middleware(AccessLogMiddleware, **options)
    return TestClient(app, client=PEER, raise_server_exceptions=False)


def _record_access() -> list[dict[str, Any]]:
    """Send every access-log request and record the line it wrote.

    Returns:
        list[dict[str, Any]]: Per request, the status and the normalized
        lines (zero or one).
    """
    results = []
    for request in ACCESS_REQUESTS:
        sink = io.StringIO()
        client = _access_app(ACCESS_APPS[request["app"]], sink)
        response = client.get(request["path"], headers=request.get("headers", {}))
        lines = [normalize_line(line) for line in sink.getvalue().splitlines()]
        results.append({**request, "status": response.status_code, "lines": lines})
    return results


def record_core() -> dict[str, Any]:
    """Record every ``core`` fixture.

    Returns:
        dict[str, Any]: The content of ``core.json``.
    """
    return {
        "peer": list(PEER),
        "access_apps": ACCESS_APPS,
        "redaction": _record_redaction(),
        "formatter": _record_lines(),
        "rotation": [_record_rotation(*scenario) for scenario in ROTATION_SCENARIOS],
        "client_ip": _record_client_ip(),
        "access_log": _record_access(),
    }
