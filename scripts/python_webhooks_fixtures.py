"""Record the Python SDK's webhook signatures and sender for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/webhooks.json``:

* ``expected``: ``WebhookSignatureVerifier.expected`` for every algorithm,
  encoding and body of the tables below (or the constructor's
  ``ValueError``).
* ``constructor``: the ``ValueError`` message of each refused configuration.
* ``verify``: ``verify(body, signature)`` with and without a prefix.
* ``requests``: one request to a FastAPI app whose routes depend on
  ``verifier.dependency(...)``, with the status, ``content-type`` and raw
  body. ``time.time`` is fixed at :data:`NOW` for the freshness check.
* ``sender``: ``WebhookSender`` scenarios against the scripted server of
  ``python_http_fixtures``. ``time.time`` is fixed at :data:`NOW` and the
  backoff ``asyncio.sleep`` records instead of waiting. ``uuid4`` counts
  from ``UUID(int=1)``, so the delivery ids are fixed; the Rust ids are
  random, and the test compares their shape and that the header carries
  the result's id.
"""

import asyncio
import types
import uuid
from typing import Any
from unittest import mock

import httpx
from fastapi import Depends, FastAPI
from fastapi.testclient import TestClient

from python_http_fixtures import FakeHttp, FakeTime
from python_ports import closed_port
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.api import webhooks
from tempest_fastapi_sdk.api.webhooks import WebhookSender, WebhookSignatureVerifier

NOW: float = 1_700_000_000.75
"""The fixed wall clock, in seconds since the epoch."""

SECRET: str = "whsec_test_secret"
"""The shared secret of every signing case."""

ALGORITHMS: list[str] = [
    "sha1", "sha224", "sha256", "sha384", "sha512", "md5", "sha3_256", "blake2b", "shake_128", "sha512_256", "whirlpool",
]
"""Algorithm names given to the constructor."""

BODIES: list[str] = ["", '{"id":1}', "Olá, mundo ☕", "\x00\xff binary-ish"]
"""Bodies signed (UTF-8 encoded)."""

SECRETS: list[str] = ["", "   ", "\t\n", "\xa0", "s", "segredo ção"]
"""Secrets given to the constructor (UTF-8 encoded)."""


def _verifier_error(callable_: Any) -> str | None:
    """Run a constructor and keep its ``ValueError`` message.

    Args:
        callable_ (Any): A zero-argument callable building the verifier.

    Returns:
        str | None: The message, or ``None`` when it was accepted.
    """
    try:
        callable_()
    except ValueError as error:
        return str(error)
    return None


def record_expected() -> list[dict[str, Any]]:
    """``expected`` for every algorithm, encoding and body.

    Returns:
        list[dict[str, Any]]: One entry per combination.
    """
    cases: list[dict[str, Any]] = []
    for algorithm in ALGORITHMS:
        for encoding in ("hex", "base64"):
            for body in BODIES:
                try:
                    verifier = WebhookSignatureVerifier(SECRET, algorithm=algorithm, encoding=encoding)
                    expected: str | None = verifier.expected(body.encode())
                    error: str | None = None
                except (ValueError, TypeError) as caught:
                    expected = None
                    error = f"{type(caught).__name__}: {caught}"
                cases.append({"algorithm": algorithm, "encoding": encoding, "body": body, "expected": expected, "error": error})
    return cases


def record_constructor() -> list[dict[str, Any]]:
    """The constructor on every secret and on refused options.

    Returns:
        list[dict[str, Any]]: One entry per configuration.
    """
    cases: list[dict[str, Any]] = [
        {"secret": secret, "options": {}, "error": _verifier_error(lambda s=secret: WebhookSignatureVerifier(s))}
        for secret in SECRETS
    ]
    for options in ({"encoding": "base32"}, {"encoding": "HEX"}, {"algorithm": "SHA256"}, {"algorithm": "nope"}):
        cases.append(
            {"secret": SECRET, "options": options, "error": _verifier_error(lambda o=options: WebhookSignatureVerifier(SECRET, **o))}
        )
    return cases


