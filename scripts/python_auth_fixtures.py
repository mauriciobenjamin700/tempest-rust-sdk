"""Record the Python SDK's password and JWT utilities for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth.json``:

* ``policy``: ``check_password_policy`` on every case, violation or ``None``.
* ``bcrypt``: hashes made by Python and what ``PasswordUtils.verify``
  answers for each candidate, with and without the legacy truncation.
* ``encode``: tokens ``JWTUtils.encode`` makes with the clock frozen at
  ``NOW``, compared byte for byte.
* ``decode``: tokens crafted around every PyJWT rule, and whether
  ``JWTUtils.decode`` returns the payload, raises ``TOKEN_EXPIRED`` or
  ``INVALID_TOKEN``. Times are fixed (2001 and 2286), far from the real clock.
"""

import base64
import datetime
import hashlib
import hmac
import json
from typing import Any
from unittest import mock

import jwt as pyjwt

from tempest_fastapi_sdk.exceptions.jwt import ExpiredTokenException, InvalidTokenException
from tempest_fastapi_sdk.utils import jwt as jwt_module
from tempest_fastapi_sdk.utils import password as password_module
from tempest_fastapi_sdk.utils.jwt import JWTUtils
from tempest_fastapi_sdk.utils.password import PasswordPolicy, PasswordUtils, check_password_policy

SECRET: str = "s3cret-key-with-at-least-32-bytes!!"
"""HMAC key of every token."""

NOW: int = 1_900_000_000
"""The frozen clock of the encode cases (2030-03-17)."""

FAR: int = 10 ** 10
"""An ``exp`` far in the future (2286)."""

FIXED_SALT: bytes = b"$2b$04$" + b"tempestrustsdkfixturee"
"""A fixed bcrypt salt, so the recorded hashes are stable."""

PAST: int = 1_000_000_000
"""An instant long gone (2001), so the fixture does not depend on the clock."""

POLICY_CASES: list[tuple[str, dict[str, Any]]] = [
    ("short", {}),
    ("longenough", {}),
    ("x" * 73, {}),
    ("é" * 37, {}),
    ("é" * 36, {}),
    ("abc", {"min_length": 3}),
    ("abc", {"min_length": 3, "require_complexity": True}),
    ("abcdefgh", {"require_complexity": True}),
    ("Abcdefg1", {"require_complexity": True}),
    ("Abcdefg1!", {"require_complexity": True}),
    ("ABCDEFG1!", {"require_complexity": True}),
    ("Ábcdéfg1 ", {"require_complexity": True}),
    ("Abcdefg²!", {"require_complexity": True}),
    ("Abcdefg½!", {"require_complexity": True}),
    ("Abcdefgh1", {"require_complexity": True, "max_bytes": 8}),
    ("😀😀😀😀😀😀😀😀", {"require_complexity": True}),
    ("Aa1!", {"min_length": 2, "require_complexity": True}),
]
"""Passwords and policy arguments."""


def record_policy() -> list[dict[str, Any]]:
    """Run every policy case.

    Returns:
        list[dict[str, Any]]: One entry per case, with the violation or
        ``None``.
    """
    cases: list[dict[str, Any]] = []
    for password, kwargs in POLICY_CASES:
        violation = check_password_policy(password, PasswordPolicy(**kwargs))
        cases.append(
            {
                "password": password,
                "policy": {**{"min_length": 8, "max_bytes": 72, "require_complexity": False}, **kwargs},
                "violation": None
                if violation is None
                else {"message": violation.message, "details": violation.details, "code": str(violation.code)},
            }
        )
    return cases


def record_bcrypt() -> dict[str, Any]:
    """Hash with Python and verify candidates.

    Returns:
        dict[str, Any]: The hashes and the verify outcomes.
    """
    utils = PasswordUtils(rounds=4)
    plains: list[str] = ["correct horse", "sénha-çom-acento", "a" * 72]
    with mock.patch.object(password_module._bcrypt, "gensalt", return_value=FIXED_SALT):
        hashes: dict[str, str] = {plain: utils.hash(plain) for plain in plains}
    candidates: list[tuple[str, str]] = [
        ("correct horse", "correct horse"),
        ("correct horse", "correct horsE"),
        ("sénha-çom-acento", "sénha-çom-acento"),
        ("a" * 72, "a" * 72),
        ("a" * 72, "a" * 80),
    ]
    verify: list[dict[str, Any]] = []
    for truncate in (True, False):
        checker = PasswordUtils(rounds=4, truncate_legacy_bcrypt=truncate)
        for stored, candidate in candidates:
            verify.append(
                {
                    "hash": hashes[stored],
                    "candidate": candidate,
                    "truncate": truncate,
                    "expected": checker.verify(candidate, hashes[stored]),
                }
            )
        for malformed in ("", "not-a-hash", "$2b$04$short"):
            verify.append(
                {
                    "hash": malformed,
                    "candidate": "x",
                    "truncate": truncate,
                    "expected": checker.verify("x", malformed),
                }
            )
    return {"verify": verify}


