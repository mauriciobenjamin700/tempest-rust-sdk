"""Record the Python spreadsheet reader for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/spreadsheet_reader.json``:

- ``workbooks``: each test workbook, base64. They are built here part by
  part, the XML written by hand and every ZIP entry dated 1980-01-01, so
  the bytes are the same on every run (``openpyxl`` stamps the clock into
  the archive) and each reader rule has a cell that exercises it: shared
  strings with runs, phonetic runs and ``x005F_``, inline strings, the
  ``str``, ``e``, ``b`` and ``d`` cell types, built-in and custom date
  formats, durations, the 1900 leap-year quirk, the 1904 date system,
  dates past year 9999, missing rows, empty ``<c/>`` cells, cells without
  a reference, rows wider and narrower than the header, and a sheet XML
  that inflates past the compression ratio;
- ``calls``: ``read_xlsx``, ``read_xlsx_sheets`` and ``read_xlsx_as`` on
  them, each with its arguments and either the rows, read back with
  :func:`encode` (with ``summary``, the count and the first two), or the
  error: an ``AppException`` as status, code,
  message, details and message params, a ``ValueError`` as its message.
"""

from __future__ import annotations

import base64
import zipfile
from datetime import datetime, time, timedelta
from io import BytesIO
from typing import Any

from pydantic import BaseModel

from tempest_fastapi_sdk.exceptions.base import AppException
from tempest_fastapi_sdk.spreadsheet import read_xlsx, read_xlsx_as, read_xlsx_sheets

MAIN: str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
RELS: str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PACKAGE_RELS: str = "http://schemas.openxmlformats.org/package/2006/relationships"

STYLES: str = f"""<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="{MAIN}">
<numFmts count="4">
<numFmt numFmtId="164" formatCode="dd/mm/yyyy"/>
<numFmt numFmtId="165" formatCode="[$-416]&quot;R$&quot; #,##0.00"/>
<numFmt numFmtId="166" formatCode="[h]:mm:ss"/>
<numFmt numFmtId="167" formatCode="&quot;day&quot; 0"/>
</numFmts>
<fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>
<fills count="1"><fill><patternFill patternType="none"/></fill></fills>
<borders count="1"><border/></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="9">
<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
<xf numFmtId="14" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="166" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="21" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="22" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="167" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
<xf numFmtId="10" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
</cellXfs>
</styleSheet>"""

SHARED: list[str] = [
    "<si><t>texto</t></si>",
    "<si><r><t>inte</t></r><r><rPr><b/></rPr><t>iro</t></r><rPh sb=\"0\" eb=\"1\"><t>IGNORADO</t></rPh></si>",
    "<si><t>Café &amp; pão</t></si>",
    "<si><t>sub_x005F_x0041_</t></si>",
    "<si><t xml:space=\"preserve\">  espaço  </t></si>",
    "<si/>",
]

TYPES_SHEET: str = """
<row r="1">
<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="inlineStr"><is><t>decimal</t></is></c>
<c r="D1" t="inlineStr"><is><t>data</t></is></c><c r="E1" t="inlineStr"><is><t>hora</t></is></c>
<c r="F1" t="inlineStr"><is><t>duracao</t></is></c><c r="G1" t="inlineStr"><is><t>bool</t></is></c>
<c r="H1" t="inlineStr"><is><t>moeda</t></is></c><c r="I1" t="inlineStr"><is><t>pct</t></is></c>
<c r="J1" t="inlineStr"><is><t>literal</t></is></c>
</row>
<row r="2">
<c r="A2" t="s"><v>2</v></c><c r="B2"><v>42</v></c><c r="C2"><v>3.50</v></c><c r="D2" s="2"><v>46000</v></c>
<c r="E2" s="5"><v>0.5</v></c><c r="F2" s="4"><v>1.25</v></c><c r="G2" t="b"><v>1</v></c>
<c r="H2" s="3"><v>1234.5</v></c><c r="I2" s="8"><v>0.4</v></c><c r="J2" s="7"><v>7</v></c>
</row>
<row r="3">
<c r="A3" t="inlineStr"><is><r><t>em </t></r><r><t>linha</t></r></is></c><c r="B3"><v>30.0</v></c><c r="C3"><v>1E3</v></c>
<c r="D3" s="6"><v>46000.75</v></c><c r="E3" s="1"><v>0</v></c><c r="F3" t="str"><f>A1</f><v>resultado</v></c>
<c r="G3" t="b"><v>0</v></c><c r="H3" t="e"><v>#DIV/0!</v></c><c r="I3" t="d"><v>2026-01-02T03:04:05</v></c>
<c r="J3" s="2"><v>3000000</v></c>
</row>
<row r="5">
<c r="A5" t="s"><v>3</v></c><c r="C5"/><c t="inlineStr"><is><t>sem ref</t></is></c><c r="E5" s="2"><v>59</v></c>
<c r="F5" s="2"><v>61</v></c><c r="G5" s="2"><v>-1</v></c>
</row>
<row r="6"><c r="A6" t="inlineStr"><is><t></t></is></c><c r="B6" t="s"><v>5</v></c><c r="C6"><v></v></c></row>
<row r="7">
<c r="A7" t="s"><v>4</v></c><c r="B7"><v>-7</v></c><c r="C7"><v>2.5e-3</v></c><c r="K7"><v>99</v></c>
</row>
<row r="8"><c r="A8" t="inlineStr"><is><t>curta</t></is></c></row>
<row r="9"/>
<row r="10"><c r="B10" s="4"><v>-0.5</v></c><c r="D10" s="2"><v>0.999999999</v></c></row>
"""

