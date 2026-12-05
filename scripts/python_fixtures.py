"""Record the Python SDK's behavior as fixtures for the Rust contract tests.

Run inside the ``tempest-fastapi-sdk`` environment, so the fixtures come from
the real Python code and not from a reading of it:

    uv run --project ../tempest-fastapi-sdk python scripts/python_fixtures.py

Writes three files:

- ``crates/tempest-rust-sdk/src/exceptions/builtin_translations.json``: the
  built-in message catalog, embedded by the Rust crate.
- ``crates/tempest-rust-sdk/tests/fixtures/exceptions.json``: for every
  exception case, the status, the headers and the **raw** response body a
  FastAPI app answers, plus catalog resolution cases. The Rust tests compare
  byte for byte.
- ``crates/tempest-rust-sdk/tests/fixtures/schemas.json``: datetime
  serialization, cursors, Link headers, ``to_dict`` and the validation result
  of every pagination and search case.
- ``crates/tempest-rust-sdk/tests/fixtures/db.json``: a set of rows and, for
  every filter dictionary and ``Q`` tree, the rows a repository on SQLite
  returns or the error it raises.
"""

import asyncio
import datetime
import json
import pathlib
import uuid
from importlib.metadata import version
from typing import Any, ClassVar

from fastapi import FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import (
    AppException,
    ConflictException,
    ForbiddenException,
    InvalidFilterValueException,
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
from tempest_fastapi_sdk import (
    BasePaginationFilterSchema,
    BaseResponseSchema,
    BaseSearchSchema,
    CompactPaginationFilterSchema,
    CursorPaginationFilterSchema,
    SyncFilterSchema,
    build_pagination_link_header,
    decode_cursor,
    encode_cursor,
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
    "invalid_filter_value": InvalidFilterValueException("created_at__between", [1]),
    "invalid_filter_value_long": InvalidFilterValueException("id__between", ["x" * 80]),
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


class OrderedFilter(BasePaginationFilterSchema):
    """Pagination filter with an allow-list and a custom ceiling."""

    orderable_columns: ClassVar[frozenset[str] | None] = frozenset({"name", "created_at"})
    max_page_size: ClassVar[int | None] = 50


class UnboundedFilter(BasePaginationFilterSchema):
    """Pagination filter without a page-size ceiling."""

    max_page_size: ClassVar[int | None] = None


class OrderedCursorFilter(CursorPaginationFilterSchema):
    """Cursor filter with an allow-list and a custom ceiling."""

    orderable_columns: ClassVar[frozenset[str] | None] = frozenset({"created_at", "id"})
    max_limit: ClassVar[int | None] = 100


class ProductSearch(BaseSearchSchema):
    """Search schema with an allow-list of columns."""

    searchable_columns: ClassVar[frozenset[str] | None] = frozenset({"sku", "name"})


SCHEMAS: dict[str, type[Any]] = {
    "pagination": BasePaginationFilterSchema,
    "pagination_ordered": OrderedFilter,
    "pagination_unbounded": UnboundedFilter,
    "compact": CompactPaginationFilterSchema,
    "cursor": CursorPaginationFilterSchema,
    "cursor_ordered": OrderedCursorFilter,
    "sync": SyncFilterSchema,
    "search": BaseSearchSchema,
    "search_columns": ProductSearch,
}

VALIDATE_CASES: list[tuple[str, dict[str, Any]]] = [
    ("pagination", {}),
    ("pagination", {"page": 2, "page_size": 100, "order_by": "name", "ascending": False, "is_active": True}),
    ("pagination", {"page": 0, "page_size": 101}),
    ("pagination", {"page": -1, "page_size": 0}),
    ("pagination", {"order_by": "   "}),
    ("pagination", {"order_by": "  name  "}),
    ("pagination_ordered", {"order_by": "hashed_password"}),
    ("pagination_ordered", {"page": 0, "order_by": "hashed_password"}),
    ("pagination_ordered", {"page_size": 51, "order_by": "name"}),
    ("pagination_unbounded", {"page_size": 10000}),
    ("compact", {"size": 30}),
    ("compact", {"page_size": 31}),
    ("compact", {"size": 101}),
    ("cursor", {}),
    ("cursor", {"limit": 501, "cursor": "  abc  "}),
    ("cursor", {"limit": 0}),
    ("cursor_ordered", {"order_by": "name"}),
    ("cursor_ordered", {"limit": 101}),
    ("sync", {}),
    ("sync", {"limit": 501, "include_deleted": False}),
    ("sync", {"since": "2026-06-12T18:30:00Z", "limit": 0}),
    ("search", {"q": "  notebook  "}),
    ("search", {"q": "   "}),
    ("search", {"q": "x" * 257}),
    ("search", {"q": "ção" * 86}),
    ("search", {"q": "a", "fields": ["anything"]}),
    ("search_columns", {"q": "a", "fields": ["sku", "name"]}),
    ("search_columns", {"q": "a", "fields": ["price"]}),
    ("search_columns", {"q": "", "fields": ["price"]}),
    ("search_columns", {"q": "a", "fields": ["it's"]}),
]


def validate_case(schema: type[Any], data: dict[str, Any]) -> dict[str, Any]:
    """Validate ``data`` against ``schema`` and describe the outcome.

    Args:
        schema (type[Any]): The schema class.
        data (dict[str, Any]): The input, as a client would send it.

    Returns:
        dict[str, Any]: ``{"ok": dump}``, ``{"errors": [...]}`` with the
        Pydantic error items, or ``{"app": {...}}`` for an ``AppException``.
    """
    from pydantic import ValidationError

    try:
        instance = schema.model_validate(data)
    except ValidationError as error:
        return {
            "errors": [
                {key: item[key] for key in ("type", "loc", "msg", "input", "ctx") if key in item}
                for item in error.errors(include_url=False)
            ]
        }
    except AppException as error:
        return {"app": {"status": error.status_code, "code": error.code, "detail": error.detail, "details": error.details}}
    return {"ok": json.loads(instance.model_dump_json()), "to_dict": instance.to_dict()}


DATETIME_CASES: list[str] = [
    "2024-01-01T12:00:00Z",
    "2024-01-01T12:00:00.123Z",
    "2024-01-01T12:00:00.000001+00:00",
    "2024-01-01T09:00:00-03:00",
    "2024-01-01T12:00:00",
    "2024-01-01T12:00:00.5",
    "2024-01-01 12:00:00",
    "2024-01-01T23:30:00+05:30",
]

CURSOR_PAYLOADS: list[dict[str, Any]] = [
    {"id": "123", "value": 1737},
    {"id": "ção", "v": 1.5, "n": None, "ok": True, "list": [1, "é"]},
    {"emoji": "😀", "quote": "a\"b", "slash": "a/b", "tab": "a\tb"},
    {},
]

CURSOR_DECODE_CASES: list[str] = [
    "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ",
    "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ==",
    "e30",
    "WzEsMl0",
    "bm90IGpzb24",
    "!!!",
    "",
]

LINK_CASES: list[dict[str, Any]] = [
    {"base_url": "https://x.io/api/items", "page": 1, "page_size": 20, "pages": 1},
    {"base_url": "https://x.io/api/items", "page": 1, "page_size": 20, "pages": 3},
    {"base_url": "https://x.io/api/items", "page": 2, "page_size": 20, "pages": 3},
    {"base_url": "https://x.io/api/items", "page": 3, "page_size": 20, "pages": 3},
    {"base_url": "https://x.io/api/items", "page": 1, "page_size": 20, "pages": 0},
    {"base_url": "https://x.io/api/items?tag=x&flag#frag", "page": 2, "page_size": 10, "pages": 3,
     "extra_params": {"tag": "y", "s": "a b/c&d=é"}},
    {"base_url": "/relative?page=9", "page": 2, "page_size": 5, "pages": 4, "page_param": "p", "size_param": "n"},
    {"base_url": "https://x.io/api/items?q=a%20b", "page": 1, "page_size": 10, "pages": 2, "python_bug": True},
]


def record_schemas() -> dict[str, Any]:
    """Record every schema behavior the Rust port must match.

    Returns:
        dict[str, Any]: The fixture document.
    """
    datetimes: list[dict[str, str]] = []
    for value in DATETIME_CASES:
        schema = BaseResponseSchema.model_validate(
            {"id": "00000000-0000-0000-0000-000000000001", "is_active": True, "created_at": value, "updated_at": value}
        )
        datetimes.append({"input": value, "json": schema.model_dump_json()})
    decoded: list[dict[str, Any]] = []
    for cursor in CURSOR_DECODE_CASES:
        try:
            decoded.append({"cursor": cursor, "payload": decode_cursor(cursor)})
        except ValueError as error:
            decoded.append({"cursor": cursor, "error": str(error)})
    links: list[dict[str, Any]] = []
    for case in LINK_CASES:
        arguments: dict[str, Any] = {key: value for key, value in case.items() if key != "python_bug"}
        links.append({**case, "expected": build_pagination_link_header(**arguments)})
    return {
        "python_sdk_version": version("tempest-fastapi-sdk"),
        "datetimes": datetimes,
        "cursor_encode": [{"payload": payload, "cursor": encode_cursor(payload)} for payload in CURSOR_PAYLOADS],
        "cursor_decode": decoded,
        "links": links,
        "validate": [
            {"schema": name, "input": data, "result": validate_case(SCHEMAS[name], data)} for name, data in VALIDATE_CASES
        ],
    }


PRODUCT_ROWS: list[dict[str, Any]] = [
    {
        "id": "00000000-0000-4000-8000-000000000001",
        "sku": "A1",
        "name": "Notebook Pro",
        "category": "eletronicos",
        "price": 5000,
        "rating": 4.5,
        "released_on": "2023-11-20",
        "is_active": True,
        "created_at": "2024-01-01T10:00:00Z",
    },
    {
        "id": "00000000-0000-4000-8000-000000000002",
        "sku": "A2",
        "name": "notebook air",
        "category": "eletronicos",
        "price": 4000,
        "rating": None,
        "released_on": "2024-03-01",
        "is_active": True,
        "created_at": "2024-01-02T23:30:00Z",
    },
    {
        "id": "00000000-0000-4000-8000-000000000003",
        "sku": "B1",
        "name": "Caneta 50%_off",
        "category": "papelaria",
        "price": 5,
        "rating": 3.0,
        "released_on": None,
        "is_active": False,
        "created_at": "2024-01-02T00:00:00Z",
    },
    {
        "id": "00000000-0000-4000-8000-000000000004",
        "sku": "B2",
        "name": "Caderno\\pautado",
        "category": None,
        "price": None,
        "rating": 4.0,
        "released_on": "2024-03-01",
        "is_active": True,
        "created_at": "2024-01-03T12:00:00Z",
    },
    {
        "id": "00000000-0000-4000-8000-000000000005",
        "sku": "C1",
        "name": "Café",
        "category": "mercado",
        "price": 30,
        "rating": 5.0,
        "released_on": None,
        "is_active": True,
        "created_at": "2024-01-05T08:00:00Z",
    },
]
"""The rows both sides insert before running :data:`FILTER_CASES`."""

FILTER_CASES: list[dict[str, Any]] = [
    {},
    {"category": "eletronicos"},
    {"name": "NOTEBOOK"},
    {"name": "50%_"},
    {"name": "\\"},
    {"is_active": False},
    {"category": None},
    {"category": ["papelaria", "mercado"]},
    {"category": []},
    {"sku": "A1", "is_active": True},
    {"id": "00000000-0000-4000-8000-000000000003"},
    {"id__in": ["00000000-0000-4000-8000-000000000001", "00000000-0000-4000-8000-000000000005"]},
    {"price__gt": 30},
    {"price__gte": 30},
    {"price__lt": 4000},
    {"price__lte": 4000},
    {"price__ne": 5},
    {"price__ne": None},
    {"price__gt": None},
    {"rating__gte": 4.5},
    {"category__in": "papelaria"},
    {"category__notin": ["papelaria"]},
    {"category__not_in": "papelaria"},
    {"price__between": [5, 4000]},
    {"price__between": [1]},
    {"price__between": 5},
    {"price__between": ["x" * 80, 1]},
    {"sku__iexact": "a1"},
    {"name__like": "Note%"},
    {"name__ilike": "%CAF%"},
    {"name__contains": "book"},
    {"name__icontains": "BOOK"},
    {"name__contains": "_"},
    {"name__contains": 5},
    {"name__startswith": "cane"},
    {"name__endswith": "AIR"},
    {"category__isnull": True},
    {"category__isnull": False},
    {"category__isnull": 0},
    {"created_at": "2024-01-02"},
    {"created_at__gte": "2024-01-02T23:30:00Z"},
    {"released_on": "2024-03-01"},
    {"start_in": "2024-01-02", "end_in": "2024-01-03"},
    {"start_in": None, "end_in": "2024-01-01"},
    {"usr_id": 1},
    {"price__foo": 1},
    {"createdAt": "2024-01-02"},
]
"""Filter dictionaries, run through ``BaseRepository.list(filters=...)``."""

Q_CASES: list[dict[str, Any]] = [
    {"or": [{"leaf": {"category": "eletronicos"}}, {"leaf": {"category": "mercado"}}]},
    {"and": [{"leaf": {"is_active": True}}, {"not": {"leaf": {"category": "papelaria"}}}]},
    {"not": {"leaf": {"price__gt": None}}},
    {"not": {"or": [{"leaf": {"name": "café"}}, {"leaf": {"price__lt": 10}}]}},
    {"or": [{"leaf": {"sku": "A1"}}, {"leaf": {"usr_id": 1}}]},
    {"leaf": {"sku__in": ["A1", "B2"], "rating__isnull": False}},
]
"""``Q`` trees: ``leaf`` is ``Q(**conditions)``; ``and``, ``or``, ``not`` are
``&``, ``|`` and ``~``. Run through ``BaseRepository.list(where=...)``."""


def _python_value(model: Any, key: str, value: Any) -> Any:
    """Turn a JSON filter value into what a Pydantic schema would hand over.

    The Rust side reads a ``YYYY-MM-DD`` string on a date or timestamp
    column as a ``date``, an ISO timestamp there as a ``datetime`` and a
    UUID string on a UUID column as a ``UUID``; this applies the same
    reading, so both sides compare the same values.
    """
    base: str = key.rpartition("__")[0] if "__" in key else key
    if base in ("start_in", "end_in"):
        base = "created_at"
    column = model.__table__.columns.get(base)
    if column is None:
        return value
    if isinstance(value, list):
        return [_python_value(model, key, item) for item in value]
    python_type: type = column.type.python_type
    if python_type is uuid.UUID and isinstance(value, str):
        return uuid.UUID(value)
    if issubclass(python_type, datetime.date) and isinstance(value, str):
        if len(value) == 10:
            return datetime.date.fromisoformat(value)
        return datetime.datetime.fromisoformat(value)
    return value


def _q(tree: dict[str, Any], model: Any) -> Any:
    """Build the ``Q`` a :data:`Q_CASES` tree describes."""
    from tempest_fastapi_sdk import Q

    if "leaf" in tree:
        return Q(**{key: _python_value(model, key, value) for key, value in tree["leaf"].items()})
    if "not" in tree:
        return ~_q(tree["not"], model)
    left, right = (_q(child, model) for child in tree.get("and") or tree["or"])
    return left & right if "and" in tree else left | right


async def _record_db_async() -> dict[str, Any]:
    """Insert :data:`PRODUCT_ROWS` and run every filter and ``Q`` case."""
    import warnings

    from sqlalchemy import Date, String
    from sqlalchemy.orm import Mapped, mapped_column

    from tempest_fastapi_sdk import AsyncDatabaseManager, BaseModel, BaseRepository, DroppedFilterWarning

    class ProductModel(BaseModel):
        sku: Mapped[str] = mapped_column(String(20))
        name: Mapped[str] = mapped_column(String(100))
        category: Mapped[str | None] = mapped_column(String(50), nullable=True)
        price: Mapped[int | None] = mapped_column(nullable=True)
        rating: Mapped[float | None] = mapped_column(nullable=True)
        released_on: Mapped[datetime.date | None] = mapped_column(Date, nullable=True)

    manager = AsyncDatabaseManager("sqlite+aiosqlite:///:memory:")
    await manager.connect()
    async with manager.engine.begin() as connection:
        await connection.run_sync(ProductModel.__table__.create)

    async def run(**kwargs: Any) -> dict[str, Any]:
        async with manager.get_session_context() as session:
            repository = BaseRepository(session, model=ProductModel)
            try:
                with warnings.catch_warnings():
                    warnings.simplefilter("ignore", DroppedFilterWarning)
                    rows = await repository.list(**kwargs)
            except AppException as error:
                return {"error": {"code": error.code, "details": error.details}}
            return {"skus": sorted(row.sku for row in rows)}

    async with manager.get_session_context() as session:
        for row in PRODUCT_ROWS:
            values = {key: _python_value(ProductModel, key, value) for key, value in row.items()}
            values["created_at"] = datetime.datetime.fromisoformat(row["created_at"])
            values["updated_at"] = values["created_at"]
            session.add(ProductModel(**values))
        await session.commit()
    filters = [
        {
            "filters": case,
            "result": await run(filters={key: _python_value(ProductModel, key, value) for key, value in case.items()}),
        }
        for case in FILTER_CASES
    ]
    trees = [{"q": tree, "result": await run(where=_q(tree, ProductModel))} for tree in Q_CASES]
    await manager.disconnect()
    return {
        "python_sdk_version": version("tempest-fastapi-sdk"),
        "rows": PRODUCT_ROWS,
        "filters": filters,
        "q": trees,
    }


def record_db() -> dict[str, Any]:
    """Record the repository filter behavior on SQLite."""
    return asyncio.run(_record_db_async())


def main() -> None:
    """Write every fixture file."""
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
    (tests_dir / "schemas.json").write_text(json.dumps(record_schemas(), ensure_ascii=False, indent=2) + "\n")
    (tests_dir / "db.json").write_text(json.dumps(record_db(), ensure_ascii=False, indent=2) + "\n")
    (tests_dir / "exceptions.json").write_text(json.dumps(fixtures, ensure_ascii=False, indent=2) + "\n")
    (CRATE / "src" / "exceptions" / "builtin_translations.json").write_text(
        json.dumps(_BUILTIN_TRANSLATIONS, ensure_ascii=False, indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
