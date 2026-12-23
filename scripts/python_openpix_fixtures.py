"""Record the Python SDK's OpenPix integration for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/openpix.json``. The calls and the
types are in ``python_payment_client_fixtures.py``; here:

- ``constants``, ``events`` and ``environments``;
- ``money``: the three conversions, with the messages of what they refuse;
- ``public_keys``: ``decode_public_key``;
- ``signatures``: ``RSAWebhookSignatureVerifier.verify`` under attack;
- ``deliveries``: the FastAPI dependency behind a route;
- ``answers``: what the client makes of errors and unexpected answers, and how
  many requests it sends;
- ``keys``: a ``dict[str, Any]`` with blanks around its keys.

The RSA keys come from a seeded generator and sign nothing but these bodies.
"""

import asyncio
import base64
import contextlib
import json
from typing import Any

import httpx
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, padding, rsa
from cryptography.hazmat.primitives.asymmetric.types import PublicKeyTypes
from fastapi import Depends, FastAPI
from fastapi.testclient import TestClient
from pydantic import BaseModel, ConfigDict, ValidationError
from python_auth_firebase_fixtures import _key
from python_http_fixtures import FakeHttp
from starlette.requests import Request
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.api.webhooks import RSAWebhookSignatureVerifier
from tempest_fastapi_sdk.integrations.payment import openpix
from tempest_fastapi_sdk.integrations.payment.openpix import (
    OpenPixClient,
    OpenPixEnvironmentEnum,
    OpenPixEventEnum,
    OpenPixWebhookEvent,
    decode_public_key,
    make_openpix_webhook_dependency,
    webhook_verifier,
)
from tempest_fastapi_sdk.integrations.payment.openpix.money import (
    cents_to_reais,
    reais_to_cents,
    to_cents,
)
from tempest_fastapi_sdk.utils.http_client import HTTPClient
from tempest_fastapi_sdk.utils.retry import RetryPolicy

CREDENTIAL: str = "s3cret-fixture-credential"
"""The made-up AppID."""

BODY: str = '{"event":"OPENPIX:CHARGE_COMPLETED","charge":{"value":1990}}'
"""The body most signatures are over."""

SPKI: serialization.PublicFormat = serialization.PublicFormat.SubjectPublicKeyInfo
"""The format of a ``PUBLIC KEY``."""


def _pem(key: PublicKeyTypes, kind: serialization.PublicFormat = SPKI) -> str:
    """A public key as PEM.

    Args:
        key (PublicKeyTypes): The key.
        kind (serialization.PublicFormat): Its format.

    Returns:
        str: The text.
    """
    return key.public_bytes(serialization.Encoding.PEM, kind).decode()


def _sign(key: rsa.RSAPrivateKey, body: str, algorithm: hashes.HashAlgorithm | None = None) -> str:
    """Sign a body as the provider does.

    Args:
        key (rsa.RSAPrivateKey): The private key.
        body (str): The body.
        algorithm (hashes.HashAlgorithm | None): The hash, SHA-256 when
            ``None``.

    Returns:
        str: The base64 signature.
    """
    signed: bytes = key.sign(body.encode(), padding.PKCS1v15(), algorithm or hashes.SHA256())
    return base64.b64encode(signed).decode()