VERIFY_CASES: list[dict[str, Any]] = [
    {"prefix": "", "signature": "{sig}"},
    {"prefix": "", "signature": "{SIG}"},
    {"prefix": "", "signature": ""},
    {"prefix": "", "signature": "{sig} "},
    {"prefix": "", "signature": "sha256={sig}"},
    {"prefix": "sha256=", "signature": "sha256={sig}"},
    {"prefix": "sha256=", "signature": "{sig}"},
    {"prefix": "sha256=", "signature": "SHA256={sig}"},
    {"prefix": "sha256=", "signature": "sha256=sha256={sig}"},
    {"prefix": "sha256=", "signature": "sha256="},
    {"prefix": "v1,", "signature": "v1,{b64}", "encoding": "base64"},
    {"prefix": "", "signature": "{b64}", "encoding": "base64"},
    {"prefix": "", "signature": "{b64_unpadded}", "encoding": "base64"},
]
"""``verify`` cases; ``{sig}``/``{SIG}`` are the hex digest (lower/upper case),
``{b64}`` the base64 one."""


def record_verify() -> list[dict[str, Any]]:
    """``verify`` on every case of :data:`VERIFY_CASES`.

    Returns:
        list[dict[str, Any]]: Each case with the signature filled and the result.
    """
    body = b'{"event":"order.paid"}'
    cases: list[dict[str, Any]] = []
    for case in VERIFY_CASES:
        encoding = case.get("encoding", "hex")
        hex_digest = WebhookSignatureVerifier(SECRET).expected(body)
        b64_digest = WebhookSignatureVerifier(SECRET, encoding="base64").expected(body)
        signature = case["signature"].format(
            sig=hex_digest, SIG=hex_digest.upper(), b64=b64_digest, b64_unpadded=b64_digest.rstrip("=")
        )
        verifier = WebhookSignatureVerifier(SECRET, encoding=encoding, prefix=case["prefix"])
        cases.append(
            {"prefix": case["prefix"], "encoding": encoding, "body": body.decode(), "signature": signature,
             "expected": verifier.verify(body, signature)}
        )
    return cases


BODY: bytes = b'{"event":"invoice.paid","id":42}'
"""The body of every dependency request."""


def build_app() -> FastAPI:
    """The FastAPI app of the dependency cases.

    Routes: ``/plain`` (``X-Signature``, hex), ``/prefixed`` (GitHub-style
    ``X-Hub-Signature-256: sha256=``), ``/fresh`` (plus
    ``X-Webhook-Timestamp`` within 300 s), ``/tight`` (custom message,
    ``X-Ts`` within 0 s) and ``/b64`` (base64 signatures). Each answers the
    raw body back.

    Returns:
        FastAPI: The app.
    """
    app = FastAPI()
    register_exception_handlers(app)
    plain = WebhookSignatureVerifier(SECRET)
    prefixed = WebhookSignatureVerifier(SECRET, header_name="X-Hub-Signature-256", prefix="sha256=")
    b64 = WebhookSignatureVerifier(SECRET, algorithm="sha512", encoding="base64", header_name="Webhook-Signature")
    routes: dict[str, Any] = {
        "/plain": plain.dependency(),
        "/prefixed": prefixed.dependency(),
        "/fresh": plain.dependency(timestamp_header="X-Webhook-Timestamp"),
        "/tight": plain.dependency(error_message="Assinatura inválida", timestamp_header="X-Ts", max_age_seconds=0),
        "/b64": b64.dependency(),
    }
    for path, dependency in routes.items():

        async def handler(body: bytes = Depends(dependency)) -> dict[str, str]:
            return {"received": body.decode("utf-8", "replace")}

        app.post(path)(handler)
    return app


def _signatures() -> dict[str, str]:
    """The valid signatures of :data:`BODY`, by placeholder.

    Returns:
        dict[str, str]: ``sig``, ``SIG`` and ``b64`` (SHA-512, base64).
    """
    sig = WebhookSignatureVerifier(SECRET).expected(BODY)
    return {
        "sig": sig,
        "SIG": sig.upper(),
        "b64": WebhookSignatureVerifier(SECRET, algorithm="sha512", encoding="base64").expected(BODY),
        "other": WebhookSignatureVerifier("another-secret").expected(BODY),
    }


