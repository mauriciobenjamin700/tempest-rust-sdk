//! Contract tests: a workbook written by `SheetWriter` reads back as the
//! Python SDK's does.
//!
//! `tests/fixtures/spreadsheet.json` is recorded by
//! `scripts/python_spreadsheet_fixtures.py`: each scenario's workbook,
//! written by Python's `SheetWriter`, loaded back with `openpyxl` and
//! dumped. [`dump`] reads the `.xlsx` this crate writes the way `openpyxl`
//! does (merged cells past the anchor are not cells, a number under a date
//! format is a date), so the two dumps compare as values.
//!
//! The one difference normalized here: `rust_xlsxwriter` names the font of
//! every format (`Calibri`), where `openpyxl` writes none and leaves the
//! default to the reader; with no `font_name` in the theme, `Calibri`
//! reads as `None`.
#![cfg(feature = "spreadsheet")]

use std::collections::HashMap;
use std::io::{Cursor, Read};

use chrono::{NaiveDate, NaiveDateTime};
use quick_xml::events::{BytesStart, Event};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::spreadsheet::{
    BR_CURRENCY_FORMAT, BR_CURRENCY_FORMAT_NO_SYMBOL, BR_DATE_FORMAT, BR_DATETIME_FORMAT,
    BR_INTEGER_FORMAT, BR_PERCENT_FORMAT, BR_QUANTITY_FORMAT, CellValue, Column, Formula,
    HorizontalAlignment, RowOptions, SheetStyle, SheetWriter, TEXT_FORMAT, new_workbook,
    workbook_to_bytes,
};

const FIXTURES: &str = include_str!("fixtures/spreadsheet.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// One XML element with its attributes, children and text.
#[derive(Debug, Default)]
struct Node {
    name: String,
    attributes: HashMap<String, String>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|child| child.name == name)
    }

    fn all(&self, name: &str) -> Vec<&Self> {
        self.children
            .iter()
            .filter(|child| child.name == name)
            .collect()
    }

    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    fn descendant(&self, name: &str) -> Option<&Self> {
        self.child(name).or_else(|| {
            self.children
                .iter()
                .find_map(|child| child.descendant(name))
        })
    }
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_owned()
}

fn open(start: &BytesStart<'_>) -> Node {
    Node {
        name: local(start.name().as_ref()),
        attributes: start
            .attributes()
            .map(|attribute| {
                let attribute = attribute.expect("attribute");
                (
                    local(attribute.key.as_ref()),
                    attribute
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .expect("value")
                        .into_owned(),
                )
            })
            .collect(),
        ..Node::default()
    }
}

