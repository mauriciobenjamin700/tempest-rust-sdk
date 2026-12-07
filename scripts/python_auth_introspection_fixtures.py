"""Record the Python SDK's ``IntrospectionAuth`` for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_introspection.json``.

One FastAPI app mounts three authenticators (``INSTANCES``) under
``/<name>/claims`` (``Depends(auth.get_claims)``) and ``/<name>/user``
(``Depends(auth.get_user_id)``). They share one fake upstream, an
``httpx.MockTransport`` that answers each bearer from ``UPSTREAM``; the
userinfo URL is a callable that points at an unreachable host while a step
says ``"upstream": "down"``, where the transport raises
``httpx.ConnectError``. ``time.monotonic`` of the module is a counter
moved by a step's ``advance``, so the cache TTL is exact.

Each step records the response status and raw body, plus the upstream
calls the step made (path and ``Authorization``): a cache hit makes none.
"""

from __future__ import annotations

import asyncio
import types
from typing import Any
from unittest import mock
from uuid import UUID

import httpx
from fastapi import Depends, FastAPI

import tempest_fastapi_sdk.auth.introspection as introspection_module
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.auth.introspection import IntrospectionAuth

USER_ID: str = "12345678-1234-5678-1234-567812345678"
"""The subject most upstream answers carry."""

INSTANCES: list[dict[str, Any]] = [
    {
        "name": "bound",
        "cache_ttl_seconds": 30,
        "required_app": "app1",
        "audiences": ["svc", ""],
    },
    {
        "name": "open",
        "cache_ttl_seconds": 0,
        "subject_claim": "uid",
    },
    {
        "name": "roles",
        "cache_ttl_seconds": 10,
        "required_app": "admin",
        "app_claim": "roles",
        "audiences": ["svc"],
    },
]
"""The keyword arguments of each ``IntrospectionAuth``, keyed by route."""

UPSTREAM: dict[str, dict[str, Any]] = {
    "good": {"status": 200, "json": {"sub": USER_ID, "aud": "svc", "access_apps": ["app1", "app2"], "uid": USER_ID}},
    "azp": {"status": 200, "json": {"sub": USER_ID, "azp": "svc", "access_apps": ["app1"]}},
    "client-id-list": {"status": 200, "json": {"sub": USER_ID, "aud": ["other", "svc"], "access_apps": ["app1"]}},
    "client-id": {"status": 200, "json": {"sub": USER_ID, "client_id": "svc", "access_apps": ["app1"]}},
    "other-aud": {"status": 200, "json": {"sub": USER_ID, "aud": "other", "azp": 7, "access_apps": ["app1"]}},
    "no-aud": {"status": 200, "json": {"sub": USER_ID, "access_apps": ["app1"]}},
    "no-app": {"status": 200, "json": {"sub": USER_ID, "aud": "svc", "access_apps": ["app2"]}},
    "null-app": {"status": 200, "json": {"sub": USER_ID, "aud": "svc", "access_apps": None}},
    "dict-app": {"status": 200, "json": {"sub": USER_ID, "aud": "svc", "access_apps": {"app1": True}}},
    "number-app": {"status": 200, "json": {"sub": USER_ID, "aud": "svc", "access_apps": 3}},
    "roles-admin": {"status": 200, "json": {"sub": USER_ID, "aud": "svc", "roles": ["admin"]}},
    "bad-sub": {"status": 200, "json": {"sub": "not-a-uuid", "aud": "svc", "access_apps": ["app1"], "uid": 5}},
    "no-sub": {"status": 200, "json": {"aud": "svc", "access_apps": ["app1"]}},
    "braced-sub": {
        "status": 200,
        "json": {"sub": "{12345678123456781234567812345678}", "aud": "svc", "access_apps": ["app1"], "uid": "urn:uuid:" + USER_ID},
    },
    "revoked": {"status": 401, "json": {"error": "invalid_token"}},
    "forbidden": {"status": 403, "json": {"error": "nope"}},
    "teapot": {"status": 418, "json": {"error": "teapot"}},
    "boom": {"status": 500, "json": {"error": "boom"}},
    "list": {"status": 200, "json": ["sub"]},
    "not-json": {"status": 200, "text": "<html>nope</html>"},
}
"""What the fake upstream answers to each bearer."""

UPSTREAM_PATH: str = "/userinfo"
"""Path of the userinfo endpoint; the host differs between the SDKs."""


def _get(path: str, token: str | None = None, **extra: Any) -> dict[str, Any]:
    """A step: ``GET path`` with an optional bearer.

    Args:
        path (str): The request path.
        token (str | None): The bearer, or ``None`` for no header.
        **extra (Any): ``advance``, ``upstream`` or ``authorization`` (a raw
            header that replaces the bearer).

    Returns:
        dict[str, Any]: The step.
    """
    step: dict[str, Any] = {"path": path}
    if token is not None:
        step["authorization"] = f"Bearer {token}"
    step.update(extra)
    return step


