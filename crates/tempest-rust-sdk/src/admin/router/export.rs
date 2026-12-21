//! The CSV, JSON and `.xlsx` export of a model list: Python's
//! `export_view`, `_export_value`, `_csv_cell`, `_to_csv`, `_to_json`,
//! `_xlsx_cell` and `build_xlsx`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use sea_orm::Condition;
use serde_json::Value as Json;

use super::pages::{ListQuery, all_of, list_search, resolve_list_query};
#[cfg(not(feature = "spreadsheet"))]
use super::redirect;
use super::{AdminError, AdminResult, AdminState, Incoming, Params, endpoint, param};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::{AdminRow, PageQuery};
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;
use crate::python::{dumps, isoformat, repr_float, repr_value};
#[cfg(not(feature = "spreadsheet"))]
use crate::schemas::link_headers::urlencode;

/// Rows one export writes at most: Python's `export_max_rows` default.
pub const ADMIN_EXPORT_MAX_ROWS: u64 = 5000;

/// The install hint of the `.xlsx` refusal: Python's
/// `ADMIN_SPREADSHEET_EXTRA`, kept so the flash matches the Python panel.
#[cfg(not(feature = "spreadsheet"))]
const ADMIN_SPREADSHEET_EXTRA: &str = "tempest-fastapi-sdk[spreadsheet]";

/// Leading characters a spreadsheet reads as the start of a formula, the
/// set OWASP lists for CSV injection: Python's `_CSV_FORMULA_TRIGGERS`.
const CSV_FORMULA_TRIGGERS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];

/// Neutralize a formula at the start of a cell or after `;`, `\r` or `\n`
/// (with optional intervening `"`): Python's `_csv_cell`.
fn neutralize_csv_formula(text: &str) -> String {
    let mut out: String = String::with_capacity(text.len() + 2);
    let chars: Vec<char> = text.chars().collect();
    let mut index: usize = 0;
    while index < chars.len() {
        let ch: char = chars[index];
        out.push(ch);
        index += 1;
        if matches!(ch, ';' | '\r' | '\n') {
            let mut look: usize = index;
            while look < chars.len() && chars[look] == '"' {
                look += 1;
            }
            if look < chars.len() && CSV_FORMULA_TRIGGERS.contains(&chars[look]) {
                while index < look {
                    out.push('"');
                    index += 1;
                }
                out.push('\'');
            }
        }
    }
    if out.starts_with(CSV_FORMULA_TRIGGERS) {
        out.insert(0, '\'');
    }
    out
}

/// Characters that make Python's `csv` writer quote a cell: the
/// delimiter, the quote and the line breaks. A `;` is not quoted, as in
/// Python; the defect both SDKs share is in D11.
const CSV_QUOTED: [char; 4] = [',', '"', '\r', '\n'];

/// The formats the route serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Csv,
    Json,
    Xlsx,
}

impl ExportFormat {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            "xlsx" => Some(Self::Xlsx),
            _ => None,
        }
    }
}

/// One exported cell: Python's `_export_value`, which keeps `None`,
/// booleans and numbers and turns everything else into text.
#[derive(Debug, Clone, PartialEq)]
enum ExportCell {
    None,
    Bool(bool),
    Integer(String),
    Float(f64),
    Text(String),
}

impl ExportCell {
    /// The cell of a JSON column: Python gets the decoded document, so a
    /// scalar keeps its type and a container is `str()` of it.
    fn of_json(value: &Json) -> Self {
        match value {
            Json::Null => Self::None,
            Json::Bool(flag) => Self::Bool(*flag),
            Json::Number(number) if number.is_f64() => {
                Self::Float(number.as_f64().unwrap_or(f64::NAN))
            }
            Json::Number(number) => Self::Integer(number.to_string()),
            Json::String(text) => Self::Text(text.clone()),
            Json::Array(_) | Json::Object(_) => Self::Text(repr_value(value)),
        }
    }

    fn of(value: &AdminValue) -> Self {
        match value {
            AdminValue::None => Self::None,
            AdminValue::Bool(flag) => Self::Bool(*flag),
            AdminValue::Int(number) => Self::Integer(number.to_string()),
            AdminValue::Float(number) => Self::Float(*number),
            AdminValue::Text(text) => Self::Text(text.clone()),
            AdminValue::DateTime(instant) => Self::Text(isoformat(instant)),
            AdminValue::Json(document) => Self::of_json(document),
            AdminValue::Uuid(_) | AdminValue::Date(_) | AdminValue::Time(_) => {
                Self::Text(value.python_str())
            }
        }
    }