def _signatures() -> list[dict[str, Any]]:
    """Judge good and bad signatures and keys.

    Returns:
        list[dict[str, Any]]: Name, key, algorithm, body, signature and
        verdict.
    """
    key, other = _key(41), _key(42)
    pem: str = _pem(key.public_key())
    good: str = _sign(key, BODY)
    raw: bytes = base64.b64decode(good)
    lines: list[str] = pem.splitlines()
    alphabet: str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    bare: str = good.rstrip("=")
    respelled: str = bare[:-1] + alphabet[alphabet.index(bare[-1]) ^ 1] + good[len(bare) :]
    modulus: int = key.public_key().public_numbers().n
    shifted: int = int.from_bytes(raw, "big") + modulus
    flipped: bytes = bytes([raw[0] ^ 1]) + raw[1:]

    def encode(value: bytes) -> str:
        """The base64 of a signature."""
        return base64.b64encode(value).decode()

    private: str = key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    ).decode()
    cases: list[tuple[str, str, str, str, str]] = [
        ("good", pem, "sha256", BODY, good),
        ("sha384", pem, "sha384", BODY, _sign(key, BODY, hashes.SHA384())),
        ("sha512", pem, "sha512", BODY, _sign(key, BODY, hashes.SHA512())),
        ("another hash", pem, "sha256", BODY, _sign(key, BODY, hashes.SHA512())),
        ("body altered", pem, "sha256", BODY.replace("1990", "1"), good),
        ("body with one more byte", pem, "sha256", BODY + "\n", good),
        ("empty body", pem, "sha256", "", _sign(key, "")),
        ("empty signature", pem, "sha256", BODY, ""),
        ("blank signature", pem, "sha256", BODY, "   "),
        ("only padding", pem, "sha256", BODY, "===="),
        ("not base64", pem, "sha256", BODY, "not a signature"),
        ("non-ASCII signature", pem, "sha256", BODY, good + "é"),
        ("no padding", pem, "sha256", BODY, bare),
        ("non-canonical last symbol", pem, "sha256", BODY, respelled),
        ("line breaks in the signature", pem, "sha256", BODY, f" {good[:76]}\r\n {good[76:]}"),
        ("symbols outside the alphabet", pem, "sha256", BODY, f"!{good}!"),
        ("text after the padding", pem, "sha256", BODY, good + "AAAA"),
        ("URL-safe alphabet", pem, "sha256", BODY, good.replace("+", "-").replace("/", "_")),
        ("one bit flipped", pem, "sha256", BODY, encode(flipped)),
        ("truncated", pem, "sha256", BODY, encode(raw[:-1])),
        ("a leading zero", pem, "sha256", BODY, encode(b"\0" + raw)),
        ("all zeros", pem, "sha256", BODY, encode(bytes(len(raw)))),
        ("the number one", pem, "sha256", BODY, encode(bytes(len(raw) - 1) + b"\1")),
        ("all ones", pem, "sha256", BODY, encode(b"\xff" * len(raw))),
        ("signature plus modulus", pem, "sha256", BODY, encode(shifted.to_bytes(len(raw) + 1, "big"))),
        ("another key", _pem(other.public_key()), "sha256", BODY, good),
        ("PKCS#1 key", _pem(key.public_key(), serialization.PublicFormat.PKCS1), "sha256", BODY, good),
        ("key with CRLF", pem.replace("\n", "\r\n"), "sha256", BODY, good),
        ("key without a last line break", pem.strip(), "sha256", BODY, good),
        ("key in one line", pem.replace("\n", ""), "sha256", BODY, good),
        ("indented key", "\n".join(f"    {line}" for line in lines), "sha256", BODY, good),
        ("text around the key", f"OpenPix\n{pem}\nthe end", "sha256", BODY, good),
        ("the right key first", pem + _pem(other.public_key()), "sha256", BODY, good),
        ("the right key second", _pem(other.public_key()) + pem, "sha256", BODY, good),
        ("empty key", "", "sha256", BODY, good),
        ("blank key", " \n", "sha256", BODY, good),
        ("truncated key", "\n".join([*lines[:2], *lines[3:]]), "sha256", BODY, good),
        ("key without the end", "\n".join(lines[:-1]), "sha256", BODY, good),
        ("key without the armor", "".join(lines[1:-1]), "sha256", BODY, good),
        ("the private key", private, "sha256", BODY, good),
        (
            "an elliptic curve key",
            _pem(ec.derive_private_key(7, ec.SECP256R1()).public_key()),
            "sha256",
            BODY,
            good,
        ),
        (
            "an Ed25519 key",
            _pem(ed25519.Ed25519PrivateKey.from_private_bytes(bytes(32)).public_key()),
            "sha256",
            BODY,
            good,
        ),
        ("the published key", openpix.OPENPIX_WEBHOOK_PUBLIC_KEY, "sha256", BODY, good),
    ]
    return [
        {
            "name": name,
            "key": given if "PRIVATE" not in given else "-----BEGIN PRIVATE KEY-----",
            "algorithm": algorithm,
            "body": body,
            "signature": signature,
            "verified": RSAWebhookSignatureVerifier(given, algorithm=algorithm).verify(
                body.encode(), signature
            ),
        }
        for name, given, algorithm, body, signature in cases
    ]


