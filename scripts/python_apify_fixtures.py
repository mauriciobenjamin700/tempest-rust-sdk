"""Record the Python Apify integration for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/apify.json``. Sections:

- ``constants``: the public constants and the defaults of the arguments.
- ``exceptions``: ``ApifyRequestException`` envelopes and translations.
- ``actors``: what ``normalize_actor_id`` keeps or refuses.
- ``factory``: the ``ValueError`` of ``apify_http_client``.
- ``usernames``: what ``extract_instagram_username`` and
  ``instagram_profile_url`` answer; ``raises`` when Python itself fails.
- ``lookalikes``: hosts that only end in ``instagram.com``, which Python
  reads as Instagram inside a text.
- ``calls``: every call of the client and of the scraper against a scripted
  transport, with the requests it sent and what it answered.

No request leaves the process: the HTTP client runs on a ``MockTransport``.
"""

import asyncio
import inspect
import json
from typing import Any

import httpx

from tempest_fastapi_sdk.exceptions import ApifyRequestException, default_message_catalog
from tempest_fastapi_sdk.integrations.scraping.apify import (
    APIFY_BASE_URL,
    DEFAULT_INSTAGRAM_POST_ACTOR_ID,
    DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID,
    INSTAGRAM_RESERVED_PATHS,
    ApifyClient,
    InstagramApifyScraper,
    apify_http_client,
    extract_instagram_username,
    instagram_profile_url,
    normalize_actor_id,
)
from tempest_fastapi_sdk.utils.retry import RetryPolicy

TOKEN: str = "contract-token"
SERVER: str = "http://apify.local"

ACTORS: list[str] = [
    "aYG0l9s7dbB7j3gbS", "apify~instagram-scraper", "apify/instagram-scraper", "a.b_c-d/E.f", "0",
    "", " ", "a b", " a", "a\n", "a/b/c", "a~b~c", "a/b~c", "a~b/c", "/a", "a/", "~", "/", "..", "a..b", "../users/me", ".a",
    "-a", "_a", "a?x=1", "a#b", "a%2Fb", "café", "it's", "a\u00a0b",
]

FACTORY: list[dict[str, Any]] = [
    {"api_token": ""}, {"api_token": " \t\n"}, {"api_token": "t", "base_url": ""}, {"api_token": "t", "base_url": " / "},
    {"api_token": "t", "timeout": 0.0}, {"api_token": "t", "timeout": -5.0}, {"api_token": "", "base_url": "", "timeout": 0.0},
]

USERNAMES: list[str] = [
    "loja", "@Loja", "@@loja", "  @Loja.Um_2  ", "a", "_", "a" * 30, "a" * 31, ".a", "a.", "a..b", "a.b", "a-b", "é", "\u212a1",
    "", "   ", "@", "a@b.com", "p", "@Explore", "your_activity", "a/b", "a?b", "a#b",
    "https://www.instagram.com/Loja/", "http://instagram.com/loja?hl=pt#x", "https://instagr.am/loja", "HTTPS://WWW.INSTAGRAM.COM/LOJA",
    "ftp://instagram.com/loja", "instagram.com/loja", "www.instagram.com/@loja", "m.instagram.com/loja/reels", "www.instagr.am/loja",
    "br.instagram.com/loja", "https://br.instagram.com/loja", "https://instagram.com:443/loja", "https://user:pw@instagram.com/loja",
    "https://instagram.com@evil.com/loja", "https://instagram.com", "https://instagram.com/", "https://instagram.com//loja", "https://instagram.com?loja",
    "https://notinstagram.com/loja", "https://instagram.com.evil.com/loja", "https://example.com/loja",
    "https://instagram.com/p/Cx1", "https://instagram.com/stories/loja/1", "https://instagram.com/reel/Cx1", "https://instagram.com/lo%20ja",
    "https://instagram.com/loja;v=1", "https://instagram.com/loja;v=1/x", "abc://instagram.com/loja;v=1", "abc://instagram.com/loja",
    "://instagram.com/loja", "1x://instagram.com/loja", "//instagram.com/loja/://", "x:y://instagram.com/loja", "https:///instagram.com/loja",
    "\x01https://instagram.com/loja", "https://[::1]/loja", "https://[::1/loja", "https://instagram.com]/loja",
    "siga https://www.instagram.com/loja/ hoje", "siga (instagram.com/Loja).", "perfil: instagram.com/loja, ou ligue", "veja instagram.com/loja!!! ja",
    "https://instagram.com/p/Cx1 e instagram.com/loja", "https://instagram.com/p/Cx1 e nada mais", "me chama @loja la", "dois nomes",
    "a <a href='https://instagram.com/loja'>x</a>", "a WWW.INSTAGRAM.COM/LOJA b", "a br.instagram.com/loja b", "a http://x.y.instagr.am/loja b",
    "a instagram.com.evil.com/loja b", "a https://evil.com/loja b", "a xhttps://instagram.com/loja b", "a b\x1cinstagram.com/loja\x1cx",
]

