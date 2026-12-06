"""Record the Python SDK's passkey (WebAuthn) flow for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_webauthn.json``.

Each scenario builds a real FastAPI app with ``make_auth_router(webauthn=...)``
over a ``UserAuthService`` and a ``WebAuthnService`` on SQLite in memory, and
replays a list of steps against it. The browser is a deterministic fake
authenticator: three fixed keys (P-256, Ed25519 and a 2048-bit RSA key whose
primes come from a fixed seed), fixed credential ids, and ``fido2``'s
``os.urandom`` patched so challenge ``n`` is 32 bytes of value ``n``. The
``challenge_id`` handles are ``challenge-<n>``. A ``register`` or
``authenticate`` step builds the response the authenticator would give to
the options a previous step saved, and records the request it sent: the Rust
side replays the very same bytes. ECDSA signs with RFC 6979, so the signature
is the same on every run.

A step may also be a direct service call (``revoke_user_passkeys``) or a SQL
statement. Time is one clock, moved by a step's ``advance``: the service and
``WebAuthnService`` ``utcnow``, the JWT clock, the ``time.monotonic`` of the
in-memory challenge store and the ``time.time`` of ``TOTPHelper``. Each
scenario ends with the rows of the user, refresh-token and credential tables.
"""

from __future__ import annotations

import asyncio
import base64
import datetime
import hashlib
import json
import os
import pathlib
import types
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock

import fido2.server as fido2_server
import httpx
import jwt.api_jwt as pyjwt_module
import pyotp
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, padding, rsa
from fastapi import FastAPI
from fido2 import cbor
from fido2.cose import ES256, RS256, EdDSA
from sqlalchemy import event, select, text
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.auth.service as service_module
import tempest_fastapi_sdk.auth.webauthn as webauthn_module
import tempest_fastapi_sdk.utils.jwt as jwt_module
import tempest_fastapi_sdk.utils.totp as totp_module
from tempest_fastapi_sdk import (
    AttemptThrottle,
    BaseModel,
    BaseUserModel,
    InMemoryThrottleBackend,
    MFAMixin,
    NameMixin,
    PasswordUtils,
    UserAuthService,
    make_auth_router,
    make_user_recovery_code_model,
    make_user_refresh_token_model,
    make_user_token_model,
    register_exception_handlers,
)
from tempest_fastapi_sdk.auth.webauthn import MemoryWebAuthnChallengeStore, WebAuthnService
from tempest_fastapi_sdk.db.user_webauthn_credential_model import make_web_authn_credential_model
from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.settings.mixins import AuthSettings, JWTSettings

from python_auth_flows_fixtures import (
    FIXED_NOW,
    JWT_ENV,
    PASSWORD,
    REFRESH_COLUMNS,
    Counter,
    _canonical,
    _canonical_cookie,
    _dig,
    _post,
    _substitute,
)
from python_auth_mfa_fixtures import SECRETS, Clock, _fill_codes

RP_ID: str = "example.com"
"""The relying party of every scenario."""

ORIGIN: str = "https://example.com"
"""The origin the fake browser reports unless a step says otherwise."""

AAGUID: bytes = bytes.fromhex("d8522d9f575b486688a9ba99fa02f35b")
"""The authenticator model every fake credential reports."""

USER_COLUMNS: tuple[str, ...] = (
    "id",
    "email",
    "name",
    "is_active",
    "hashed_password",
    "last_login_at",
    "totp_enabled_at",
    "totp_last_step",
    "created_at",
    "updated_at",
)
CREDENTIAL_COLUMNS: tuple[str, ...] = (
    "id",
    "user_id",
    "credential_id",
    "credential_data",
    "sign_count",
    "name",
    "transports",
    "aaguid",
    "backed_up",
    "last_used_at",
    "is_active",
    "created_at",
    "updated_at",
)

FLAG_UP: int = 0x01
FLAG_UV: int = 0x04
FLAG_BE: int = 0x08
FLAG_BS: int = 0x10
FLAG_AT: int = 0x40
FLAG_ED: int = 0x80


class WebAuthnContractUser(NameMixin, MFAMixin, BaseUserModel):
    """The user table of the scenarios: ``BaseUserModel`` with a name and MFA.

    ``NameMixin`` is what makes ``WebAuthnService`` read the name; its column
    is made nullable, as the Rust contract model declares it, so an account
    signed up without a name stores ``NULL`` on both sides.
    """

    __tablename__ = "webauthn_users"

    name: Mapped[str | None] = mapped_column(nullable=True, default=None)


