"""Record the Python SDK's bearer-token dependencies for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/bearer.json``:

* ``constants``: every name of ``tempest_fastapi_sdk.utils.token_types``.
* ``token_type_allowed``, ``token_actor``, ``token_amr``: each helper on
  every payload of the cases below, with what Python answers.
* ``cases``: one request to a real FastAPI app whose routes depend on
  ``make_bearer_token_dependency`` and ``make_mfa_required_dependency``,
  with the status, the headers the Rust test compares and the raw body.

Tokens expire in 2286 or expired in 2001, so the real clock never changes
the answer and two runs write the same bytes.
"""

from typing import Any

import jwt as pyjwt
from fastapi import Depends, FastAPI, Request
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.api import make_bearer_token_dependency, make_mfa_required_dependency
from tempest_fastapi_sdk.utils import JWTUtils
from tempest_fastapi_sdk.exceptions.unauthorized import MISSING_TOKEN_MESSAGE
from tempest_fastapi_sdk.utils import token_types

SECRET: str = "s3cret-key-with-at-least-32-bytes!!"
"""The signing secret of every token."""

FAR: int = 10**10
"""An ``exp`` in 2286."""

PAST: int = 1_000_000_000
"""An ``exp`` in 2001."""

RECORDED_HEADERS: tuple[str, ...] = ("content-type", "www-authenticate")
"""Response headers compared by the Rust tests."""


def _token(claims: dict[str, Any], *, exp: int = FAR) -> str:
    """Sign ``claims`` plus ``exp`` with :data:`SECRET`.

    Args:
        claims (dict[str, Any]): The claims.
        exp (int): The expiry.

    Returns:
        str: The compact token.
    """
    return pyjwt.encode({"sub": "42", **claims, "exp": exp}, SECRET, algorithm="HS256")


ACCESS: str = _token({"typ": "access"})
REFRESH: str = _token({"typ": "refresh"})
MFA_PENDING: str = _token({"typ": "mfa"})
STREAM: str = _token({"typ": "stream"})
UNTYPED: str = _token({})
LEGACY_REFRESH: str = _token({"refresh": True})
LEGACY_MFA: str = _token({"purpose": "mfa_pending"})
RESET: str = _token({"purpose": "password_reset"})
OWN_REFRESH: str = _token({"type": "refresh"})
OWN_ACCESS: str = _token({"type": "access"})
EXPIRED: str = _token({"typ": "access"}, exp=PAST)
PWD: str = _token({"typ": "access", "amr": ["pwd"]})
OTP: str = _token({"typ": "access", "amr": ["pwd", "otp"]})
HWK: str = _token({"typ": "access", "amr": ["hwk"]})
AMR_TEXT: str = _token({"typ": "access", "amr": "otp"})
AMR_MIXED: str = _token({"typ": "access", "amr": [1, "otp"]})
REFRESH_OTP: str = _token({"typ": "refresh", "amr": ["pwd", "otp"]})
EXPIRED_OTP: str = _token({"typ": "access", "amr": ["otp"]}, exp=PAST)

PAYLOADS: list[dict[str, Any]] = [
    {},
    {"typ": "access"},
    {"typ": "refresh"},
    {"typ": "mfa"},
    {"typ": "stream"},
    {"typ": 7},
    {"typ": None},
    {"typ": ""},
    {"refresh": True},
    {"refresh": 1},
    {"refresh": "true"},
    {"purpose": "mfa_pending"},
    {"purpose": "password_reset"},
    {"purpose": None},
    {"purpose": 3},
    {"purpose": ""},
    {"type": "refresh"},
    {"type": "access"},
    {"token_type": "access", "type": 9},
    {"typ": "access", "type": "refresh"},
    {"typ": 1, "type": "refresh"},
    {"refresh": True, "purpose": "password_reset"},
    {"type": 5, "refresh": True},
]

ACCEPTED: list[list[str]] = [
    ["access"],
    ["refresh"],
    ["mfa"],
    ["access", "refresh"],
    ["password_reset"],
    [],
]

LEGACY: list[list[str]] = [[], ["type"], ["token_type", "type"]]

