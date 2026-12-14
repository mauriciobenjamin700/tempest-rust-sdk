//! An `.xlsx` read back the way `openpyxl` reads it: the Python
//! recorders' `dump` (`scripts/python_spreadsheet_fixtures.py`), shared by
//! the spreadsheet and admin contract tests.
//!
//! Merged cells past the anchor are not cells, and a number under a date
//! format is a date. `rust_xlsxwriter` names the font of every format
//! (`Calibri`), where `openpyxl` writes none; [`without_default_font`]
//! reads it as `None`.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use quick_xml::events::{BytesStart, Event};
use serde_json::{Map, Value, json};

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
            } else if cell.attribute("t") == Some("b") {
                (json!(raw == Some("1")), "b")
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

/// A shared string with its `_xHHHH_` escapes decoded, as `openpyxl`
/// reads it: `rust_xlsxwriter` writes `\r` as `_x000D_`.
fn unescape(text: &str) -> String {
    let mut out: String = String::new();
    let mut rest: &str = text;
    while let Some(start) = rest.find("_x") {
        let candidate: &str = &rest[start + 2..];
        let code: Option<char> = candidate
            .get(..5)
            .filter(|tail| tail.ends_with('_'))
            .and_then(|tail| u32::from_str_radix(&tail[..4], 16).ok())
            .and_then(char::from_u32);
        out.push_str(&rest[..start]);
        if let Some(character) = code {
            out.push(character);
            rest = &candidate[5..];
        } else {
            out.push_str("_x");
            rest = candidate;
        }
    }
    out.push_str(rest);
    out
}

/// A saved workbook as `openpyxl` reads it: the Python recorder's `dump`.
pub fn dump(data: &[u8]) -> Value {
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
                        .map(|text| unescape(&text.text))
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

/// `Calibri`, the font `rust_xlsxwriter` names in every format, as `None`
/// when the theme names no font.
pub fn without_default_font(mut dump: Value, theme_font: bool) -> Value {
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