def _described(event: OpenPixWebhookEvent) -> dict[str, Any]:
    """A delivery as JSON.

    Args:
        event (OpenPixWebhookEvent): The delivery.

    Returns:
        dict[str, Any]: Its fields.
    """
    return {
        "event_name": event.event_name,
        "event": event.event.value if event.event else None,
        "payload": event.payload,
        "body": event.body.decode("latin-1"),
    }


def _deliveries() -> dict[str, Any]:
    """Post deliveries to a route behind the dependency.

    Returns:
        dict[str, Any]: The key, and the request and answer of each one.
    """
    key: rsa.RSAPrivateKey = _key(41)
    pem: str = _pem(key.public_key())
    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    usual: Any = make_openpix_webhook_dependency(verifier=webhook_verifier(public_key_pem=pem))
    renamed: Any = make_openpix_webhook_dependency(
        verifier=webhook_verifier(public_key_pem=pem, header_name="X-Woovi-Signature"),
        error_message="assinatura inválida",
    )
    published: Any = make_openpix_webhook_dependency()

    async def usual_route(event: OpenPixWebhookEvent = Depends(usual)) -> dict[str, Any]:
        """Answer what was delivered."""
        return _described(event)

    async def renamed_route(event: OpenPixWebhookEvent = Depends(renamed)) -> dict[str, Any]:
        """Answer what was delivered."""
        return _described(event)

    async def published_route(event: OpenPixWebhookEvent = Depends(published)) -> dict[str, Any]:
        """Answer what was delivered."""
        return _described(event)

    app.post("/usual")(usual_route)
    app.post("/renamed")(renamed_route)
    app.post("/published")(published_route)
    client: TestClient = TestClient(app)
    header: str = openpix.OPENPIX_WEBHOOK_SIGNATURE_HEADER
    bodies: list[str] = [
        BODY,
        '{"event":"OPENPIX:SOMETHING_NEW","x":[1.0,null]}',
        '{"event":"openpix:charge_completed"}',
        '{"event":5}',
        '{"event":true}',
        '{"evento":"é"}',
        "[1]",
        "null",
        "not json",
        "",
    ]
    requests: list[tuple[str, str, list[tuple[str, str]]]] = [
        ("/usual", body, [(header, _sign(key, body))]) for body in bodies
    ]
    good: str = _sign(key, BODY)
    requests += [
        ("/usual", BODY, []),
        ("/usual", BODY, [(header, "")]),
        ("/usual", BODY, [(header, "é")]),
        ("/usual", BODY + " ", [(header, good)]),
        ("/usual", BODY, [(header.upper(), good)]),
        ("/usual", BODY, [(header, good), (header, "bm8=")]),
        ("/usual", BODY, [(header, "bm8="), (header, good)]),
        ("/usual", BODY, [("X-Woovi-Signature", good)]),
        ("/renamed", BODY, [("x-woovi-signature", good)]),
        ("/renamed", BODY, [(header, good)]),
        ("/published", BODY, [(header, good)]),
    ]
    recorded: list[dict[str, Any]] = []
    for path, body, headers in requests:
        response: httpx.Response = client.post(
            path,
            content=body.encode(),
            headers=[(name.encode(), value.encode("latin-1")) for name, value in headers],
        )
        recorded.append(
            {
                "path": path,
                "body": body,
                "headers": headers,
                "status": response.status_code,
                "answer": response.json(),
            }
        )
    lost: dict[str, Any] = {}
    for name, body in {
        "null_event": '{"event":null}',
        "lone_surrogate": '{"event":"OPENPIX:CHARGE_COMPLETED","comment":"\\ud83d"}',
    }.items():
        answered: Any = asyncio.run(_deliver(usual, body, _sign(key, body)))
        lost[name] = {"body": body, "event_name": answered.event_name}
    return {"key": pem, "requests": recorded, "deviations": lost}