ACTOR_PAYLOADS: list[dict[str, Any]] = [
    {"sub": "u1"},
    {"act": None},
    {"act": {"sub": "op7"}},
    {"act": {"sub": ""}},
    {"act": {"sub": 7}},
    {"act": {}},
    {"act": "op7"},
    {"act": ["op7"]},
    {"act": {"sub": "op7", "act": {"sub": "op1"}}},
    {"act": False},
]

AMR_PAYLOADS: list[dict[str, Any]] = [
    {},
    {"amr": None},
    {"amr": []},
    {"amr": ["pwd"]},
    {"amr": ["pwd", "otp"]},
    {"amr": ["otp", "pwd", "otp"]},
    {"amr": "otp"},
    {"amr": [1]},
    {"amr": ["pwd", None]},
    {"amr": {"otp": True}},
]

BEARER_CASES: list[dict[str, Any]] = [
    {"name": "no header", "path": "/me"},
    {"name": "access", "path": "/me", "authorization": f"Bearer {ACCESS}"},
    {"name": "lowercase scheme", "path": "/me", "authorization": f"bearer {ACCESS}"},
    {"name": "uppercase scheme", "path": "/me", "authorization": f"BEARER {ACCESS}"},
    {"name": "extra spaces", "path": "/me", "authorization": f"Bearer    {ACCESS}   "},
    {"name": "tab separator", "path": "/me", "authorization": f"Bearer\t{ACCESS}"},
    {"name": "scheme only", "path": "/me", "authorization": "Bearer"},
    {"name": "scheme and space", "path": "/me", "authorization": "Bearer "},
    {"name": "empty header", "path": "/me", "authorization": ""},
    {"name": "basic scheme", "path": "/me", "authorization": "Basic dXNlcjpwYXNz"},
    {"name": "token scheme", "path": "/me", "authorization": f"Token {ACCESS}"},
    {"name": "garbage", "path": "/me", "authorization": "Bearer garbage"},
    {"name": "two words", "path": "/me", "authorization": f"Bearer {ACCESS} extra"},
    {"name": "expired", "path": "/me", "authorization": f"Bearer {EXPIRED}"},
    {"name": "refresh on access route", "path": "/me", "authorization": f"Bearer {REFRESH}"},
    {"name": "mfa pending on access route", "path": "/me", "authorization": f"Bearer {MFA_PENDING}"},
    {"name": "stream on access route", "path": "/me", "authorization": f"Bearer {STREAM}"},
    {"name": "untyped", "path": "/me", "authorization": f"Bearer {UNTYPED}"},
    {"name": "legacy refresh", "path": "/me", "authorization": f"Bearer {LEGACY_REFRESH}"},
    {"name": "legacy mfa pending", "path": "/me", "authorization": f"Bearer {LEGACY_MFA}"},
    {"name": "reset link", "path": "/me", "authorization": f"Bearer {RESET}"},
    {"name": "own type claim passes", "path": "/me", "authorization": f"Bearer {OWN_REFRESH}"},
    {"name": "refresh route takes refresh", "path": "/refresh", "authorization": f"Bearer {REFRESH}"},
    {"name": "refresh route refuses access", "path": "/refresh", "authorization": f"Bearer {ACCESS}"},
    {"name": "refresh route takes legacy", "path": "/refresh", "authorization": f"Bearer {LEGACY_REFRESH}"},
    {"name": "strict untyped", "path": "/strict", "authorization": f"Bearer {UNTYPED}"},
    {"name": "strict own refresh", "path": "/strict", "authorization": f"Bearer {OWN_REFRESH}"},
    {"name": "strict own access", "path": "/strict", "authorization": f"Bearer {OWN_ACCESS}"},
    {"name": "strict access", "path": "/strict", "authorization": f"Bearer {ACCESS}"},
    {"name": "custom message missing", "path": "/custom"},
    {"name": "custom message wrong type", "path": "/custom", "authorization": f"Bearer {REFRESH}"},
    {"name": "custom message garbage", "path": "/custom", "authorization": "Bearer garbage"},
    {"name": "soft missing", "path": "/soft"},
    {"name": "soft access", "path": "/soft", "authorization": f"Bearer {ACCESS}"},
    {"name": "soft garbage", "path": "/soft", "authorization": "Bearer garbage"},
    {"name": "soft expired", "path": "/soft", "authorization": f"Bearer {EXPIRED}"},
    {"name": "soft refresh", "path": "/soft", "authorization": f"Bearer {REFRESH}"},
    {"name": "soft wrong scheme", "path": "/soft", "authorization": f"Basic {ACCESS}"},
    {"name": "cookie", "path": "/cookie", "cookie": f"access_token={ACCESS}"},
    {"name": "cookie among others", "path": "/cookie", "cookie": f"theme=dark; access_token={ACCESS}; lang=pt"},
    {"name": "cookie quoted", "path": "/cookie", "cookie": f'access_token="{ACCESS}"'},
    {"name": "cookie repeated, last wins", "path": "/cookie", "cookie": f"access_token=garbage; access_token={ACCESS}"},
    {"name": "cookie empty", "path": "/cookie", "cookie": "access_token="},
    {"name": "cookie other name", "path": "/cookie", "cookie": f"session={ACCESS}"},
    {"name": "header wins over cookie", "path": "/cookie", "authorization": "Bearer garbage", "cookie": f"access_token={ACCESS}"},
    {"name": "wrong scheme falls to cookie", "path": "/cookie", "authorization": "Basic abc", "cookie": f"access_token={ACCESS}"},
    {"name": "query", "path": f"/cookie?access_token={ACCESS}"},
    {"name": "query percent encoded", "path": "/cookie?access_token=" + ACCESS.replace(".", "%2E")},
    {"name": "query repeated, last wins", "path": f"/cookie?access_token=garbage&access_token={ACCESS}"},
    {"name": "query empty", "path": "/cookie?access_token="},
    {"name": "cookie wins over query", "path": "/cookie?access_token=garbage", "cookie": f"access_token={ACCESS}"},
    {"name": "query on header-only route", "path": f"/me?access_token={ACCESS}"},
    {"name": "cookie on header-only route", "path": "/me", "cookie": f"access_token={ACCESS}"},
    {"name": "factory", "path": "/factory", "authorization": f"Bearer {ACCESS}"},
    {"name": "mfa missing", "path": "/mfa"},
    {"name": "mfa without amr", "path": "/mfa", "authorization": f"Bearer {ACCESS}"},
    {"name": "mfa password only", "path": "/mfa", "authorization": f"Bearer {PWD}"},
    {"name": "mfa otp", "path": "/mfa", "authorization": f"Bearer {OTP}"},
    {"name": "mfa hwk refused by default", "path": "/mfa", "authorization": f"Bearer {HWK}"},
    {"name": "mfa amr as text", "path": "/mfa", "authorization": f"Bearer {AMR_TEXT}"},
    {"name": "mfa amr with a number", "path": "/mfa", "authorization": f"Bearer {AMR_MIXED}"},
    {"name": "mfa refresh with otp", "path": "/mfa", "authorization": f"Bearer {REFRESH_OTP}"},
    {"name": "mfa expired", "path": "/mfa", "authorization": f"Bearer {EXPIRED_OTP}"},
    {"name": "mfa garbage", "path": "/mfa", "authorization": "Bearer garbage"},
    {"name": "mfa wrong scheme", "path": "/mfa", "authorization": f"Basic {OTP}"},
    {"name": "mfa untyped without amr", "path": "/mfa", "authorization": f"Bearer {UNTYPED}"},
    {"name": "mfa custom hwk", "path": "/mfa-custom", "authorization": f"Bearer {HWK}"},
    {"name": "mfa custom cookie", "path": "/mfa-custom", "cookie": f"access_token={OTP}"},
    {"name": "mfa custom missing", "path": "/mfa-custom"},
    {"name": "mfa custom password only", "path": "/mfa-custom", "authorization": f"Bearer {PWD}"},
    {"name": "mfa custom wrong type", "path": "/mfa-custom", "authorization": f"Bearer {REFRESH_OTP}"},
    {"name": "mfa ignores the query", "path": f"/mfa-custom?access_token={OTP}"},
]