    /// The text Python's `csv` writer puts in the cell, a formula already
    /// neutralized with a leading `'` (`_csv_cell`), including triggers
    /// after `;`, `\r` or `\n` (and optional `"` quotes); numbers keep
    /// their sign.
    fn csv_text(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Bool(true) => "True".to_owned(),
            Self::Bool(false) => "False".to_owned(),
            Self::Integer(digits) => digits.clone(),
            Self::Float(number) => repr_float(*number),
            Self::Text(text) => neutralize_csv_formula(text),
        }
    }

    /// The `.xlsx` cell: Python's `_xlsx_cell`, the CSV value without the
    /// formula guard (an `.xlsx` text cell is never evaluated). A whole
    /// number past `i64` is written as a float, as `openpyxl` does.
    #[cfg(feature = "spreadsheet")]
    fn xlsx_value(&self) -> crate::spreadsheet::CellValue {
        use crate::spreadsheet::CellValue;
        match self {
            Self::None => CellValue::Empty,
            Self::Bool(flag) => CellValue::Bool(*flag),
            Self::Integer(digits) => digits.parse::<i64>().map_or_else(
                |_| CellValue::Number(digits.parse::<f64>().unwrap_or(f64::NAN)),
                CellValue::Int,
            ),
            Self::Float(number) => CellValue::Number(*number),
            Self::Text(text) => CellValue::Text(text.clone()),
        }
    }

    /// The JSON Python's `json.dumps` writes for the cell.
    fn json_text(&self) -> String {
        match self {
            Self::None => "null".to_owned(),
            Self::Bool(flag) => flag.to_string(),
            Self::Integer(digits) => digits.clone(),
            Self::Float(number) if number.is_nan() => "NaN".to_owned(),
            Self::Float(number) if number.is_infinite() => if *number > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            }
            .to_owned(),
            Self::Float(number) => repr_float(*number),
            Self::Text(text) => dumps(&Json::String(text.clone())),
        }
    }
}

/// One CSV cell as Python's `csv.writer` (excel dialect, minimal quoting)
/// writes it. `alone` is a row of one cell, where an empty cell is
/// written `""`.
fn csv_field(text: &str, alone: bool) -> String {
    if text.contains(CSV_QUOTED) || (alone && text.is_empty()) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// One CSV row as Python's `csv.writer` writes it, `\r\n` included.
pub(super) fn csv_row(out: &mut String, cells: &[String]) {
    let alone: bool = cells.len() == 1;
    let fields: Vec<String> = cells.iter().map(|cell| csv_field(cell, alone)).collect();
    out.push_str(&fields.join(","));
    out.push_str("\r\n");
}

fn cell(row: &AdminRow, column: &str) -> ExportCell {
    row.get(column).map_or(ExportCell::None, ExportCell::of)
}

/// Python's `_to_csv`: a header row, then one row per record.
fn to_csv(columns: &[String], rows: &[AdminRow]) -> String {
    let mut out: String = String::new();
    csv_row(&mut out, columns);
    for row in rows {
        let cells: Vec<String> = columns
            .iter()
            .map(|column| cell(row, column).csv_text())
            .collect();
        csv_row(&mut out, &cells);
    }
    out
}

/// Python's `_to_json`: `json.dumps(rows, ensure_ascii=False)`.
fn to_json(columns: &[String], rows: &[AdminRow]) -> String {
    let objects: Vec<String> = rows
        .iter()
        .map(|row| {
            let entries: Vec<String> = columns
                .iter()
                .map(|column| {
                    format!(
                        "{}: {}",
                        dumps(&Json::String(column.clone())),
                        cell(row, column).json_text()
                    )
                })
                .collect();
            format!("{{{}}}", entries.join(", "))
        })
        .collect();
    format!("[{}]", objects.join(", "))
}

/// Longest worksheet name Excel opens: Python's `_SHEET_TITLE_MAX`.
#[cfg(feature = "spreadsheet")]
const SHEET_TITLE_MAX: usize = 31;

/// Characters Excel refuses in a worksheet name: Python's
/// `_SHEET_TITLE_FORBIDDEN`.
#[cfg(feature = "spreadsheet")]
const SHEET_TITLE_FORBIDDEN: &str = "[]:*?/\\";

/// `Content-Type` of an `.xlsx` workbook: Python's `XLSX_MEDIA_TYPE`.
#[cfg(feature = "spreadsheet")]
const XLSX_MEDIA_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Python's `build_xlsx`: a styled header row, one row per record and
/// the header frozen, on one sheet named after the model (Excel's
/// forbidden characters dropped, cut at 31 characters, `export` when
/// nothing is left).
#[cfg(feature = "spreadsheet")]
fn to_xlsx(title: &str, columns: &[String], rows: &[AdminRow]) -> Result<Vec<u8>, AdminError> {
    use crate::spreadsheet::{
        CellValue, Column, RowOptions, SheetWriter, new_workbook, workbook_to_bytes,
    };
    let clean: String = title
        .chars()
        .filter(|character| !SHEET_TITLE_FORBIDDEN.contains(*character))
        .take(SHEET_TITLE_MAX)
        .collect();
    let sheet_title: &str = if clean.is_empty() { "export" } else { &clean };
    let failed = |error: crate::spreadsheet::XlsxError| {
        AdminError::http(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string())
    };
    let mut workbook = new_workbook(&[sheet_title]).map_err(failed)?;
    let sheet = workbook.worksheet_from_index(0).map_err(failed)?;
    let mut writer: SheetWriter<'_> =
        SheetWriter::new(sheet, columns.iter().map(Column::new).collect());
    writer.header_row(None).map_err(failed)?;
    let options: RowOptions = RowOptions::default();
    for row in rows {
        let values: Vec<CellValue> = columns
            .iter()
            .map(|column| cell(row, column).xlsx_value())
            .collect();
        writer.write_row(&values, &options).map_err(failed)?;
    }
    writer.freeze_below(None).map_err(failed)?;
    workbook_to_bytes(&mut workbook).map_err(failed)
}

fn attachment(payload: impl Into<Body>, media: &'static str, filename: &str) -> Response {
    let mut response: Response = Response::new(payload.into());
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(media));
    if let Ok(disposition) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
    {
        headers.insert(CONTENT_DISPOSITION, disposition);
    }
    response
}