REQUEST_CASES: list[dict[str, Any]] = [
    {"path": "/plain", "headers": [["X-Signature", "{sig}"]]},
    {"path": "/plain", "headers": [["x-signature", "{sig}"]]},
    {"path": "/plain", "headers": []},
    {"path": "/plain", "headers": [["X-Signature", ""]]},
    {"path": "/plain", "headers": [["X-Signature", "{SIG}"]]},
    {"path": "/plain", "headers": [["X-Signature", "{other}"]]},
    {"path": "/plain", "headers": [["X-Signature", "{sig}"]], "body": '{"event":"invoice.paid","id":43}'},
    {"path": "/plain", "headers": [["X-Signature", "{sig}"], ["X-Signature", "{other}"]]},
    {"path": "/plain", "headers": [["X-Signature", "{other}"], ["X-Signature", "{sig}"]]},
    {"path": "/plain", "headers": [["X-Signature", "  {sig}  "]]},
    {"path": "/plain", "headers": [["X-Signature", "assinatura-\xe9"]]},
    {"path": "/prefixed", "headers": [["X-Hub-Signature-256", "sha256={sig}"]]},
    {"path": "/prefixed", "headers": [["X-Hub-Signature-256", "{sig}"]]},
    {"path": "/prefixed", "headers": [["X-Hub-Signature-256", "sha1={sig}"]]},
    {"path": "/prefixed", "headers": [["X-Signature", "sha256={sig}"]]},
    {"path": "/b64", "headers": [["Webhook-Signature", "{b64}"]]},
    {"path": "/b64", "headers": [["Webhook-Signature", "{sig}"]]},
    {"path": "/fresh", "headers": [["X-Signature", "{sig}"]]},
    {"path": "/fresh", "headers": [["X-Signature", "{other}"], ["X-Webhook-Timestamp", "1700000000"]]},
    {"path": "/fresh", "headers": [["X-Signature", "{sig}"], ["X-Webhook-Timestamp", "{ts}"]]},
    {"path": "/tight", "headers": [["X-Signature", "{other}"]]},
    {"path": "/tight", "headers": [["X-Signature", "{sig}"], ["X-Ts", "1700000000.75"]]},
    {"path": "/tight", "headers": [["X-Signature", "{sig}"], ["X-Ts", "1700000000"]]},
    {"path": "/tight", "headers": [["X-Signature", "{sig}"]]},
]
"""Dependency requests. ``{ts}`` cases repeat with every :data:`TIMESTAMPS`
value."""

TIMESTAMPS: list[str] = [
    "1700000000", "1700000000.75", "1699999700.75", "1699999700.74", "1700000300.75", "1700000300.76",
    "1699999701", "1699999700", "1700000300", "1700000301", "", "abc", "nan", "NaN", "inf", "-inf",
    "Infinity", "1_700_000_000", "1__700_000_000", "_1700000000", "1700000000_", "1.7e9", "1.7E+9",
    "17e8", "+1700000000", "-1700000000", "0x6553f100", "1700000000.", ".5", ".", "1e", "\xa01700000000",
    "1700000000\x85", "0", "1 700 000 000", "1,7e9", "١٧٠٠٠٠٠٠٠٠",
]
"""Values of the timestamp header in the ``{ts}`` cases."""


