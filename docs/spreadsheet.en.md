# Spreadsheets: `.xlsx` the recipient works with

`tempest_rust_sdk::spreadsheet` ports the writing, the reading and the
Google Sheets support of `tempest_fastapi_sdk.spreadsheet` from 1.0.0. A PDF is what you send
when the numbers are final; a spreadsheet is what you send when the
recipient has to sort, filter, re-total or audit them.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.2", features = ["spreadsheet"] }
```

The formats and the theme (`SheetStyle`) are in every build; the writer
and the readers need the `spreadsheet` feature, Python's extra of the
same name.

## Formats that do not change with the reader's machine

A number format lives in the file, but Excel draws `#,##0.00` with the
**reader's** locale: a budget built in São Paulo shows `1,234.56` on an
en-US laptop. These formats pin pt-BR in the format itself with the
`[$-416]` language code:

| Constant | Shows |
| --- | --- |
| `BR_CURRENCY_FORMAT` | `R$ 1.234,56` |
| `BR_CURRENCY_FORMAT_NO_SYMBOL`, `BR_QUANTITY_FORMAT` | `1.234,56` |
| `BR_INTEGER_FORMAT` | `1.234` |
| `BR_PERCENT_FORMAT` | `30,00%` (the cell holds `0.30`) |
| `BR_DATE_FORMAT`, `BR_DATETIME_FORMAT` | `14/08/2026`, `14/08/2026 19:30` |
| `TEXT_FORMAT` | the text as is (a CPF with leading zeros) |

!!! tip "Write numbers, not text"
    A cell holding `"R$ 1.234,56"` neither sorts nor sums. A cell holding
    `1234.56` with `BR_CURRENCY_FORMAT` looks the same and stays a number.

## The writer

`SheetWriter` keeps the row cursor: describe the columns once and append
rows.

```rust
use tempest_rust_sdk::spreadsheet::{
    BR_CURRENCY_FORMAT, CellValue, Column, Formula, HorizontalAlignment, RowOptions, SheetWriter,
    new_workbook, workbook_to_bytes,
};

let mut workbook = new_workbook(&["Orçamento"]).unwrap();
let mut writer = SheetWriter::new(
    workbook.worksheet_from_index(0).unwrap(),
    vec![
        Column { width: Some(48), wrap: true, ..Column::new("Item") },
        Column { width: Some(12), horizontal: Some(HorizontalAlignment::Center), ..Column::new("Qtd.") },
        Column {
            width: Some(18),
            number_format: Some(BR_CURRENCY_FORMAT.to_owned()),
            ..Column::new("Valor")
        },
    ],
);
writer.title_block(&["PREFEITURA MUNICIPAL", "Pregão 1/2026"], None).unwrap();
writer.header_row(None).unwrap();
let row = RowOptions::default();
writer.write_row(&["Serviço de instalação".into(), 2.into(), 2930.0.into()], &row).unwrap();
writer.write_row(&["Cabo blindado".into(), 10.into(), 12.35.into()], &row).unwrap();
writer
    .total_row(&["Total".into(), CellValue::Empty, Formula::new("=SUM(C4:C5)").unwrap().into()])
    .unwrap();
writer.freeze_below(Some(4)).unwrap();
writer.apply_widths().unwrap();
let bytes: Vec<u8> = workbook_to_bytes(&mut workbook).unwrap();
assert!(bytes.starts_with(b"PK"));
```

- `title_block`: merged, centred, bold title lines.
- `header_row`: the header with the theme's fill and colour.
- `write_row`: one body row; `RowOptions` changes formats, bold, fill and
  grid.
- `group_row` / `total_row`: subheading and total, bold on the theme's
  fill.
- `blank_rows`, `freeze_below`, `apply_widths`.

!!! warning "Text is always text"
    A `String` starting with `=` is written as text, never as a formula:
    only `Formula` becomes one. Before that split, every user-supplied
    string in an export was a formula-injection vector.