/// `GET {prefix}/m/{slug}/export.{fmt}`: the list's rows (same search,
/// filters and order, at most `export_max_rows`) as an attachment.
///
/// `.xlsx` needs the `spreadsheet` feature: without it, like Python
/// without the `[spreadsheet]` extra, it redirects to the list with an
/// error flash.
async fn export_view<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let admin: &AdminModel = state.known_admin(slug)?;
    let format: ExportFormat = ExportFormat::parse(param(&params, "fmt"))
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "unsupported format"))?;
    let (principal, _) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::View)?;
    #[cfg(not(feature = "spreadsheet"))]
    if format == ExportFormat::Xlsx {
        let flash: String = crate::admin::i18n::admin_text(
            state.locale(),
            "export.error.xlsx_extra",
            &[("extra", ADMIN_SPREADSHEET_EXTRA.to_owned())],
        );
        let query: String = urlencode(&[
            ("flash".to_owned(), flash),
            ("flash_cat".to_owned(), "error".to_owned()),
        ]);
        return Ok(redirect(&format!("{}/m/{slug}/?{query}", state.prefix)));
    }
    let q: &str = incoming.query_param("q").unwrap_or_default();
    let sort: &str = incoming.query_param("sort").unwrap_or_default();
    let direction: &str = incoming.query_param("dir").unwrap_or("asc");
    let parent_fields: Vec<String> = super::related::parent_filter_fields(&state, admin);
    let query: ListQuery = resolve_list_query(admin, &incoming, sort, direction, &parent_fields);
    let search: Option<Condition> =
        all_of(list_search(admin, q)?, state.scope_for(&principal, admin));
    let rows: Vec<AdminRow> = admin
        .entity()
        .page(
            &state.db,
            PageQuery {
                filters: query.filters,
                condition: search,
                order: query.order,
                offset: 0,
                limit: state.export_max_rows,
            },
        )
        .await?;
    let columns: Vec<String> = admin.resolved_list_display();
    let slug: String = admin.get_slug();
    Ok(match format {
        ExportFormat::Json => attachment(
            to_json(&columns, &rows),
            "application/json; charset=utf-8",
            &format!("{slug}.json"),
        ),
        #[cfg(feature = "spreadsheet")]
        ExportFormat::Xlsx => attachment(
            to_xlsx(&slug, &columns, &rows)?,
            XLSX_MEDIA_TYPE,
            &format!("{slug}.xlsx"),
        ),
        #[cfg(not(feature = "spreadsheet"))]
        ExportFormat::Xlsx => unreachable!("answered above"),
        ExportFormat::Csv => attachment(
            to_csv(&columns, &rows),
            "text/csv; charset=utf-8",
            &format!("{slug}.csv"),
        ),
    })
}