def build_app() -> FastAPI:
    """Build the app every request case runs against.

    Returns:
        FastAPI: An app with one route per dependency configuration.
    """
    jwt: JWTUtils = JWTUtils(SECRET)
    app: FastAPI = FastAPI()
    app.state.jwt = jwt
    register_exception_handlers(app)
    bearer = make_bearer_token_dependency(jwt)
    soft = make_bearer_token_dependency(jwt, soft=True)
    refresh = make_bearer_token_dependency(jwt, accepted_typ=(token_types.REFRESH_TOKEN_TYPE,))
    strict = make_bearer_token_dependency(jwt, strict=True, legacy_claims=("type",))
    custom = make_bearer_token_dependency(jwt, error_message="Faça login")
    cookie = make_bearer_token_dependency(jwt, cookie_name="access_token", query_param="access_token")

    def from_state(request: Request) -> JWTUtils:
        """Read the helper from the app state.

        Args:
            request (Request): The request being served.

        Returns:
            JWTUtils: ``app.state.jwt``.
        """
        return request.app.state.jwt

    factory = make_bearer_token_dependency(from_state)
    mfa = make_mfa_required_dependency(jwt)
    mfa_custom = make_mfa_required_dependency(
        jwt,
        methods={"otp", "hwk"},
        cookie_name="access_token",
        unauthorized_message="Sem token",
        forbidden_message="Precisa de MFA",
    )
    for path, dependency in (
        ("/me", bearer),
        ("/soft", soft),
        ("/refresh", refresh),
        ("/strict", strict),
        ("/custom", custom),
        ("/cookie", cookie),
        ("/factory", factory),
        ("/mfa", mfa),
        ("/mfa-custom", mfa_custom),
    ):

        async def claims(payload: dict[str, Any] | None = Depends(dependency)) -> dict[str, Any]:
            """Echo the claims the dependency yielded.

            Args:
                payload (dict[str, Any] | None): The decoded claims.

            Returns:
                dict[str, Any]: ``{"claims": payload}``.
            """
            return {"claims": payload}

        app.add_api_route(path, claims, methods=["GET"])
    return app