## Reading a spreadsheet

The way back: an upload, a file, a downloaded export. Row 1 is the header
and every later row becomes a map (`XlsxRow`) keyed by it. A blank row is
skipped without shifting the numbering.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::spreadsheet::{
    Column, RowOptions, SheetWriter, XlsxCellValue, XlsxLimits, XlsxSource, new_workbook,
    read_xlsx, read_xlsx_as, workbook_to_bytes,
};

#[derive(Debug, Schema)]
struct Sale {
    produto: String,
    total: f64,
}

let mut workbook = new_workbook(&["Vendas"]).unwrap();
let mut writer = SheetWriter::new(
    workbook.worksheet_from_index(0).unwrap(),
    vec![Column::new("produto"), Column::new("total")],
);
writer.header_row(None).unwrap();
writer.write_row(&["Café".into(), 12.5.into()], &RowOptions::default()).unwrap();
writer.write_row(&["Pão".into(), 3.into()], &RowOptions::default()).unwrap();
let source = XlsxSource::from(workbook_to_bytes(&mut workbook).unwrap());

let rows = read_xlsx(&source, "Vendas", &XlsxLimits::default()).unwrap();
assert_eq!(rows[1]["total"], XlsxCellValue::Int(3));

let sales: Vec<Sale> = read_xlsx_as(&source, 0, true, &XlsxLimits::default()).unwrap();
assert_eq!((sales[0].produto.as_str(), sales[0].total), ("Café", 12.5));
```

- `read_xlsx(source, sheet, limits)`: one tab, by title or position
  (`SheetRef`; a negative one counts from the end, as a Python index).
- `read_xlsx_sheets(source, limits)`: every tab, by title, in workbook
  order.
- `read_xlsx_as::<T>(source, sheet, omit_blank, limits)`: each row becomes
  a `T` (`#[derive(Schema)]`). With `omit_blank`, an empty cell is left out
  and the field's default applies. The first failing row answers
  `SpreadsheetRowError` (422) with its row number in the sheet.
- `read_xlsx_async`, `read_xlsx_sheets_async`, `read_xlsx_as_async`: the
  same on the blocking pool, at most 4 reads at once
  (`DEFAULT_MAX_CONCURRENT_XLSX_READS`) or the `Semaphore` you pass.

### What each cell holds

`XlsxCellValue` follows openpyxl's rules:

| Cell | Value |
| --- | --- |
| number written without `.` or exponent | `Int` (`50`) |
| any other number | `Float` (`30.0`) |
| number with a date format | `DateTime` (a date-only cell at midnight) |
| number between 0 and 1 with a date format | `Time` |
| duration format (`[h]:mm`) | `Duration` |
| date outside the calendar | `Text("#VALUE!")` |
| formula | the result cached in the file |
| error (`#DIV/0!`) | the error text |

!!! tip "Declare numbers as `f64`"
    The Google export writes `30.0` and `50` in the same column. An `i64`
    field refuses `30.0`; an `f64` takes both.

### Limits against hostile files

An `.xlsx` is a ZIP, and the size of the upload says nothing about what
gets parsed: 1.7 MB can inflate to 505 MB of XML. Before any tab is opened
the reader checks the ZIP's central directory; then it counts rows as it
reads.

| `XlsxLimits` | Default | Past it |
| --- | --- | --- |
| `max_uncompressed_bytes` | 100 MiB | `SpreadsheetTooLargeError` (413) |
| `max_compression_ratio` | 100 (members of 1 MiB or more) | `SpreadsheetTooLargeError` (413) |
| `max_rows` | 100,000 data rows per tab | `SpreadsheetTooLargeError` (413) |

`None` turns a limit off; zero or negative is refused with
`SpreadsheetReadError::Invalid`, Python's `ValueError`. The reader never
returns part of a tab.

!!! warning "A file that is not a spreadsheet"
    A file that is not a ZIP, or a ZIP without the workbook parts, answers
    `InvalidSpreadsheetError` (422); a missing tab, `SheetNotFoundError`
    (422), with the tabs that exist in `details`.

