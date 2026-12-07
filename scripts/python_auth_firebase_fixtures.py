"""Record the Python SDK's ``FirebaseAuth`` for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_firebase.json``.

The real ``firebase_admin`` verifies every token: only the network and the
clock are faked. Two RSA keys are derived from a seeded generator (no key
material lives in the repository); the certificate endpoint is replaced at
``CertificateFetchRequest.__call__`` by a function that answers the X.509
certificates of both keys (``200``), or ``503`` while a step says
``"certs": "down"``. ``google.auth._helpers.utcnow`` is ``FIXED_NOW`` moved
by a step's ``advance``. The tokens are signed with PyJWT (RS256 is
deterministic), so the fixture carries them as they are, plus the JWKS of
the same keys, which the Rust side serves from a local server.

The app mounts the dependencies of :class:`FirebaseAuth` and
:class:`FirebaseUserResolver` (``ROUTES``); each step records the status
and the raw body.
"""

from __future__ import annotations

import asyncio
import base64
import datetime
import json
import os
import random
from typing import Any
from unittest import mock

import firebase_admin
import google.auth._helpers as google_helpers
import httpx
import jwt as pyjwt
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID
from fastapi import Depends, FastAPI
from firebase_admin import _token_gen

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.auth.firebase import FirebaseAuth, FirebaseIdentity, FirebaseUserResolver

PROJECT_ID: str = "demo-project"
"""The Firebase project the tokens are issued for."""

ISSUER: str = f"https://securetoken.google.com/{PROJECT_ID}"
"""The ``iss`` of a valid token."""

FIXED_NOW: datetime.datetime = datetime.datetime(2026, 1, 15, 12, 0, 0)
"""The clock of the first step (naive UTC, as ``google.auth`` reads it)."""

NOW: int = int(FIXED_NOW.replace(tzinfo=datetime.UTC).timestamp())
"""``FIXED_NOW`` in Unix seconds."""

CUSTOM_TOKEN_AUDIENCE: str = (
    "https://identitytoolkit.googleapis.com/google.identity.identitytoolkit.v1.IdentityToolkit"
)
"""The ``aud`` of a Firebase custom token, refused by ``verify_id_token``."""


def _is_probable_prime(candidate: int, rng: random.Random) -> bool:
    """Miller-Rabin with 40 seeded rounds.

    Args:
        candidate (int): The odd number to test.
        rng (random.Random): The seeded generator of witnesses.

    Returns:
        bool: Whether ``candidate`` is (very probably) prime.
    """
    for small in (3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37):
        if candidate % small == 0:
            return candidate == small
    exponent, shifts = candidate - 1, 0
    while exponent % 2 == 0:
        exponent //= 2
        shifts += 1
    for _ in range(40):
        witness = pow(rng.randrange(2, candidate - 1), exponent, candidate)
        if witness in (1, candidate - 1):
            continue
        for _ in range(shifts - 1):
            witness = pow(witness, 2, candidate)
            if witness == candidate - 1:
                break
        else:
            return False
    return True


def _prime(rng: random.Random, bits: int) -> int:
    """A ``bits``-bit prime with its two top bits set.

    Args:
        rng (random.Random): The seeded generator.
        bits (int): The size.

    Returns:
        int: The prime.
    """
    while True:
        candidate = rng.getrandbits(bits) | (3 << (bits - 2)) | 1
        if _is_probable_prime(candidate, rng):
            return candidate


def _key(seed: int) -> rsa.RSAPrivateKey:
    """A 2048-bit RSA key derived from ``seed``.

    Args:
        seed (int): The generator seed.

    Returns:
        rsa.RSAPrivateKey: The key.
    """
    rng = random.Random(seed)
    public_exponent: int = 65537
    while True:
        p, q = _prime(rng, 1024), _prime(rng, 1024)
        phi = (p - 1) * (q - 1)
        if p != q and phi % public_exponent != 0:
            break
    d = pow(public_exponent, -1, phi)
    numbers = rsa.RSAPrivateNumbers(
        p=p,
        q=q,
        d=d,
        dmp1=d % (p - 1),
        dmq1=d % (q - 1),
        iqmp=pow(q, -1, p),
        public_numbers=rsa.RSAPublicNumbers(public_exponent, p * q),
    )
    return numbers.private_key()