WebAuthnUserToken = make_user_token_model(
    user_table="webauthn_users", tablename="webauthn_user_tokens", class_name="WebAuthnUserToken"
)
WebAuthnRefreshToken = make_user_refresh_token_model(
    user_table="webauthn_users", tablename="webauthn_refresh_tokens", class_name="WebAuthnRefreshToken"
)
WebAuthnRecoveryCode = make_user_recovery_code_model(
    user_table="webauthn_users", tablename="webauthn_recovery_codes", class_name="WebAuthnRecoveryCode"
)
WebAuthnCredential = make_web_authn_credential_model(
    user_table="webauthn_users", tablename="user_webauthn_credentials", class_name="WebAuthnCredential"
)


def _is_probable_prime(candidate: int) -> bool:
    """Miller-Rabin with the first twelve primes as bases."""
    bases = (2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37)
    if candidate < 2:
        return False
    for prime in bases:
        if candidate % prime == 0:
            return candidate == prime
    exponent, shift = candidate - 1, 0
    while exponent % 2 == 0:
        exponent //= 2
        shift += 1
    for base in bases:
        value = pow(base, exponent, candidate)
        if value in (1, candidate - 1):
            continue
        for _ in range(shift - 1):
            value = pow(value, 2, candidate)
            if value == candidate - 1:
                break
        else:
            return False
    return True


def _prime(seed: bytes) -> int:
    """The first 1024-bit prime at or after the number ``seed`` hashes to."""
    digest = hashlib.sha512(seed).digest() + hashlib.sha512(seed + b"/2").digest()
    candidate = int.from_bytes(digest, "big") | (1 << 1023) | 1
    while not (_is_probable_prime(candidate) and (candidate - 1) % 65537 != 0):
        candidate += 2
    return candidate


def _rsa_key() -> rsa.RSAPrivateKey:
    """A fixed 2048-bit RSA key: primes from a seed, so every run has the same key."""
    p, q = _prime(b"tempest-webauthn-rsa-p"), _prime(b"tempest-webauthn-rsa-q")
    public = rsa.RSAPublicNumbers(65537, p * q)
    d = pow(65537, -1, (p - 1) * (q - 1))
    return rsa.RSAPrivateNumbers(
        p, q, d, rsa.rsa_crt_dmp1(d, p), rsa.rsa_crt_dmq1(d, q), rsa.rsa_crt_iqmp(p, q), public
    ).private_key()


class Authenticator:
    """One fake authenticator: a fixed key and credential id."""

    def __init__(self, name: str, private: Any, cose: Any, credential_id: bytes) -> None:
        """Hold the key, its COSE form and the credential id."""
        self.name: str = name
        self.private: Any = private
        self.cose: Any = cose
        self.credential_id: bytes = credential_id

    def sign(self, message: bytes) -> bytes:
        """Sign as the algorithm of the key does."""
        if isinstance(self.private, ec.EllipticCurvePrivateKey):
            return self.private.sign(message, ec.ECDSA(hashes.SHA256(), deterministic_signing=True))
        if isinstance(self.private, ed25519.Ed25519PrivateKey):
            return self.private.sign(message)
        return self.private.sign(message, padding.PKCS1v15(), hashes.SHA256())


def _authenticators() -> dict[str, Authenticator]:
    """The three keys of every scenario."""
    p256 = ec.derive_private_key(int.from_bytes(hashlib.sha256(b"tempest-p256").digest(), "big"), ec.SECP256R1())
    edwards = ed25519.Ed25519PrivateKey.from_private_bytes(hashlib.sha256(b"tempest-ed25519").digest())
    modulus = _rsa_key()
    return {
        "p256": Authenticator("p256", p256, ES256.from_cryptography_key(p256.public_key()), b"\x01" * 16),
        "ed25519": Authenticator(
            "ed25519", edwards, EdDSA.from_cryptography_key(edwards.public_key()), bytes(range(1, 33))
        ),
        "rs256": Authenticator("rs256", modulus, RS256.from_cryptography_key(modulus.public_key()), b"\xaa" * 20),
        "ghost": Authenticator("ghost", p256, ES256.from_cryptography_key(p256.public_key()), b"\x0f" * 16),
    }


