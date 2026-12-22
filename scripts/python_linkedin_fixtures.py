"""Record the Python LinkedIn integration for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/linkedin.json``. Sections:

- ``constants``: the public constants and the defaults of the arguments.
- ``exceptions``: the envelopes and translations of the four exceptions.
- ``versions``: what ``validate_linkedin_api_version`` keeps or refuses.
- ``factory`` / ``oauth_factory``: the ``ValueError`` of both constructors.
- ``authorization``: the consent URLs.
- ``schemas``: what each schema accepts, and the payloads it builds.
- ``calls``: every call against a scripted transport, with the requests it
  sent and what it answered. ``redirect`` marks the calls where Python takes
  a ``3xx`` as a success.

No request leaves the process: the HTTP clients run on a ``MockTransport``.
"""

import asyncio
import inspect
import json
from typing import Any

import httpx
from pydantic import ValidationError

from tempest_fastapi_sdk.exceptions import AppException, default_message_catalog
from tempest_fastapi_sdk.integrations.social import linkedin
from tempest_fastapi_sdk.integrations.social.linkedin import (
    LinkedInApiException,
    LinkedInArticleContentSchema,
    LinkedInClient,
    LinkedInFeedDistributionEnum,
    LinkedInForbiddenException,
    LinkedInLifecycleStateEnum,
    LinkedInMediaUploadSchema,
    LinkedInOAuthClient,
    LinkedInPostCreateSchema,
    LinkedInPostResultSchema,
    LinkedInRateLimitException,
    LinkedInTokenSchema,
    LinkedInUnauthorizedException,
    LinkedInUserInfoSchema,
    LinkedInVisibilityEnum,
    linkedin_http_client,
    validate_linkedin_api_version,
)
from tempest_fastapi_sdk.utils.retry import RetryPolicy

SERVER: str = "http://linkedin.local"
TOKEN: str = "contract-token"
PERSON: str = "urn:li:person:abc123"
COMPANY: str = "urn:li:organization:42"
IMAGE: str = "urn:li:image:C4E1"
HEADERS: tuple[str, ...] = ("authorization", "accept", "content-type", "linkedin-version", "x-restli-protocol-version")

CONSTANTS: list[str] = [
    "LINKEDIN_API_VERSION", "LINKEDIN_AUTH_URL", "LINKEDIN_BASE_URL", "LINKEDIN_ORGANIZATION_SCOPES", "LINKEDIN_PERSONAL_SCOPES",
    "LINKEDIN_RESTLI_ID_HEADER", "LINKEDIN_RESTLI_PROTOCOL_HEADER", "LINKEDIN_RESTLI_PROTOCOL_VERSION", "LINKEDIN_TOKEN_URL",
    "LINKEDIN_USERINFO_PATH", "LINKEDIN_VERSION_HEADER",
]

EXCEPTIONS: dict[str, tuple[type[AppException], list[dict[str, Any]]]] = {
    "api": (LinkedInApiException, [
        {"upstream_status": None}, {"upstream_status": 500, "reason": "upstream_error"},
        {"upstream_status": 422, "reason": "X", "service_error_code": 7, "retry_after": 1.5, "message": "M"},
    ]),
    "unauthorized": (LinkedInUnauthorizedException, [{}, {"reason": ""}, {"reason": "X", "service_error_code": 7, "message": "M"}]),
    "forbidden": (LinkedInForbiddenException, [{}, {"reason": ""}, {"reason": "X", "service_error_code": 7, "message": "M"}]),
    "rate_limit": (LinkedInRateLimitException, [{}, {"retry_after": 60.0}, {"reason": "X", "service_error_code": 7, "retry_after": 0.0, "message": "M"}]),
}

VERSIONS: list[str] = ["202505", " 202512 ", "202501", "", "2025", "2025-05", "202500", "202513", "2025055", "20250a", "+20255"]

FACTORY: list[dict[str, Any]] = [
    {"access_token": ""}, {"access_token": " "}, {"access_token": "t", "api_version": "2025"}, {"access_token": "t", "api_version": "202513"},
    {"access_token": "t", "base_url": " / "}, {"access_token": "t", "timeout": 0.0}, {"access_token": "t", "timeout": -1.0},
    {"access_token": "", "api_version": "", "base_url": "", "timeout": 0.0}, {"access_token": "t", "base_url": "", "timeout": 0.0},
]