async def _deliver(dependency: Any, body: str, signature: str) -> OpenPixWebhookEvent:
    """Run the dependency outside a route, whose answer JSON could refuse.

    Args:
        dependency (Any): The dependency.
        body (str): The body.
        signature (str): Its signature.

    Returns:
        OpenPixWebhookEvent: The delivery.
    """
    async def receive() -> dict[str, Any]:
        """Give the body."""
        return {"type": "http.request", "body": body.encode(), "more_body": False}

    header: bytes = openpix.OPENPIX_WEBHOOK_SIGNATURE_HEADER.encode()
    scope: dict[str, Any] = {"type": "http", "headers": [(header, signature.encode())]}
    return await dependency(Request(scope, receive))


def _refusal(function: Any, value: Any) -> dict[str, Any]:
    """Call a conversion.

    Args:
        function (Any): The function.
        value (Any): Its argument.

    Returns:
        dict[str, Any]: ``value``, and ``result`` or ``error``.
    """
    try:
        return {"value": value, "result": function(value)}
    except ValueError as error:
        return {"value": value, "error": str(error)}


def _money() -> dict[str, Any]:
    """Run the conversions.

    Returns:
        dict[str, Any]: Each function with its cases.
    """
    shared: list[Any] = [
        0, 1, 1990, -1, 1990.0, 19.9, 0.005, 1.005, -0.0, -0.5, 1e3, 2.675, 0.1,
        "1990", " 1990 ", "1990.0", "1990.5", "1.99e3", "-1", "-0", "0.005", "0.0049", "19.905",
        "abc", "", " ", "1,99", "NaN", "Infinity", "-inf", "9223372036854775807", None, {},
    ]  # fmt: skip
    return {
        "to_cents": [_refusal(to_cents, value) for value in shared],
        "reais_to_cents": [_refusal(reais_to_cents, value) for value in shared[:-7] + shared[-6:]],
        "cents_to_reais": [
            _refusal(lambda cents: str(cents_to_reais(cents)), value) for value in [0, 1, 99, 1990, 10**12, -1]
        ],
    }