def _b64(data: bytes) -> str:
    """Base64url without padding, as WebAuthn JSON writes bytes."""
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


def _client_data(kind: str, challenge: str, origin: str) -> bytes:
    """The ``clientDataJSON`` a browser writes."""
    return json.dumps(
        {"type": kind, "challenge": challenge, "origin": origin, "crossOrigin": False}, separators=(",", ":")
    ).encode()


def _registration(key: Authenticator, spec: dict[str, Any], challenge: str) -> dict[str, Any]:
    """The registration response of ``key`` to ``challenge``, bent by ``spec``."""
    flags = spec.get("flags", FLAG_UP | FLAG_AT)
    rp_hash = hashlib.sha256(spec.get("rp_id", RP_ID).encode()).digest()
    attested = AAGUID + len(key.credential_id).to_bytes(2, "big") + key.credential_id + cbor.encode(key.cose)
    auth_data = rp_hash + bytes([flags]) + spec.get("counter", 0).to_bytes(4, "big") + attested
    if flags & FLAG_ED:
        auth_data += cbor.encode({"credProtect": 1})
    attestation = cbor.encode({"fmt": "none", "attStmt": {}, "authData": auth_data})
    client_data = _client_data(
        spec.get("type", "webauthn.create"), spec.get("challenge", challenge), spec.get("origin", ORIGIN)
    )
    response: dict[str, Any] = {"clientDataJSON": _b64(client_data), "attestationObject": _b64(attestation)}
    if "transports" in spec:
        response["transports"] = spec["transports"]
    credential: dict[str, Any] = {
        "id": spec.get("id", _b64(key.credential_id)),
        "rawId": _b64(key.credential_id),
        "type": "public-key",
        "response": response,
        "clientExtensionResults": {},
    }
    for field in spec.get("drop", ()):
        credential.pop(field, None)
    return credential


def _assertion(key: Authenticator, spec: dict[str, Any], challenge: str) -> dict[str, Any]:
    """The assertion of ``key`` over ``challenge``, bent by ``spec``."""
    flags = spec.get("flags", FLAG_UP)
    rp_hash = hashlib.sha256(spec.get("rp_id", RP_ID).encode()).digest()
    auth_data = rp_hash + bytes([flags]) + spec.get("counter", 0).to_bytes(4, "big")
    client_data = _client_data(
        spec.get("type", "webauthn.get"), spec.get("challenge", challenge), spec.get("origin", ORIGIN)
    )
    signature = key.sign(auth_data + hashlib.sha256(client_data).digest())
    if spec.get("tamper"):
        signature = signature[:-1] + bytes([signature[-1] ^ 0x01])
    raw_id: str = spec.get("raw_id", _b64(key.credential_id))
    credential: dict[str, Any] = {
        "id": raw_id,
        "rawId": raw_id,
        "type": "public-key",
        "response": {
            "clientDataJSON": _b64(client_data),
            "authenticatorData": _b64(auth_data),
            "signature": _b64(signature),
            "userHandle": None,
        },
        "clientExtensionResults": {},
    }
    for field in spec.get("drop", ()):
        credential.pop(field, None)
    return credential


def _ceremony_request(
    step: dict[str, Any], keys: dict[str, Authenticator], saved: dict[str, str]
) -> dict[str, Any]:
    """The HTTP request of a ``register`` or ``authenticate`` step."""
    if "register" in step:
        spec = step["register"]
        credential = _registration(keys[spec["key"]], spec, saved.get(spec["options"] + "_challenge", ""))
        payload: dict[str, Any] = {"challenge_id": saved.get(spec["options"], spec["options"]), "credential": credential}
        if "name" in spec:
            payload["name"] = spec["name"]
        return _post("/auth/webauthn/register/complete", payload, bearer="{" + spec["bearer"] + "}")
    spec = step["authenticate"]
    credential = _assertion(keys[spec["key"]], spec, saved.get(spec["options"] + "_challenge", ""))
    return _post(
        "/auth/webauthn/authenticate/complete",
        {"challenge_id": saved.get(spec["options"], spec["options"]), "credential": credential},
    )


