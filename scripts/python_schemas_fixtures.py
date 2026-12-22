"""Record the pagination, cursor and search schemas of the Python SDK.

Imported by ``scripts/python_fixtures.py``.
"""

import json
from importlib.metadata import version
from typing import Any, ClassVar

from pydantic import ValidationError
from tempest_fastapi_sdk import AppException, BaseResponseSchema
from tempest_fastapi_sdk.schemas import (
    BasePaginationFilterSchema,
    BaseSearchSchema,
    CompactPaginationFilterSchema,
    CursorPaginationFilterSchema,
    SyncFilterSchema,
    build_pagination_link_header,
    decode_cursor,
    encode_cursor,
)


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