def _certificate(key: rsa.RSAPrivateKey) -> str:
    """A self-signed X.509 certificate of ``key``, in PEM.

    Args:
        key (rsa.RSAPrivateKey): The key.

    Returns:
        str: The certificate.
    """
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "securetoken.system.gserviceaccount.com")])
    certificate = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(1)
        .not_valid_before(datetime.datetime(2025, 1, 1, tzinfo=datetime.UTC))
        .not_valid_after(datetime.datetime(2035, 1, 1, tzinfo=datetime.UTC))
        .sign(key, hashes.SHA256())
    )
    return certificate.public_bytes(serialization.Encoding.PEM).decode()


def _b64url_uint(value: int) -> str:
    """A JWK integer: big-endian bytes, base64url without padding.

    Args:
        value (int): The integer.

    Returns:
        str: The encoding.
    """
    raw = value.to_bytes((value.bit_length() + 7) // 8, "big")
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def _jwk(kid: str, key: rsa.RSAPrivateKey) -> dict[str, str]:
    """The JWK of ``key``'s public half, as Google's JWKS endpoint lists it.

    Args:
        kid (str): The key id.
        key (rsa.RSAPrivateKey): The key.

    Returns:
        dict[str, str]: The JWK.
    """
    numbers = key.public_key().public_numbers()
    return {"kty": "RSA", "alg": "RS256", "use": "sig", "kid": kid, "n": _b64url_uint(numbers.n), "e": _b64url_uint(numbers.e)}


def _segment(value: Any) -> str:
    """A JWS segment of a JSON value or raw text.

    Args:
        value (Any): A ``str`` is encoded as is; anything else as JSON.

    Returns:
        str: The base64url segment, unpadded.
    """
    raw = value.encode() if isinstance(value, str) else json.dumps(value, separators=(",", ":")).encode()
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def _claims(**overrides: Any) -> dict[str, Any]:
    """The claims of a valid ID token, with ``overrides`` (``None`` drops).

    Args:
        **overrides (Any): Claims to set, or ``None`` to remove.

    Returns:
        dict[str, Any]: The claims.
    """
    claims: dict[str, Any] = {
        "iss": ISSUER,
        "aud": PROJECT_ID,
        "auth_time": NOW - 60,
        "user_id": "user-1",
        "sub": "user-1",
        "iat": NOW - 60,
        "exp": NOW + 3600,
        "email": "ada@example.com",
        "email_verified": True,
        "firebase": {"identities": {"email": ["ada@example.com"]}, "sign_in_provider": "password"},
    }
    for key, value in overrides.items():
        if value is None:
            claims.pop(key, None)
        else:
            claims[key] = value
    return claims


async def _record() -> dict[str, Any]:
    """Sign the tokens, replay the steps and record every answer.

    Returns:
        dict[str, Any]: The fixture.
    """
    keys: dict[str, rsa.RSAPrivateKey] = {"k1": _key(1), "k2": _key(2)}
    pems: dict[str, bytes] = {
        kid: key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
        for kid, key in keys.items()
    }
    certificates: dict[str, str] = {kid: _certificate(key) for kid, key in keys.items()}

    def sign(claims: Any, kid: Any = "k1", key: str = "k1", alg: str = "RS256", **header: Any) -> str:
        fields: dict[str, Any] = {"alg": alg, "typ": "JWT", **header}
        if kid is not None:
            fields["kid"] = kid
        signing_input = f"{_segment(fields)}.{_segment(claims)}"
        signature = pyjwt.get_algorithm_by_name("RS256").sign(signing_input.encode(), keys[key])
        return f"{signing_input}.{base64.urlsafe_b64encode(signature).rstrip(b'=').decode()}"

    valid: str = sign(_claims())
    tokens: dict[str, str] = {
        "valid": valid,
        "valid_k2": sign(_claims(sub="user-2", user_id="user-2"), kid="k2", key="k2"),
        "minimal": sign(_claims(email=None, email_verified=None, firebase=None, sub="ghost")),
        "phone": sign(
            _claims(email="", email_verified="yes", phone_number="+5511999990000", firebase={"sign_in_provider": "phone"}, sub="user-3")
        ),
        "odd_claims": sign(_claims(email=7, firebase="password", uid="spoofed", email_verified=0)),
        "expired": sign(_claims(exp=NOW - 1)),
        "expires_now": sign(_claims(exp=NOW)),
        "skew_expired": sign(_claims(exp=NOW - 20)),
        "too_early": sign(_claims(iat=NOW + 5)),
        "skew_early": sign(_claims(iat=NOW + 20)),
        "no_iat": sign(_claims(iat=None)),
        "no_exp": sign(_claims(exp=None)),
        "string_exp": sign(_claims(exp="soon")),
        "float_times": sign(_claims(iat=NOW - 0.5, exp=NOW + 0.5)),
        "wrong_aud": sign(_claims(aud="other-project")),
        "list_aud": sign(_claims(aud=[PROJECT_ID])),
        "custom_token": sign(_claims(aud=CUSTOM_TOKEN_AUDIENCE)),
        "wrong_iss": sign(_claims(iss="https://securetoken.google.com/other-project")),
        "no_sub": sign(_claims(sub=None)),
        "empty_sub": sign(_claims(sub="")),
        "int_sub": sign(_claims(sub=42)),
        "long_sub": sign(_claims(sub="x" * 129)),
        "max_sub": sign(_claims(sub="é" * 128)),
        "no_kid": sign(_claims(), kid=None),
        "empty_kid": sign(_claims(), kid=""),
        "int_kid": sign(_claims(), kid=5),
        "unknown_kid": sign(_claims(), kid="k9"),
        "wrong_key": sign(_claims(), kid="k1", key="k2"),
        "hs256": sign(_claims(), alg="HS256"),
        "tampered": valid.split(".")[0] + "." + _segment(_claims(sub="admin")) + "." + valid.split(".")[2],
        "two_segments": ".".join(valid.split(".")[:2]),
        "four_segments": valid + ".x",
        "garbage_payload": valid.split(".")[0] + "." + _segment("not json") + "." + valid.split(".")[2],
        "list_payload": valid.split(".")[0] + "." + _segment([1, 2]) + "." + valid.split(".")[2],
        "noisy_signature": valid.split(".")[0] + "." + valid.split(".")[1] + ".!!" + valid.split(".")[2],
    }
    certs_state: dict[str, str] = {"state": "up"}
    now: list[datetime.datetime] = [FIXED_NOW]

    def fetch(_self: Any, url: str, method: str = "GET", **_kwargs: Any) -> Any:
        body = json.dumps(certificates).encode()
        status = 503 if certs_state["state"] == "down" else 200
        return type("Response", (), {"status": status, "data": body, "headers": {}})()

    async def resolve(identity: FirebaseIdentity) -> dict[str, str] | None:
        if identity.uid == "ghost":
            return None
        return {"id": f"local-{identity.uid}"}

    app = FastAPI()
    register_exception_handlers(app)
    patches = [
        mock.patch.object(_token_gen.CertificateFetchRequest, "__call__", fetch),
        mock.patch.object(google_helpers, "utcnow", lambda: now[0]),
        mock.patch.dict(os.environ, {"FIREBASE_AUTH_EMULATOR_HOST": ""}),
    ]
    for patch in patches:
        patch.start()
    try:
        account: dict[str, str] = {
            "type": "service_account",
            "project_id": PROJECT_ID,
            "private_key_id": "k1",
            "private_key": pems["k1"].decode(),
            "client_email": f"firebase-adminsdk@{PROJECT_ID}.iam.gserviceaccount.com",
            "client_id": "1",
            "token_uri": "https://oauth2.googleapis.com/token",
        }
        auth = FirebaseAuth(credentials_json=json.dumps(account), app_name="contract")
        skew = FirebaseAuth(credentials_json=json.dumps(account), app_name="contract", clock_skew_seconds=30)
        disabled = FirebaseAuth(enabled=False)
        _mount(app, "", auth, FirebaseUserResolver(auth, resolve))
        _mount(app, "/skew", skew, FirebaseUserResolver(skew, resolve))
        _mount(app, "/disabled", disabled, FirebaseUserResolver(disabled, resolve))
        steps: list[dict[str, Any]] = []
        transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in STEPS:
                now[0] = now[0] + datetime.timedelta(seconds=step.get("advance", 0))
                certs_state["state"] = step.get("certs", "up")
                headers: dict[str, str] = {}
                if "token" in step:
                    headers["authorization"] = f"Bearer {tokens[step['token']]}"
                if "authorization" in step:
                    headers["authorization"] = step["authorization"]
                response = await client.get(step["path"], headers=headers)
                steps.append({**step, "status": response.status_code, "body": response.text})
    finally:
        for patch in reversed(patches):
            patch.stop()
        firebase_admin.delete_app(firebase_admin.get_app("contract"))
    return {
        "project_id": PROJECT_ID,
        "now": NOW,
        "jwks": {"keys": [_jwk(kid, key) for kid, key in keys.items()]},
        "tokens": tokens,
        "steps": steps,
    }


def _identity(identity: FirebaseIdentity | None) -> dict[str, Any] | None:
    """The JSON a route answers for an identity.

    Args:
        identity (FirebaseIdentity | None): The identity, or ``None``.

    Returns:
        dict[str, Any] | None: Every field, ``claims`` as a plain dict.
    """
    if identity is None:
        return None
    return {
        "uid": identity.uid,
        "email": identity.email,
        "email_verified": identity.email_verified,
        "phone_number": identity.phone_number,
        "provider": identity.provider,
        "claims": dict(identity.claims),
    }


def _mount(app: FastAPI, prefix: str, auth: FirebaseAuth, users: FirebaseUserResolver[dict[str, str]]) -> None:
    """Mount the dependencies of ``auth`` and ``users`` under ``prefix``.

    Args:
        app (FastAPI): The application.
        prefix (str): The route prefix.
        auth (FirebaseAuth): The authenticator.
        users (FirebaseUserResolver[dict[str, str]]): The user resolver.
    """

    @app.get(f"{prefix}/identity")
    async def identity(value: FirebaseIdentity = Depends(auth.get_identity)) -> Any:
        return _identity(value)

    @app.get(f"{prefix}/optional")
    async def optional(value: FirebaseIdentity | None = Depends(auth.get_optional_identity)) -> Any:
        return {"identity": _identity(value)}

    @app.get(f"{prefix}/uid")
    async def uid(value: str = Depends(auth.get_uid)) -> Any:
        return {"uid": value}

    @app.get(f"{prefix}/user")
    async def user(value: dict[str, str] = Depends(users.get_user)) -> Any:
        return value

    @app.get(f"{prefix}/optional-user")
    async def optional_user(value: dict[str, str] | None = Depends(users.get_optional_user)) -> Any:
        return {"user": value}


def _step(path: str, token: str | None = None, **extra: Any) -> dict[str, Any]:
    """A step: ``GET path`` with the bearer of fixture token ``token``.

    Args:
        path (str): The request path.
        token (str | None): The token name, or ``None`` for no header.
        **extra (Any): ``advance``, ``certs`` or ``authorization``.

    Returns:
        dict[str, Any]: The step.
    """
    step: dict[str, Any] = {"path": path}
    if token is not None:
        step["token"] = token
    step.update(extra)
    return step


REFUSED: list[str] = [
    "expired",
    "too_early",
    "no_iat",
    "no_exp",
    "string_exp",
    "wrong_aud",
    "list_aud",
    "custom_token",
    "wrong_iss",
    "no_sub",
    "empty_sub",
    "int_sub",
    "long_sub",
    "no_kid",
    "empty_kid",
    "int_kid",
    "unknown_kid",
    "wrong_key",
    "hs256",
    "tampered",
    "two_segments",
    "four_segments",
    "garbage_payload",
    "list_payload",
]
"""Tokens ``/identity`` refuses (or, for ``string_exp``, fails on)."""

STEPS: list[dict[str, Any]] = [
    _step("/identity"),
    _step("/identity", authorization="Basic abc"),
    _step("/identity", "valid"),
    _step("/identity", "valid_k2"),
    _step("/identity", "minimal"),
    _step("/identity", "phone"),
    _step("/identity", "odd_claims"),
    _step("/identity", "float_times"),
    _step("/identity", "max_sub"),
    _step("/identity", "expires_now"),
    _step("/identity", "noisy_signature"),
    *[_step("/identity", token) for token in REFUSED],
    _step("/identity", "valid", certs="down"),
    _step("/identity", "two_segments", certs="down"),
    _step("/uid"),
    _step("/uid", "valid"),
    _step("/uid", "expired"),
    _step("/optional"),
    _step("/optional", "valid"),
    _step("/optional", "expired"),
    _step("/optional", "tampered"),
    _step("/optional", "string_exp"),
    _step("/optional", "valid", certs="down"),
    _step("/user"),
    _step("/user", "valid"),
    _step("/user", "minimal"),
    _step("/user", "expired"),
    _step("/optional-user"),
    _step("/optional-user", "valid"),
    _step("/optional-user", "minimal"),
    _step("/optional-user", "wrong_key"),
    _step("/skew/identity", "skew_expired"),
    _step("/skew/identity", "skew_early"),
    _step("/skew/identity", "expired"),
    _step("/skew/identity", "valid", advance=3600 + 30),
    _step("/skew/identity", "valid", advance=1),
    _step("/identity", "valid"),
    _step("/disabled/identity"),
    _step("/disabled/identity", "valid"),
    _step("/disabled/optional"),
    _step("/disabled/uid", "valid"),
    _step("/disabled/user", "valid"),
    _step("/disabled/optional-user"),
]
"""The requests, in order, against one app."""


def record_auth_firebase() -> dict[str, Any]:
    """Record the Firebase fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