STEPS: list[dict[str, Any]] = [
    _get("/bound/claims"),
    _get("/bound/claims", authorization="Basic abc"),
    _get("/bound/claims", authorization="Bearer    "),
    _get("/bound/claims", "good"),
    _get("/bound/claims", "good"),
    _get("/bound/user", "good"),
    _get("/bound/claims", "good", advance=29.5),
    _get("/bound/claims", "good", advance=0.5),
    _get("/bound/claims", "azp"),
    _get("/bound/claims", "client-id-list"),
    _get("/bound/claims", "client-id"),
    _get("/bound/claims", "other-aud"),
    _get("/bound/claims", "other-aud"),
    _get("/bound/claims", "no-aud"),
    _get("/bound/claims", "no-app"),
    _get("/bound/claims", "null-app"),
    _get("/bound/claims", "dict-app"),
    _get("/bound/claims", "number-app"),
    _get("/bound/user", "bad-sub"),
    _get("/bound/user", "no-sub"),
    _get("/bound/user", "braced-sub"),
    _get("/bound/claims", "revoked"),
    _get("/bound/claims", "forbidden"),
    _get("/bound/claims", "teapot"),
    _get("/bound/claims", "boom"),
    _get("/bound/claims", "list"),
    _get("/bound/claims", "not-json"),
    _get("/bound/claims", "azp", upstream="down"),
    _get("/bound/claims", "good", upstream="down", advance=1),
    _get("/bound/claims", "fresh", upstream="down"),
    _get("/open/claims", "good"),
    _get("/open/claims", "good"),
    _get("/open/claims", "other-aud"),
    _get("/open/user", "good"),
    _get("/open/user", "bad-sub"),
    _get("/open/user", "braced-sub"),
    _get("/open/claims", "number-app"),
    _get("/roles/claims", "roles-admin"),
    _get("/roles/claims", "good"),
    _get("/roles/user", "roles-admin", advance=9),
    _get("/roles/user", "roles-admin", advance=1),
    _get("/open/claims", "revoked", authorization="bearer   revoked  "),
]
"""The requests, in order, against one app (the caches carry over)."""


async def _record() -> dict[str, Any]:
    """Replay :data:`STEPS` and record every answer.

    Returns:
        dict[str, Any]: The instances, the upstream table and the steps.
    """
    now: list[float] = [1000.0]
    upstream: dict[str, str] = {"state": "up"}
    calls: list[dict[str, Any]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.host == "down.invalid":
            raise httpx.ConnectError("unreachable", request=request)
        authorization: str = request.headers.get("authorization", "")
        calls.append({"path": request.url.path, "authorization": authorization})
        answer: dict[str, Any] = UPSTREAM.get(authorization.removeprefix("Bearer "), {"status": 401, "json": {}})
        if "text" in answer:
            return httpx.Response(answer["status"], text=answer["text"])
        return httpx.Response(answer["status"], json=answer["json"])

    def userinfo_url() -> str:
        host: str = "down.invalid" if upstream["state"] == "down" else "idp.test"
        return f"http://{host}{UPSTREAM_PATH}"

    app = FastAPI()
    register_exception_handlers(app)
    http_client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    patch = mock.patch.object(introspection_module, "time", types.SimpleNamespace(monotonic=lambda: now[0]))
    patch.start()
    try:
        for instance in INSTANCES:
            options: dict[str, Any] = {key: value for key, value in instance.items() if key != "name"}
            auth = IntrospectionAuth(userinfo_url=userinfo_url, http_client=http_client, **options)
            _mount(app, instance["name"], auth)
        steps: list[dict[str, Any]] = []
        transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in STEPS:
                now[0] += step.get("advance", 0)
                upstream["state"] = step.get("upstream", "up")
                calls.clear()
                headers: dict[str, str] = {}
                if "authorization" in step:
                    headers["authorization"] = step["authorization"]
                response = await client.get(step["path"], headers=headers)
                steps.append(
                    {
                        **step,
                        "status": response.status_code,
                        "body": response.text,
                        "upstream_calls": list(calls),
                    }
                )
    finally:
        patch.stop()
        await http_client.aclose()
    return {"instances": INSTANCES, "upstream_path": UPSTREAM_PATH, "upstream": UPSTREAM, "steps": steps}


def _mount(app: FastAPI, name: str, auth: IntrospectionAuth) -> None:
    """Mount ``/<name>/claims`` and ``/<name>/user`` for ``auth``.

    Args:
        app (FastAPI): The application.
        name (str): The route prefix.
        auth (IntrospectionAuth): The authenticator.
    """

    @app.get(f"/{name}/claims")
    async def claims(claims: dict[str, Any] = Depends(auth.get_claims)) -> dict[str, Any]:
        return claims

    @app.get(f"/{name}/user")
    async def user(user_id: UUID = Depends(auth.get_user_id)) -> dict[str, str]:
        return {"user_id": str(user_id)}


def record_auth_introspection() -> dict[str, Any]:
    """Record the introspection fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
