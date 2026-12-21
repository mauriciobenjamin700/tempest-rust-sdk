//! Contract tests: a workbook written by `SheetWriter` reads back as the
//! Python SDK's does.
//!
//! `tests/fixtures/spreadsheet.json` is recorded by
//! `scripts/python_spreadsheet_fixtures.py`: each scenario's workbook,
//! written by Python's `SheetWriter`, loaded back with `openpyxl` and
//! dumped. `xlsx_dump::dump` reads the `.xlsx` this crate writes the way `openpyxl`
//! does (merged cells past the anchor are not cells, a number under a date
//! format is a date), so the two dumps compare as values.
//!
//! The one difference normalized here: `rust_xlsxwriter` names the font of
//! every format (`Calibri`), where `openpyxl` writes none and leaves the
//! default to the reader; with no `font_name` in the theme, `Calibri`
//! reads as `None`.
#![cfg(feature = "spreadsheet")]

mod xlsx_dump;

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{Value, json};
use tempest_rust_sdk::spreadsheet::{
    BR_CURRENCY_FORMAT, BR_CURRENCY_FORMAT_NO_SYMBOL, BR_DATE_FORMAT, BR_DATETIME_FORMAT,
    BR_INTEGER_FORMAT, BR_PERCENT_FORMAT, BR_QUANTITY_FORMAT, CellValue, Column, Formula,
    HorizontalAlignment, RowOptions, SheetStyle, SheetWriter, TEXT_FORMAT, new_workbook,
    workbook_to_bytes,
};
use xlsx_dump::{dump, without_default_font};

const FIXTURES: &str = include_str!("fixtures/spreadsheet.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn value(spec: &Value) -> CellValue {
    let text = || spec[1].as_str().expect("text");
    match spec[0].as_str().expect("kind") {
        "none" => CellValue::Empty,
        "str" => text().into(),
        "int" => spec[1].as_i64().expect("int").into(),
        "float" => spec[1].as_f64().expect("float").into(),
        "decimal" => text().parse::<f64>().expect("decimal").into(),
        "date" => NaiveDate::parse_from_str(text(), "%Y-%m-%d")
            .expect("date")
            .into(),
        "datetime" => NaiveDateTime::parse_from_str(text(), "%Y-%m-%dT%H:%M:%S")
            .expect("datetime")
            .into(),
        _ => Formula::new(text()).expect("formula").into(),
    }
}

fn horizontal(name: &str) -> HorizontalAlignment {
    match name {
        "center" => HorizontalAlignment::Center,
        "right" => HorizontalAlignment::Right,
        "left" => HorizontalAlignment::Left,
        other => panic!("unexpected alignment {other}"),
    }
}

fn column(spec: &Value) -> Column {
    Column {
        title: spec["title"].as_str().expect("title").to_owned(),
        width: spec["width"]
            .as_u64()
            .map(|width| u16::try_from(width).expect("width")),
        number_format: spec["number_format"].as_str().map(ToOwned::to_owned),
        horizontal: spec["horizontal"].as_str().map(horizontal),
        wrap: spec["wrap"].as_bool().unwrap_or(false),
    }
}

fn style(spec: &Value) -> SheetStyle {
    let defaults: SheetStyle = SheetStyle::default();
    let text = |key: &str, default: &str| spec[key].as_str().unwrap_or(default).to_owned();
    SheetStyle {
        title_size: spec["title_size"]
            .as_u64()
            .map_or(defaults.title_size, |size| {
                u16::try_from(size).expect("size")
            }),
        header_background: text("header_background", &defaults.header_background),
        header_foreground: text("header_foreground", &defaults.header_foreground),
        header_size: spec["header_size"]
            .as_u64()
            .map_or(defaults.header_size, |size| {
                u16::try_from(size).expect("size")
            }),
        group_background: text("group_background", &defaults.group_background),
        total_background: text("total_background", &defaults.total_background),
        border_color: text("border_color", &defaults.border_color),
        font_name: spec["font_name"].as_str().map(ToOwned::to_owned),
    }
}

fn values(arguments: &Value) -> Vec<CellValue> {
    arguments["values"]
        .as_array()
        .expect("values")
        .iter()
        .map(value)
        .collect()
}

