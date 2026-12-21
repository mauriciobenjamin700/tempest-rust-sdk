"""Record the Python SDK's RevenueCat integration behavior for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/revenuecat.json``.
"""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import json
import tempfile
import types
from pathlib import Path
from typing import Any
from unittest import mock
from uuid import UUID

from fastapi import Depends, FastAPI, Request
from fastapi.testclient import TestClient
from sqlalchemy import select

from python_http_fixtures import FakeHttp
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.exceptions import ValidationException
from tempest_fastapi_sdk.db import AsyncDatabaseManager, BaseWebhookEventModel, WebhookInbox
from tempest_fastapi_sdk.integrations.subscriptions.revenuecat import (
    DEFAULT_SIGNATURE_TOLERANCE_SECONDS,
    REVENUECAT_API_BASE_URL,
    REVENUECAT_AUTHORIZATION_HEADER,
    REVENUECAT_PROVIDER,
    REVENUECAT_SIGNATURE_HEADER,
    RevenueCatClient,
    RevenueCatEnvironmentEnum,
    RevenueCatEvent,
    RevenueCatEventTypeEnum,
    RevenueCatPeriodTypeEnum,
    RevenueCatReasonEnum,
    RevenueCatStoreEnum,
    RevenueCatWebhook,
    RevenueCatWebhookDelivery,
    SubscriptionStatusEnum,
    make_revenuecat_webhook_dependency,
    make_revenuecat_webhook_router,
    normalize,
    parse_signature_header,
    parse_webhook,
    revenuecat_http_client,
    sign_payload,
    verify_authorization,
    verify_signature,
)
from tempest_fastapi_sdk.integrations.subscriptions.revenuecat import webhooks as rc_webhooks

NOW: float = 1_700_000_000.0
"""Fixed wall clock, seconds since the epoch."""

SECRET: str = "whk-secret-value"
"""Dashboard Authorization secret used across cases."""

SIGNING: str = "hmac-signing-secret"
"""HMAC signing secret used across cases."""

DOCUMENTED_INITIAL_PURCHASE: dict[str, Any] = {
    "event": {
        "event_timestamp_ms": 1658726378679,
        "product_id": "com.subscription.weekly",
        "period_type": "NORMAL",
        "purchased_at_ms": 1658726374000,
        "expiration_at_ms": 1659331174000,
        "environment": "PRODUCTION",
        "entitlement_id": None,
        "entitlement_ids": ["pro"],
        "presented_offering_id": None,
        "transaction_id": "123456789012345",
        "original_transaction_id": "123456789012345",
        "is_family_share": False,
        "country_code": "US",
        "app_user_id": "1234567890",
        "aliases": ["$RCAnonymousID:8069238d6049ce87cc529853916d624c"],
        "original_app_user_id": "$RCAnonymousID:87c6049c58069238dce29853916d624c",
        "currency": "USD",
        "price": 4.99,
        "price_in_purchased_currency": 4.99,
        "subscriber_attributes": {
            "$email": {"updated_at_ms": 1662955084635, "value": "firstlast@gmail.com"}
        },
        "store": "APP_STORE",
        "takehome_percentage": 0.7,
        "tax_percentage": 0.0,
        "commission_percentage": 0.3,
        "offer_code": None,
        "type": "INITIAL_PURCHASE",
        "id": "12345678-1234-1234-1234-123456789012",
        "app_id": "1234567890",
        "experiments": [
            {
                "experiment_id": "prexp123",
                "experiment_variant": "b",
                "enrolled_at_ms": 1658726378679,
            }
        ],
    },
    "api_version": "1.0",
}
"""Documented INITIAL_PURCHASE webhook sample from RevenueCat."""