def _b64(data: bytes) -> str:
    """Encode URL-safe base64 without padding.

    Args:
        data (bytes): The raw bytes.

    Returns:
        str: The encoded segment.
    """
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


def _signed(header_segment: str, payload_segment: str, digest: Any = hashlib.sha256) -> str:
    """Sign two raw segments with ``SECRET``.

    Args:
        header_segment (str): The encoded header.
        payload_segment (str): The encoded payload.
        digest (Any): The hash of the HMAC.

    Returns:
        str: The compact token.
    """
    signing_input: bytes = f"{header_segment}.{payload_segment}".encode()
    signature: bytes = hmac.new(SECRET.encode(), signing_input, digest).digest()
    return f"{header_segment}.{payload_segment}.{_b64(signature)}"


def _raw(header: Any, payload: Any) -> str:
    """Sign a header and a payload serialized as given.

    Args:
        header (Any): The header, any JSON value.
        payload (Any): The payload, any JSON value, or ``bytes`` to send
            verbatim.

    Returns:
        str: The compact token.
    """
    header_bytes: bytes = json.dumps(header, separators=(",", ":")).encode()
    payload_bytes: bytes = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
    return _signed(_b64(header_bytes), _b64(payload_bytes))


def decode_cases() -> list[dict[str, Any]]:
    """Build every decode case.

    Returns:
        list[dict[str, Any]]: Token, issuer and algorithm of each case.
    """
    past: int = PAST
    valid: str = pyjwt.encode({"sub": "42", "exp": FAR}, SECRET, algorithm="HS256")
    head, body, signature = valid.split(".")
    tampered: str = f"{head}.{body}.{signature[:-2]}{'AA' if signature[-2:] != 'AA' else 'BB'}"
    alphabet: str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    loose_last: str = alphabet[alphabet.index(signature[-1]) ^ 1]
    non_canonical: str = f"{head}.{body}.{signature[:-1]}{loose_last}"
    cases: list[tuple[str, str, str | None, str]] = [
        ("valid", valid, None, "HS256"),
        ("no exp", pyjwt.encode({"sub": "42"}, SECRET, algorithm="HS256"), None, "HS256"),
        ("expired", pyjwt.encode({"exp": past}, SECRET, algorithm="HS256"), None, "HS256"),
        ("exp as digit string", _raw({"alg": "HS256", "typ": "JWT"}, {"exp": str(FAR)}), None, "HS256"),
        ("exp as float", _raw({"alg": "HS256", "typ": "JWT"}, {"exp": FAR + 0.9}), None, "HS256"),
        ("exp as true", _raw({"alg": "HS256", "typ": "JWT"}, {"exp": True}), None, "HS256"),
        ("exp as text", _raw({"alg": "HS256", "typ": "JWT"}, {"exp": "soon"}), None, "HS256"),
        ("exp null", _raw({"alg": "HS256", "typ": "JWT"}, {"exp": None}), None, "HS256"),
        ("iat in the future", pyjwt.encode({"iat": FAR, "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("iat as text", _raw({"alg": "HS256"}, {"iat": "x", "exp": FAR}), None, "HS256"),
        ("nbf in the future", pyjwt.encode({"nbf": FAR, "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("nbf future and expired", pyjwt.encode({"nbf": FAR, "exp": past}, SECRET, algorithm="HS256"), None, "HS256"),
        ("iat past nbf past", pyjwt.encode({"iat": past, "nbf": past, "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("aud without audience", pyjwt.encode({"aud": "api", "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("empty aud", pyjwt.encode({"aud": "", "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("sub as int", _raw({"alg": "HS256", "typ": "JWT"}, {"sub": 42, "exp": FAR}), None, "HS256"),
        ("jti as int", _raw({"alg": "HS256", "typ": "JWT"}, {"jti": 7, "exp": FAR}), None, "HS256"),
        ("issuer matches", pyjwt.encode({"iss": "tempest", "exp": FAR}, SECRET, algorithm="HS256"), "tempest", "HS256"),
        ("issuer missing", pyjwt.encode({"exp": FAR}, SECRET, algorithm="HS256"), "tempest", "HS256"),
        ("issuer differs", pyjwt.encode({"iss": "other", "exp": FAR}, SECRET, algorithm="HS256"), "tempest", "HS256"),
        ("iss ignored without issuer", pyjwt.encode({"iss": "other", "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("issuer and expired", pyjwt.encode({"iss": "other", "exp": past}, SECRET, algorithm="HS256"), "tempest", "HS256"),
        ("hs512 token, hs256 expected", pyjwt.encode({"exp": FAR}, SECRET, algorithm="HS512"), None, "HS256"),
        ("hs512", pyjwt.encode({"exp": FAR, "role": "admin"}, SECRET, algorithm="HS512"), None, "HS512"),
        ("hs384", pyjwt.encode({"exp": FAR}, SECRET, algorithm="HS384"), None, "HS384"),
        ("alg none", f"{_b64(b'{\"alg\":\"none\"}')}.{_b64(b'{}')}.", None, "HS256"),
        ("tampered signature", tampered, None, "HS256"),
        ("non-canonical signature bits", non_canonical, None, "HS256"),
        ("wrong key", pyjwt.encode({"exp": FAR}, "another-secret-key-of-32-bytes-ok!", algorithm="HS256"), None, "HS256"),
        ("expired with wrong key", pyjwt.encode({"exp": past}, "another-secret-key-of-32-bytes-ok!", algorithm="HS256"), None, "HS256"),
        ("two segments", f"{head}.{body}", None, "HS256"),
        ("garbage", "not a token", None, "HS256"),
        ("empty", "", None, "HS256"),
        ("padded segments", f"{head}=.{body}.{signature}", None, "HS256"),
        ("junk in segment", f"{head}!.{body}.{signature}", None, "HS256"),
        ("payload not an object", _raw({"alg": "HS256"}, [1, 2]), None, "HS256"),
        ("payload not json", _raw({"alg": "HS256"}, b"{nope"), None, "HS256"),
        ("header not an object", _raw("HS256", {"exp": FAR}), None, "HS256"),
        ("header without alg", _raw({"typ": "JWT"}, {"exp": FAR}), None, "HS256"),
        ("kid as int", _raw({"alg": "HS256", "kid": 1}, {"exp": FAR}), None, "HS256"),
        ("kid as text", _raw({"alg": "HS256", "kid": "k1"}, {"exp": FAR}), None, "HS256"),
        ("crit unknown", _raw({"alg": "HS256", "crit": ["exp"], "exp": 1}, {"exp": FAR}), None, "HS256"),
        ("crit b64 true", _raw({"alg": "HS256", "crit": ["b64"], "b64": True}, {"exp": FAR}), None, "HS256"),
        ("b64 false", _signed(_b64(b'{"alg":"HS256","crit":["b64"],"b64":false}'), ""), None, "HS256"),
        ("unicode payload", pyjwt.encode({"name": "José ☃", "exp": FAR}, SECRET, algorithm="HS256"), None, "HS256"),
        ("duplicate key", _raw({"alg": "HS256"}, b'{"exp": 1, "exp": 9999999999, "sub": "a"}'), None, "HS256"),
    ]
    recorded: list[dict[str, Any]] = []
    for name, token, issuer, algorithm in cases:
        utils = JWTUtils(SECRET, algorithm=algorithm, issuer=issuer)
        try:
            outcome: dict[str, Any] = {"ok": utils.decode(token)}
        except ExpiredTokenException:
            outcome = {"error": "TOKEN_EXPIRED"}
        except InvalidTokenException:
            outcome = {"error": "INVALID_TOKEN"}
        recorded.append({"name": name, "token": token, "issuer": issuer, "algorithm": algorithm, **outcome})
    return recorded


class _FrozenDatetime(datetime.datetime):
    """``datetime`` whose ``now`` is ``NOW``."""

    @classmethod
    def now(cls, tz: datetime.tzinfo | None = None) -> "_FrozenDatetime":
        """Return the frozen instant.

        Args:
            tz (datetime.tzinfo | None): Ignored; the instant is UTC.

        Returns:
            _FrozenDatetime: ``NOW`` in UTC.
        """
        return cls.fromtimestamp(NOW, datetime.UTC)


def encode_cases() -> list[dict[str, Any]]:
    """Encode with the clock frozen at ``NOW``.

    Returns:
        list[dict[str, Any]]: Arguments and token of each case.
    """
    cases: list[dict[str, Any]] = [
        {"payload": {"sub": "42"}, "ttl_seconds": None, "issuer": None, "algorithm": "HS256"},
        {"payload": {"sub": "42", "roles": ["admin"], "meta": {"a": 1}}, "ttl_seconds": 900, "issuer": None, "algorithm": "HS256"},
        {"payload": {"name": "José ☃"}, "ttl_seconds": 60, "issuer": "tempest", "algorithm": "HS384"},
        {"payload": {"iss": "custom", "exp": 1}, "ttl_seconds": 60, "issuer": "tempest", "algorithm": "HS512"},
        {"payload": {"sub": "zero"}, "ttl_seconds": 0, "issuer": None, "algorithm": "HS256"},
        {"payload": {"sub": "negative"}, "ttl_seconds": -30, "issuer": None, "algorithm": "HS256"},
    ]
    with mock.patch.object(jwt_module, "datetime", _FrozenDatetime):
        for case in cases:
            utils = JWTUtils(SECRET, algorithm=case["algorithm"], issuer=case["issuer"])
            ttl = None if case["ttl_seconds"] is None else datetime.timedelta(seconds=case["ttl_seconds"])
            case["token"] = utils.encode(case["payload"], ttl=ttl)
    return cases


def record_auth() -> dict[str, Any]:
    """Record every auth case.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "secret": SECRET,
        "now": NOW,
        "policy": record_policy(),
        "bcrypt": record_bcrypt(),
        "encode": encode_cases(),
        "decode": decode_cases(),
    }
