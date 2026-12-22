"""Record ``tests/fixtures/oidc_verifier.json`` from the Python SDK.

Replays :class:`~tempest_fastapi_sdk.api.oidc_verifier.OIDCTokenVerifier`
against a scripted JWK Set served by ``FakeHttp`` (``scripts/python_http_fixtures.py``),
with the verifier's monotonic clock faked. Every key is derived from a
seeded generator and every signature is deterministic (PKCS#1 v1.5,
Ed25519, RFC 6979 ECDSA, and PSS with a fixed salt), so the fixture is
the same on every run.

Recorded, per scenario: the replies of ``/jwks``, the verifier options,
the steps (``{"advance": seconds}`` or ``{"token": name, "audiences": [...]}``),
and per verification the claims or the refusal plus how many times the
key set was fetched. Also recorded: the configuration errors and
:class:`~tempest_fastapi_sdk.api.oauth.OIDCProvider` with a
``token_verifier`` (``verify_token_audience`` and ``fetch_user``).
"""

from __future__ import annotations

import asyncio
import base64
import hashlib
import json
import random
from typing import Any

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, padding, rsa
from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature
from python_auth_firebase_fixtures import _key as _rsa_key
from python_http_fixtures import FakeHttp
from python_ports import closed_port

from tempest_fastapi_sdk.api.oauth import OAuthTokens, OIDCProvider
from tempest_fastapi_sdk.api.oidc_verifier import OIDCTokenVerifier
from tempest_fastapi_sdk.exceptions.base import AppException

ISSUER: str = "https://idp.example.com/realms/main"
"""The realm every token claims to come from."""

START: float = 1000.0
"""The fake monotonic clock's first reading."""

FUTURE: int = 4_102_444_800
"""2100-01-01: an ``exp`` (or ``nbf``/``iat``) far ahead of any run."""

PAST: int = 946_684_800
"""2000-01-01: an ``exp`` long gone, an ``iat`` long issued."""

RSA_A: rsa.RSAPrivateKey = _rsa_key(301)
RSA_B: rsa.RSAPrivateKey = _rsa_key(302)
EC_KEY: ec.EllipticCurvePrivateKey = ec.derive_private_key(
    random.Random(303).getrandbits(250) | 1,
    ec.SECP256R1(),
)
ED_KEY: ed25519.Ed25519PrivateKey = ed25519.Ed25519PrivateKey.from_private_bytes(
    random.Random(304).randbytes(32),
)
PSS_SALT: bytes = bytes(range(32))
"""The fixed PSS salt (the digest size of SHA-256)."""