async def _rows(engine: Any) -> dict[str, list[dict[str, Any]]]:
    """Return the rows of the three tables, in id order."""
    factory = async_sessionmaker(engine, expire_on_commit=False)
    tables: dict[str, list[dict[str, Any]]] = {}
    async with factory() as session:
        for name, model, columns in (
            ("users", WebAuthnContractUser, USER_COLUMNS),
            ("user_refresh_tokens", WebAuthnRefreshToken, REFRESH_COLUMNS),
            ("user_webauthn_credentials", WebAuthnCredential, CREDENTIAL_COLUMNS),
        ):
            result = await session.execute(select(model).order_by(model.id))
            tables[name] = [
                {
                    column: (
                        getattr(row, column).hex()
                        if isinstance(getattr(row, column), bytes)
                        else _canonical(column, getattr(row, column))
                    )
                    for column in columns
                }
                for row in result.scalars().all()
            ]
    return tables


def _canonical_body(text_body: str) -> str:
    """Mark every ``created_at`` / ``updated_at`` of a body."""
    for field in ("created_at", "updated_at"):
        marker = f'"{field}":"'
        start = text_body.find(marker)
        while start >= 0:
            value_start = start + len(marker)
            end = text_body.index('"', value_start)
            text_body = text_body[:value_start] + "<ts>" + text_body[end:]
            start = text_body.find(marker, value_start)
    return text_body


async def _call(service: UserAuthService, factory: Any, step: dict[str, Any]) -> tuple[Any, dict[str, Any] | None]:
    """Run one service call on a fresh session, committing on success."""
    async with factory() as session:
        result = await session.execute(
            select(WebAuthnContractUser).where(WebAuthnContractUser.email == step["email"])
        )
        user = result.scalar_one()
        try:
            if step["call"] == "revoke_user_passkeys":
                value: Any = await service.revoke_user_passkeys(session, user_id=user.id)
            else:
                raise ValueError(step["call"])
        except AppException as exc:
            return None, {"status": exc.status_code, "code": exc.code, "message": exc.message}
        await session.commit()
        return value, None