HEADERS_SHEET: str = """
<row r="1">
<c r="A1"><v>2026</v></c><c r="B1"><v>1.5</v></c><c r="C1" t="b"><v>1</v></c><c r="D1" s="2"><v>46000</v></c>
<c r="F1" t="inlineStr"><is><t>a</t></is></c><c r="G1" t="inlineStr"><is><t>a</t></is></c>
<c r="H1" s="4"><v>1.5</v></c><c r="I1" s="5"><v>0.25</v></c><c r="J1"><v>1e20</v></c>
</row>
<row r="2">
<c r="A2"><v>1</v></c><c r="B2"><v>2</v></c><c r="C2"><v>3</v></c><c r="D2"><v>4</v></c><c r="E2"><v>5</v></c>
<c r="F2"><v>6</v></c><c r="G2"><v>7</v></c><c r="H2"><v>8</v></c><c r="I2"><v>9</v></c><c r="J2"><v>10</v></c>
</row>
"""

SALES_SHEET: str = """
<row r="1"><c r="A1" t="inlineStr"><is><t>produto</t></is></c><c r="B1" t="inlineStr"><is><t>total</t></is></c>
<c r="C1" t="inlineStr"><is><t>quantidade</t></is></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t>Café</t></is></c><c r="B2"><v>12.5</v></c><c r="C2"><v>2</v></c></row>
<row r="3"><c r="A3" t="inlineStr"><is><t>Pão</t></is></c><c r="B3"><v>3</v></c></row>
"""

ERRORS_SHEET: str = """
<row r="1"><c r="A1" t="inlineStr"><is><t>produto</t></is></c><c r="B1" t="inlineStr"><is><t>total</t></is></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t>Leite</t></is></c><c r="B2"><v>4</v></c></row>
<row r="4"><c r="A4" t="inlineStr"><is><t>Queijo</t></is></c><c r="B4" t="inlineStr"><is><t>abc</t></is></c></row>
"""

MISSING_SHEET: str = """
<row r="1"><c r="A1" t="inlineStr"><is><t>produto</t></is></c><c r="B1" t="inlineStr"><is><t>total</t></is></c></row>
<row r="2"><c r="A2" t="inlineStr"><is><t></t></is></c><c r="B2"><v>1</v></c></row>
"""

LATE_SHEET: str = """
<row r="3"><c r="A3" t="inlineStr"><is><t>cabecalho</t></is></c></row>
<row r="4"><c r="A4"><v>1</v></c></row>
"""

DATE1904_SHEET: str = """
<row r="1"><c r="A1" t="inlineStr"><is><t>d</t></is></c><c r="B1" t="inlineStr"><is><t>e</t></is></c></row>
<row r="2"><c r="A2" s="2"><v>1</v></c><c r="B2" s="2"><v>45000.5</v></c></row>
<row r="3"><c r="A3" s="2"><v>0.25</v></c><c r="B3" s="2"><v>59</v></c></row>
"""


def sheet_xml(rows: str) -> str:
    """One worksheet part around ``rows``."""
    return (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
        f'<worksheet xmlns="{MAIN}" xmlns:r="{RELS}"><sheetData>{rows}</sheetData></worksheet>'
    )


def bomb_rows() -> str:
    """A tab whose XML is mostly one repeated row: over 1 MiB, ratio > 100."""
    row: str = '<row><c t="inlineStr"><is><t>x</t></is></c></row>'
    return '<row r="1"><c r="A1" t="inlineStr"><is><t>h</t></is></c></row>' + row * 30_000