DOCUMENTED_CUSTOMER_INFO: dict[str, Any] = {
    "request_date": "2019-07-26T17:40:10Z",
    "request_date_ms": 1564162810884,
    "subscriber": {
        "entitlements": {
            "pro_cat": {
                "expires_date": None,
                "grace_period_expires_date": None,
                "product_identifier": "onetime",
                "purchase_date": "2019-04-05T21:52:45Z",
            }
        },
        "first_seen": "2019-02-21T00:08:41Z",
        "management_url": "https://apps.apple.com/account/subscriptions",
        "non_subscriptions": {
            "onetime": [
                {
                    "id": "cadba0c81b",
                    "is_sandbox": True,
                    "purchase_date": "2019-04-05T21:52:45Z",
                    "store": "app_store",
                }
            ]
        },
        "original_app_user_id": "XXX-XXXXX-XXXXX-XX",
        "original_application_version": "1.0",
        "original_purchase_date": "2019-01-30T23:54:10Z",
        "other_purchases": {},
        "subscriptions": {
            "onemonth": {
                "auto_resume_date": None,
                "billing_issues_detected_at": None,
                "expires_date": "2019-06-17T22:47:55Z",
                "grace_period_expires_date": None,
                "is_sandbox": True,
                "original_purchase_date": "2019-02-21T00:42:05Z",
                "ownership_type": "PURCHASED",
                "period_type": "normal",
                "purchase_date": "2019-06-17T22:42:55Z",
                "refunded_at": None,
                "store": "app_store",
                "store_transaction_id": 1000000652379790,
                "unsubscribe_detected_at": "2019-06-17T22:48:38Z",
            },
            "yearly_android": {
                "expires_date": "2020-06-17T22:47:55Z",
                "is_sandbox": False,
                "period_type": "trial",
                "store": "play_store",
                "store_transaction_id": "GPA.3311-2233-4455-66778",
            },
        },
        "subscriber_attributes": {"$email": {"value": "person@example.com"}},
    },
}
"""Documented GET /v1/subscribers/{app_user_id} sample with both transaction id shapes."""


class _RevenueCatInbox(BaseWebhookEventModel):
    """SQLite inbox table for the router contract scenarios."""

    __tablename__ = "contract_revenuecat_inbox"


def _minimal_body(event_id: str = "evt-1", **extra: Any) -> bytes:
    """Build a minimal webhook payload JSON body.

    Args:
        event_id (str): Event id.
        **extra (Any): Extra event fields.

    Returns:
        bytes: UTF-8 encoded JSON bytes.
    """
    payload: dict[str, Any] = {"id": event_id, "type": "RENEWAL", **extra}
    return json.dumps({"api_version": "1.0", "event": payload}).encode()


def record_enums() -> dict[str, Any]:
    """Record every enum vocabulary and constant value.

    Returns:
        dict[str, Any]: Constants and ordered member lists.
    """
    return {
        "constants": {
            "provider": REVENUECAT_PROVIDER,
            "authorization_header": REVENUECAT_AUTHORIZATION_HEADER,
            "signature_header": REVENUECAT_SIGNATURE_HEADER,
            "default_tolerance_seconds": DEFAULT_SIGNATURE_TOLERANCE_SECONDS,
            "api_base_url": REVENUECAT_API_BASE_URL,
        },
        "event_types": [member.value for member in RevenueCatEventTypeEnum],
        "period_types": [member.value for member in RevenueCatPeriodTypeEnum],
        "environments": [member.value for member in RevenueCatEnvironmentEnum],
        "stores": [member.value for member in RevenueCatStoreEnum],
        "reasons": [member.value for member in RevenueCatReasonEnum],
        "statuses": [member.value for member in SubscriptionStatusEnum],
    }


def record_verify_authorization() -> list[dict[str, Any]]:
    """Record ``verify_authorization`` across header and secret shapes.

    Returns:
        list[dict[str, Any]]: Input pairs and expected boolean results.
    """
    pairs: list[tuple[str, str]] = [
        (SECRET, SECRET),
        (f"Bearer {SECRET}", SECRET),
        (SECRET, f"Bearer {SECRET}"),
        (f"Bearer {SECRET}", f"Bearer {SECRET}"),
        (f"  bEaReR  {SECRET}  ", SECRET),
        (f"Bearer\t{SECRET}", SECRET),
        ("Bearer", SECRET),
        ("Bearer ", SECRET),
        ("Bearerfoo", "Bearerfoo"),
        ("Bearerfoo", "foo"),
        ("Bearer two words", "two words"),
        ("nope", SECRET),
        ("", SECRET),
        ("", ""),
        ("   ", "   "),
        ("Bearer ", "Bearer "),
        ("Bearer", "Bearer"),
        (SECRET, ""),
        (SECRET, "   "),
        (SECRET, "Bearer "),
        ("segredo-ção", "segredo-ção"),
        ("Bearer segredo-ção", "segredo-ção"),
    ]
    return [
        {"header": header, "secret": secret, "expected": verify_authorization(header, secret)}
        for header, secret in pairs
    ]