def _send(client: TestClient, case: dict[str, Any]) -> dict[str, Any]:
    """Send one case and record the answer.

    Args:
        client (TestClient): Client of the app.
        case (dict[str, Any]): An entry of :data:`BEARER_CASES`.

    Returns:
        dict[str, Any]: The case with ``status``, ``headers`` and ``body``.
    """
    headers: dict[str, str] = {}
    if "authorization" in case:
        headers["Authorization"] = case["authorization"]
    if "cookie" in case:
        headers["Cookie"] = case["cookie"]
    response = client.get(case["path"], headers=headers)
    return {
        **case,
        "status": response.status_code,
        "headers": {name: response.headers.get(name) for name in RECORDED_HEADERS},
        "body": response.content.decode(),
    }


def record_bearer() -> dict[str, Any]:
    """Record the constants, the helpers and every request case.

    Returns:
        dict[str, Any]: The fixture.
    """
    constants: dict[str, Any] = {
        name: sorted(value) if isinstance(value, frozenset) else value
        for name in token_types.__all__
        if not callable(value := getattr(token_types, name))
    }
    allowed: list[dict[str, Any]] = [
        {
            "payload": payload,
            "accepted": accepted,
            "strict": strict,
            "legacy_claims": legacy,
            "expected": token_types.token_type_allowed(
                payload, accepted, strict=strict, legacy_claims=legacy
            ),
        }
        for payload in PAYLOADS
        for accepted in ACCEPTED
        for strict in (False, True)
        for legacy in LEGACY
    ]
    client: TestClient = TestClient(build_app(), raise_server_exceptions=False)
    return {
        "secret": SECRET,
        "missing_token_message": MISSING_TOKEN_MESSAGE,
        "constants": constants,
        "token_type_allowed": allowed,
        "token_actor": [
            {"payload": payload, "expected": token_types.token_actor(payload)} for payload in ACTOR_PAYLOADS
        ],
        "token_amr": [
            {"payload": payload, "expected": token_types.token_amr(payload)} for payload in AMR_PAYLOADS
        ],
        "cases": [_send(client, case) for case in BEARER_CASES],
    }
