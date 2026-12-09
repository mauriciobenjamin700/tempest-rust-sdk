"""Record the Python spreadsheet writer for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/spreadsheet.json``:

- ``formats`` and ``style``: the number-format constants and the default
  theme;
- ``formula_errors``: the ``ValueError`` of a ``Formula`` that does not
  start with ``=``;
- ``workbooks``: each of :data:`SCENARIOS` written with ``SheetWriter``,
  saved, loaded back with ``openpyxl`` and dumped by :func:`dump`, with
  the row cursor after every call.

The dump is what a reader of the file sees, not the bytes: per sheet the
title, merged ranges, frozen cell and column widths; per cell its value
(numbers as floats, dates as Excel serials, formulas as their text), type,
number format, font, fill, alignment and border. Colours keep their last
six hex digits: ``openpyxl`` writes ``00`` as alpha where Excel writes
``FF``.
"""

from __future__ import annotations

from datetime import date, datetime
from decimal import Decimal
from io import BytesIO
from typing import Any

from openpyxl import load_workbook
from openpyxl.utils.datetime import to_excel

from tempest_fastapi_sdk.spreadsheet import (
    BR_CURRENCY_FORMAT,
    BR_CURRENCY_FORMAT_NO_SYMBOL,
    BR_DATE_FORMAT,
    BR_DATETIME_FORMAT,
    BR_INTEGER_FORMAT,
    BR_PERCENT_FORMAT,
    BR_QUANTITY_FORMAT,
    DEFAULT_SHEET_STYLE,
    TEXT_FORMAT,
    Column,
    Formula,
    SheetStyle,
    SheetWriter,
    new_workbook,
    workbook_to_bytes,
)

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "budget",
        "sheets": ["Orçamento"],
        "columns": [
            {"title": "Item", "width": 48, "wrap": True},
            {"title": "Qtd.", "width": 12, "horizontal": "center"},
            {"title": "Valor", "width": 18, "number_format": BR_CURRENCY_FORMAT},
        ],
        "calls": [
            ["title_block", {"lines": ["PREFEITURA MUNICIPAL", "Pregão 1/2026"]}],
            ["header_row", {}],
            ["write_row", {"values": [["str", "Serviço de instalação"], ["int", 2], ["decimal", "2930.00"]]}],
            ["write_row", {"values": [["str", "Cabo\x01 blindado"], ["float", 1.5], ["decimal", "12.35"]]}],
            ["group_row", {"values": [["str", "Mão de obra"], ["none"], ["none"]]}],
            ["write_row", {"values": [["str", "=HYPERLINK(\"x\")"], ["none"], ["formula", "=C4*2"]]}],
            ["total_row", {"values": [["str", "Total"], ["none"], ["formula", "=SUM(C4:C6)"]]}],
            ["blank_rows", {"count": 2}],
            [
                "write_row",
                {
                    "values": [["date", "2026-08-14"], ["datetime", "2026-08-14T19:30:00"], ["float", 0.3]],
                    "formats": [None, BR_DATETIME_FORMAT, BR_PERCENT_FORMAT],
                },
            ],
            ["write_row", {"values": [["date", "2026-08-14"], ["datetime", "2026-08-14T19:30:00"], ["int", 1], ["str", "extra"]]}],
            ["freeze_below", {}],
            ["apply_widths", {}],
        ],
    },
    {
        "name": "themed",
        "sheets": ["Preços", "Resumo"],
        "style": {"title_size": 14, "header_background": "C00000", "font_name": "Arial", "border_color": "000000"},
        "start_row": 3,
        "columns": [
            {"title": "Código", "number_format": TEXT_FORMAT},
            {"title": "Quantidade", "width": 10, "number_format": BR_INTEGER_FORMAT, "horizontal": "right"},
        ],
        "calls": [
            ["title_block", {"lines": ["Tabela de preços"], "span": 4}],
            ["header_row", {"titles": ["Cód.", "Qtd.", "Obs."]}],
            ["write_row", {"values": [["str", "0001"], ["int", 1234]], "border": False, "background": "EEEEEE"}],
            ["write_row", {"values": [["str", "0002"], ["int", -5]], "bold": True}],
            ["freeze_below", {"row": 2}],
            ["apply_widths", {}],
        ],
    },
    {"name": "untitled", "sheets": [], "columns": [], "calls": [["write_row", {"values": [["str", "solto"]]}]]},
]
"""The workbooks: sheets, the first sheet's writer and its calls."""


def _value(spec: list[Any]) -> Any:
    """A cell value from its JSON spec.

    Args:
        spec (list[Any]): ``[kind]`` or ``[kind, text]``.

    Returns:
        Any: The value.
    """
    kind: str = spec[0]
    if kind == "none":
        return None
    if kind == "decimal":
        return Decimal(spec[1])
    if kind == "date":
        return date.fromisoformat(spec[1])
    if kind == "datetime":
        return datetime.fromisoformat(spec[1])
    if kind == "formula":
        return Formula(spec[1])
    return spec[1]