def _b64(data: bytes) -> str:
    """Base64url without padding."""
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def _uint(value: int) -> str:
    """A JWK unsigned integer."""
    return _b64(value.to_bytes(max(1, (value.bit_length() + 7) // 8), "big"))


def _rsa_jwk(key: rsa.RSAPrivateKey, **extra: Any) -> dict[str, Any]:
    """The public JWK of an RSA key."""
    numbers = key.public_key().public_numbers()
    return {"kty": "RSA", **extra, "n": _uint(numbers.n), "e": _uint(numbers.e)}


def _ec_jwk(**extra: Any) -> dict[str, Any]:
    """The public JWK of :data:`EC_KEY`."""
    numbers = EC_KEY.public_key().public_numbers()
    return {
        "kty": "EC",
        "crv": "P-256",
        **extra,
        "x": _b64(numbers.x.to_bytes(32, "big")),
        "y": _b64(numbers.y.to_bytes(32, "big")),
    }


def _ed_jwk(**extra: Any) -> dict[str, Any]:
    """The public JWK of :data:`ED_KEY`."""
    raw = ED_KEY.public_key().public_bytes_raw()
    return {"kty": "OKP", "crv": "Ed25519", **extra, "x": _b64(raw)}


def _mgf1(seed: bytes, length: int) -> bytes:
    """MGF1 with SHA-256 (RFC 8017, B.2.1)."""
    output = b""
    counter = 0
    while len(output) < length:
        output += hashlib.sha256(seed + counter.to_bytes(4, "big")).digest()
        counter += 1
    return output[:length]


def _pss_sign(key: rsa.RSAPrivateKey, message: bytes) -> bytes:
    """RSASSA-PSS with SHA-256 and :data:`PSS_SALT` (RFC 8017, 8.1.1)."""
    numbers = key.private_numbers()
    modulus = numbers.public_numbers.n
    em_bits = modulus.bit_length() - 1
    em_len = (em_bits + 7) // 8
    digest = hashlib.sha256(message).digest()
    hashed = hashlib.sha256(b"\0" * 8 + digest + PSS_SALT).digest()
    block = b"\0" * (em_len - len(PSS_SALT) - len(hashed) - 2) + b"\x01" + PSS_SALT
    masked = bytearray(a ^ b for a, b in zip(block, _mgf1(hashed, em_len - len(hashed) - 1), strict=True))
    masked[0] &= 0xFF >> (8 * em_len - em_bits)
    encoded = int.from_bytes(bytes(masked) + hashed + b"\xbc", "big")
    return pow(encoded, numbers.d, modulus).to_bytes((modulus.bit_length() + 7) // 8, "big")


def _sign(alg: str, key: Any, message: bytes) -> bytes:
    """A JWS signature of ``message``."""
    if alg.startswith("RS"):
        digest = {"RS256": hashes.SHA256(), "RS384": hashes.SHA384(), "RS512": hashes.SHA512()}[alg]
        return bytes(key.sign(message, padding.PKCS1v15(), digest))
    if alg == "PS256":
        return _pss_sign(key, message)
    if alg == "ES256":
        r, s = decode_dss_signature(key.sign(message, ec.ECDSA(hashes.SHA256(), deterministic_signing=True)))
        return r.to_bytes(32, "big") + s.to_bytes(32, "big")
    return bytes(key.sign(message))


def _compact(value: Any) -> bytes:
    """Compact JSON."""
    return json.dumps(value, separators=(",", ":")).encode()


def _token(
    header: dict[str, Any],
    payload: Any,
    *,
    key: Any = RSA_A,
    alg: str | None = None,
    raw_payload: bytes | None = None,
    trim: int = 0,
) -> str:
    """A signed compact JWS."""
    head = _b64(_compact(header))
    body = _b64(raw_payload if raw_payload is not None else _compact(payload))
    signing_input = f"{head}.{body}".encode()
    signature = _sign(alg or header["alg"], key, signing_input)
    return f"{head}.{body}.{_b64(signature[: len(signature) - trim])}"


def _claims(**changes: Any) -> dict[str, Any]:
    """The base access-token claims with ``changes`` (``...`` drops one)."""
    claims: dict[str, Any] = {
        "iss": ISSUER,
        "sub": "user-1",
        "aud": "account",
        "azp": "web",
        "exp": FUTURE,
        "iat": PAST,
        "email": "ana@x.com",
        "name": "Ana",
    }
    for name, value in changes.items():
        if value is ...:
            claims.pop(name, None)
        else:
            claims[name] = value
    return claims


def _rs(kid: Any = "rsa-1", **changes: Any) -> str:
    """An RS256 token of :data:`RSA_A` with ``kid``."""
    return _token({"alg": "RS256", "typ": "JWT", "kid": kid}, _claims(**changes))


def _tokens() -> dict[str, str]:
    """Every token the scenarios present, by name."""
    header = _b64(_compact({"alg": "RS256", "kid": "rsa-1"}))
    body = _b64(_compact(_claims()))
    good = _rs()
    signature = good.rsplit(".", 1)[1]
    return {
        "ok_rs256": good,
        "ok_noalg": _rs("rsa-noalg"),
        "ok_ps256": _token({"alg": "PS256", "kid": "pss-1"}, _claims()),
        "ok_es256": _token({"alg": "ES256", "kid": "ec-1"}, _claims(), key=EC_KEY),
        "ok_eddsa": _token({"alg": "EdDSA", "kid": "ed-1"}, _claims(), key=ED_KEY),
        "rotated": _token({"alg": "RS256", "kid": "rsa-2"}, _claims(), key=RSA_B),
        "rs384_on_rs256_key": _token({"alg": "RS384", "kid": "rsa-noalg"}, _claims()),
        "rs256_on_hmac_key": _rs("hmac-1"),
        "es256_short_signature": _token({"alg": "ES256", "kid": "ec-1"}, _claims(), key=EC_KEY, trim=1),
        "forged": _token({"alg": "RS256", "kid": "rsa-1"}, _claims(), key=RSA_B),
        "kid_junk": _rs("junk"),
        "kid_ec_short": _rs("ec-short"),
        "kid_rsa_oaep": _rs("rsa-oaep"),
        "kid_enc": _rs("enc-1"),
        "kid_nobody": _rs("nobody"),
        "kid_p384_short": _token({"alg": "ES256", "kid": "p384-short"}, _claims(), key=EC_KEY),
        "not_a_jwt": "x",
        "two_segments": f"{header}.{body}",
        "header_not_json": f"{_b64(b'{nope')}.{body}.{signature}",
        "header_array": f"{_b64(b'[1]')}.{body}.{signature}",
        "signature_bad_length": f"{header}.{body}.a",
        "signature_not_canonical": f"{header}.{body}.{signature[:-1]}{'B' if signature[-1] == 'A' else 'A'}",
        "padded_header": f"{_b64(_compact({'alg': 'RS256', 'kid': 'rsa-1'}))}==.{body}.{signature}",
        "kid_number": _rs(7),
        "crit_unknown": _token({"alg": "RS256", "kid": "rsa-1", "crit": ["exp"], "exp": 1}, _claims()),
        "crit_missing": _token({"alg": "RS256", "kid": "rsa-1", "crit": ["b64"]}, _claims()),
        "detached": f"{_b64(_compact({'alg': 'RS256', 'kid': 'rsa-1', 'b64': False, 'crit': ['b64']}))}..{signature}",
        "alg_missing": _token({"kid": "rsa-1"}, _claims(), alg="RS256"),
        "alg_none": _token({"alg": "none", "kid": "rsa-1"}, _claims(), alg="RS256"),
        "alg_hs256": _token({"alg": "HS256", "kid": "rsa-1"}, _claims(), alg="RS256"),
        "no_kid": _token({"alg": "RS256"}, _claims()),
        "empty_kid": _rs(""),
        "expired": _rs(exp=PAST),
        "exp_missing": _rs(exp=...),
        "exp_null": _rs(exp=None),
        "exp_text": _rs(exp=str(FUTURE)),
        "exp_float": _rs(exp=FUTURE + 0.9),
        "exp_true": _rs(exp=True),
        "exp_word": _rs(exp="soon"),
        "sub_missing": _rs(sub=...),
        "sub_number": _rs(sub=7),
        "iss_missing": _rs(iss=...),
        "iss_other": _rs(iss="https://evil.example.com"),
        "iss_number": _rs(iss=7),
        "jti_number": _rs(jti=7),
        "jti_text": _rs(jti="j-1"),
        "nbf_future": _rs(nbf=FUTURE),
        "nbf_word": _rs(nbf="later"),
        "iat_future": _rs(iat=FUTURE),
        "iat_word": _rs(iat="then"),
        "payload_array": _token({"alg": "RS256", "kid": "rsa-1"}, [1, 2]),
        "payload_not_json": _token({"alg": "RS256", "kid": "rsa-1"}, None, raw_payload=b"{nope"),
        "aud_other": _rs(aud="other", azp="other"),
        "azp_mobile": _rs(aud="account", azp="mobile"),
        "aud_list": _rs(aud=["account", "web"], azp=...),
        "only_sub": _rs(email=..., name=..., preferred_username="ana", email_verified="true"),
    }


def _main_jwks() -> dict[str, Any]:
    """The realm's key set: usable keys and every kind the parser skips."""
    return {
        "keys": [
            _rsa_jwk(RSA_B, kid="rsa-1", use="sig", alg="RS256"),
            _rsa_jwk(RSA_A, kid="rsa-1", use="sig", alg="RS256"),
            _rsa_jwk(RSA_A, kid="rsa-noalg"),
            _rsa_jwk(RSA_A, kid="pss-1", use="sig", alg="PS256"),
            _ec_jwk(kid="ec-1"),
            _ed_jwk(kid="ed-1", alg="EdDSA"),
            {"kty": "oct", "kid": "hmac-1", "k": _b64(b"secret")},
            _rsa_jwk(RSA_A, kid="enc-1", use="enc"),
            _rsa_jwk(RSA_A, use="sig"),
            {"kid": "junk"},
            {**_ec_jwk(kid="ec-short"), "x": _b64(b"short")},
            _rsa_jwk(RSA_A, kid="rsa-oaep", alg="RSA-OAEP"),
            _ec_jwk(kid="ec-rs", alg="RS256"),
            {**_ec_jwk(kid="p384-short"), "crv": "P-384"},
        ],
    }


def _json(body: Any, status: int = 200) -> dict[str, Any]:
    """A JSON reply."""
    return {"status": status, "headers": [["content-type", "application/json"]], "body": json.dumps(body)}


ALL_ALGORITHMS: list[str] = ["RS256", "RS384", "PS256", "ES256", "EdDSA"]


def _scenarios() -> list[dict[str, Any]]:
    """Every verifier scenario."""
    main = _json(_main_jwks())
    only_a = _json({"keys": [_rsa_jwk(RSA_A, kid="rsa-1")]})
    only_b = _json({"keys": [_rsa_jwk(RSA_B, kid="rsa-2")]})
    web = ["web"]

    def steps(*names: str, audiences: list[str] | None = None) -> list[dict[str, Any]]:
        return [{"token": name, "audiences": audiences if audiences is not None else web} for name in names]

    def failure(name: str, reply: dict[str, Any] | None, **extra: Any) -> dict[str, Any]:
        return {"name": name, "options": {}, "jwks": [reply] if reply else [], **extra, "steps": steps("ok_rs256")}

    return [
        {
            "name": "every algorithm and every skipped key",
            "options": {"algorithms": ALL_ALGORITHMS},
            "jwks": [main],
            "steps": steps(
                "ok_rs256",
                "ok_noalg",
                "ok_ps256",
                "ok_es256",
                "ok_eddsa",
                "rs384_on_rs256_key",
                "rs256_on_hmac_key",
                "es256_short_signature",
                "forged",
                "kid_junk",
                "kid_ec_short",
                "kid_rsa_oaep",
                "kid_enc",
                "kid_nobody",
                "kid_p384_short",
            ),
        },
        {
            "name": "header refusals fetch nothing",
            "options": {},
            "jwks": [main],
            "steps": steps(
                "not_a_jwt",
                "two_segments",
                "header_not_json",
                "header_array",
                "signature_bad_length",
                "signature_not_canonical",
                "padded_header",
                "kid_number",
                "crit_unknown",
                "crit_missing",
                "alg_missing",
                "alg_none",
                "alg_hs256",
                "no_kid",
                "empty_kid",
                "ok_es256",
            ),
        },
        {
            "name": "claims",
            "options": {},
            "jwks": [main],
            "steps": steps(
                "detached",
                "expired",
                "exp_missing",
                "exp_null",
                "exp_text",
                "exp_float",
                "exp_true",
                "exp_word",
                "sub_missing",
                "sub_number",
                "iss_missing",
                "iss_other",
                "iss_number",
                "jti_number",
                "jti_text",
                "nbf_future",
                "nbf_word",
                "iat_future",
                "iat_word",
                "payload_array",
                "payload_not_json",
            ),
        },
        {
            "name": "audiences",
            "options": {},
            "jwks": [main],
            "steps": [
                *steps("ok_rs256", "aud_other", "azp_mobile", "aud_list"),
                *steps("azp_mobile", audiences=["web", "mobile"]),
                *steps("ok_rs256", audiences=[]),
                *steps("ok_rs256", audiences=["", ""]),
            ],
        },
        {
            "name": "leeway",
            "options": {"leeway": 10_000_000_000},
            "jwks": [main],
            "steps": steps("expired", "nbf_future", "iat_future", "ok_rs256"),
        },
        {
            "name": "extra required claims",
            "options": {"required_claims": ["email", "jti", "email"]},
            "jwks": [main],
            "steps": steps("ok_rs256", "jti_text", "exp_missing"),
        },
        failure("key set answers 404", _json({"error": "gone"}, 404)),
        {
            "name": "a 5xx is retried by the HTTP client",
            "options": {},
            "jwks": [_json({}, 503), _json({}, 503), _json({}, 503), _json({}, 503)],
            "steps": steps("ok_rs256"),
        },
        failure("key set is not json", {"status": 200, "body": "<html>"}),
        failure("keys is not a list", _json({"keys": "x"})),
        failure("key set is a list", _json([{"kid": "a"}])),
        failure("a key is not an object", _json({"keys": [1, _rsa_jwk(RSA_A, kid="rsa-1")]})),
        failure("no keys", _json({"keys": []})),
        failure("no usable key", _json({"keys": [{"kid": "x"}, {"kty": "RSA", "kid": "y"}]})),
        failure("no signing key", _json({"keys": [_rsa_jwk(RSA_A, kid="rsa-1", use="enc"), _rsa_jwk(RSA_A)]})),
        failure("key set unreachable", None, url="closed"),
        {
            "name": "a failure cools down before the next fetch",
            "options": {},
            "jwks": [_json({}, 404), main],
            "steps": [*steps("ok_rs256", "ok_rs256"), {"advance": 61}, *steps("ok_rs256", "kid_nobody")],
        },
        {
            "name": "the key set lives for lifespan",
            "options": {},
            "jwks": [main, main],
            "steps": [
                *steps("ok_rs256"),
                {"advance": 299},
                *steps("ok_rs256"),
                {"advance": 2},
                *steps("ok_rs256"),
            ],
        },
        {
            "name": "a rotated key is fetched after the cool-down",
            "options": {},
            "jwks": [only_a, only_b],
            "steps": [*steps("ok_rs256", "rotated"), {"advance": 61}, *steps("rotated", "ok_rs256")],
        },
        {
            "name": "a failed refresh keeps failing until the cool-down ends",
            "options": {"lifespan": 100, "min_refresh_interval": 30},
            "jwks": [main, _json({}, 404)],
            "steps": [
                *steps("ok_rs256"),
                {"advance": 101},
                *steps("ok_rs256"),
                {"advance": 10},
                *steps("ok_rs256"),
                {"advance": 30},
                *steps("ok_rs256"),
            ],
        },
    ]


CONFIG_ERRORS: list[dict[str, Any]] = [
    {"algorithms": ["none", "NONE"]},
    {"algorithms": []},
    {"leeway": -1},
    {"lifespan": -0.5},
    {"min_refresh_interval": -1},
]


def _error(exc: AppException) -> dict[str, Any]:
    """What a refusal carries."""
    return {"status": exc.status_code, "code": exc.code, "message": exc.message, "details": exc.details}


class _Clock:
    """A settable monotonic clock."""

    def __init__(self) -> None:
        """Start at :data:`START`."""
        self.now: float = START

    def __call__(self) -> float:
        """The current reading."""
        return self.now


async def _attempt(call: Any) -> dict[str, Any]:
    """The value of ``call`` or the refusal it raised."""
    try:
        return {"value": await call}
    except AppException as exc:
        return {"error": _error(exc)}


def _fetches(server: FakeHttp) -> int:
    """How many times ``/jwks`` was asked so far."""
    return len(server.requests.get("/jwks", []))


async def _run(scenario: dict[str, Any], tokens: dict[str, str]) -> list[dict[str, Any]]:
    """Replay one scenario."""
    server = FakeHttp({"/jwks": list(scenario["jwks"])})
    port = await server.start()
    url = f"http://127.0.0.1:{closed_port()}/jwks" if scenario.get("url") == "closed" else f"http://127.0.0.1:{port}/jwks"
    verifier = OIDCTokenVerifier(ISSUER, url, **scenario["options"])
    clock = _Clock()
    verifier._clock = clock
    results: list[dict[str, Any]] = []
    try:
        for step in scenario["steps"]:
            if "advance" in step:
                clock.now += step["advance"]
                continue
            before = _fetches(server)
            outcome = await _attempt(verifier.verify(tokens[step["token"]], accepted_audiences=step["audiences"]))
            results.append({**outcome, "fetches": _fetches(server) - before})
    finally:
        await verifier.aclose()
        await server.stop()
    return results


def _user(user: Any) -> dict[str, Any]:
    """An ``OAuthUser`` as JSON."""
    return {
        "provider": user.provider,
        "subject": user.subject,
        "email": user.email,
        "email_verified": user.email_verified,
        "name": user.name,
        "picture": user.picture,
        "raw": user.raw,
    }


async def _provider(tokens: dict[str, str]) -> dict[str, Any]:
    """``OIDCProvider`` with a ``token_verifier``."""
    server = FakeHttp({"/jwks": [_json(_main_jwks())]})
    port = await server.start()
    verifier = OIDCTokenVerifier(ISSUER, f"http://127.0.0.1:{port}/jwks")
    provider = OIDCProvider(
        client_id="web",
        client_secret="s",
        redirect_uri="https://app.example.com/callback",
        authorize_url="https://idp.example.com/authorize",
        token_url="https://idp.example.com/token",
        provider_name="oidc:main",
        extra_audiences=["mobile"],
        token_verifier=verifier,
    )
    steps: list[dict[str, Any]] = [
        {"call": "verify_token_audience", "token": name} for name in ("ok_rs256", "aud_other", "azp_mobile", "forged")
    ] + [{"call": "fetch_user", "token": name} for name in ("ok_rs256", "only_sub", "aud_other")]
    results: list[dict[str, Any]] = []
    try:
        for step in steps:
            bundle = OAuthTokens(access_token=tokens[step["token"]], token_type="Bearer")
            if step["call"] == "verify_token_audience":
                results.append(await _attempt(provider.verify_token_audience(bundle)))
            else:
                outcome = await _attempt(provider.fetch_user(bundle))
                if "value" in outcome:
                    outcome["value"] = _user(outcome["value"])
                results.append(outcome)
    finally:
        await verifier.aclose()
        await server.stop()
    return {"steps": steps, "results": results, "fetches": _fetches(server)}


async def _record() -> dict[str, Any]:
    """Every recorded section."""
    tokens = _tokens()
    scenarios = _scenarios()
    for scenario in scenarios:
        scenario["results"] = await _run(scenario, tokens)
    config_errors: list[dict[str, Any]] = []
    for options in CONFIG_ERRORS:
        try:
            OIDCTokenVerifier(ISSUER, "http://127.0.0.1:1/jwks", **options)
        except ValueError as error:
            config_errors.append({"options": options, "message": str(error)})
    return {
        "issuer": ISSUER,
        "tokens": tokens,
        "scenarios": scenarios,
        "config_errors": config_errors,
        "provider": await _provider(tokens),
    }


def record_oidc_verifier() -> dict[str, Any]:
    """Record the fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