/// Write one scenario: the cursor after each call and the file.
fn write(scenario: &Value) -> (Vec<u32>, Vec<u8>) {
    let titles: Vec<&str> = scenario["sheets"]
        .as_array()
        .expect("sheets")
        .iter()
        .map(|title| title.as_str().expect("title"))
        .collect();
    let mut workbook = new_workbook(&titles).expect("workbook");
    let mut cursors: Vec<u32> = Vec::new();
    {
        let columns: Vec<Column> = scenario["columns"]
            .as_array()
            .expect("columns")
            .iter()
            .map(column)
            .collect();
        let mut writer = SheetWriter::with_style(
            workbook.worksheet_from_index(0).expect("sheet"),
            columns,
            style(&scenario["style"]),
            scenario["start_row"]
                .as_u64()
                .map_or(1, |row| u32::try_from(row).expect("row")),
        );
        for call in scenario["calls"].as_array().expect("calls") {
            let arguments: &Value = &call[1];
            let cursor: u32 = match call[0].as_str().expect("name") {
                "title_block" => {
                    let lines: Vec<&str> = arguments["lines"]
                        .as_array()
                        .expect("lines")
                        .iter()
                        .map(|line| line.as_str().expect("line"))
                        .collect();
                    let span: Option<usize> = arguments["span"]
                        .as_u64()
                        .map(|span| usize::try_from(span).expect("span"));
                    writer.title_block(&lines, span).expect("title")
                }
                "header_row" => {
                    let titles: Option<Vec<&str>> = arguments["titles"].as_array().map(|titles| {
                        titles
                            .iter()
                            .map(|title| title.as_str().expect("title"))
                            .collect()
                    });
                    writer.header_row(titles.as_deref()).expect("header")
                }
                "write_row" => {
                    let options: RowOptions = RowOptions {
                        formats: arguments["formats"].as_array().map(|formats| {
                            formats
                                .iter()
                                .map(|format| format.as_str().map(ToOwned::to_owned))
                                .collect()
                        }),
                        bold: arguments["bold"].as_bool().unwrap_or(false),
                        background: arguments["background"].as_str().map(ToOwned::to_owned),
                        border: arguments["border"].as_bool().unwrap_or(true),
                    };
                    writer.write_row(&values(arguments), &options).expect("row")
                }
                "group_row" => writer.group_row(&values(arguments)).expect("group"),
                "total_row" => writer.total_row(&values(arguments)).expect("total"),
                "blank_rows" => writer.blank_rows(
                    u32::try_from(arguments["count"].as_u64().expect("count")).expect("count"),
                ),
                "freeze_below" => {
                    writer
                        .freeze_below(
                            arguments["row"]
                                .as_u64()
                                .map(|row| u32::try_from(row).expect("row")),
                        )
                        .expect("freeze");
                    writer.row
                }
                _ => {
                    writer.apply_widths().expect("widths");
                    writer.row
                }
            };
            cursors.push(cursor);
        }
    }
    (cursors, workbook_to_bytes(&mut workbook).expect("bytes"))
}

#[test]
fn workbooks_read_back_as_python_writes_them() {
    for scenario in fixtures()["workbooks"].as_array().expect("workbooks") {
        let (cursors, data) = write(scenario);
        assert_eq!(json!(cursors), scenario["cursors"], "{}", scenario["name"]);
        let theme_font: bool = scenario["style"]["font_name"].is_string();
        let ours: Value = without_default_font(dump(&data), theme_font);
        let theirs: &Value = &scenario["dump"];
        for (ours, theirs) in ours
            .as_array()
            .expect("sheets")
            .iter()
            .zip(theirs.as_array().expect("sheets"))
        {
            for key in ["title", "merged", "freeze", "widths"] {
                assert_eq!(ours[key], theirs[key], "{} {key}", scenario["name"]);
            }
            let ours: &Vec<Value> = ours["cells"].as_array().expect("cells");
            let theirs: &Vec<Value> = theirs["cells"].as_array().expect("cells");
            for (ours, theirs) in ours.iter().zip(theirs) {
                assert_eq!(ours, theirs, "{}", scenario["name"]);
            }
            assert_eq!(ours.len(), theirs.len(), "{}", scenario["name"]);
        }
        assert_eq!(
            ours.as_array().map(Vec::len),
            theirs.as_array().map(Vec::len)
        );
    }
}

#[test]
fn formats_theme_and_formula_errors_are_python_s() {
    let recorded: Value = fixtures();
    let formats: &Value = &recorded["formats"];
    for (name, ours) in [
        ("BR_CURRENCY_FORMAT", BR_CURRENCY_FORMAT),
        ("BR_CURRENCY_FORMAT_NO_SYMBOL", BR_CURRENCY_FORMAT_NO_SYMBOL),
        ("BR_QUANTITY_FORMAT", BR_QUANTITY_FORMAT),
        ("BR_INTEGER_FORMAT", BR_INTEGER_FORMAT),
        ("BR_PERCENT_FORMAT", BR_PERCENT_FORMAT),
        ("BR_DATE_FORMAT", BR_DATE_FORMAT),
        ("BR_DATETIME_FORMAT", BR_DATETIME_FORMAT),
        ("TEXT_FORMAT", TEXT_FORMAT),
    ] {
        assert_eq!(json!(ours), formats[name], "{name}");
    }
    let theme: SheetStyle = SheetStyle::default();
    assert_eq!(
        json!({
            "title_size": theme.title_size,
            "header_background": theme.header_background,
            "header_foreground": theme.header_foreground,
            "header_size": theme.header_size,
            "group_background": theme.group_background,
            "total_background": theme.total_background,
            "border_color": theme.border_color,
            "font_name": theme.font_name,
        }),
        recorded["style"]
    );
    for case in recorded["formula_errors"].as_array().expect("errors") {
        let error = Formula::new(case[0].as_str().expect("expression")).expect_err("refused");
        assert_eq!(json!(error.to_string()), case[1]);
    }
}