def _color(color: Any) -> str | None:
    """The last six hex digits of an ``openpyxl`` colour.

    Args:
        color (Any): The colour, or ``None``.

    Returns:
        str | None: ``RRGGBB``.
    """
    if color is None or not isinstance(color.rgb, str):
        return None
    return color.rgb[-6:]


def _cell(cell: Any) -> dict[str, Any]:
    """One cell as a reader sees it.

    Args:
        cell (Any): The loaded cell.

    Returns:
        dict[str, Any]: Value, type and style.
    """
    value: Any = cell.value
    if isinstance(value, datetime | date):
        value = float(to_excel(value))
    elif isinstance(value, int | float) and not isinstance(value, bool):
        value = float(value)
    border = cell.border
    return {
        "ref": cell.coordinate,
        "value": value,
        "type": cell.data_type,
        "number_format": cell.number_format,
        "font": {
            "bold": bool(cell.font.b),
            "size": float(cell.font.sz) if cell.font.sz is not None else None,
            "color": _color(cell.font.color),
            "name": cell.font.name,
        },
        "fill": _color(cell.fill.fgColor) if cell.fill.fill_type == "solid" else None,
        "alignment": {
            "horizontal": cell.alignment.horizontal,
            "vertical": cell.alignment.vertical,
            "wrap": bool(cell.alignment.wrap_text),
        },
        "border": [
            [side.style, _color(side.color)]
            for side in (border.left, border.right, border.top, border.bottom)
        ],
    }


def dump(data: bytes) -> list[dict[str, Any]]:
    """A saved workbook as a reader sees it.

    Args:
        data (bytes): The ``.xlsx``.

    Returns:
        list[dict[str, Any]]: One entry per sheet.
    """
    workbook = load_workbook(BytesIO(data))
    sheets: list[dict[str, Any]] = []
    for sheet in workbook.worksheets:
        sheets.append(
            {
                "title": sheet.title,
                "merged": sorted(str(merged) for merged in sheet.merged_cells.ranges),
                "freeze": sheet.freeze_panes,
                "widths": {
                    letter: dimension.width
                    for letter, dimension in sorted(sheet.column_dimensions.items())
                    if dimension.customWidth
                },
                "cells": [
                    _cell(cell)
                    for row in sheet.iter_rows()
                    for cell in row
                    if cell.value is not None or cell.has_style
                ],
            }
        )
    return sheets


def _scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Write one workbook and dump it.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario, the cursor after each call and the
        dump.
    """
    workbook = new_workbook(*scenario["sheets"])
    style: SheetStyle = SheetStyle(**scenario["style"]) if "style" in scenario else DEFAULT_SHEET_STYLE
    writer = SheetWriter(
        workbook.worksheets[0],
        [Column(**column) for column in scenario["columns"]],
        style=style,
        start_row=scenario.get("start_row", 1),
    )
    cursors: list[int] = []
    for name, arguments in scenario["calls"]:
        options: dict[str, Any] = dict(arguments)
        if "values" in options:
            options["values"] = [_value(spec) for spec in options["values"]]
        result: Any = getattr(writer, name)(**options)
        cursors.append(writer.row if result is None else result)
    return {**scenario, "cursors": cursors, "dump": dump(workbook_to_bytes(workbook))}


def record_spreadsheet() -> dict[str, Any]:
    """Record every scenario and constant.

    Returns:
        dict[str, Any]: The fixture document.
    """
    formula_errors: list[list[str]] = []
    for expression in ["SUM(A1)", "", " =A1"]:
        try:
            Formula(expression)
        except ValueError as error:
            formula_errors.append([expression, str(error)])
    return {
        "formats": {
            "BR_CURRENCY_FORMAT": BR_CURRENCY_FORMAT,
            "BR_CURRENCY_FORMAT_NO_SYMBOL": BR_CURRENCY_FORMAT_NO_SYMBOL,
            "BR_QUANTITY_FORMAT": BR_QUANTITY_FORMAT,
            "BR_INTEGER_FORMAT": BR_INTEGER_FORMAT,
            "BR_PERCENT_FORMAT": BR_PERCENT_FORMAT,
            "BR_DATE_FORMAT": BR_DATE_FORMAT,
            "BR_DATETIME_FORMAT": BR_DATETIME_FORMAT,
            "TEXT_FORMAT": TEXT_FORMAT,
        },
        "style": {
            "title_size": DEFAULT_SHEET_STYLE.title_size,
            "header_background": DEFAULT_SHEET_STYLE.header_background,
            "header_foreground": DEFAULT_SHEET_STYLE.header_foreground,
            "header_size": DEFAULT_SHEET_STYLE.header_size,
            "group_background": DEFAULT_SHEET_STYLE.group_background,
            "total_background": DEFAULT_SHEET_STYLE.total_background,
            "border_color": DEFAULT_SHEET_STYLE.border_color,
            "font_name": DEFAULT_SHEET_STYLE.font_name,
        },
        "formula_errors": formula_errors,
        "workbooks": [_scenario(scenario) for scenario in SCENARIOS],
    }


__all__: list[str] = ["record_spreadsheet", "dump"]
