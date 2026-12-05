"""Record the Python SDK's behavior as fixtures for the Rust contract tests.

Run inside the ``tempest-fastapi-sdk`` environment, so the fixtures come from
the real Python code and not from a reading of it:

    uv run --project ../tempest-fastapi-sdk python scripts/python_fixtures.py

Writes two files:

- ``crates/tempest-rust-sdk/src/exceptions/builtin_translations.json``: the
  built-in message catalog, embedded by the Rust crate.
- ``crates/tempest-rust-sdk/tests/fixtures/exceptions.json``: for every
  exception case, the status, the headers and the **raw** response body a
  FastAPI app answers, plus catalog resolution cases. The Rust tests compare
  byte for byte.
"""

import json
import pathlib
from importlib.metadata import version
from typing import Any

from fastapi import FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import (
    AppException,
    ConflictException,
    ForbiddenException,
    MFARequiredException,
    NotFoundException,
    OrderByNotAllowedException,
    PageSizeTooLargeException,
    TooManyRequestsException,
    UnauthorizedException,
    UnknownFilterKeyException,
    ValidationException,
    default_message_catalog,
    parse_accept_language,
    register_exception_handlers,
)
from tempest_fastapi_sdk.exceptions.i18n import _BUILTIN_TRANSLATIONS

ROOT: pathlib.Path = pathlib.Path(__file__).resolve().parent.parent
CRATE: pathlib.Path = ROOT / "crates" / "tempest-rust-sdk"

CASES: dict[str, AppException] = {
    "app_exception_default": AppException(),
    "app_exception_custom": AppException(
        "Custom failure", code="CUSTOM", status_code=418, details={"b": 1, "a": 2}, field="email"
    ),
    "not_found": NotFoundException(),
    "not_found_message": NotFoundException("User not found", details={"user_id": "42"}),
    "conflict": ConflictException(),
    "forbidden": ForbiddenException(),
    "mfa_required": MFARequiredException(),
    "unauthorized": UnauthorizedException(),
    "validation": ValidationException(),
    "too_many_requests": TooManyRequestsException(),
    "too_many_requests_retry": TooManyRequestsException(retry_after_seconds=30),
    "order_by_not_allowed": OrderByNotAllowedException("hashed_password", allowed=["name", "created_at"]),
    "order_by_not_allowed_no_allowed": OrderByNotAllowedException("hashed_password"),
    "page_size_too_large": PageSizeTooLargeException(500, max_page_size=100),
    "unknown_filter_key": UnknownFilterKeyException("usr_id"),
    "non_ascii": NotFoundException("Usuário não encontrado — ç", details={"nome": "João"}),
}

RESOLVE_CASES: list[tuple[str, str, dict[str, str]]] = [
    ("NOT_FOUND", "pt-BR", {}),
    ("NOT_FOUND", "pt", {}),
    ("NOT_FOUND", "PT_br", {}),
    ("NOT_FOUND", "en", {}),
    ("NOT_FOUND", "en-GB", {}),
    ("NOT_FOUND", "fr", {}),
    ("MISSING_KEY", "pt-BR", {}),
    ("VALIDATION.value_error", "pt-BR", {}),
    ("VALIDATION.value_error", "pt-BR", {"error": "boom"}),
]

ACCEPT_LANGUAGE_CASES: list[str] = [
    "",
    "pt-BR,pt;q=0.9,en;q=0.8",
    "en;q=0.5, pt-BR;q=0.5, fr",
    "*, de;q=bad, es;q=0.1",
    " , ;q=1",
]


def record_responses() -> dict[str, dict[str, Any]]:
    """Raise every case in a real FastAPI app and record the response.

    Returns:
        dict[str, dict[str, Any]]: Case name to status, the headers the
        exception adds, and the raw body.
    """
    app: FastAPI = FastAPI()
    register_exception_handlers(app)

    def make_route(exc: AppException) -> Any:
        """Build a route that raises ``exc``.

        Args:
            exc (AppException): The exception to raise.

        Returns:
            Any: The async endpoint.
        """

        async def endpoint() -> None:
            """Raise the case's exception.

            Raises:
                AppException: Always.
            """
            raise exc

        return endpoint

    for name, exc in CASES.items():
        app.add_api_route(f"/{name}", make_route(exc))
    client: TestClient = TestClient(app)
    recorded: dict[str, dict[str, Any]] = {}
    for name in CASES:
        response = client.get(f"/{name}")
        recorded[name] = {
            "status": response.status_code,
            "retry_after": response.headers.get("retry-after"),
            "body": response.content.decode(),
        }
    return recorded


def main() -> None:
    """Write both fixture files."""
    catalog = default_message_catalog()
    fixtures: dict[str, Any] = {
        "python_sdk_version": version("tempest-fastapi-sdk"),
        "responses": record_responses(),
        "resolve": [
            {"key": key, "locale": locale, "params": params, "expected": catalog.resolve(key, locale, params)}
            for key, locale, params in RESOLVE_CASES
        ],
        "accept_language": [
            {"header": header, "expected": parse_accept_language(header)} for header in ACCEPT_LANGUAGE_CASES
        ],
        "negotiate": [
            {"header": header, "expected": catalog.negotiate(header)} for header in ACCEPT_LANGUAGE_CASES
        ],
    }
    tests_dir: pathlib.Path = CRATE / "tests" / "fixtures"
    tests_dir.mkdir(parents=True, exist_ok=True)
    (tests_dir / "exceptions.json").write_text(json.dumps(fixtures, ensure_ascii=False, indent=2) + "\n")
    (CRATE / "src" / "exceptions" / "builtin_translations.json").write_text(
        json.dumps(_BUILTIN_TRANSLATIONS, ensure_ascii=False, indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