async def _answers() -> list[dict[str, Any]]:
    """Meet errors and unexpected answers.

    Returns:
        list[dict[str, Any]]: The call, the replies, the outcome and how many
        requests were sent.
    """
    charge: dict[str, Any] = {"charge": {"status": "SOMETHING_NEW", "value": 1990}}
    secret: str = '{"error":"LEAK-VALUE"}'
    path: str = "/api/v1/charge"
    scripts: list[tuple[str, str, list[dict[str, Any]]]] = [
        ("create", path, [{"status": 200, "body": json.dumps(charge)}]),
        ("create", path, [{"status": 200, "body": '{"charge":null}'}]),
        ("create", path, [{"status": 201, "body": "{}"}]),
        ("create", path, [{"status": 200, "body": '{"charge":{"type":"LEAK-VALUE"}}'}]),
        ("create", path, [{"status": 200, "body": '{"charge":{"value":"LEAK-VALUE"}}'}]),
        ("create", path, [{"status": 200, "body": '["LEAK-VALUE"]'}]),
        ("create", path, [{"status": 200, "body": "<html>LEAK-VALUE"}]),
        ("create", path, [{"status": 200, "body": ""}]),
        ("create", path, [{"status": 400, "body": secret}]),
        ("create", path, [{"status": 401, "body": secret}]),
        ("create", path, [{"status": 302, "body": "", "headers": [["location", "/elsewhere"]]}]),
        ("create", path, [{"status": 500, "body": secret}] * 3),
        ("create", path, [{"status": 503, "body": secret}, {"status": 200, "body": "{}"}]),
        ("create", path, [{"close": True}]),
        ("once", path, [{"status": 503, "body": secret}] * 3),
        ("get", f"{path}/a%2Fb", [{"status": 404, "body": secret}]),
        ("get", f"{path}/a%2Fb", [{"status": 429, "body": secret}, {"status": 200, "body": "{}"}]),
    ]
    recorded: list[dict[str, Any]] = []
    for call, target, replies in scripts:
        server: FakeHttp = FakeHttp({target: replies})
        port: int = await server.start()
        http: HTTPClient = HTTPClient(
            base_url=f"http://127.0.0.1:{port}",
            retry_policy=RetryPolicy(backoff_initial_seconds=0.001),
            default_headers={"Authorization": CREDENTIAL},
        )
        outcome: dict[str, Any]
        async with http:
            client: OpenPixClient = OpenPixClient(http)
            try:
                answer: BaseModel
                if call == "create":
                    body: Any = openpix.ChargePayload(correlation_id="order-1", value=1990)
                    answer = await client.create_charge(body=body, return_existing=True)
                elif call == "once":
                    body = openpix.ChargePayload(correlation_id="order-1", value=1990)
                    answer = await client.create_charge(body=body)
                else:
                    answer = await client.get_charge("a/b")
                outcome = {"ok": answer.model_dump(mode="json", by_alias=True)}
            except httpx.HTTPStatusError as error:
                outcome = {"status": error.response.status_code}
            except (ValidationError, json.JSONDecodeError):
                outcome = {"unexpected": True}
            except httpx.TransportError:
                outcome = {"transport": True}
        with contextlib.suppress(RuntimeError):
            await server.stop()
        sent: int = len(server.requests[target])
        recorded.append(
            {"call": call, "path": target, "replies": replies, "outcome": outcome, "requests": sent}
        )
    return recorded


class _Mapping(BaseModel):
    """A schema with a ``dict[str, Any]``, configured as the generated ones."""

    model_config = ConfigDict(str_strip_whitespace=True)

    metadata: dict[str, Any]


def _keys() -> list[list[Any]]:
    """Parse mappings with blanks around their keys.

    Returns:
        list[list[Any]]: Each mapping and what Pydantic made of it.
    """
    given: list[dict[str, Any]] = [
        {"same": {" kept ": 1}},
        {" a ": 1, "b": 2, "a": 3},
        {"a": 1, "b": 2, " a": 3},
        {"\x1c a": 1, "a": 2, "\x1f": 3},
        {"\u00a0a\u2003": 1, "\u0085": 2, "": 3},
        {"\ufeffa": 1, "\u200ba": 2},
    ]
    return [[value, list(_Mapping(metadata=value).metadata.items())] for value in given]


def record_openpix() -> dict[str, Any]:
    """Record everything.

    Returns:
        dict[str, Any]: The fixture.
    """
    pem: str = openpix.OPENPIX_WEBHOOK_PUBLIC_KEY
    published: str = base64.b64encode(pem.encode()).decode()
    return {
        "constants": {
            "DEFAULT_BASE_URL": openpix.DEFAULT_BASE_URL,
            "OPENPIX_WEBHOOK_PUBLIC_KEY": pem,
            "OPENPIX_WEBHOOK_SIGNATURE_HEADER": openpix.OPENPIX_WEBHOOK_SIGNATURE_HEADER,
        },
        "events": [event.value for event in OpenPixEventEnum],
        "environments": {member.value: member.base_url for member in OpenPixEnvironmentEnum},
        "money": _money(),
        "public_keys": [
            _refusal(decode_public_key, value)
            for value in [
                published, published + "\n", published[:-8], "", "a", "!!", "é", "YWJj", "YWJj=",
                "YW=j", "YQ", "YR==", "/w==", pem,
            ]
        ],
        "signatures": _signatures(),
        "deliveries": _deliveries(),
        "answers": asyncio.run(_answers()),
        "keys": _keys(),
    }
