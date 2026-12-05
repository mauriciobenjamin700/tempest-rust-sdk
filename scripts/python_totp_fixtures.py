"""Record the Python SDK's TOTP helper and opaque tokens for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/totp.json``:

* ``uris``: ``TOTPHelper.provisioning_uri`` for issuers and accounts that
  need percent-encoding.
* ``matching``: ``TOTPHelper.matching_step`` with ``time.time`` frozen at
  each case's ``now``: the step, ``None``, or the exception ``pyotp`` /
  ``base64`` / ``hmac`` raised (type and message). The codes are made by
  ``pyotp`` itself for a step near ``now``, so the cases cover the window
  edges, malformed codes and malformed secrets.
* ``opaque``: ``hash_opaque_token`` and ``verify_opaque_token``.
"""

from typing import Any
from unittest import mock

import pyotp

from tempest_fastapi_sdk.utils import totp as totp_module
from tempest_fastapi_sdk.utils.opaque_token import hash_opaque_token, verify_opaque_token
from tempest_fastapi_sdk.utils.totp import TOTPHelper

RFC_SECRET: str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
"""RFC 6238's SHA-1 key (``12345678901234567890``) in base32."""

SECRETS: list[str] = [
    RFC_SECRET,
    RFC_SECRET.lower(),
    "JBSWY3DPEHPK3PXP",
    "JBSWY3DPEHPK3PX",
    "JBSWY3DPEHPK3P",
    "JBSWY3DPEHPK3",
    "JBSWY3DPEHPK",
    "JBSWY3DPEH",
    "JBSWY3DPE",
    "A",
    "",
    "JBSWY3DPEHPK3PX=",
    "JBSWY3DP=HPK3PXP",
    "JBSWY3DPEHPK3PX1",
    "JBSWY3DPEHPK3PXÁ",
    "========",
]
"""Secrets: valid, lower case, every unpadded length, and malformed ones."""

NOW: int = 1_900_000_015
"""The frozen clock (2030-03-17), mid-step."""

URI_CASES: list[tuple[str, str, str]] = [
    ("Tempest", "ana@example.com", RFC_SECRET),
    ("My App", "ana maria@example.com", "JBSWY3DPEHPK3PXP"),
    ("Café & Co:/?", "a/b+c@exämple.com", "JBSWY3DPEHPK3PXP"),
    ("", "", ""),
    ("x~y_z.-", "~_.-", "AB=="),
]
"""``(issuer, account_name, secret)``."""


def _outcome(helper: TOTPHelper, secret: str, code: str, now: int, window: int) -> dict[str, Any]:
    """Run ``matching_step`` with the clock frozen.

    Args:
        helper (TOTPHelper): The helper.
        secret (str): The base32 secret.
        code (str): The submitted code.
        now (int): Unix seconds returned by ``time.time``.
        window (int): The drift window.

    Returns:
        dict[str, Any]: ``step`` (an int or ``None``) or ``error`` and
        ``error_type``.
    """
    with mock.patch.object(totp_module.time, "time", return_value=float(now)):
        try:
            return {"step": helper.matching_step(secret, code, window=window)}
        except Exception as error:  # noqa: BLE001
            return {"error": str(error), "error_type": type(error).__name__}


def _code(secret: str, step: int) -> str | None:
    """``pyotp``'s code for ``step``, or ``None`` when the secret is malformed.

    Args:
        secret (str): The base32 secret.
        step (int): The counter.

    Returns:
        str | None: Six digits.
    """
    try:
        return str(pyotp.TOTP(secret).generate_otp(step))
    except Exception:  # noqa: BLE001
        return None


def record_matching() -> list[dict[str, Any]]:
    """Build and run every ``matching_step`` case.

    Returns:
        list[dict[str, Any]]: One entry per case with its outcome.
    """
    helper = TOTPHelper(issuer="Tempest")
    current: int = NOW // 30
    cases: list[tuple[str, str, int, int]] = []
    for secret in SECRETS:
        for offset in (-3, -2, -1, 0, 1, 2, 3):
            code = _code(secret, current + offset) or "123456"
            for window in (0, 1, 2):
                cases.append((secret, code, NOW, window))
        cases.append((secret, "000000", NOW, 1))
        cases.append((secret, "abc", NOW, 1))
    rfc: str = _code(RFC_SECRET, current) or ""
    for code in (
        f" {rfc[:3]} {rfc[3:]} ",
        f"{rfc[:3]}-{rfc[3:]}",
        f"\t{rfc}\n",
        f" {rfc} ",
        rfc[:5],
        rfc + "0",
        "",
        "12345a",
        "١٢٣٤٥٦",
        "12345²",
        "+12345",
        "1_2345",
    ):
        cases.append((RFC_SECRET, code, NOW, 1))
    cases.append((RFC_SECRET, rfc, NOW, -1))
    cases.append((RFC_SECRET, rfc, NOW, 100))
    cases.append((RFC_SECRET, "287082", 59, 1))
    cases.append((RFC_SECRET, "287082", 59, 0))
    cases.append((RFC_SECRET, "287082", 10, 1))
    cases.append((RFC_SECRET, "755224", 10, 1))
    return [
        {"secret": secret, "code": code, "now": now, "window": window, **_outcome(helper, secret, code, now, window)}
        for secret, code, now, window in cases
    ]


def record_totp() -> dict[str, Any]:
    """Record every TOTP and opaque-token case.

    Returns:
        dict[str, Any]: ``uris``, ``matching`` and ``opaque``.
    """
    plaintexts: list[str] = ["", "abc", "ação", "tok_" + "x" * 43, "😀"]
    return {
        "uris": [
            {
                "issuer": issuer,
                "account_name": account,
                "secret": secret,
                "expected": TOTPHelper(issuer=issuer).provisioning_uri(secret, account),
            }
            for issuer, account, secret in URI_CASES
        ],
        "matching": record_matching(),
        "opaque": {
            "hash": [{"plaintext": text, "expected": hash_opaque_token(text)} for text in plaintexts],
            "verify": [
                {"plaintext": text, "token_hash": token_hash, "expected": verify_opaque_token(text, token_hash)}
                for text in plaintexts
                for token_hash in (hash_opaque_token(text), hash_opaque_token(text).upper(), hash_opaque_token("abc"), "")
            ],
        },
    }