def record_requests() -> list[dict[str, Any]]:
    """Every dependency request, with what the app answered.

    Returns:
        list[dict[str, Any]]: One entry per request.
    """
    signatures = _signatures()
    client = TestClient(build_app(), raise_server_exceptions=False)
    cases: list[dict[str, Any]] = []
    expanded: list[dict[str, Any]] = []
    for case in REQUEST_CASES:
        if any("{ts}" in value for _, value in case["headers"]):
            expanded.extend(
                {**case, "headers": [[name, value.replace("{ts}", ts)] for name, value in case["headers"]]} for ts in TIMESTAMPS
            )
        else:
            expanded.append(case)
    with mock.patch.object(webhooks, "time", types.SimpleNamespace(time=lambda: NOW)):
        for case in expanded:
            headers = [[name, value.format(**signatures)] for name, value in case["headers"]]
            body = case.get("body", BODY.decode())
            response = client.post(
                case["path"],
                content=body.encode(),
                headers=[(name.encode("latin-1"), value.encode()) for name, value in headers],
            )
            cases.append(
                {"path": case["path"], "headers": headers, "body": body, "status": response.status_code,
                 "content_type": response.headers.get("content-type"), "response": response.text}
            )
    return cases


SENDER_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "delivered_first_try",
        "options": {"signer": {"prefix": "sha256=", "header_name": "X-Hub-Signature-256"}},
        "script": {"/hook": [{"status": 204}]},
        "send": {"url": "{base}/hook", "event": "order.paid",
                 "payload": {"id": "8c5e", "total": 4200, "price": 1.5, "big": 1e16, "tiny": 1e-7, "name": "Café ☕ 😀", "items": [1, None, True], "nested": {"z": 1, "a": "q\"\\\n"}},
                 "headers": [["X-Extra", "1"], ["X-Webhook-Event", "overridden"], ["content-type", "text/plain"]]},
    },
    {
        "name": "extra_headers_in_another_case_are_sent_too",
        "options": {"signer": {}},
        "script": {"/hook": [{"status": 200}]},
        "send": {"url": "{base}/hook", "event": "real", "payload": {},
                 "headers": [["x-webhook-event", "spoofed"], ["X-SIGNATURE", "forged"], ["Content-Type", "text/plain"]]},
    },
    {
        "name": "retries_5xx_then_delivers",
        "options": {"signer": {}},
        "script": {"/hook": [{"status": 503}, {"status": 502}, {"status": 200}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": {"a": 1}},
    },
    {
        "name": "gives_up_after_max_attempts",
        "options": {"signer": {}},
        "script": {"/hook": [{"status": 500}] * 3},
        "send": {"url": "{base}/hook", "event": "e", "payload": [1, 2]},
    },
    {
        "name": "client_error_is_not_retried",
        "options": {"signer": {}},
        "script": {"/hook": [{"status": 404}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": "text"},
    },
    {
        "name": "redirect_is_not_followed",
        "options": {},
        "script": {"/hook": [{"status": 302, "headers": [["location", "/elsewhere"]]}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": None},
    },
    {
        "name": "rate_limited_is_retried_ignoring_retry_after",
        "options": {},
        "script": {"/hook": [{"status": 429, "headers": [["retry-after", "120"]]}, {"status": 201}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": {}},
    },
    {
        "name": "transport_error_is_retried",
        "options": {},
        "script": {"/hook": [{"close": True}, {"status": 200}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": {"x": "y"}},
    },
    {
        "name": "transport_errors_until_give_up",
        "options": {"max_attempts": 2},
        "script": {"/hook": [{"close": True}, {"close": True}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": {"x": "y"}},
    },
    {
        "name": "connect_error",
        "options": {"max_attempts": 2},
        "script": {},
        "send": {"url": "{closed}/hook", "event": "e", "payload": {}},
    },
    {
        "name": "read_timeout_is_retried",
        "options": {"timeout": 0.2},
        "script": {"/hook": [{"status": 200, "delay": 1.0}, {"status": 200}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": {}},
    },
    {
        "name": "custom_headers_and_backoff",
        "options": {"max_attempts": 4, "backoff_base": 2.0, "event_header": "X-Event", "id_header": "X-Delivery",
                    "timestamp_header": "X-Sent-At", "signer": {"algorithm": "sha512", "encoding": "base64", "header_name": "Webhook-Signature"}},
        "script": {"/hook": [{"status": 502}] * 4},
        "send": {"url": "{base}/hook", "event": "user.created", "payload": {"user": {"id": 7}}},
    },
    {
        "name": "zero_attempts_still_sends_once",
        "options": {"max_attempts": 0},
        "script": {"/hook": [{"status": 503}]},
        "send": {"url": "{base}/hook", "event": "e", "payload": {}},
    },
    {
        "name": "send_many_in_order",
        "options": {"signer": {}},
        "script": {"/a": [{"status": 503}, {"status": 200}], "/b": [{"status": 410}], "/c": [{"status": 200}]},
        "send_many": {"event": "batch", "deliveries": [["{base}/a", {"n": 1}], ["{base}/b", {"n": 2}], ["{base}/c", {"n": 3}]]},
    },
]
"""``WebhookSender`` scenarios; ``{base}`` and ``{closed}`` as in the client ones."""


def _sender(options: dict[str, Any], client: httpx.AsyncClient) -> WebhookSender:
    """Build the sender of a scenario.

    Args:
        options (dict[str, Any]): The scenario's options; ``signer`` holds the
            verifier's keyword arguments.
        client (httpx.AsyncClient): The injected client.

    Returns:
        WebhookSender: The sender.
    """
    kwargs = dict(options)
    signer = kwargs.pop("signer", None)
    verifier = WebhookSignatureVerifier(SECRET, **signer) if signer is not None else None
    return WebhookSender(client, signer=verifier, allow_private_networks=True, **kwargs)


def _delivery(result: webhooks.WebhookDelivery) -> dict[str, Any]:
    """Reduce a ``WebhookDelivery`` to what the contract compares.

    Args:
        result (webhooks.WebhookDelivery): The outcome.

    Returns:
        dict[str, Any]: Every field.
    """
    return {
        "url": result.url,
        "event": result.event,
        "delivered": result.delivered,
        "status_code": result.status_code,
        "attempts": result.attempts,
        "delivery_id": result.delivery_id,
        "error": result.error,
    }


async def _run_sender(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one sender scenario.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario with the results, the sleeps and the
        requests received.
    """
    server = FakeHttp(scenario["script"])
    port = await server.start()
    urls = {"base": f"http://127.0.0.1:{port}", "closed": f"http://127.0.0.1:{closed_port()}"}
    fake = FakeTime()
    fake_asyncio = types.SimpleNamespace(sleep=fake.sleep, gather=asyncio.gather)
    ids = iter(range(1, 100))
    fake_uuid = types.SimpleNamespace(uuid4=lambda: uuid.UUID(int=next(ids)))
    with (
        mock.patch.object(webhooks, "asyncio", fake_asyncio),
        mock.patch.object(webhooks, "time", types.SimpleNamespace(time=lambda: NOW)),
        mock.patch.object(webhooks, "uuid", fake_uuid),
    ):
        async with httpx.AsyncClient() as client:
            sender = _sender(scenario["options"], client)
            if "send" in scenario:
                send = scenario["send"]
                result = await sender.send(
                    send["url"].format(**urls), event=send["event"], payload=send["payload"],
                    headers=dict(send.get("headers", [])) or None,
                )
                results = [_delivery(result)]
            else:
                many = scenario["send_many"]
                deliveries = [(url.format(**urls), payload) for url, payload in many["deliveries"]]
                results = [_delivery(r) for r in await sender.send_many(deliveries, event=many["event"])]
    await server.stop()
    for result in results:
        result["url"] = result["url"].replace(urls["base"], "{base}").replace(urls["closed"], "{closed}")
    return {**scenario, "results": results, "sleeps": fake.sleeps, "requests": dict(sorted(server.requests.items()))}


def record_sender() -> list[dict[str, Any]]:
    """Every sender scenario.

    Returns:
        list[dict[str, Any]]: The scenarios with their results.
    """
    return [asyncio.run(_run_sender(scenario)) for scenario in SENDER_SCENARIOS]


def record_webhooks() -> dict[str, Any]:
    """Every table of the webhooks fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "secret": SECRET,
        "now": NOW,
        "expected": record_expected(),
        "constructor": record_constructor(),
        "verify": record_verify(),
        "requests": record_requests(),
        "sender": record_sender(),
    }