def _patches(clock: Clock, counter: Counter, secrets: Any) -> list[Any]:
    """Pin every source of time and randomness of a scenario."""
    challenges = iter(range(1, 256))
    handles = iter(range(1, 10_000))
    return [
        mock.patch.object(service_module, "utcnow", lambda: clock.now),
        mock.patch.object(webauthn_module, "utcnow", lambda: clock.now),
        mock.patch.object(service_module, "generate_opaque_token", counter.token),
        mock.patch.object(service_module, "uuid4", counter.uuid),
        mock.patch.object(jwt_module, "datetime", clock.datetime_class()),
        mock.patch.object(pyjwt_module, "datetime", clock.datetime_class()),
        mock.patch.object(totp_module, "time", types.SimpleNamespace(time=lambda: clock.now.timestamp())),
        mock.patch.object(webauthn_module, "time", types.SimpleNamespace(monotonic=lambda: clock.now.timestamp())),
        mock.patch.object(
            webauthn_module, "secrets", types.SimpleNamespace(token_urlsafe=lambda _n: f"challenge-{next(handles)}")
        ),
        mock.patch.object(fido2_server, "os", types.SimpleNamespace(urandom=lambda n: bytes([next(challenges)]) * n)),
        mock.patch.object(pyotp, "random_base32", lambda: next(secrets)),
        mock.patch.dict(os.environ, {"ENV": "test"}, clear=False),
    ]


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything."""
    counter = Counter()
    clock = Clock()
    keys = _authenticators()
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    factory = async_sessionmaker(engine, expire_on_commit=False)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session

    auth_settings = AuthSettings(**scenario["settings"])
    service = UserAuthService(
        user_model=WebAuthnContractUser,
        token_model=WebAuthnUserToken,
        auth_settings=auth_settings,
        jwt_settings=JWTSettings(**JWT_ENV),
        passwords=PasswordUtils(rounds=4),
        refresh_token_model=WebAuthnRefreshToken,
    )
    webauthn = WebAuthnService(
        user_model=WebAuthnContractUser,
        credential_model=WebAuthnCredential,
        auth_settings=auth_settings,
        challenge_store=MemoryWebAuthnChallengeStore(),
    )
    mfa_throttle = AttemptThrottle(InMemoryThrottleBackend(clock=lambda: 1000.0), max_attempts=3, window_seconds=900)
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_auth_router(
            service,
            session_factory=session_factory,
            recovery_code_model=WebAuthnRecoveryCode,
            login_throttle=False,
            mfa_throttle=mfa_throttle,
            webauthn=webauthn,
        )
    )

    @event.listens_for(BaseModel, "before_insert", propagate=True)
    def _pin_insert(_mapper: Any, _connection: Any, target: Any) -> None:
        target.id = counter.uuid()

    recorded: list[dict[str, Any]] = []
    saved: dict[str, str] = {}
    patches = _patches(clock, counter, iter(SECRETS))
    for patch in patches:
        patch.start()
    try:
        transport = httpx.ASGITransport(app=app)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in scenario["steps"]:
                clock.now += datetime.timedelta(seconds=step.get("advance", 0))
                if "call" in step:
                    value, error = await _call(service, factory, step)
                    recorded.append({"call": step["call"], "email": step["email"], "result": value, "error": error})
                    continue
                if "sql" in step:
                    async with engine.begin() as connection:
                        await connection.execute(text(step["sql"]))
                    recorded.append({"sql": step["sql"]})
                    continue
                if "register" in step or "authenticate" in step:
                    request = _ceremony_request(step, keys, saved)
                else:
                    request = step["request"]
                request = _substitute(_fill_codes(request, saved, clock.now), saved)
                headers: dict[str, str] = {}
                if "bearer" in request:
                    headers["authorization"] = f"Bearer {request['bearer']}"
                response = await client.request(
                    request["method"], request["path"], json=request.get("json"), headers=headers
                )
                for name, path in step.get("save", {}).items():
                    saved[name] = _dig(response.json(), path)
                    if path == "challenge_id":
                        saved[name + "_challenge"] = _dig(response.json(), "options.publicKey.challenge")
                recorded.append(
                    {
                        "request": request,
                        "status": response.status_code,
                        "set_cookie": [_canonical_cookie(value) for value in response.headers.get_list("set-cookie")],
                        "body": _canonical_body(response.text),
                    }
                )
        rows = await _rows(engine)
    finally:
        for patch in reversed(patches):
            patch.stop()
        event.remove(BaseModel, "before_insert", _pin_insert)
        await engine.dispose()
    return {
        "name": scenario["name"],
        "settings": scenario["settings"],
        "steps": [
            {"advance": step.get("advance", 0), **recorded_step}
            for step, recorded_step in zip(scenario["steps"], recorded, strict=True)
        ],
        "rows": rows,
    }


def _bearer(path: str, token: str, payload: Any = None) -> dict[str, Any]:
    """A POST with a bearer token."""
    return _post(path, payload, bearer="{" + token + "}")


def _begin(token: str, password: str = PASSWORD, code: str | None = None) -> dict[str, Any]:
    """A ``/webauthn/register/begin`` request."""
    payload: dict[str, Any] = {"current_password": password}
    if code is not None:
        payload["code"] = code
    return _bearer("/auth/webauthn/register/begin", token, payload)


def _login_begin(email: str | None = None) -> dict[str, Any]:
    """A ``/webauthn/authenticate/begin`` request."""
    return _post("/auth/webauthn/authenticate/begin", {} if email is None else {"email": email})


def _register(options: str, key: str, bearer: str = "a0", **spec: Any) -> dict[str, Any]:
    """A registration step answering the options saved as ``options``."""
    return {"register": {"options": options, "key": key, "bearer": bearer, **spec}}


def _authenticate(options: str, key: str, **spec: Any) -> dict[str, Any]:
    """An assertion step answering the options saved as ``options``."""
    return {"authenticate": {"options": options, "key": key, **spec}}


def _list(token: str) -> dict[str, Any]:
    """A ``GET /webauthn/credentials`` request."""
    return {"request": {"method": "GET", "path": "/auth/webauthn/credentials", "bearer": "{" + token + "}"}}


def _delete(token: str, credential_id: str) -> dict[str, Any]:
    """A ``/webauthn/credentials/delete`` request."""
    return {"request": _bearer("/auth/webauthn/credentials/delete", token, {"credential_id": credential_id})}


WEBAUTHN_SETTINGS: dict[str, Any] = {
    "AUTH_AUTO_ACTIVATE": True,
    "AUTH_WEBAUTHN_ENABLED": True,
    "AUTH_WEBAUTHN_RP_ID": RP_ID,
    "AUTH_WEBAUTHN_RP_NAME": "Tempest Contract",
}

P256_ID: str = _b64(b"\x01" * 16)
ED25519_ID: str = _b64(bytes(range(1, 33)))
RS256_ID: str = _b64(b"\xaa" * 20)

PASSKEYS: dict[str, Any] = {
    "name": "passkeys_default_origin",
    "settings": WEBAUTHN_SETTINGS,
    "steps": [
        {"request": _post("/auth/signup", {"email": "ana@example.com", "password": PASSWORD, "name": "Ana"}),
         "save": {"a0": "access_token"}},
        {"request": _post("/auth/signup", {"email": "bob@example.com", "password": PASSWORD}),
         "save": {"b0": "access_token"}},
        {"request": _post("/auth/webauthn/register/begin", {"current_password": PASSWORD})},
        {"request": _begin("a0", "wrong-password")},
        {"request": _bearer("/auth/webauthn/register/begin", "a0", {})},
        {"request": _begin("a0", code="12")},
        {"request": _begin("a0"), "save": {"c1": "challenge_id"}},
        _register("challenge-999", "p256"),
        _register("c1", "p256", origin="https://evil.example.org"),
        _register("c1", "p256"),
        {"request": _begin("a0"), "save": {"c2": "challenge_id"}},
        _register("c2", "p256", flags=FLAG_UP | FLAG_UV | FLAG_BE | FLAG_BS | FLAG_AT, counter=3,
                  transports=["usb", "nfc"], name="YubiKey 5"),
        {"request": _begin("a0"), "save": {"c3": "challenge_id"}},
        _register("c3", "p256"),
        {"request": _begin("a0"), "save": {"c4": "challenge_id"}},
        _register("c4", "ed25519", origin="https://app.example.com", flags=FLAG_UP | FLAG_AT | FLAG_ED,
                  transports=[]),
        {"request": _begin("a0"), "save": {"c5": "challenge_id"}},
        _register("c5", "rs256", transports=["internal", "hybrid"], name="Windows Hello"),
        {"request": _begin("a0"), "save": {"c6": "challenge_id"}},
        _register("c6", "ghost", challenge=_b64(b"\x63" * 32)),
        {"request": _begin("a0"), "save": {"c7": "challenge_id"}},
        _register("c7", "ghost", type="webauthn.get"),
        {"request": _begin("a0"), "save": {"c8": "challenge_id"}},
        _register("c8", "ghost", rp_id="other.example"),
        {"request": _begin("a0"), "save": {"c9": "challenge_id"}},
        _register("c9", "ghost", flags=FLAG_AT),
        {"request": _begin("a0"), "save": {"c10": "challenge_id"}},
        _register("c10", "ghost", id=_b64(b"\x0e" * 16)),
        {"request": _begin("a0"), "save": {"c11": "challenge_id"}},
        _register("c11", "ghost", drop=["response"]),
        {"request": _begin("a0"), "save": {"c12": "challenge_id"}},
        _register("c12", "ghost", origin="http://example.com"),
        {"request": _begin("a0"), "save": {"c13": "challenge_id"}},
        {**_register("c13", "ghost"), "advance": 301},
        _list("a0"),
        _list("b0"),
        {"request": _login_begin(), "save": {"d1": "challenge_id"}},
        {"request": _login_begin(" ANA@example.com "), "save": {"d2": "challenge_id"}},
        {"request": _login_begin("nobody@example.com")},
        {"request": _post("/auth/webauthn/authenticate/begin", {"email": 42})},
        _authenticate("d1", "p256", counter=5, flags=FLAG_UP | FLAG_UV),
        _authenticate("d1", "p256", counter=6),
        _authenticate("d2", "p256", counter=5),
        {"request": _login_begin(), "save": {"d3": "challenge_id"}},
        _authenticate("d3", "ed25519"),
        {"request": _login_begin(), "save": {"d4": "challenge_id"}},
        _authenticate("d4", "ed25519"),
        {"request": _login_begin(), "save": {"d5": "challenge_id"}},
        _authenticate("d5", "rs256", counter=1),
        {"request": _login_begin(), "save": {"d6": "challenge_id"}},
        _authenticate("d6", "rs256", counter=2, tamper=True),
        {"request": _login_begin(), "save": {"d7": "challenge_id"}},
        _authenticate("d7", "ghost"),
        {"request": _login_begin(), "save": {"d8": "challenge_id"}},
        _authenticate("d8", "p256", counter=9, drop=["response"]),
        {"request": _login_begin(), "save": {"d9": "challenge_id"}},
        _authenticate("d9", "p256", counter=9, origin="https://example.com.evil"),
        {"request": _login_begin(), "save": {"d10": "challenge_id"}},
        _authenticate("d10", "p256", counter=9, flags=0),
        {"request": _login_begin(), "save": {"d11": "challenge_id"}},
        _authenticate("d11", "p256", counter=9, type="webauthn.create"),
        {"request": _login_begin(), "save": {"d12": "challenge_id"}},
        _authenticate("d12", "p256", counter=9, rp_id="evil.example"),
        {"request": _login_begin(), "save": {"d13": "challenge_id"}},
        _authenticate("d13", "p256", counter=9, challenge=_b64(b"\x01" * 32)),
        {"request": _login_begin(), "save": {"d14": "challenge_id"}, "advance": 60},
        _authenticate("d14", "p256", counter=10),
        {"sql": "UPDATE user_webauthn_credentials SET credential_id = X'0202020202020202020202020202020202' "
                "WHERE credential_id = X'01010101010101010101010101010101'"},
        {"request": _login_begin(), "save": {"d16": "challenge_id"}},
        _authenticate("d16", "p256", counter=11, raw_id=_b64(b"\x02" * 17)),
        {"sql": "UPDATE user_webauthn_credentials SET credential_id = X'01010101010101010101010101010101' "
                "WHERE credential_id = X'0202020202020202020202020202020202'"},
        _list("a0"),
        {"request": {"method": "POST", "path": "/auth/webauthn/authenticate/complete", "json": {"challenge_id": ""}}},
        _delete("a0", "A"),
        _delete("a0", _b64(b"\x0f" * 16)),
        _delete("b0", RS256_ID),
        _delete("a0", RS256_ID + "=="),
        _delete("a0", RS256_ID),
        {"call": "revoke_user_passkeys", "email": "bob@example.com"},
        {"request": _begin("b0"), "save": {"c14": "challenge_id"}},
        _register("c14", "ghost", bearer="b0", name="Spare key"),
        _list("b0"),
        _delete("a0", _b64(b"\x0f" * 16)),
        {"call": "revoke_user_passkeys", "email": "bob@example.com"},
        {"sql": "UPDATE webauthn_users SET is_active = 0 WHERE email = 'ana@example.com'"},
        {"request": _login_begin(), "save": {"d15": "challenge_id"}},
        _authenticate("d15", "p256", counter=11),
        _list("b0"),
    ],
}
"""Ana registers three passkeys (P-256, Ed25519, RS256) and logs in with each;
every refusal of ``fido2`` the router can reach is one step."""

MFA_ORIGINS: dict[str, Any] = {
    "name": "passkeys_mfa_listed_origins",
    "settings": {
        **WEBAUTHN_SETTINGS,
        "AUTH_MFA_ENABLED": True,
        "AUTH_MFA_ISSUER": "Tempest Contract",
        "AUTH_MFA_RECOVERY_CODES_COUNT": 2,
        "AUTH_WEBAUTHN_ALLOWED_ORIGINS": ["http://localhost:5173"],
        "AUTH_WEBAUTHN_USER_VERIFICATION": "required",
        "AUTH_WEBAUTHN_RESIDENT_KEY": "required",
        "AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS": 60,
    },
    "steps": [
        {"request": _post("/auth/signup", {"email": "carol@example.com", "password": PASSWORD}),
         "save": {"a0": "access_token"}},
        {"request": _bearer("/auth/mfa/enroll", "a0"), "save": {"secret": "secret"}},
        {"request": _bearer("/auth/mfa/confirm", "a0", {"code": "{totp:secret}"})},
        {"request": _begin("a0")},
        {"request": _begin("a0", code="000000")},
        {"request": _begin("a0", code="{totp:secret}"), "save": {"c1": "challenge_id"}, "advance": 30},
        {"request": _begin("a0", code="{totp:secret}")},
        _register("c1", "p256", origin="http://localhost:5173"),
        {"request": _begin("a0", code="token-2"), "save": {"c2": "challenge_id"}},
        _register("c2", "p256", origin=ORIGIN, flags=FLAG_UP | FLAG_UV | FLAG_AT),
        {"request": _begin("a0", code="token-3"), "save": {"c3": "challenge_id"}},
        _register("c3", "p256", origin="http://localhost:5173", flags=FLAG_UP | FLAG_UV | FLAG_AT, counter=1),
        {"request": _login_begin("carol@example.com"), "save": {"d1": "challenge_id"}},
        _authenticate("d1", "p256", origin="http://localhost:5173", counter=2),
        {"request": _login_begin("carol@example.com"), "save": {"d2": "challenge_id"}},
        _authenticate("d2", "p256", origin="http://localhost:5173", counter=2, flags=FLAG_UP | FLAG_UV),
        {"request": _login_begin(), "save": {"d3": "challenge_id"}},
        {**_authenticate("d3", "p256", origin="http://localhost:5173", counter=3, flags=FLAG_UP | FLAG_UV), "advance": 61},
        {"request": _begin("a0", code="111111")},
        {"request": _begin("a0", code="222222")},
        {"request": _begin("a0", code="333333")},
        {"request": _begin("a0", code="444444")},
        {"request": _begin("a0", "wrong-password", code="555555")},
    ],
}
"""Carol has MFA: ``register/begin`` asks for the second factor. Origins are an
explicit list and user verification is required. The last steps spend the
``mfa:<id>`` budget (3 failures) that ``register/begin`` shares with
``/mfa/verify``; the password is checked before it."""

DISABLED: dict[str, Any] = {
    "name": "passkeys_disabled",
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_WEBAUTHN_RP_ID": RP_ID},
    "steps": [
        {"request": _post("/auth/signup", {"email": "dave@example.com", "password": PASSWORD}),
         "save": {"a0": "access_token"}},
        {"request": _begin("a0")},
        {"request": _login_begin()},
    ],
}
"""Without ``AUTH_WEBAUTHN_ENABLED`` the routes do not exist."""


REDIS_STATE: dict[str, Any] = {
    "challenge": _b64(b"\x07" * 32),
    "user_verification": "preferred",
    "note": "ceremônia",
}
"""A state for the Redis store; the accent pins ``json.dumps``'s ASCII escaping."""


