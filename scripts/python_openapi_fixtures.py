"""Record the Python SDK's OpenAPI error documentation for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/openapi.json`` and the shared
component to ``crates/tempest-rust-sdk/src/openapi/error_response_schema.json``.

Every route of a real FastAPI app declares its errors with ``@raises`` (on a
``TempestAPIRouter``) or with ``responses=error_responses(...)``; the
fixture keeps the error responses ``app.openapi()`` produced for each one,
plus the HTML FastAPI serves at ``/docs``, ``/docs/oauth2-redirect`` and
``/redoc``.
"""

from typing import Any

from fastapi import FastAPI
from fastapi.openapi.docs import get_swagger_ui_oauth2_redirect_html
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import (
    ConflictException,
    ForbiddenException,
    NotFoundException,
    TempestAPIRouter,
    UnauthorizedException,
)
from tempest_fastapi_sdk.api import error_responses, raises
from tempest_fastapi_sdk.exceptions import (
    InvalidFilterValueException,
    MFARequiredException,
    OrderByNotAllowedException,
    PageSizeTooLargeException,
    TooManyRequestsException,
    UnknownFilterKeyException,
    ValidationException,
    default_message_catalog,
)

TITLE: str = "Tempest API"
"""Title of the recorded app, shown by the docs pages."""


class ServiceNotFoundException(NotFoundException):
    """Raised when the service does not exist.

    The second line never reaches the summary.
    """

    code = "SERVICE_NOT_FOUND"
    message = "Service not found"
    field = "service_id"
    details_example = {"service_id": "42"}


class LegacyNotFoundException(NotFoundException):
    """Raised by the legacy lookup, which reuses the generic code."""

    code = "NOT_FOUND"


class NoDocException(ConflictException):
    code = "NO_DOC"
    message = "No docstring here"


GENERIC: tuple[type[Any], ...] = (
    NotFoundException,
    ServiceNotFoundException,
    LegacyNotFoundException,
    ConflictException,
    NoDocException,
    UnauthorizedException,
    ForbiddenException,
    MFARequiredException,
    ValidationException,
    TooManyRequestsException,
)
"""Every generic exception, a subclass with its own code, one reusing the
generic code (a qualified example key) and one without a docstring."""

LISTING: tuple[type[Any], ...] = (
    OrderByNotAllowedException,
    PageSizeTooLargeException,
    UnknownFilterKeyException,
    InvalidFilterValueException,
    NotFoundException,
    NotFoundException,
)
"""The pagination and filter exceptions, with a duplicate to collapse."""


def build_app() -> FastAPI:
    """Build the recorded app.

    Returns:
        FastAPI: One route per documented case.
    """
    app: FastAPI = FastAPI(title=TITLE)
    router: TempestAPIRouter = TempestAPIRouter()
    catalog = default_message_catalog()

    @router.get("/generic")
    @raises(*GENERIC)
    async def generic() -> None:
        """Every generic exception, messages as declared."""

    @router.get("/listing")
    @raises(*LISTING, catalog=catalog, locale="pt-BR")
    async def listing() -> None:
        """The listing exceptions, messages from the pt-BR catalog."""

    @router.get("/english")
    @raises(*GENERIC, catalog=catalog, locale="en")
    async def english() -> None:
        """Every generic exception, messages from the en catalog."""

    @router.get(
        "/described",
        responses=error_responses(
            NotFoundException,
            ServiceNotFoundException,
            ConflictException,
            descriptions={404: "Lookups that miss"},
        ),
    )
    async def described() -> None:
        """A per-status description override."""

    app.include_router(router)
    return app


def oauth2_redirect_page() -> str:
    """Return the page FastAPI serves at ``/docs/oauth2-redirect``.

    Returns:
        str: The HTML, vendored into the Rust crate as is.
    """
    return bytes(get_swagger_ui_oauth2_redirect_html().body).decode()


def record_openapi() -> tuple[dict[str, Any], dict[str, Any]]:
    """Record every case.

    Returns:
        tuple[dict[str, Any], dict[str, Any]]: The fixture, and the
        ``ErrorResponseSchema`` component vendored into the Rust crate.
    """
    app: FastAPI = build_app()
    schema: dict[str, Any] = app.openapi()
    routes: dict[str, Any] = {}
    for path, item in schema["paths"].items():
        responses: dict[str, Any] = item["get"]["responses"]
        routes[path] = {status: body for status, body in responses.items() if status != "200"}
    client: TestClient = TestClient(app)
    pages: dict[str, str] = {
        url: client.get(url).text for url in ("/docs", "/docs/oauth2-redirect", "/redoc")
    }
    fixture: dict[str, Any] = {"title": TITLE, "routes": routes, "pages": pages}
    return fixture, schema["components"]["schemas"]["ErrorResponseSchema"]