/// The export route.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/m/{{slug}}/export.{{fmt}}"),
        get(endpoint(state, export_view::<B>)),
    )
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use serde_json::json;

    use super::*;

    fn row(values: &[(&str, AdminValue)]) -> AdminRow {
        values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect::<IndexMap<String, AdminValue>>()
    }

    #[test]
    fn every_formula_trigger_is_neutralized_but_numbers_keep_their_sign() {
        for trigger in CSV_FORMULA_TRIGGERS {
            let text: String = format!("{trigger}1+1");
            assert_eq!(
                ExportCell::Text(text.clone()).csv_text(),
                format!("'{text}")
            );
        }
        assert_eq!(ExportCell::of(&AdminValue::Int(-5)).csv_text(), "-5");
        assert_eq!(ExportCell::of(&AdminValue::Float(-0.5)).csv_text(), "-0.5");
        assert_eq!(
            ExportCell::of(&AdminValue::Json(json!(-4))).csv_text(),
            "-4"
        );
        assert_eq!(
            ExportCell::of(&AdminValue::Json(json!("=1+1"))).csv_text(),
            "'=1+1"
        );
        assert_eq!(ExportCell::Text(" =1".to_owned()).csv_text(), " =1");
    }

    #[test]
    fn quotes_only_what_python_quotes() {
        let columns: Vec<String> = vec!["label".to_owned(), "n".to_owned()];
        let rows: Vec<AdminRow> = vec![row(&[
            ("label", AdminValue::Text("a,\"b\";c".to_owned())),
            ("n", AdminValue::Text("x;=1+1".to_owned())),
        ])];
        assert_eq!(
            to_csv(&columns, &rows),
            "label,n\r\n\"a,\"\"b\"\";c\",x;'=1+1\r\n"
        );
        assert_eq!(
            ExportCell::Text("a\n\"\"=b;-c".to_owned()).csv_text(),
            "a\n\"\"'=b;'-c"
        );
    }

    #[test]
    fn a_json_float_keeps_python_repr() {
        assert_eq!(
            ExportCell::of(&AdminValue::Json(json!(1e16))).csv_text(),
            "1e+16"
        );
        assert_eq!(
            ExportCell::of(&AdminValue::Json(json!(2.0))).json_text(),
            "2.0"
        );
        assert_eq!(
            ExportCell::of(&AdminValue::Json(json!(1e-5))).json_text(),
            "1e-05"
        );
    }

    #[test]
    fn a_lone_empty_cell_is_quoted_as_python_writes_it() {
        let columns: Vec<String> = vec!["note".to_owned()];
        let rows: Vec<AdminRow> = vec![row(&[("note", AdminValue::None)])];
        assert_eq!(to_csv(&columns, &rows), "note\r\n\"\"\r\n");
    }

    #[test]
    fn json_keeps_scalars_and_writes_non_finite_floats_as_python() {
        let columns: Vec<String> = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let rows: Vec<AdminRow> = vec![row(&[
            ("a", AdminValue::Float(f64::NAN)),
            ("b", AdminValue::Float(f64::NEG_INFINITY)),
            ("c", AdminValue::Json(json!({"k": [1]}))),
        ])];
        assert_eq!(
            to_json(&columns, &rows),
            r#"[{"a": NaN, "b": -Infinity, "c": "{'k': [1]}"}]"#
        );
        assert_eq!(to_json(&columns, &[]), "[]");
    }

    #[test]
    fn only_the_three_formats_parse() {
        assert_eq!(ExportFormat::parse("csv"), Some(ExportFormat::Csv));
        assert_eq!(ExportFormat::parse("json"), Some(ExportFormat::Json));
        assert_eq!(ExportFormat::parse("xlsx"), Some(ExportFormat::Xlsx));
        assert_eq!(ExportFormat::parse("CSV"), None);
    }
}