OAUTH_FACTORY: list[dict[str, Any]] = [
    {"auth_url": " "}, {"token_url": ""}, {"api_base_url": "/"}, {"timeout": 0.0}, {"auth_url": "", "token_url": "", "timeout": 0.0},
]

CALLBACK: str = "https://app.example.com/cb?x=1&y=\u00e7"

AUTHORIZATION: list[dict[str, Any]] = [
    {"redirect_uri": CALLBACK, "state": "s t+a/te"}, {"redirect_uri": f" {CALLBACK} ", "state": " s "},
    {"redirect_uri": CALLBACK, "state": "s", "scopes": list(linkedin.LINKEDIN_ORGANIZATION_SCOPES)},
    {"redirect_uri": CALLBACK, "state": "s", "scopes": [" openid ", "email", "openid"]},
    {"redirect_uri": CALLBACK, "state": "s", "scopes": []}, {"redirect_uri": CALLBACK, "state": "s", "scopes": ["openid", " "]},
    {"redirect_uri": " ", "state": "s"}, {"redirect_uri": CALLBACK, "state": " "}, {"redirect_uri": "", "state": "", "scopes": []},
    {"client_id": " ", "redirect_uri": "", "state": ""}, {"enabled": False, "redirect_uri": "", "state": ""},
    {"auth_url": " https://proxy.local/auth ", "redirect_uri": CALLBACK, "state": "s"},
]

_POST: dict[str, Any] = {"author_urn": PERSON, "commentary": " Ol\u00e1 "}

SCHEMAS: dict[str, tuple[Any, list[Any]]] = {
    "article": (LinkedInArticleContentSchema, [
        {"source": "https://example.com", "title": " T "}, {"source": "s", "title": "t", "description": "", "thumbnail": f" {IMAGE} "},
        {"source": " ", "title": ""}, {}, {"source": "s", "title": "t", "thumbnail": PERSON},
    ]),
    "media_upload": (LinkedInMediaUploadSchema, [
        {"uploadUrl": " https://up.local/1 ", "image": IMAGE, "uploadUrlExpiresAt": 1770000000000, "extra": 1}, {"uploadUrl": "u", "image": IMAGE},
        {"uploadUrl": "", "image": ""}, {"uploadUrl": "u", "image": "urn:li:share:1"}, {},
    ]),
    "post_create": (LinkedInPostCreateSchema, [
        _POST, {**_POST, "visibility": "CONNECTIONS", "distribution": "NONE", "lifecycle_state": "DRAFT"},
        {**_POST, "article": {"source": "s", "title": "t"}}, {**_POST, "article": {"source": "s", "title": "t", "description": "d", "thumbnail": IMAGE}},
        {**_POST, "media_urn": IMAGE}, {**_POST, "commentary": "", "media_urn": IMAGE, "alt_text": "a"}, {**_POST, "commentary": "", "article": {"source": "s", "title": "t"}},
        {**_POST, "commentary": " "}, {**_POST, "alt_text": "a"}, {**_POST, "media_urn": IMAGE, "article": {"source": "s", "title": "t"}, "alt_text": "a"},
        {**_POST, "media_urn": "x", "author_urn": "y", "visibility": "public"}, {},
    ]),
    "post_result": (LinkedInPostResultSchema, [
        {"post_urn": "p", "author_urn": "a", "visibility": "PUBLIC", "lifecycle_state": "DRAFT"}, {"post_urn": "", "author_urn": "", "visibility": "x"},
    ]),
    "token": (LinkedInTokenSchema, [
        {"access_token": " a ", "expires_in": 5184000}, {"access_token": "a", "expires_in": "60", "token_type": "bearer", "refresh_token": "r", "refresh_token_expires_in": 9, "scope": "openid,profile"},
        {"access_token": "", "expires_in": 1.5}, {},
    ]),
    "userinfo": (LinkedInUserInfoSchema, [
        {"sub": " abc "}, {"sub": "a", "name": "N", "given_name": "G", "family_name": "F", "email": "e@example.com", "email_verified": "true", "picture": "p", "locale": "pt-BR"},
        {"sub": "a", "locale": {"country": "BR", "language": " pt "}, "email_verified": True}, {"sub": ""}, {}, {"sub": "a", "locale": 3}, {"sub": "a", "locale": {"country": 1}},
    ]),
}

