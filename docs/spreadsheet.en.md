# Spreadsheets: `.xlsx` the recipient works with

`tempest_rust_sdk::spreadsheet` ports the writing half of
`tempest_fastapi_sdk.spreadsheet` from 0.385.0. A PDF is what you send
when the numbers are final; a spreadsheet is what you send when the
recipient has to sort, filter, re-total or audit them.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["spreadsheet"] }
```

The formats and the theme (`SheetStyle`) are in every build; the writer
needs the `spreadsheet` feature (`rust_xlsxwriter`), Python's extra of the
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

## What differs

- `Column::width` is the width stored in the file, as in openpyxl.
- Every written cell names its font (`Calibri` with no `font_name` in the
  theme), where openpyxl writes no name; Excel shows the same.
- A one-column `title_block` does not merge: `rust_xlsxwriter` refuses a
  single-cell merged range.
- There is no `Decimal`: money goes as `f64` with the currency format.
- Reading (`read_xlsx` and family) and Google Sheets arrive in the next
  slices.

## Recap

- Formats with `[$-416]` so the file does not change with the locale.
- A number in the cell, the format on the column.
- Only `Formula` is a formula.