LOOKALIKES: list[str] = [
    "a https://notinstagram.com/loja b", "a fakeinstagram.com/loja b", "a my-instagram.com/loja b", "a my_instagram.com/loja b", "a 1instagr.am/loja b",
]

POST: dict[str, Any] = {
    "id": "3456789012345678901", "shortCode": "CxYz1", "caption": " P\u00e3o quente ", "displayUrl": "https://cdn.example.com/1.jpg",
    "timestamp": "2026-05-10T16:00:00.000Z", "url": "https://www.instagram.com/p/CxYz1/", "likesCount": 90, "commentsCount": 8,
}


def _times(*values: Any) -> list[dict[str, Any]]:
    """Build one post per timestamp.

    Args:
        *values (Any): The timestamps.

    Returns:
        list[dict[str, Any]]: The dataset items.
    """
    return [{"id": str(index), "timestamp": value} for index, value in enumerate(values)]


ITEMS: list[dict[str, Any]] = [
    POST,
    {"id": 12, "shortcode": "abc", "takenAtTimestamp": 1770000000, "likes_count": -1, "comments_count": 3.0},
    {"id": True, "postId": " p1 ", "images": [1, " ", " https://cdn.example.com/2.jpg "], "posted_at": "2026-05-10"},
    {"id": 0, "post_url": "u", "video_url": "v", "media_url": "m", "caption": 3, "likesCount": True, "likes_count": 4},
    {"id": 1.5, "shortCode": "only", "caption": "", "likesCount": "9", "likes_count": 1.5, "commentsCount": None, "comments_count": 0},
    {"id": 2.0, "post_id": "p2", "likesCount": -1, "likes_count": 7, "images": "x", "url": " "},
    {"id": "", "error": "no_items"}, {}, {"error": "not_found", "errorDescription": "x"},
    {"id": "t", "timestamp": None, "postedAt": "bad", "posted_at": "2026-05-10"},
    *_times(
        "2026-05-10T16:00:00", "2026-05-10T16:00:00-03:00", "2026-05-10 16:00", "2026-05-10T16:00:00.123456+05:30", " 2026-05-10T16:00:00Z ",
        "", "1770000000", "2026-13-01", "ontem", True, [1], 0, -1, 1770000000.1234565, 0.5, 1770000000000, 1e300, 253402300799,
        253402300800, -62135596800, -62135596801,
    ),
]

PROFILES: list[list[Any]] = [
    [{"username": "Loja", "private": False, "followersCount": 2400, "postsCount": 55}],
    [{"username": "@LOJA", "isPrivate": True, "followers_count": 1, "posts_count": 0}],
    [{"private": None, "isPrivate": None, "is_private": True}], [{"private": "yes", "isPrivate": True}],
    [{"error": "not_found"}], [{"error": " not_found ", "errorDescription": "Gone", "errors": ["Gone", 3, " ", "Other", "not_found"]}],
    [{"error": "partial", "id": "1"}], [{"error": "partial", "id": None}], [{"exists": False, "followersCount": 3}], [{"exists": True, "error": "x"}],
    [{"exists": "no"}], [{}], [], [{"username": " "}, {"username": "second"}], [{"followersCount": -1, "postsCount": 1.0, "errors": "x"}],
]