def xlsx(
    sheets: list[tuple[str, str]],
    *,
    date1904: bool = False,
    shared: bool = True,
    content_types: bool = True,
) -> bytes:
    """A workbook with ``sheets`` (title, rows XML), dated 1980-01-01."""
    overrides: str = "".join(
        f'<Override PartName="/xl/worksheets/sheet{index}.xml" '
        f'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        for index in range(1, len(sheets) + 1)
    )
    parts: dict[str, str] = {
        "_rels/.rels": (
            f'<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="{PACKAGE_RELS}">'
            f'<Relationship Id="rId1" Type="{RELS}/officeDocument" Target="xl/workbook.xml"/>'
            "</Relationships>"
        ),
        "xl/workbook.xml": (
            f'<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="{MAIN}" xmlns:r="{RELS}">'
            + (f'<workbookPr date1904="1"/>' if date1904 else "<workbookPr/>")
            + "<sheets>"
            + "".join(
                f'<sheet name="{title}" sheetId="{index}" r:id="rId{index}"/>'
                for index, (title, _) in enumerate(sheets, start=1)
            )
            + "</sheets></workbook>"
        ),
        "xl/_rels/workbook.xml.rels": (
            f'<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="{PACKAGE_RELS}">'
            + "".join(
                f'<Relationship Id="rId{index}" Type="{RELS}/worksheet" Target="worksheets/sheet{index}.xml"/>'
                for index in range(1, len(sheets) + 1)
            )
            + f'<Relationship Id="rIdS" Type="{RELS}/styles" Target="styles.xml"/>'
            + (f'<Relationship Id="rIdT" Type="{RELS}/sharedStrings" Target="sharedStrings.xml"/>' if shared else "")
            + "</Relationships>"
        ),
        "xl/styles.xml": STYLES,
    }
    if content_types:
        parts["[Content_Types].xml"] = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            '<Override PartName="/xl/styles.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>'
            + (
                '<Override PartName="/xl/sharedStrings.xml" '
                'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>'
                if shared
                else ""
            )
            + overrides
            + "</Types>"
        )
    if shared:
        parts["xl/sharedStrings.xml"] = (
            f'<?xml version="1.0" encoding="UTF-8"?><sst xmlns="{MAIN}" count="{len(SHARED)}">'
            + "".join(SHARED)
            + "</sst>"
        )
    for index, (_, rows) in enumerate(sheets, start=1):
        parts[f"xl/worksheets/sheet{index}.xml"] = sheet_xml(rows)
    buffer: BytesIO = BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, text in parts.items():
            info: zipfile.ZipInfo = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, text.encode())
    return buffer.getvalue()


WORKBOOKS: dict[str, bytes] = {
    "types": xlsx([("Tipos", TYPES_SHEET)]),
    "headers": xlsx([("Cabeçalhos", HEADERS_SHEET)]),
    "multi": xlsx(
        [("Vendas", SALES_SHEET), ("Resumo", ERRORS_SHEET), ("Vazia", ""), ("Tarde", LATE_SHEET)],
    ),
    "sales": xlsx([("Vendas", SALES_SHEET), ("Erros", ERRORS_SHEET), ("Faltando", MISSING_SHEET)]),
    "date1904": xlsx([("Datas", DATE1904_SHEET)], date1904=True, shared=False),
    "bomb": xlsx([("Bomba", bomb_rows())], shared=False),
    "no_content_types": xlsx([("Tipos", TYPES_SHEET)], content_types=False),
    "not_zip": b"this is not a zip archive",
}


class Sale(BaseModel):
    """The row schema of ``read_xlsx_as``; ``Sale`` in the Rust test."""

    produto: str
    total: float
    quantidade: int = 0


def encode(value: Any) -> dict[str, Any]:
    """A read cell as ``{"t": type, "v": value}``, exact for every type."""
    if value is None:
        return {"t": "empty", "v": None}
    if isinstance(value, bool):
        return {"t": "bool", "v": value}
    if isinstance(value, int):
        return {"t": "int", "v": value}
    if isinstance(value, float):
        return {"t": "float", "v": repr(value)}
    if isinstance(value, str):
        return {"t": "text", "v": value}
    if isinstance(value, datetime):
        return {"t": "datetime", "v": value.isoformat()}
    if isinstance(value, time):
        return {"t": "time", "v": value.isoformat()}
    if isinstance(value, timedelta):
        return {"t": "duration", "v": repr(value.total_seconds())}
    raise TypeError(f"unexpected cell {value!r}")