fn parse(xml: &str) -> Node {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Node> = vec![Node::default()];
    loop {
        match reader.read_event().expect("xml") {
            Event::Start(start) => stack.push(open(&start)),
            Event::Empty(start) => {
                let node: Node = open(&start);
                stack.last_mut().expect("parent").children.push(node);
            }
            Event::End(_) => {
                let node: Node = stack.pop().expect("node");
                stack.last_mut().expect("parent").children.push(node);
            }
            Event::Text(text) => {
                let text: String = text
                    .xml_content(quick_xml::XmlVersion::Implicit1_0)
                    .into_owned();
                stack.last_mut().expect("node").text.push_str(&text);
            }
            Event::GeneralRef(reference) => {
                let name: String = reference.to_string();
                let character: &str = match name.as_str() {
                    "amp" => "&",
                    "lt" => "<",
                    "gt" => ">",
                    "quot" => "\"",
                    "apos" => "'",
                    other => panic!("unexpected entity {other}"),
                };
                stack.last_mut().expect("node").text.push_str(character);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    stack.pop().expect("root")
}

fn entry(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Node> {
    let mut file = archive.by_name(name).ok()?;
    let mut xml: String = String::new();
    file.read_to_string(&mut xml).expect("read");
    Some(parse(&xml))
}

fn color(node: Option<&Node>) -> Value {
    node.and_then(|node| node.attribute("rgb"))
        .map_or(Value::Null, |rgb| json!(rgb[rgb.len().saturating_sub(6)..]))
}

/// `openpyxl`'s `is_date_format`: a `d`, `m`, `h`, `y` or `s` outside
/// brackets, quotes and escapes.
fn is_date_format(format: &str) -> bool {
    let section: &str = format.split(';').next().unwrap_or_default();
    let mut depth_bracket: bool = false;
    let mut quoted: bool = false;
    let mut escaped: bool = false;
    for character in section.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            '[' if !quoted => depth_bracket = true,
            ']' if !quoted => depth_bracket = false,
            'd' | 'm' | 'h' | 'y' | 's' | 'D' | 'M' | 'H' | 'Y' | 'S'
                if !quoted && !depth_bracket =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn builtin_format(id: &str) -> &'static str {
    match id {
        "1" => "0",
        "2" => "0.00",
        "3" => "#,##0",
        "4" => "#,##0.00",
        "9" => "0%",
        "10" => "0.00%",
        "14" => "mm-dd-yy",
        "22" => "m/d/yy h:mm",
        "49" => "@",
        _ => "General",
    }
}

fn split_reference(reference: &str) -> (u32, u32) {
    let letters: String = reference
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    let row: u32 = reference[letters.len()..].parse().expect("row");
    let column: u32 = letters.chars().fold(0, |column, letter| {
        column * 26 + (u32::from(letter) - u32::from('A') + 1)
    });
    (row, column)
}

fn letter(column: u32) -> String {
    let mut column: u32 = column;
    let mut letters: Vec<char> = Vec::new();
    while column > 0 {
        let rest: u32 = (column - 1) % 26;
        letters.push(char::from_u32(u32::from('A') + rest).expect("letter"));
        column = (column - 1) / 26;
    }
    letters.iter().rev().collect()
}

/// The styles of `styles.xml`: one JSON style per `cellXfs` entry.
fn styles(node: &Node) -> Vec<(String, Value)> {
    let formats: HashMap<String, String> = node
        .child("numFmts")
        .map(|formats| {
            formats
                .all("numFmt")
                .iter()
                .map(|format| {
                    (
                        format.attribute("numFmtId").expect("id").to_owned(),
                        format.attribute("formatCode").expect("code").to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let fonts: Vec<&Node> = node.child("fonts").expect("fonts").all("font");
    let fills: Vec<&Node> = node.child("fills").expect("fills").all("fill");
    let borders: Vec<&Node> = node.child("borders").expect("borders").all("border");
    let index = |xf: &Node, name: &str| -> usize {
        xf.attribute(name).unwrap_or("0").parse().expect("index")
    };
    node.child("cellXfs")
        .expect("cellXfs")
        .all("xf")
        .iter()
        .map(|xf| {
            let id: &str = xf.attribute("numFmtId").unwrap_or("0");
            let number_format: String = formats
                .get(id)
                .cloned()
                .unwrap_or_else(|| builtin_format(id).to_owned());
            let font: &Node = fonts[index(xf, "fontId")];
            let fill: Option<&Node> = fills[index(xf, "fillId")]
                .child("patternFill")
                .filter(|pattern| pattern.attribute("patternType") == Some("solid"));
            let border: &Node = borders[index(xf, "borderId")];
            let alignment: Option<&Node> = xf.child("alignment");
            let sides: Vec<Value> = ["left", "right", "top", "bottom"]
                .iter()
                .map(|side| {
                    let side: Option<&Node> = border.child(side);
                    json!([
                        side.and_then(|side| side.attribute("style")),
                        color(side.and_then(|side| side.child("color")))
                    ])
                })
                .collect();
            let style: Value = json!({
                "font": {
                    "bold": font.child("b").is_some_and(|bold| bold.attribute("val") != Some("0")),
                    "size": font.child("sz").and_then(|size| size.attribute("val")).map(|size| size.parse::<f64>().expect("size")),
                    "color": color(font.child("color")),
                    "name": font.child("name").and_then(|name| name.attribute("val")),
                },
                "fill": fill.map_or(Value::Null, |pattern| color(pattern.child("fgColor"))),
                "alignment": {
                    "horizontal": alignment.and_then(|alignment| alignment.attribute("horizontal")),
                    "vertical": alignment.and_then(|alignment| alignment.attribute("vertical")),
                    "wrap": alignment.and_then(|alignment| alignment.attribute("wrapText")).is_some_and(|wrap| wrap == "1"),
                },
                "border": sides,
            });
            (number_format, style)
        })
        .collect()
}

/// One worksheet as `openpyxl` reads it.
fn sheet_dump(title: &str, sheet: &Node, strings: &[String], styles: &[(String, Value)]) -> Value {
    let mut merged: Vec<String> = sheet
        .child("mergeCells")
        .map(|cells| {
            cells
                .all("mergeCell")
                .iter()
                .map(|cell| cell.attribute("ref").expect("ref").to_owned())
                .collect()
        })
        .unwrap_or_default();
    merged.sort();
    let covered = |row: u32, column: u32| -> bool {
        merged.iter().any(|range| {
            let (first, last) = range.split_once(':').expect("range");
            let (top, left) = split_reference(first);
            let (bottom, right) = split_reference(last);
            (top..=bottom).contains(&row)
                && (left..=right).contains(&column)
                && (row, column) != (top, left)
        })
    };
    let freeze: Value = sheet
        .descendant("pane")
        .filter(|pane| pane.attribute("state") == Some("frozen"))
        .and_then(|pane| pane.attribute("topLeftCell"))
        .map_or(Value::Null, |cell| json!(cell));
    let mut widths: Map<String, Value> = Map::new();
    if let Some(columns) = sheet.child("cols") {
        for column in columns.all("col") {
            if column.attribute("customWidth") != Some("1") {
                continue;
            }
            let first: u32 = column.attribute("min").expect("min").parse().expect("min");
            let last: u32 = column.attribute("max").expect("max").parse().expect("max");
            let width: f64 = column
                .attribute("width")
                .expect("width")
                .parse()
                .expect("width");
            for index in first..=last {
                widths.insert(letter(index), json!(width));
            }
        }
    }
    let mut cells: Vec<(u32, u32, Value)> = Vec::new();
    for row in sheet.child("sheetData").expect("sheetData").all("row") {
        for cell in row.all("c") {
            let reference: &str = cell.attribute("r").expect("r");
            let (row_number, column_number) = split_reference(reference);
            if covered(row_number, column_number) {
                continue;
            }
            let style: usize = cell.attribute("s").unwrap_or("0").parse().expect("s");
            let (number_format, style) = &styles[style];
            let raw: Option<&str> = cell.child("v").map(|value| value.text.as_str());
            let (value, kind): (Value, &str) = if let Some(formula) = cell.child("f") {
                (json!(format!("={}", formula.text)), "f")
            } else if cell.attribute("t") == Some("s") {
                (
                    json!(strings[raw.expect("v").parse::<usize>().expect("index")]),
                    "s",
                )
            } else if let Some(raw) = raw {
                let number: f64 = raw.parse().expect("number");
                (
                    json!(number),
                    if is_date_format(number_format) {
                        "d"
                    } else {
                        "n"
                    },
                )
            } else {
                (Value::Null, "n")
            };
            let mut entry: Map<String, Value> = Map::new();
            entry.insert("ref".to_owned(), json!(reference));
            entry.insert("value".to_owned(), value);
            entry.insert("type".to_owned(), json!(kind));
            entry.insert("number_format".to_owned(), json!(number_format));
            for (key, part) in style.as_object().expect("style") {
                entry.insert(key.clone(), part.clone());
            }
            cells.push((row_number, column_number, Value::Object(entry)));
        }
    }
    cells.sort_by_key(|(row, column, _)| (*row, *column));
    json!({
        "title": title,
        "merged": merged,
        "freeze": freeze,
        "widths": widths,
        "cells": cells.into_iter().map(|(_, _, cell)| cell).collect::<Vec<Value>>(),
    })
}

/// A saved workbook as `openpyxl` reads it: the Python recorder's `dump`.
fn dump(data: &[u8]) -> Value {
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).expect("zip");
    let workbook: Node = entry(&mut archive, "xl/workbook.xml").expect("workbook");
    let strings: Vec<String> = entry(&mut archive, "xl/sharedStrings.xml")
        .map(|node| {
            node.descendant("sst")
                .expect("sst")
                .all("si")
                .iter()
                .map(|item| {
                    item.child("t")
                        .map(|text| text.text.clone())
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let styles: Vec<(String, Value)> = styles(
        entry(&mut archive, "xl/styles.xml")
            .expect("styles")
            .descendant("styleSheet")
            .expect("styleSheet"),
    );
    let names: Vec<String> = workbook
        .descendant("sheets")
        .expect("sheets")
        .all("sheet")
        .iter()
        .map(|sheet| sheet.attribute("name").expect("name").to_owned())
        .collect();
    let mut sheets: Vec<Value> = Vec::new();
    for (position, title) in names.iter().enumerate() {
        let root: Node = entry(
            &mut archive,
            &format!("xl/worksheets/sheet{}.xml", position + 1),
        )
        .expect("sheet");
        let sheet: &Node = root.descendant("worksheet").expect("worksheet");
        sheets.push(sheet_dump(title, sheet, &strings, &styles));
    }
    Value::Array(sheets)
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

/// `Calibri`, the font `rust_xlsxwriter` names in every format, as `None`
/// when the theme names no font.
fn without_default_font(mut dump: Value, theme_font: bool) -> Value {
    if theme_font {
        return dump;
    }
    for sheet in dump.as_array_mut().expect("sheets") {
        for cell in sheet["cells"].as_array_mut().expect("cells") {
            if cell["font"]["name"] == "Calibri" {
                cell["font"]["name"] = Value::Null;
            }
        }
    }
    dump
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