## Reading a Google Sheet

A sheet shared as "Anyone with the link" is read without an API key,
through the public export. Any shape of link works: the share link, the
edit link, one with `#gid=` (the tab), one without `https://`, or the bare
ID.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::spreadsheet::{
    GoogleCsvLimits, GoogleExportFormat, SheetExportClient, SpreadsheetReadError,
    google_sheet_export_url, read_google_sheet_as,
};

#[derive(Debug, Schema)]
struct Sale {
    produto: String,
    total: f64,
}

async fn import(client: &dyn SheetExportClient, link: &str) -> Result<Vec<Sale>, SpreadsheetReadError> {
    read_google_sheet_as::<Sale>(client, link, true, GoogleCsvLimits::default()).await
}

let url = google_sheet_export_url(
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit#gid=42",
    GoogleExportFormat::Csv,
)
.unwrap();
assert_eq!(url, "https://docs.google.com/spreadsheets/d/1AbC-_9z/export?format=csv&gid=42");
```

- `read_google_sheet(client, link, limits)`: one tab as CSV. Every cell is
  **formatted text** in the sheet's locale (`"R$ 1.234,56"`).
- `read_google_sheet_as::<T>(...)`: each row into a schema; the first
  failing row answers `GoogleSheetRowError` (422) with its row number.
- `download_google_sheet_xlsx(client, link, max_bytes)`: the whole
  workbook as `.xlsx`, for `read_xlsx` and family.
- `read_google_sheet_xlsx(client, link, max_bytes, limits)`: every tab,
  with typed cells.

The `client` is a `SheetExportClient`. With the `http` feature,
`reqwest::Client` implements the trait: pass
`reqwest::Client::builder().timeout(...)` with the timeout you want. In a
test, implement the trait with canned answers.

!!! warning "A sheet that is not shared"
    Without link sharing, Google answers with the HTML sign-in page. The
    reader checks the `Content-Type` and answers `GoogleSheetAccessError`
    (502) with the URL, the status and the type received.

The body is counted as it arrives: past 10 MiB (CSV) or 32 MiB (`.xlsx`)
the transfer stops with `SpreadsheetTooLargeError` (413).

## What differs

- `Column::width` is the width stored in the file, as in openpyxl.
- Every written cell names its font (`Calibri` with no `font_name` in the
  theme), where openpyxl writes no name; Excel shows the same.
- A one-column `title_block` does not merge: `rust_xlsxwriter` refuses a
  single-cell merged range.
- There is no `Decimal`: money goes as `f64` with the currency format.
- `CellValue::Bool` is the boolean cell openpyxl writes for a `bool`
  (D81).
- The source is `XlsxSource`: bytes or a path. A file object does not
  go in; read the upload into a `Vec<u8>`.
- Reading uses no ready-made engine: it parses the XML with `zip` and
  `quick-xml` to tell `30` from `30.0` as openpyxl does.
- Dates and times reach the schema as ISO 8601 text, durations as
  seconds.
- The async reads share one semaphore per process; Python keeps one per
  event loop.
- The `client` is required: there is no owned client with a `timeout`
  as in Python. Redirects follow the client's policy (`reqwest` follows
  by default).
- The export format is the `GoogleExportFormat` enum: the `ValueError` of
  an invalid format does not exist.
- `gid` takes ASCII digits only; Python's `\d` takes other Unicode
  digits.

## Recap

- Formats with `[$-416]` so the file does not change with the locale.
- A number in the cell, the format on the column.
- Only `Formula` is a formula.
- `read_xlsx` reads a tab as rows keyed by its header; `read_xlsx_as`
  validates each row into a schema.
- The ZIP is checked before reading; past a limit, 413 and no partial
  data.
- A Google Sheet by link, without an API key: CSV with formatted text or
  typed `.xlsx`, through the `SheetExportClient`.