def record_parse_signature_header() -> list[dict[str, Any]]:
    """Record ``parse_signature_header`` across valid and malformed inputs.

    Returns:
        list[dict[str, Any]]: Header inputs and parsed tuples.
    """
    headers: list[str] = [
        "t=1700000000,v1=abc123",
        "t=1700000000,v1=first,v1=second",
        " t=1700000000 , v1=abc123 ",
        "v1=abc123,t=1700000000",
        "v0=old,t=100,v1=sig1,v2=other",
        "t=notanint,v1=abc123",
        "t=100,t=bad,v1=abc123",
        "t=bad,t=200,v1=abc123",
        "t=1700000000,v1=",
        "t=1700000000",
        "v1=abc123",
        "",
        "garbage,without,equals",
        "t=+1_700_000_000,v1=sig",
        "t=-5,v1=sig",
        "t=1700000000,v1= spaced",
    ]
    cases: list[dict[str, Any]] = []
    for header in headers:
        timestamp, signatures = parse_signature_header(header)
        cases.append({"header": header, "timestamp": timestamp, "signatures": list(signatures)})
    return cases


def record_signatures() -> dict[str, Any]:
    """Record ``sign_payload`` and ``verify_signature`` cases.

    Returns:
        dict[str, Any]: Signed headers, constructor errors, and verification cases.
    """
    signed_cases: list[dict[str, Any]] = []
    for body, secret, ts in [
        ('{"id":"evt-1"}', SIGNING, 1_700_000_000),
        ("", SIGNING, 1_700_000_000),
        ("Olá, café ☕", "segredo-ção", 1_700_000_000),
        ('{"id":"evt-1"}', "", 1_700_000_000),
        ('{"id":"evt-1"}', "   ", 1_700_000_000),
    ]:
        try:
            header: str | None = sign_payload(body.encode(), secret, timestamp=ts)
            error: str | None = None
        except ValueError as exc:
            header = None
            error = str(exc)
        signed_cases.append(
            {"body": body, "secret": secret, "timestamp": ts, "header": header, "error": error}
        )

    body_text = '{"api_version":"1.0","event":{"id":"evt-1","type":"RENEWAL"}}'
    body_bytes = body_text.encode()
    valid_hdr = sign_payload(body_bytes, SIGNING, timestamp=int(NOW))
    old_hdr = sign_payload(body_bytes, SIGNING, timestamp=1_000)
    wrong_hdr = sign_payload(body_bytes, "other-secret", timestamp=int(NOW))
    valid_sig = valid_hdr.split("v1=")[1]
    empty_key_digest = hmac.new(b"", f"{int(NOW)}.".encode() + body_bytes, hashlib.sha256).hexdigest()

    verify_specs: list[dict[str, Any]] = [
        {"body": body_text, "header": valid_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW},
        {"body": body_text, "header": valid_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW + 300},
        {"body": body_text, "header": valid_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW - 300},
        {"body": body_text, "header": valid_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW + 301},
        {"body": body_text, "header": valid_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW - 301},
        {"body": body_text, "header": old_hdr, "secret": SIGNING, "tolerance_seconds": 0, "now": NOW},
        {"body": body_text, "header": old_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": 1_299.0},
        {"body": body_text, "header": old_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": 1_301.0},
        {"body": body_text, "header": wrong_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW},
        {"body": body_text + " ", "header": valid_hdr, "secret": SIGNING, "tolerance_seconds": 300, "now": NOW},
        {
            "body": body_text,
            "header": f"t={int(NOW)},v1=0000,v1={valid_sig}",
            "secret": SIGNING,
            "tolerance_seconds": 300,
            "now": NOW,
        },
        {
            "body": body_text,
            "header": f"t={int(NOW)},v1={valid_sig.upper()}",
            "secret": SIGNING,
            "tolerance_seconds": 300,
            "now": NOW,
        },
        {
            "body": body_text,
            "header": f"t={int(NOW)},v1={empty_key_digest}",
            "secret": "",
            "tolerance_seconds": 300,
            "now": NOW,
        },
        {
            "body": body_text,
            "header": f"t={int(NOW)},v1={empty_key_digest}",
            "secret": "\xa0",
            "tolerance_seconds": 300,
            "now": NOW,
        },
        {"body": body_text, "header": "t=bad,v1=abc", "secret": SIGNING, "tolerance_seconds": 300, "now": NOW},
        {"body": body_text, "header": f"t={int(NOW)}", "secret": SIGNING, "tolerance_seconds": 300, "now": NOW},
        {"body": body_text, "header": "", "secret": SIGNING, "tolerance_seconds": 300, "now": NOW},
    ]
    for spec in verify_specs:
        spec["expected"] = verify_signature(
            spec["body"].encode(),
            spec["header"],
            spec["secret"],
            tolerance_seconds=spec["tolerance_seconds"],
            now=spec["now"],
        )
    return {"sign": signed_cases, "verify": verify_specs}


def record_parse_webhook() -> list[dict[str, Any]]:
    """Record ``parse_webhook`` on valid and invalid payloads.

    Returns:
        list[dict[str, Any]]: Raw body text and either dumped result or error.
    """
    inputs: list[tuple[str, str]] = [
        ("minimal", json.dumps({"api_version": "1.0", "event": {"id": "evt-1", "type": "RENEWAL"}})),
        ("no_api_version", json.dumps({"event": {"id": "evt-2", "type": "TEST"}})),
        (
            "trimmed_and_nulls",
            json.dumps(
                {
                    "api_version": "  1.0  ",
                    "event": {
                        "id": "  evt-3  ",
                        "type": "  INITIAL_PURCHASE  ",
                        "app_user_id": "  user-1  ",
                        "aliases": None,
                        "entitlement_ids": None,
                        "experiments": None,
                        "subscriber_attributes": None,
                        "future_extra": 42,
                    },
                    "top_extra": "kept",
                }
            ),
        ),
        ("documented_initial_purchase", json.dumps(DOCUMENTED_INITIAL_PURCHASE)),
        ("not_json", "not json"),
        ("missing_event", json.dumps({"api_version": "1.0"})),
        ("missing_id", json.dumps({"api_version": "1.0", "event": {"type": "RENEWAL"}})),
        ("empty_id", json.dumps({"api_version": "1.0", "event": {"id": "   ", "type": "RENEWAL"}})),
        ("missing_type", json.dumps({"api_version": "1.0", "event": {"id": "evt-1"}})),
        ("empty_type", json.dumps({"api_version": "1.0", "event": {"id": "evt-1", "type": "  "}})),
        ("null_api_version", json.dumps({"api_version": None, "event": {"id": "evt-1", "type": "TEST"}})),
    ]
    cases: list[dict[str, Any]] = []
    for name, body in inputs:
        try:
            webhook = parse_webhook(body.encode())
            cases.append(
                {
                    "name": name,
                    "body": body,
                    "ok": True,
                    "dump": webhook.model_dump(mode="json"),
                    "subscriber_attributes": webhook.event.subscriber_attributes,
                }
            )
        except ValidationException as exc:
            cases.append(
                {
                    "name": name,
                    "body": body,
                    "ok": False,
                    "status": exc.status_code,
                    "code": exc.code,
                    "detail": exc.detail,
                }
            )
    return cases


def _snapshot_dict(event: RevenueCatEvent) -> dict[str, Any]:
    """Serialize ``normalize(event)`` to JSON-friendly primitives.

    Args:
        event (RevenueCatEvent): The event to normalize.

    Returns:
        dict[str, Any]: Every field of ``SubscriptionSnapshot``.
    """
    snap = normalize(event)

    def fmt(dt: Any) -> str | None:
        if dt is None:
            return None
        iso: str = dt.isoformat().replace("+00:00", "Z")
        return iso

    return {
        "status": snap.status.value,
        "event_id": snap.event_id,
        "event_type": snap.event_type,
        "app_user_id": snap.app_user_id,
        "original_app_user_id": snap.original_app_user_id,
        "aliases": list(snap.aliases),
        "product_id": snap.product_id,
        "new_product_id": snap.new_product_id,
        "entitlement_ids": list(snap.entitlement_ids),
        "period_type": snap.period_type,
        "store": snap.store,
        "environment": snap.environment,
        "purchased_at": fmt(snap.purchased_at),
        "period_end": fmt(snap.period_end),
        "grace_period_end": fmt(snap.grace_period_end),
        "reason": snap.reason,
        "event_at": fmt(snap.event_at),
    }


def record_normalize() -> list[dict[str, Any]]:
    """Record ``normalize`` for every event type, reason, period and unknown type.

    Returns:
        list[dict[str, Any]]: Event payload and normalized snapshot.
    """
    raw_events: list[dict[str, Any]] = [
        {"id": f"evt-{member.value}", "type": member.value, "period_type": "NORMAL", "app_user_id": "user-1"}
        for member in RevenueCatEventTypeEnum
    ]
    raw_events.extend(
        [
            {"id": "evt-trial", "type": "INITIAL_PURCHASE", "period_type": "TRIAL"},
            {"id": "evt-trial-renew", "type": "RENEWAL", "period_type": "TRIAL"},
            {"id": "evt-cancel-cs", "type": "CANCELLATION", "cancel_reason": "CUSTOMER_SUPPORT"},
            {"id": "evt-cancel-be", "type": "CANCELLATION", "cancel_reason": "BILLING_ERROR"},
            {"id": "evt-cancel-unsub", "type": "CANCELLATION", "cancel_reason": "UNSUBSCRIBE"},
            {"id": "evt-cancel-dev", "type": "CANCELLATION", "cancel_reason": "DEVELOPER_INITIATED"},
            {"id": "evt-cancel-pi", "type": "CANCELLATION", "cancel_reason": "PRICE_INCREASE"},
            {"id": "evt-cancel-none", "type": "CANCELLATION"},
            {"id": "evt-exp-paused", "type": "EXPIRATION", "expiration_reason": "SUBSCRIPTION_PAUSED"},
            {"id": "evt-exp-unsub", "type": "EXPIRATION", "expiration_reason": "UNSUBSCRIBE"},
            {"id": "evt-billing", "type": "BILLING_ISSUE", "grace_period_expiration_at_ms": 1_700_000_000_000},
            {"id": "evt-change", "type": "PRODUCT_CHANGE", "product_id": "monthly", "new_product_id": "yearly"},
            {"id": "evt-unknown", "type": "SOMETHING_NEW_IN_2027", "app_user_id": "u-9"},
            {
                "id": "evt-empty-cancel",
                "type": "EXPIRATION",
                "cancel_reason": "",
                "expiration_reason": "UNSUBSCRIBE",
            },
            DOCUMENTED_INITIAL_PURCHASE["event"],
        ]
    )
    cases: list[dict[str, Any]] = []
    for raw in raw_events:
        event = RevenueCatEvent.model_validate(raw)
        cases.append({"event": raw, "expected": _snapshot_dict(event)})
    return cases


def record_dependency_requests() -> dict[str, Any]:
    """Record ``make_revenuecat_webhook_dependency`` HTTP responses.

    Returns:
        dict[str, Any]: Constructor error and list of request/response cases.
    """
    constructor_error: str | None = None
    try:
        make_revenuecat_webhook_dependency(None, signing_secret=None)
    except ValueError as exc:
        constructor_error = str(exc)

    def per_tenant(request: Request) -> str:
        return "" if request.headers.get("X-Tenant") == "hmac" else SECRET

    app = FastAPI()
    register_exception_handlers(app)
    routes: dict[str, Any] = {
        "/auth-only": make_revenuecat_webhook_dependency(SECRET),
        "/hmac-only": make_revenuecat_webhook_dependency(None, signing_secret=SIGNING),
        "/hmac-empty-auth": make_revenuecat_webhook_dependency("", signing_secret=SIGNING),
        "/auth-empty-hmac": make_revenuecat_webhook_dependency(SECRET, signing_secret=""),
        "/both": make_revenuecat_webhook_dependency(SECRET, signing_secret=SIGNING),
        "/both-empty": make_revenuecat_webhook_dependency("", signing_secret="Bearer "),
        "/per-tenant": make_revenuecat_webhook_dependency(per_tenant, signing_secret=SIGNING),
        "/custom-msg": make_revenuecat_webhook_dependency(SECRET, error_message="Credenciais inválidas"),
    }
    for path, dep in routes.items():

        async def endpoint(delivery: RevenueCatWebhookDelivery = Depends(dep)) -> dict[str, Any]:
            return {
                "id": delivery.webhook.event.id,
                "known": delivery.event_type is not None,
                "len": len(delivery.body),
            }

        app.post(path)(endpoint)

    body_ok = _minimal_body().decode()
    body_unknown = _minimal_body(type="SOMETHING_NEW").decode()
    body_no_id = json.dumps({"api_version": "1.0", "event": {"type": "RENEWAL"}})
    valid_sig = sign_payload(body_ok.encode(), SIGNING, timestamp=int(NOW))
    stale_sig = sign_payload(body_ok.encode(), SIGNING, timestamp=int(NOW) - 301)
    wrong_sig = sign_payload(body_ok.encode(), "other", timestamp=int(NOW))

    specs: list[dict[str, Any]] = [
        {"path": "/auth-only", "headers": [], "body": body_ok},
        {"path": "/auth-only", "headers": [["Authorization", "wrong"]], "body": body_ok},
        {"path": "/auth-only", "headers": [["Authorization", SECRET]], "body": body_ok},
        {"path": "/auth-only", "headers": [["Authorization", f"Bearer {SECRET}"]], "body": body_ok},
        {"path": "/auth-only", "headers": [["Authorization", SECRET]], "body": body_unknown},
        {"path": "/auth-only", "headers": [["Authorization", SECRET]], "body": body_no_id},
        {"path": "/auth-only", "headers": [["Authorization", SECRET]], "body": "not json"},
        {"path": "/auth-only", "headers": [], "body": "not json"},
        {"path": "/hmac-only", "headers": [[REVENUECAT_SIGNATURE_HEADER, valid_sig]], "body": body_ok},
        {"path": "/hmac-only", "headers": [], "body": body_ok},
        {"path": "/hmac-only", "headers": [[REVENUECAT_SIGNATURE_HEADER, wrong_sig]], "body": body_ok},
        {"path": "/hmac-only", "headers": [[REVENUECAT_SIGNATURE_HEADER, stale_sig]], "body": body_ok},
        {"path": "/hmac-empty-auth", "headers": [[REVENUECAT_SIGNATURE_HEADER, valid_sig]], "body": body_ok},
        {
            "path": "/hmac-empty-auth",
            "headers": [[REVENUECAT_SIGNATURE_HEADER, wrong_sig], ["Authorization", "anything"]],
            "body": body_ok,
        },
        {"path": "/auth-empty-hmac", "headers": [["Authorization", SECRET]], "body": body_ok},
        {"path": "/auth-empty-hmac", "headers": [["Authorization", "nope"]], "body": body_ok},
        {"path": "/both", "headers": [[REVENUECAT_SIGNATURE_HEADER, valid_sig]], "body": body_ok},
        {"path": "/both", "headers": [["Authorization", SECRET]], "body": body_ok},
        {
            "path": "/both",
            "headers": [[REVENUECAT_SIGNATURE_HEADER, valid_sig], ["Authorization", SECRET]],
            "body": body_ok,
        },
        {"path": "/both-empty", "headers": [["Authorization", ""]], "body": body_ok},
        {
            "path": "/per-tenant",
            "headers": [[REVENUECAT_SIGNATURE_HEADER, valid_sig], ["X-Tenant", "hmac"]],
            "body": body_ok,
        },
        {
            "path": "/per-tenant",
            "headers": [[REVENUECAT_SIGNATURE_HEADER, valid_sig], ["X-Tenant", "both"]],
            "body": body_ok,
        },
        {"path": "/custom-msg", "headers": [], "body": body_ok},
    ]

    client = TestClient(app, raise_server_exceptions=False)
    recorded: list[dict[str, Any]] = []
    with mock.patch.object(rc_webhooks, "time", types.SimpleNamespace(time=lambda: NOW)):
        for spec in specs:
            resp = client.post(
                spec["path"],
                content=spec["body"].encode(),
                headers=[(k.encode("latin-1"), v.encode()) for k, v in spec["headers"]],
            )
            recorded.append(
                {
                    **spec,
                    "status": resp.status_code,
                    "content_type": resp.headers.get("content-type"),
                    "response": resp.text,
                }
            )
    return {"constructor_error": constructor_error, "requests": recorded}


async def _run_router_scenarios() -> list[dict[str, Any]]:
    """Run ``make_revenuecat_webhook_router`` scenarios against SQLite.

    Returns:
        list[dict[str, Any]]: Recorded responses, inbox rows, and callback counts.
    """
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory() as tmp_dir:
        db = AsyncDatabaseManager(f"sqlite+aiosqlite:///{Path(tmp_dir) / 'rc.db'}")
        await db.connect()
        await db.create_tables()
        try:
            inbox: WebhookInbox[_RevenueCatInbox] = WebhookInbox(db, model=_RevenueCatInbox)
            recorded_ids: list[UUID] = []

            async def on_recorded(event_id: UUID) -> None:
                recorded_ids.append(event_id)

            async def broken_hook(event_id: UUID) -> None:
                raise RuntimeError("broker down")

            app = FastAPI()
            register_exception_handlers(app)
            app.include_router(
                make_revenuecat_webhook_router(inbox=inbox, secret=SECRET, on_recorded=on_recorded)
            )
            app.include_router(
                make_revenuecat_webhook_router(
                    inbox=inbox,
                    secret="",
                    signing_secret=SIGNING,
                    path="/webhooks/revenuecat-hmac",
                )
            )
            app.include_router(
                make_revenuecat_webhook_router(
                    inbox=inbox,
                    secret=SECRET,
                    on_recorded=broken_hook,
                    path="/webhooks/revenuecat-broken",
                )
            )

            body_first = _minimal_body("evt-1").decode()
            body_pii = _minimal_body(
                "evt-pii",
                app_user_id="user-1",
                entitlement_ids=None,
                subscriber_attributes={"$email": {"updated_at_ms": 1, "value": "person@example.com"}},
                some_future_field="kept",
            ).decode()
            body_hmac = _minimal_body("evt-hmac").decode()
            sig_hmac = sign_payload(body_hmac.encode(), SIGNING, timestamp=int(NOW))
            body_broken = _minimal_body("evt-broken").decode()
            body_documented = json.dumps(DOCUMENTED_INITIAL_PURCHASE)

            steps: list[dict[str, Any]] = [
                {"name": "first_delivery", "path": "/webhooks/revenuecat", "headers": [["Authorization", SECRET]], "body": body_first},
                {"name": "duplicate_delivery", "path": "/webhooks/revenuecat", "headers": [["Authorization", SECRET]], "body": body_first},
                {"name": "unauthenticated", "path": "/webhooks/revenuecat", "headers": [["Authorization", "wrong"]], "body": body_first},
                {"name": "invalid_body", "path": "/webhooks/revenuecat", "headers": [["Authorization", SECRET]], "body": "not json"},
                {"name": "redacts_pii_and_keeps_extra", "path": "/webhooks/revenuecat", "headers": [["Authorization", SECRET]], "body": body_pii},
                {"name": "hmac_only_router", "path": "/webhooks/revenuecat-hmac", "headers": [[REVENUECAT_SIGNATURE_HEADER, sig_hmac]], "body": body_hmac},
                {"name": "failing_on_recorded", "path": "/webhooks/revenuecat-broken", "headers": [["Authorization", SECRET]], "body": body_broken},
                {"name": "documented_sample", "path": "/webhooks/revenuecat", "headers": [["Authorization", SECRET]], "body": body_documented},
            ]

            client = TestClient(app, raise_server_exceptions=False)
            with mock.patch.object(rc_webhooks, "time", types.SimpleNamespace(time=lambda: NOW)):
                for step in steps:
                    resp = client.post(
                        step["path"],
                        content=step["body"].encode(),
                        headers=[(k.encode("latin-1"), v.encode()) for k, v in step["headers"]],
                    )
                    async with db.get_session_context() as session:
                        rows = list((await session.execute(select(_RevenueCatInbox).order_by(_RevenueCatInbox.created_at))).scalars())
                    results.append(
                        {
                            **step,
                            "status": resp.status_code,
                            "response": resp.text,
                            "on_recorded_calls": len(recorded_ids),
                            "rows": [
                                {
                                    "provider": row.provider,
                                    "external_id": row.external_id,
                                    "event_type": row.event_type,
                                    "payload": row.payload,
                                }
                                for row in rows
                            ],
                        }
                    )
        finally:
            await db.drop_tables()
            await db.disconnect()
    return results


async def _run_client_scenarios() -> dict[str, Any]:
    """Record ``RevenueCatClient.get_subscriber`` against ``FakeHttp``.

    Returns:
        dict[str, Any]: Success, URL encoding, status error, and invalid-id cases.
    """
    script: dict[str, list[dict[str, Any]]] = {
        "/v1/subscribers/user-1456": [
            {
                "status": 200,
                "headers": [["content-type", "application/json"]],
                "body": json.dumps(DOCUMENTED_CUSTOMER_INFO),
            }
        ],
        "/v1/subscribers/%24RCAnonymousID%3A87c6049c%2Fx": [
            {
                "status": 201,
                "headers": [["content-type", "application/json"]],
                "body": json.dumps(DOCUMENTED_CUSTOMER_INFO),
            }
        ],
        "/v1/subscribers/user-unauth": [
            {
                "status": 401,
                "headers": [["content-type", "application/json"]],
                "body": json.dumps({"code": 7225, "message": "Invalid API key."}),
            }
        ],
    }
    server = FakeHttp(script)
    port = await server.start()
    base = f"http://127.0.0.1:{port}/v1"
    try:
        http = revenuecat_http_client("sk_test", base_url=base)
        client = RevenueCatClient(http)
        info_200 = await client.get_subscriber("user-1456")
        info_201 = await client.get_subscriber("$RCAnonymousID:87c6049c/x")

        status_401: int | None = None
        try:
            await client.get_subscriber("user-unauth")
        except Exception as exc:
            status_401 = getattr(getattr(exc, "response", None), "status_code", None)

        invalid_ids: list[dict[str, str]] = []
        for bad_id in ("", ".", ".."):
            try:
                await client.get_subscriber(bad_id)
            except ValueError as exc:
                invalid_ids.append({"app_user_id": bad_id, "error": str(exc)})
        await http.aclose()
    finally:
        await server.stop()

    return {
        "documented_response": DOCUMENTED_CUSTOMER_INFO,
        "info_200_dump": info_200.model_dump(mode="json"),
        "info_200_attributes": info_200.subscriber.subscriber_attributes,
        "info_201_dump": info_201.model_dump(mode="json"),
        "status_401": status_401,
        "invalid_ids": invalid_ids,
        "requests": dict(sorted(server.requests.items())),
    }


def record_revenuecat() -> dict[str, Any]:
    """Record every table of the RevenueCat contract fixture.

    Returns:
        dict[str, Any]: The complete fixture document.
    """
    return {
        "now": NOW,
        "secret": SECRET,
        "signing_secret": SIGNING,
        "enums": record_enums(),
        "verify_authorization": record_verify_authorization(),
        "parse_signature_header": record_parse_signature_header(),
        "signatures": record_signatures(),
        "parse_webhook": record_parse_webhook(),
        "normalize": record_normalize(),
        "dependency_requests": record_dependency_requests(),
        "router_scenarios": asyncio.run(_run_router_scenarios()),
        "client_scenarios": asyncio.run(_run_client_scenarios()),
    }