def rows_of(rows: list[dict[str, Any]]) -> list[list[list[Any]]]:
    """Rows as ordered ``[header, cell]`` pairs: a JSON object would lose order."""
    return [[[key, encode(value)] for key, value in row.items()] for row in rows]


CALLS: list[dict[str, Any]] = [
    {"call": "read_xlsx", "workbook": "types"},
    {"call": "read_xlsx", "workbook": "headers"},
    {"call": "read_xlsx", "workbook": "date1904"},
    {"call": "read_xlsx_sheets", "workbook": "multi"},
    {"call": "read_xlsx", "workbook": "multi", "sheet": "Resumo"},
    {"call": "read_xlsx", "workbook": "multi", "sheet": -1},
    {"call": "read_xlsx", "workbook": "multi", "sheet": -4},
    {"call": "read_xlsx", "workbook": "multi", "sheet": 4},
    {"call": "read_xlsx", "workbook": "multi", "sheet": -5},
    {"call": "read_xlsx", "workbook": "multi", "sheet": "Nada 'x'"},
    {"call": "read_xlsx_as", "workbook": "sales"},
    {"call": "read_xlsx_as", "workbook": "sales", "omit_blank": False},
    {"call": "read_xlsx_as", "workbook": "sales", "sheet": "Erros"},
    {"call": "read_xlsx_as", "workbook": "sales", "sheet": "Faltando"},
    {"call": "read_xlsx", "workbook": "types", "max_rows": 3},
    {"call": "read_xlsx", "workbook": "types", "max_rows": 6},
    {"call": "read_xlsx_sheets", "workbook": "multi", "max_rows": 1},
    {"call": "read_xlsx", "workbook": "types", "max_rows": 0},
    {"call": "read_xlsx", "workbook": "types", "max_compression_ratio": -1.0},
    {"call": "read_xlsx", "workbook": "types", "max_uncompressed_bytes": 0},
    {"call": "read_xlsx", "workbook": "types", "max_uncompressed_bytes": 500},
    {"call": "read_xlsx", "workbook": "bomb"},
    {"call": "read_xlsx", "workbook": "bomb", "max_compression_ratio": 2000.0, "summary": True},
    {"call": "read_xlsx", "workbook": "bomb", "max_compression_ratio": None, "max_rows": None, "summary": True},
    {"call": "read_xlsx", "workbook": "types", "max_rows": None, "max_uncompressed_bytes": None, "max_compression_ratio": None},
    {"call": "read_xlsx", "workbook": "no_content_types"},
    {"call": "read_xlsx", "workbook": "not_zip"},
    {"call": "read_xlsx_sheets", "workbook": "not_zip", "max_uncompressed_bytes": None, "max_compression_ratio": None},
]


def run(call: dict[str, Any]) -> dict[str, Any]:
    """Make ``call`` and record its rows or its error."""
    source: bytes = WORKBOOKS[call["workbook"]]
    limits: dict[str, Any] = {
        key: call[key] for key in ("max_rows", "max_uncompressed_bytes", "max_compression_ratio") if key in call
    }
    try:
        if call["call"] == "read_xlsx":
            rows = rows_of(read_xlsx(source, sheet=call.get("sheet", 0), **limits))
            if call.get("summary"):
                return {"count": len(rows), "rows": rows[:2]}
            return {"rows": rows}
        if call["call"] == "read_xlsx_sheets":
            sheets = read_xlsx_sheets(source, **limits)
            return {"sheets": [[title, rows_of(rows)] for title, rows in sheets.items()]}
        models = read_xlsx_as(
            source, Sale, sheet=call.get("sheet", 0), omit_blank=call.get("omit_blank", True), **limits
        )
        return {"models": [model.model_dump() for model in models]}
    except AppException as error:
        details: dict[str, Any] = dict(error.details)
        if error.code == "SPREADSHEET_INVALID":
            details = {key: "<reason>" for key in details}
        return {
            "error": {
                "status": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": details,
                "message_params": {key: str(value) for key, value in (error.message_params or {}).items()},
            }
        }
    except ValueError as error:
        return {"value_error": str(error)}


def record_spreadsheet_reader() -> dict[str, Any]:
    """Every workbook and every call with its outcome."""
    return {
        "workbooks": {name: base64.b64encode(data).decode() for name, data in WORKBOOKS.items()},
        "calls": [{**call, **run(call)} for call in CALLS],
    }
