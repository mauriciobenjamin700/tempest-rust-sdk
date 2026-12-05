"""Record how Pydantic coerces and rejects input, for ``#[derive(Schema)]``.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/input.json``. Every case validates
one dictionary against a ``BaseSchema`` and records either the dumped value
or the full error list (``type``, ``loc``, ``msg``, ``input``, ``ctx``).
"""

import datetime
import json
import uuid
from typing import Any

from pydantic import Field, TypeAdapter, ValidationError

from tempest_fastapi_sdk import BaseSchema


class InnerSchema(BaseSchema):
    """A nested schema with one required integer."""

    n: int


class ScalarsSchema(BaseSchema):
    """One optional field per supported type."""

    s: str | None = None
    i: int | None = None
    f: float | None = None
    b: bool | None = None
    u: uuid.UUID | None = None
    d: datetime.datetime | None = None
    l: list[int] | None = None
    m: InnerSchema | None = None
    o: dict[str, Any] | None = None


class ConstrainedSchema(BaseSchema):
    """Every constraint the derive supports."""

    name: str = Field(min_length=1, max_length=5)
    price: int = Field(ge=0, le=100)
    ratio: float = Field(default=0.5, gt=0, lt=1)
    tags: list[str] = Field(min_length=1, max_length=2)
    code: str | None = Field(default=None, min_length=2)
    count: int = 3


class NestedSchema(BaseSchema):
    """Required nested schema and a list of them."""

    inner: InnerSchema
    items: list[InnerSchema] = Field(default_factory=list)


SCHEMAS: dict[str, type[BaseSchema]] = {
    "scalars": ScalarsSchema,
    "constrained": ConstrainedSchema,
    "nested": NestedSchema,
}

UUID_TEXT: str = "12345678-1234-5678-1234-567812345678"

SCALAR_INPUTS: dict[str, list[Any]] = {
    "s": ["x", " x ", "", 1, 1.5, True, None, [], {}],
    "i": [1, -1, 3.0, 3.5, "12", " 12 ", "1_000", "3.0", "3.00", "3.5", "1e3", "abc", "", True, False,
          None, [], {}, "+5", "-0", "0x10", "1.", "  ", "_1", "1__0", "1_", "00012", "٣"],
    "f": [1, 1.5, "1.5", " 2 ", "abc", "1e3", "1_0", ".5", "5.", "0x1p3", True, None, [], "", " -1.5e-3 "],
    "b": [True, False, 0, 1, 2, "true", "False", "yes", "no", "on", "off", "1", "0", "t", "f", "y", "n",
          " true ", "maybe", None, 1.0, 0.0, 0.5, [], "", "TRUE", "Yes"],
    "u": [UUID_TEXT, UUID_TEXT.replace("-", ""), "{" + UUID_TEXT + "}", "urn:uuid:" + UUID_TEXT, "bad", 1,
          None, " " + UUID_TEXT + " ", UUID_TEXT[:-1] + "Z", UUID_TEXT.upper(), "", "x" * 32, UUID_TEXT[:-2], UUID_TEXT + "0",
          UUID_TEXT[:-8] + "-" + UUID_TEXT[-8:], "1234567-81234" + UUID_TEXT[13:], "{" + UUID_TEXT[:-1] + "g}",
          "urn:uuid:" + UUID_TEXT[:-1] + "g", "{" + UUID_TEXT, "é" + UUID_TEXT[1:], UUID_TEXT.replace("-", "_"),
          "urn:uuid:bad", UUID_TEXT[:-1] + "é", "0" * 31 + "-"],
    "d": ["2024-01-01T12:00:00Z", "2024-01-01T12:00:00", "2024-01-01 12:00:00+03:00", "2024-01-01",
          "2024-01-01T12:00", "2024-13-01T00:00:00", "2024-02-30", "bad", "", 1700000000, 1700000000.5,
          "1700000000", 1700000000000, None, True, "2024-01-01T12:00:00.1234567Z", " 2024-01-01T12:00:00Z ",
          "2024-01-01T25:00:00", "2024-01-01X12:00:00", "2024-01-01T12:00:00+25:00"],
    "l": [[1, 2], [1, "x"], "1", 1, None, {}, [None], ["2", 3.0], [[1]], [1, "x", "y"]],
    "m": [{"n": 1}, {"n": "x"}, {}, [], "x", 1, None],
    "o": [{}, {"a": 1}, [], "x", None],
}

CONSTRAINED_INPUTS: list[dict[str, Any]] = [
    {"name": "Pen", "price": 3, "tags": ["a"]},
    {"name": " Pen ", "price": "3", "tags": ["a", "b"], "ratio": "0.25", "code": "XY"},
    {},
    {"name": " ", "price": -1, "tags": [], "ratio": 0, "code": "X"},
    {"name": "Fountain", "price": 101, "tags": ["a", "b", "c"], "ratio": 1, "code": None},
    {"name": "Pen", "price": "x", "tags": "a", "ratio": "y", "count": None},
    {"name": "Pen", "price": 3.5, "tags": [1], "count": "4"},
    {"name": 1, "price": None, "tags": None},
    {"name": "Pen", "price": 0, "tags": ["a"], "ratio": 0.999, "extra": True},
]

NESTED_INPUTS: list[dict[str, Any]] = [
    {"inner": {"n": 1}},
    {"inner": {"n": 1}, "items": [{"n": 2}, {"n": "3"}]},
    {},
    {"inner": {}},
    {"inner": None},
    {"inner": {"n": 1}, "items": [{"n": "x"}, {}, 5]},
    {"inner": [1]},
]


def _dump_datetime(value: Any) -> Any:
    """Normalize a dumped datetime to UTC, as the Rust field stores it.

    Args:
        value (Any): The dumped ``d`` value (an ISO string or ``None``).

    Returns:
        Any: The UTC value in Pydantic's JSON format, or ``value``.
    """
    if not isinstance(value, str):
        return value
    parsed: datetime.datetime = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=datetime.UTC)
    return TypeAdapter(datetime.datetime).dump_python(parsed.astimezone(datetime.UTC), mode="json")


def _case(schema: str, data: dict[str, Any]) -> dict[str, Any]:
    """Validate one input and record the outcome.

    Args:
        schema (str): Key of :data:`SCHEMAS`.
        data (dict[str, Any]): The input.

    Returns:
        dict[str, Any]: ``schema``, ``input`` and ``ok`` or ``errors``.
    """
    try:
        dumped: dict[str, Any] = json.loads(SCHEMAS[schema].model_validate(data).model_dump_json())
    except ValidationError as error:
        return {"schema": schema, "input": data, "errors": json.loads(error.json(include_url=False))}
    if "d" in dumped:
        dumped["d"] = _dump_datetime(dumped["d"])
    return {"schema": schema, "input": data, "ok": dumped}


def record_input() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: ``{"cases": [...]}``.
    """
    cases: list[dict[str, Any]] = []
    for field, values in SCALAR_INPUTS.items():
        cases.extend(_case("scalars", {field: value}) for value in values)
    cases.extend(_case("constrained", data) for data in CONSTRAINED_INPUTS)
    cases.extend(_case("nested", data) for data in NESTED_INPUTS)
    return {"cases": cases}