class _RecordingRedis:
    """The two commands ``RedisWebAuthnChallengeStore`` sends, recorded."""

    def __init__(self) -> None:
        """Start empty."""
        self.values: dict[str, str] = {}
        self.commands: list[list[Any]] = []

    async def set(self, key: str, value: str, ex: int | None = None) -> None:
        """Record ``SET key value EX ex``."""
        self.commands.append(["SET", key, value, "EX", ex])
        self.values[key] = value

    async def getdel(self, key: str) -> str | None:
        """Record ``GETDEL key``."""
        self.commands.append(["GETDEL", key])
        return self.values.pop(key, None)


async def _record_redis_store() -> dict[str, Any]:
    """What the Redis store writes and reads back, for a custom namespace."""
    redis = _RecordingRedis()
    store = webauthn_module.RedisWebAuthnChallengeStore(redis, namespace="passkeys")
    await store.put("challenge-9", dict(REDIS_STATE), 120)
    first = await store.pop("challenge-9")
    second = await store.pop("challenge-9")
    return {
        "namespace": "passkeys",
        "challenge_id": "challenge-9",
        "ttl": 120,
        "state": REDIS_STATE,
        "commands": redis.commands,
        "first_pop": first,
        "second_pop": second,
    }


async def _record_all() -> dict[str, Any]:
    """Run every scenario, then the Redis store."""
    return {
        "scenarios": [await _run_scenario(scenario) for scenario in (PASSKEYS, MFA_ORIGINS, DISABLED)],
        "redis_store": await _record_redis_store(),
    }


PUBLIC_SUFFIX_LIST: pathlib.Path = (
    pathlib.Path(__file__).resolve().parent.parent
    / "crates"
    / "tempest-rust-sdk"
    / "src"
    / "auth"
    / "webauthn"
    / "public_suffix_list.dat"
)
"""Where the crate embeds the public suffix list ``fido2`` bundles."""


def write_public_suffix_list() -> None:
    """Copy ``fido2``'s ``public_suffix_list.dat`` next to the Rust origin check."""
    import fido2.rpid

    source = pathlib.Path(fido2.rpid.__file__).with_name("public_suffix_list.dat")
    PUBLIC_SUFFIX_LIST.write_bytes(source.read_bytes())


def record_auth_webauthn() -> dict[str, Any]:
    """Record every scenario.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "password": PASSWORD,
        "fixed_now": FIXED_NOW.isoformat(),
        "jwt": JWT_ENV,
        "secrets": list(SECRETS),
        **asyncio.run(_record_all()),
    }
