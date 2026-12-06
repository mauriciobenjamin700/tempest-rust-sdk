"""The router and service steps of ``scripts/python_webpush_fixtures.py``.

A step is an HTTP ``request`` (``app`` ``"main"``: the default router with a
dynamic VAPID key; ``"other"``: prefix ``/other``, no ``User-Agent`` stored,
``transfer_ownership``) or a service ``call``; ``replies`` scripts the push
server first. ``X-User`` names the caller (see :data:`USERS`); the
``current_user_id`` dependency answers ``401`` without it. Every request
sends an explicit ``User-Agent`` so both HTTP clients send the same headers.
"""

from typing import Any

from python_push_support import AUTH, P256DH

USERS: dict[str, str] = {
    "ana": "11111111-1111-4111-8111-111111111111",
    "bia": "22222222-2222-4222-8222-222222222222",
    "caio": "33333333-3333-4333-8333-333333333333",
}
"""The callers, by ``X-User`` value."""


def _sub(endpoint: str, auth: str = AUTH, **extra: Any) -> dict[str, Any]:
    """A subscription body.

    Args:
        endpoint (str): The endpoint.
        auth (str): The auth secret.
        **extra (Any): More body fields.

    Returns:
        dict[str, Any]: The body.
    """
    return {"endpoint": endpoint, "keys": {"p256dh": P256DH, "auth": auth}, **extra}


def _post(path: str, user: str | None, body: Any, agent: str = "UA-1", app: str = "main") -> dict[str, Any]:
    """A ``POST`` step.

    Args:
        path (str): The path.
        user (str | None): The ``X-User`` header, or none.
        body (Any): The JSON body.
        agent (str): The ``User-Agent``.
        app (str): Which app.

    Returns:
        dict[str, Any]: The step.
    """
    headers: dict[str, str] = {"user-agent": agent}
    if user is not None:
        headers["x-user"] = user
    return {"request": {"app": app, "method": "POST", "path": path, "headers": headers, "json": body}}


SUBSCRIBE: str = "/api/push/subscribe"
UNSUBSCRIBE: str = "/api/push/unsubscribe"

SERVICE_STEPS: list[dict[str, Any]] = [
    {"request": {"method": "GET", "path": "/api/push/vapid-public-key", "headers": {"user-agent": "UA"}}},
    {"request": {"app": "other", "method": "GET", "path": "/other/vapid-public-key", "headers": {"user-agent": "UA"}}},
    _post(SUBSCRIBE, None, _sub("https://push.example.com/d/ana1")),
    _post(SUBSCRIBE, None, {"endpoint": "http://x"}),
    _post(SUBSCRIBE, "ana", _sub("https://push.example.com/d/ana1")),
    _post(SUBSCRIBE, "ana", _sub("https://push.example.com/d/ana1", auth="bmV3LWF1dGg", expirationTime=99), "UA-2"),
    _post(SUBSCRIBE, "bia", _sub("https://push.example.com/d/ana1", auth="c3RvbGVu"), "UA-B"),
    _post(SUBSCRIBE, "ana", _sub("https://internal.example.com/d/x")),
    _post(SUBSCRIBE, "ana", _sub("https://127.0.0.1/d/x")),
    _post(SUBSCRIBE, "ana", _sub("http://push.example.com/d/x")),
    _post(SUBSCRIBE, "ana", _sub("https://nowhere.example.com/d/ana-unresolved")),
    _post(SUBSCRIBE, "ana", {"endpoint": "https://push.example.com/d/x"}),
    {
        "request": {
            "method": "POST",
            "path": SUBSCRIBE,
            "headers": {"user-agent": "UA", "x-user": "ana", "content-type": "application/json"},
            "content": "{",
        }
    },
    _post(SUBSCRIBE, "ana", _sub("https://push.example.com/d/ana2", expiration_time=5), "  UA spaced  "),
    _post(SUBSCRIBE, "ana", _sub("https://push.example.com/d/ana3")),
    _post(SUBSCRIBE, "ana", _sub("https://push.example.com/d/ana4")),
    _post(SUBSCRIBE, "bia", _sub("https://push.example.com/d/bia1")),
    _post(SUBSCRIBE, "bia", _sub("https://push.example.com/d/bia2")),
    _post(SUBSCRIBE, "caio", _sub("https://push.example.com/d/caio1")),
    _post(UNSUBSCRIBE, "bia", _sub("https://push.example.com/d/ana1")),
    _post(UNSUBSCRIBE, None, _sub("https://push.example.com/d/ana1")),
    _post(
        "/other/subscribe",
        "bia",
        _sub("https://push.example.com/d/ana1", auth="dGFrZW4"),
        app="other",
    ),
    _post("/other/subscribe", "caio", _sub("https://push.example.com/d/caio2"), app="other"),
    {
        "replies": {"/d/ana3": [{"status": 410}], "/d/ana4": [{"status": 404}], "/d/ana2": [{"status": 500}]},
        "call": "notify_user",
        "args": {"user": "ana", "payload": {"schema": {"title": "Hi", "url": "/inbox"}}},
    },
    {
        "call": "notify_user",
        "args": {
            "user": "ana",
            "payload": {"json": {"k": "v"}},
            "ttl_seconds": 0,
            "exclude_endpoints": ["https://push.example.com/d/ana2"],
        },
    },
    {"call": "notify_user", "args": {"user": "ana", "payload": {"text": "x"}, "exclude_endpoints": [
        "https://push.example.com/d/ana2", "https://nowhere.example.com/d/ana-unresolved"]}},
    {"call": "notify_user", "args": {"user": "caio", "payload": {"text": "nothing"}, "exclude_endpoints": []}},
    {
        "replies": {"/d/bia2": [{"status": 410}], "/d/caio1": [{"status": 404}]},
        "call": "notify_all",
        "args": {
            "payload": {"text": "broadcast"},
            "page_size": 2,
            "max_concurrency": 1,
            "exclude_endpoints": ["https://push.example.com/d/caio2"],
        },
    },
    {"call": "notify_all", "args": {"payload": {"schema": {"title": "again"}}, "max_concurrency": None}},
    {"call": "list_all"},
    {"call": "list_for_user", "args": {"user": "bia"}},
    {"call": "prune", "args": {"endpoints": ["https://push.example.com/d/caio2", "https://push.example.com/none"]}},
    _post(UNSUBSCRIBE, "ana", {"endpoint": "https://push.example.com/d/ana2", "keys": {"p256dh": "x", "auth": "y"}}),
    _post(UNSUBSCRIBE, "ana", _sub("https://push.example.com/d/unknown")),
    _post(UNSUBSCRIBE, "ana", {"endpoint": "ftp://x"}),
    {"call": "list_all"},
]
"""Every step, in order."""