def _items(value: Any) -> dict[str, Any]:
    """Build a ``200`` reply.

    Args:
        value (Any): The JSON body.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": 200, "body": json.dumps(value, ensure_ascii=False)}


ERRORS: list[tuple[int, str]] = [
    (400, '{"error": {"type": "invalid-input", "message": " Bad \u00e7 "}}'), (401, '{"error": {"type": "user-or-token-not-found"}}'),
    (404, '{"error": {"message": "Not found"}}'), (402, '{"error": " plain "}'), (403, '{"error": {"type": 3, "message": " "}}'),
    (403, '{"error": 3}'), (403, "[1]"), (404, "<html>nope</html>\n"), (404, ""), (404, "  "), (418, "\u00e9" * 400),
    (418, json.dumps({"error": {"type": "t", "message": "m" * 400}})), (302, ""),
]

RUN: dict[str, Any] = {"call": "run", "actor_id": "apify/x", "input": {"b": 1, "a": ["\u00e7", None, 1.0], "c": {"d": True}}}
POSTS: dict[str, Any] = {"call": "posts", "username": "@Loja"}

CALLS: list[dict[str, Any]] = [
    {**RUN, "replies": [_items([{"z": 1, "a": {"b": [1.5]}}, {}])]},
    {**RUN, "timeout": 5.0, "input": {}, "replies": [_items([])]},
    {**RUN, "timeout": 0.0}, {**RUN, "timeout": -1.0}, {**RUN, "actor_id": "../x", "timeout": 0.0},
    *[{**RUN, "replies": [{"status": status, "body": body}]} for status, body in ERRORS],
    *[{**RUN, "replies": [{"status": 200, "body": body}]} for body in ("", "{", "{}", "null", "3", "[1]", '[{"a": 1}, null]', "[[]]")],
    {**RUN, "replies": [{"status": 201, "body": "[]"}]},
    {**RUN, "replies": [{"status": 429}, {"status": 503}, _items([])]}, {**RUN, "replies": [{"status": 500, "body": "down"}] * 3},
    {**RUN, "replies": [{"drop": True}], "max_attempts": 1},
    {**POSTS, "replies": [_items(ITEMS)], "max_posts": 100}, {**POSTS, "replies": [_items(ITEMS)]},
    {**POSTS, "replies": [_items([{"error": "x"}, POST, POST])], "max_posts": 1}, {**POSTS, "replies": [_items([])]},
    {**POSTS, "max_posts": 0}, {**POSTS, "max_posts": 0, "username": "p"}, {**POSTS, "username": "a b"}, {**POSTS, "replies": [{"status": 401}]},
    *[{"call": "profile", "username": "https://instagram.com/Loja/", "replies": [_items(items)]} for items in PROFILES],
    {"call": "profile", "username": "it's"}, {"call": "profile", "username": "loja", "replies": [{"status": 200, "body": "{}"}]},
]


def _failure(error: Exception) -> dict[str, Any]:
    """Describe what a call raised.

    Args:
        error (Exception): The exception.

    Returns:
        dict[str, Any]: The envelope of the SDK exception, or the message of
        the ``ValueError``.
    """
    if isinstance(error, ApifyRequestException):
        return {"exception": {"status": error.status_code, "code": error.code, "detail": error.detail, "details": error.details}}
    return {"error": str(error)}


async def _call(case: dict[str, Any]) -> dict[str, Any]:
    """Run one call against its scripted replies.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the requests and the answer or the error.
    """
    sent: list[Any] = []
    replies: list[dict[str, Any]] = list(case.get("replies", []))

    def answer(request: httpx.Request) -> httpx.Response:
        """Record a request and answer the next reply.

        Args:
            request (httpx.Request): What the client sent.

        Returns:
            httpx.Response: The scripted reply.

        Raises:
            httpx.RemoteProtocolError: When the reply drops the connection.
        """
        headers: list[str | None] = [request.headers.get(name) for name in ("authorization", "accept", "content-type")]
        sent.append([request.method, request.url.raw_path.decode(), headers, request.content.decode()])
        reply: dict[str, Any] = replies.pop(0)
        if reply.get("drop"):
            raise httpx.RemoteProtocolError("Server disconnected without sending a response.")
        return httpx.Response(reply["status"], content=reply.get("body", "").encode())

    http = apify_http_client(
        f" {TOKEN} ", base_url=f" {SERVER}/v2/ ", transport=httpx.MockTransport(answer),
        retry_policy=RetryPolicy(max_attempts=case.get("max_attempts", 3), backoff_initial_seconds=0.0, retry_on_read_timeout=False),
    )
    result: dict[str, Any] = {}
    async with ApifyClient(http) as client:
        scraper: InstagramApifyScraper = InstagramApifyScraper(client)
        kwargs: dict[str, Any] = {name: case[name] for name in ("timeout", "max_posts") if name in case}
        try:
            if case["call"] == "run":
                result["ok"] = await client.run_actor_sync_items(case["actor_id"], case["input"], **kwargs)
            elif case["call"] == "posts":
                result["ok"] = [post.model_dump(mode="json") for post in await scraper.scrape_profile_posts(case["username"], **kwargs)]
            else:
                result["ok"] = (await scraper.validate_profile(case["username"])).model_dump(mode="json")
        except (ApifyRequestException, ValueError) as error:
            result.update(_failure(error))
    return {**case, "sent": sent, **result}


def _attempt(function: Any, *args: Any, **kwargs: Any) -> dict[str, Any]:
    """Call a pure function.

    Args:
        function (Any): What to call.
        *args (Any): Its arguments.
        **kwargs (Any): Its keyword arguments.

    Returns:
        dict[str, Any]: ``{"ok": ...}`` or ``{"error": message}``.
    """
    try:
        return {"ok": function(*args, **kwargs)}
    except ValueError as error:
        return {"error": str(error)}


def _exceptions() -> dict[str, Any]:
    """Dump ``ApifyRequestException`` in its shapes.

    Returns:
        dict[str, Any]: The class constants, the instances and the
        translations.
    """
    shapes: list[dict[str, Any]] = [
        {}, {"upstream_status": 401}, {"upstream_status": 500, "actor_id": "a~b", "detail": "d", "message": "M"}, {"detail": "ReadTimeout"},
    ]
    catalog = default_message_catalog()
    return {
        "example": ApifyRequestException.details_example,
        "shapes": [[shape, _failure(ApifyRequestException(**shape))["exception"]] for shape in shapes],
        "translations": {locale: catalog.resolve("APIFY_REQUEST_FAILED", locale, {}) for locale in ("pt-BR", "en-US")},
    }


async def _factory() -> dict[str, Any]:
    """Record the refusals and the default retry policy of the factory.

    Returns:
        dict[str, Any]: ``refused`` and ``policy``.
    """
    http = apify_http_client("t")
    policy: RetryPolicy = http.retry_policy
    await http.aclose()
    return {
        "refused": [[case, _attempt(apify_http_client, **case)["error"]] for case in FACTORY],
        "policy": {
            "max_attempts": policy.max_attempts, "retry_statuses": sorted(policy.retry_statuses),
            "retry_on_read_timeout": policy.retry_on_read_timeout,
        },
    }


def _username(text: str) -> dict[str, Any]:
    """Record both username helpers for one text.

    Args:
        text (str): The input.

    Returns:
        dict[str, Any]: The input, the username, and the URL or its error;
        ``raises`` when ``extract_instagram_username`` itself fails.
    """
    found: dict[str, Any] = _attempt(extract_instagram_username, text)
    if "error" in found:
        return {"text": text, "raises": found["error"]}
    return {"text": text, "username": found["ok"], "url": _attempt(instagram_profile_url, text)}


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    factory = inspect.signature(apify_http_client).parameters
    posts = inspect.signature(InstagramApifyScraper.scrape_profile_posts).parameters
    return {
        "constants": {
            "APIFY_BASE_URL": APIFY_BASE_URL,
            "DEFAULT_INSTAGRAM_POST_ACTOR_ID": DEFAULT_INSTAGRAM_POST_ACTOR_ID,
            "DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID": DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID,
            "INSTAGRAM_RESERVED_PATHS": sorted(INSTAGRAM_RESERVED_PATHS),
            "base_url": factory["base_url"].default,
            "timeout": factory["timeout"].default,
            "max_posts": posts["max_posts"].default,
        },
        "token": TOKEN,
        "exceptions": _exceptions(),
        "actors": [[actor, _attempt(normalize_actor_id, actor)] for actor in ACTORS],
        "factory": await _factory(),
        "usernames": [_username(text) for text in USERNAMES],
        "lookalikes": [_username(text) for text in LOOKALIKES],
        "calls": [await _call(case) for case in CALLS],
    }


def record_apify() -> dict[str, Any]:
    """Record the Apify integration on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())


if __name__ == "__main__":
    print(json.dumps(record_apify(), ensure_ascii=False, indent=2))