AUTHORS: list[str] = [
    f" {COMPANY} ", "urn:li:person:a:b", "", "abc", "urn:li:person:", "urn:li:person:a b", "urn:li:person:a/b", "urn:li:person:a?b", "urn:li:person:a#b",
    "urn:li:person:../x", "urn:li:member:1", "URN:li:person:1", "urn:li:share:1", "urn:li:person:a\x1cb", "it's",
]
POSTS: list[str] = [
    "urn:li:share:123", " urn:li:ugcPost:1 ", "urn:li:share:a%2Fb+\u00e7~(x)", "", "urn:li:1a:1", "urn:li:a-b:1", "urn:li:share:", "urn:li:share:..", "urn:li:share:1/2", "share:1",
]


def _reply(status: int = 200, body: Any = "", headers: list[list[str]] | None = None) -> dict[str, Any]:
    """Build a reply.

    Args:
        status (int): The status.
        body (Any): Text as it is, anything else as JSON.
        headers (list[list[str]] | None): Response headers.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": status, "body": body if isinstance(body, str) else json.dumps(body, ensure_ascii=False), "headers": headers or []}


CREATED: dict[str, Any] = _reply(201, "", [["x-restli-id", " urn:li:share:9 "]])
UPLOAD: dict[str, Any] = _reply(200, {"value": {"uploadUrl": "{server}/upload/1?sig=a%2Fb", "image": IMAGE}})
PUBLISH: dict[str, Any] = {"call": "publish", "author": PERSON, "commentary": " Ol\u00e1 (mundo) "}
SEND: dict[str, Any] = {"call": "upload", "owner": COMPANY, "data": "jpeg-bytes"}
DELETE: dict[str, Any] = {"call": "delete", "post": "urn:li:share:1"}
EXCHANGE: dict[str, Any] = {"call": "exchange", "code": " c/o de ", "redirect_uri": f" {CALLBACK} "}
USERINFO: dict[str, Any] = {"call": "userinfo", "token": " member-token "}

REFUSALS: list[dict[str, Any]] = [
    _reply(401, {"status": 401, "serviceErrorCode": 65600, "code": " INVALID_ACCESS_TOKEN ", "message": " Invalid token "}), _reply(401, "nope"),
    _reply(401, {"error": "invalid_client", "error_description": "Client authentication failed"}),
    _reply(403, {"serviceErrorCode": 100, "code": "ACCESS_DENIED", "message": "Not enough permissions"}), _reply(403, ""),
    _reply(400, {"error": "invalid_grant", "error_description": "code expired"}), _reply(400, {"code": "", "error": "e", "message": None, "error_description": "d"}),
    _reply(400, {"code": 5, "error": "e", "message": ["m"], "error_description": "d", "serviceErrorCode": True}), _reply(400, {"code": " ", "message": " "}),
    _reply(400, {"serviceErrorCode": "7"}), _reply(400, {"serviceErrorCode": -7}), _reply(400, "[1]"), _reply(422, "{"), _reply(404, "", [["retry-after", "5"]]),
]
LIMITED: list[str] = ["60", " 1.5 ", "0", "-1", "", "Wed, 21 Oct 2026 07:28:00 GMT", "1e2"]
ONCE: dict[str, Any] = {"max_attempts": 1}

CALLS: list[dict[str, Any]] = [
    {**PUBLISH, "replies": [CREATED]},
    {**PUBLISH, "author": COMPANY, "options": {"visibility": "CONNECTIONS", "distribution": "NONE", "lifecycle_state": "DRAFT"}, "replies": [CREATED]},
    {**PUBLISH, "options": {"article": {"source": "https://example.com/a", "title": " T ", "description": "D", "thumbnail": IMAGE}}, "replies": [CREATED]},
    {**PUBLISH, "commentary": "", "options": {"article": {"source": "s", "title": "t"}}, "replies": [CREATED]},
    {**PUBLISH, "options": {"media_urn": f" {IMAGE} "}, "replies": [CREATED]}, {**PUBLISH, "commentary": "", "options": {"media_urn": IMAGE, "alt_text": " a "}, "replies": [CREATED]},
    {**PUBLISH, "commentary": "  "}, {**PUBLISH, "options": {"media_urn": "urn:li:share:1"}}, {**PUBLISH, "enabled": False, "author": ""},
    *[{**PUBLISH, "author": author, "replies": [CREATED]} for author in AUTHORS],
    {**PUBLISH, "replies": [_reply(201)]}, {**PUBLISH, "replies": [_reply(200, "", [["x-restli-id", " "]])]},
    *[{**PUBLISH, "replies": [reply]} for reply in REFUSALS],
    *[{**PUBLISH, **ONCE, "replies": [_reply(429, "", [["retry-after", value]])]} for value in LIMITED],
    {**PUBLISH, **ONCE, "replies": [_reply(429, {"code": "TOO_MANY", "message": "Slow down", "serviceErrorCode": 101})]},
    {**PUBLISH, "replies": [_reply(503), _reply(500), CREATED]}, {**PUBLISH, "replies": [_reply(500, {"code": "BOOM"})] * 3},
    {**PUBLISH, **ONCE, "replies": [{"drop": True}]}, {**PUBLISH, "redirect": True, "replies": [_reply(302)]},
    {**SEND, "replies": [UPLOAD, _reply(201)]}, {**SEND, "content_type": " image/png ", "replies": [UPLOAD, _reply(201)]},
    {**SEND, "owner": "x"}, {**SEND, "data": ""}, {**SEND, "content_type": " "}, {**SEND, "owner": "x", "data": "", "content_type": ""}, {**SEND, "enabled": False},
    *[{**SEND, "replies": [_reply(200, body)]} for body in ("", "[]", "{}", {"value": []}, {"value": {}}, {"value": {"uploadUrl": "u", "image": "urn:li:share:1"}})],
    {**SEND, "replies": [_reply(403, {"code": "ACCESS_DENIED"})]}, {**SEND, "replies": [UPLOAD, _reply(401)]}, {**SEND, "replies": [UPLOAD, _reply(400, "x")]},
    {**SEND, **ONCE, "replies": [{"drop": True}]}, {**SEND, **ONCE, "replies": [UPLOAD, {"drop": True}]}, {**SEND, "redirect": True, "replies": [UPLOAD, _reply(307)]},
    *[{**DELETE, "post": post, "replies": [_reply(204)]} for post in POSTS],
    {**DELETE, "replies": [_reply(404, {"code": "NOT_FOUND"})]}, {**DELETE, "enabled": False, "post": ""}, {**DELETE, **ONCE, "replies": [{"drop": True}]},
    {**DELETE, "redirect": True, "replies": [_reply(302)]},
    {**EXCHANGE, "replies": [_reply(200, {"access_token": "t", "expires_in": 60, "scope": "openid"})]}, {**EXCHANGE, "code": " "}, {**EXCHANGE, "redirect_uri": ""},
    {**EXCHANGE, "client_id": ""}, {**EXCHANGE, "client_secret": " "}, {**EXCHANGE, "client_id": "", "client_secret": "", "code": ""}, {**EXCHANGE, "enabled": False},
    *[{**EXCHANGE, "replies": [_reply(200, body)]} for body in ("", "[]", "{}", {"access_token": "t"}, {"access_token": "", "expires_in": 1}, {"access_token": "t", "expires_in": -1})],
    {**EXCHANGE, "replies": [REFUSALS[5]]}, {**EXCHANGE, **ONCE, "replies": [{"drop": True}]},
    {**USERINFO, "replies": [_reply(200, {"sub": "abc", "name": "N", "locale": {"country": "BR", "language": "pt"}})]}, {**USERINFO, "token": " "}, {**USERINFO, "enabled": False},
    *[{**USERINFO, "replies": [_reply(200, body)]} for body in ("x", "3", "{}", {"sub": 3})],
    {**USERINFO, "replies": [REFUSALS[0]]}, {**USERINFO, **ONCE, "replies": [{"drop": True}]},
]


def _envelope(error: AppException) -> dict[str, Any]:
    """Dump an SDK exception.

    Args:
        error (AppException): The exception.

    Returns:
        dict[str, Any]: Its status, code, message and details.
    """
    return {"status": error.status_code, "code": error.code, "detail": error.detail, "details": error.details}


def _failure(error: Exception) -> dict[str, Any]:
    """Describe what a call raised.

    Args:
        error (Exception): The exception.

    Returns:
        dict[str, Any]: The envelope of an SDK exception, or the message of a
        ``ValueError``; of a ``ValidationError``, its first message.
    """
    if isinstance(error, AppException):
        return {"exception": _envelope(error)}
    if isinstance(error, ValidationError):
        return {"error": error.errors()[0]["msg"].removeprefix("Value error, ")}
    return {"error": str(error)}


async def _run(case: dict[str, Any], http: Any, oauth: LinkedInOAuthClient) -> Any:
    """Perform the call of a case.

    Args:
        case (dict[str, Any]): The case.
        http (Any): The HTTP client of the posts client.
        oauth (LinkedInOAuthClient): The OAuth client.

    Returns:
        Any: What the call answered, as JSON.
    """
    client: LinkedInClient = LinkedInClient(http, enabled=case.get("enabled", True))
    if case["call"] == "publish":
        options: dict[str, Any] = dict(case.get("options", {}))
        if "article" in options:
            options["article"] = LinkedInArticleContentSchema(**options["article"])
        return (await client.publish_post(case["author"], case["commentary"], **options)).model_dump(mode="json")
    if case["call"] == "upload":
        kwargs: dict[str, Any] = {"content_type": case["content_type"]} if "content_type" in case else {}
        return await client.upload_image(case["owner"], case["data"].encode(), **kwargs)
    if case["call"] == "delete":
        return await client.delete_post(case["post"])
    if case["call"] == "exchange":
        return (await oauth.exchange_code(case["code"], redirect_uri=case["redirect_uri"])).model_dump(mode="json")
    return (await oauth.get_userinfo(case["token"])).model_dump(mode="json")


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
        sent.append([request.method, request.url.raw_path.decode(), [request.headers.get(name) for name in HEADERS], request.content.decode()])
        reply: dict[str, Any] = replies.pop(0)
        if reply.get("drop"):
            raise httpx.RemoteProtocolError("Server disconnected without sending a response.")
        return httpx.Response(reply["status"], headers=reply["headers"], content=reply["body"].replace("{server}", SERVER).encode())

    policy: RetryPolicy = RetryPolicy(max_attempts=case.get("max_attempts", 3), backoff_initial_seconds=0.0)
    transport: httpx.MockTransport = httpx.MockTransport(answer)
    result: dict[str, Any] = {}
    async with (
        linkedin_http_client(f" {TOKEN} ", base_url=f" {SERVER}/ ", retry_policy=policy, transport=transport) as http,
        LinkedInOAuthClient(
            client_id=case.get("client_id", " id "), client_secret=case.get("client_secret", " s&cret "), token_url=f" {SERVER}/oauth/v2/accessToken ",
            api_base_url=f" {SERVER}/ ", retry_policy=policy, transport=transport, enabled=case.get("enabled", True),
        ) as oauth,
    ):
        try:
            result["ok"] = await _run(case, http, oauth)
        except (AppException, ValueError) as error:
            result.update(_failure(error))
    return {**case, "sent": sent, **result}


def _attempt(function: Any, *args: Any, **kwargs: Any) -> dict[str, Any]:
    """Call a function that opens no connection.

    Args:
        function (Any): What to call.
        *args (Any): Its arguments.
        **kwargs (Any): Its keyword arguments.

    Returns:
        dict[str, Any]: ``{"ok": ...}``, ``{"error": message}`` or
        ``{"exception": envelope}``.
    """
    try:
        return {"ok": function(*args, **kwargs)}
    except (AppException, ValueError) as error:
        return _failure(error)


def _authorization(case: dict[str, Any]) -> dict[str, Any]:
    """Build one consent URL.

    Args:
        case (dict[str, Any]): The arguments of the client and of the call.

    Returns:
        dict[str, Any]: The URL or the error.
    """
    client: dict[str, Any] = {name: case[name] for name in ("auth_url", "enabled") if name in case}
    call: dict[str, Any] = {name: case[name] for name in ("redirect_uri", "state", "scopes") if name in case}
    oauth: LinkedInOAuthClient = LinkedInOAuthClient(client_id=case.get("client_id", " app id "), client_secret="s", **client)
    return _attempt(oauth.authorization_url, **call)


def _schema(schema: Any, body: Any) -> dict[str, Any]:
    """Validate one body.

    Args:
        schema (Any): The schema class.
        body (Any): The body.

    Returns:
        dict[str, Any]: ``dump``, ``payload`` and ``person_urn`` when the
        schema has them, or the Pydantic ``errors``.
    """
    try:
        value: Any = schema.model_validate(body)
    except ValidationError as error:
        items: list[Any] = error.errors(include_url=False)
        return {"errors": [[item["type"], item["loc"], item["msg"]] for item in items]}
    found: dict[str, Any] = {"dump": value.model_dump(mode="json", by_alias=True)}
    if hasattr(value, "to_linkedin_payload"):
        found["payload"] = value.to_linkedin_payload()
    if isinstance(value, LinkedInUserInfoSchema):
        found["person_urn"] = value.person_urn
    return found


def _exceptions() -> dict[str, Any]:
    """Dump the four exceptions.

    Returns:
        dict[str, Any]: Per exception, its example, instances and
        translations.
    """
    catalog = default_message_catalog()
    return {
        name: {
            "example": cls.details_example,
            "shapes": [[kwargs, _envelope(cls(**kwargs))] for kwargs in shapes],
            "translations": {locale: catalog.resolve(cls.code, locale, {}) for locale in ("pt-BR", "en-US")},
        }
        for name, (cls, shapes) in EXCEPTIONS.items()
    }


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    http = inspect.signature(linkedin_http_client).parameters
    oauth = inspect.signature(LinkedInOAuthClient.__init__).parameters
    publish = inspect.signature(LinkedInClient.publish_post).parameters
    upload = inspect.signature(LinkedInClient.upload_image).parameters
    credentials: dict[str, str] = {"client_id": "i", "client_secret": "s"}
    return {
        "constants": {name: getattr(linkedin, name) for name in CONSTANTS},
        "defaults": {
            "http": {name: http[name].default for name in ("api_version", "base_url", "timeout")},
            "oauth": {name: oauth[name].default for name in ("auth_url", "token_url", "api_base_url", "timeout", "enabled")},
            "publish": {name: publish[name].default for name in ("visibility", "distribution", "lifecycle_state")},
            "content_type": upload["content_type"].default,
        },
        "enums": {
            cls.__name__: [member.value for member in cls]
            for cls in (LinkedInVisibilityEnum, LinkedInFeedDistributionEnum, LinkedInLifecycleStateEnum)
        },
        "token": TOKEN,
        "exceptions": _exceptions(),
        "versions": [[version, _attempt(validate_linkedin_api_version, version)] for version in VERSIONS],
        "factory": [[case, _attempt(linkedin_http_client, **case)["error"]] for case in FACTORY],
        "oauth_factory": [[case, _attempt(LinkedInOAuthClient, **credentials, **case)["error"]] for case in OAUTH_FACTORY],
        "authorization": [[case, _authorization(case)] for case in AUTHORIZATION],
        "schemas": {name: [[body, _schema(schema, body)] for body in bodies] for name, (schema, bodies) in SCHEMAS.items()},
        "calls": [await _call(case) for case in CALLS],
    }


def record_linkedin() -> dict[str, Any]:
    """Record the LinkedIn integration on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())


if __name__ == "__main__":
    print(json.dumps(record_linkedin(), ensure_ascii=False, indent=2))
