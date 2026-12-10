//! Read a Google Sheet shared as "Anyone with the link", without an API
//! key: the port of `tempest_fastapi_sdk.spreadsheet.google`.
//!
//! - [`google_sheet_export_url`] turns a share link, an edit link, a link
//!   with `#gid=` or the bare ID into the export endpoint;
//! - [`read_google_sheet`] / [`read_google_sheet_as`]: one tab as CSV,
//!   every cell a string, the header row as keys;
//! - [`download_google_sheet_xlsx`] / [`read_google_sheet_xlsx`]: the
//!   whole workbook as `.xlsx`, every tab, typed cells.
//!
//! The download goes through a [`SheetExportClient`], the seam Python's
//! injectable `httpx.AsyncClient` is: `reqwest::Client` implements it with
//! the `http` feature, a test implements it with canned answers. The body
//! is streamed and counted; past the byte limit the transfer stops with
//! [`SpreadsheetTooLargeError`](crate::exceptions::SpreadsheetTooLargeError).

use std::future::Future;
use std::pin::Pin;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::csv::read_records;
use super::reader::{
    XlsxLimits, XlsxRow, XlsxSource, check_limit, read_xlsx_sheets_async, too_large, too_many_rows,
    validate_rows,
};
use super::writer::python_repr;
use crate::exceptions::{Details, GoogleSheetAccessError, GoogleSheetRowError, MessageParams};
use crate::schemas::FromInput;
use crate::spreadsheet::SpreadsheetReadError;

/// Bytes the `.xlsx` export may answer with before the download stops
/// (32 MiB).
///
/// A workbook the reader accepts decompresses to at most
/// [`DEFAULT_XLSX_MAX_UNCOMPRESSED_BYTES`](super::DEFAULT_XLSX_MAX_UNCOMPRESSED_BYTES)
/// (100 MiB); measured workbooks compress 7 to 8 times, so 32 MiB still
/// admits one that compresses only 3.2 times.
pub const DEFAULT_GOOGLE_SHEET_MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;

/// Bytes the CSV export of one tab may answer with before the download
/// stops (10 MiB).
///
/// Smaller than the `.xlsx` limit because a byte of CSV costs more memory
/// than a byte of `.xlsx`: it is not compressed, and every cell becomes a
/// `String`. A tab of [`DEFAULT_XLSX_MAX_ROWS`](super::DEFAULT_XLSX_MAX_ROWS)
/// rows of 8 ordinary columns fits under it.
pub const DEFAULT_GOOGLE_CSV_MAX_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;

/// The media type of the `.xlsx` export.
pub const XLSX_MEDIA_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

const GOOGLE_SHEETS_HOST: &str = "docs.google.com";
const CSV_MEDIA_TYPE: &str = "text/csv";
const PUBLISHED_SEGMENT: &str = "e";

/// A boxed future of the export client.
pub type ExportFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An export answer being received: its status, its headers and its body
/// in chunks.
pub trait SheetExportResponse: Send {
    /// The HTTP status code.
    fn status(&self) -> u16;
    /// A header's value, by case-insensitive name.
    fn header(&self, name: &str) -> Option<String>;
    /// The next chunk of the body; `None` at its end.
    fn chunk(&mut self) -> ExportFuture<'_, std::io::Result<Option<Vec<u8>>>>;
}

/// What sends the export request: Python's `client` argument.
///
/// It follows redirects (the export answers with one), as Python passes
/// `follow_redirects=True`; the timeout is the client's.
pub trait SheetExportClient: Send + Sync {
    /// Send `GET url` and return the answer once its headers arrive.
    fn get<'a>(
        &'a self,
        url: &'a str,
    ) -> ExportFuture<'a, std::io::Result<Box<dyn SheetExportResponse + 'a>>>;
}

#[cfg(feature = "http")]
struct ReqwestExport(reqwest::Response);

#[cfg(feature = "http")]
impl SheetExportResponse for ReqwestExport {
    fn status(&self) -> u16 {
        self.0.status().as_u16()
    }

    fn header(&self, name: &str) -> Option<String> {
        self.0
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
    }

    fn chunk(&mut self) -> ExportFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            self.0
                .chunk()
                .await
                .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                .map_err(std::io::Error::other)
        })
    }
}

#[cfg(feature = "http")]
impl SheetExportClient for reqwest::Client {
    /// A plain `GET`; the client's redirect policy (followed by default)
    /// and timeout apply.
    fn get<'a>(
        &'a self,
        url: &'a str,
    ) -> ExportFuture<'a, std::io::Result<Box<dyn SheetExportResponse + 'a>>> {
        Box::pin(async move {
            let response: reqwest::Response = Self::get(self, url)
                .send()
                .await
                .map_err(std::io::Error::other)?;
            Ok(Box::new(ReqwestExport(response)) as Box<dyn SheetExportResponse + 'a>)
        })
    }
}

/// The format of the export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GoogleExportFormat {
    /// One tab as CSV.
    #[default]
    Csv,
    /// The whole workbook as `.xlsx`.
    Xlsx,
}

impl GoogleExportFormat {
    const fn value(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Xlsx => "xlsx",
        }
    }
}

/// The limits of a CSV read. `None` turns a limit off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoogleCsvLimits {
    /// Bytes of the download:
    /// [`DEFAULT_GOOGLE_CSV_MAX_DOWNLOAD_BYTES`].
    pub max_bytes: Option<usize>,
    /// Data rows: [`DEFAULT_XLSX_MAX_ROWS`](super::DEFAULT_XLSX_MAX_ROWS).
    pub max_rows: Option<usize>,
}

impl Default for GoogleCsvLimits {
    fn default() -> Self {
        Self {
            max_bytes: Some(DEFAULT_GOOGLE_CSV_MAX_DOWNLOAD_BYTES),
            max_rows: Some(super::DEFAULT_XLSX_MAX_ROWS),
        }
    }
}

/// One row of a CSV export: header to text, in header order.
pub type GoogleSheetRow = IndexMap<String, String>;

/// `str.isspace()`: Unicode whitespace plus the separators `\x1c`–`\x1f`.
fn python_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

/// `re.match(r"^\d+$")` on ASCII digits; `$` also matches before a final
/// newline.
fn digits(text: &str) -> bool {
    let text: &str = text.strip_suffix('\n').unwrap_or(text);
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// `re.match(r"^[A-Za-z0-9_-]+$")`.
fn sheet_id_like(text: &str) -> bool {
    let text: &str = text.strip_suffix('\n').unwrap_or(text);
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `urllib.parse.unquote`, after `+` became a space, UTF-8 with
/// replacement.
fn unquote(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index: usize = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
            && hex.bytes().all(|digit| digit.is_ascii_hexdigit())
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The first `gid` of `parse_qs(source)`: pairs split on `&`, blank values
/// dropped.
fn first_gid(source: &str) -> Option<String> {
    source.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        if value.is_empty() || unquote(&name.replace('+', " ")) != "gid" {
            return None;
        }
        Some(unquote(&value.replace('+', " ")))
    })
}

/// `_gid_from`: the tab id of the query, else of the fragment.
fn gid_from(query: &str, fragment: &str) -> Result<Option<String>, SpreadsheetReadError> {
    for source in [query, fragment] {
        if let Some(gid) = first_gid(source) {
            if !digits(&gid) {
                return Err(SpreadsheetReadError::Invalid(format!(
                    "gid must be a number, got {}.",
                    python_repr(&gid)
                )));
            }
            return Ok(Some(gid));
        }
    }
    Ok(None)
}

/// The parts of `urllib.parse.urlsplit` this module reads.
struct SplitUrl<'a> {
    scheme: String,
    netloc: &'a str,
    path: &'a str,
    query: &'a str,
    fragment: &'a str,
}

/// `urlsplit`, on a URL already stripped of `\t`, `\r` and `\n`.
fn urlsplit(url: &str) -> Result<SplitUrl<'_>, SpreadsheetReadError> {
    let url: &str = url.trim_start_matches(|character: char| character <= ' ');
    let mut scheme: String = String::new();
    let mut rest: &str = url;
    if let Some(colon) = url.find(':')
        && colon > 0
        && url.as_bytes()[0].is_ascii_alphabetic()
        && url[..colon]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        scheme = url[..colon].to_ascii_lowercase();
        rest = &url[colon + 1..];
    }
    let mut netloc: &str = "";
    if let Some(after) = rest.strip_prefix("//") {
        let end: usize = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = &after[..end];
        rest = &after[end..];
        if netloc.contains('[') != netloc.contains(']') {
            return Err(SpreadsheetReadError::Invalid("Invalid IPv6 URL".to_owned()));
        }
    }
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Ok(SplitUrl {
        scheme,
        netloc,
        path,
        query,
        fragment,
    })
}

/// `SplitResult.hostname`: no user info, no port, lower case.
fn hostname(netloc: &str) -> Option<String> {
    let host: &str = netloc.rsplit_once('@').map_or(netloc, |(_, host)| host);
    let host: &str = if let Some(bracketed) = host.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        host.split(':').next().unwrap_or_default()
    };
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// `_SHEET_PATH`: `/spreadsheets[/u/N]/d/<id>` then `/` or the end.
fn sheet_path_id(path: &str) -> Option<&str> {
    let mut rest: &str = path.strip_prefix("/spreadsheets")?;
    if let Some(after) = rest.strip_prefix("/u/") {
        let count: usize = after.bytes().take_while(u8::is_ascii_digit).count();
        if count > 0 && after[count..].starts_with("/d/") {
            rest = &after[count..];
        }
    }
    let after: &str = rest.strip_prefix("/d/")?;
    let count: usize = after
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        .count();
    let tail: &str = &after[count..];
    (count > 0 && (tail.is_empty() || tail == "\n" || tail.starts_with('/')))
        .then(|| &after[..count])
}

/// `_parse_sheet_link`: the sheet id and the tab id of a link.
fn parse_sheet_link(url: &str) -> Result<(String, Option<String>), SpreadsheetReadError> {
    let candidate: &str = url.trim_matches(python_space);
    if sheet_id_like(candidate) {
        return Ok((candidate.to_owned(), None));
    }
    let candidate: String = if candidate.starts_with(&format!("{GOOGLE_SHEETS_HOST}/")) {
        format!("https://{candidate}")
    } else {
        candidate.to_owned()
    };
    let cleaned: String = candidate.replace(['\t', '\r', '\n'], "");
    let parts: SplitUrl<'_> = urlsplit(&cleaned)?;
    let not_a_link = || {
        SpreadsheetReadError::Invalid(format!("Not a Google Sheets link: {}.", python_repr(url)))
    };
    if !matches!(parts.scheme.as_str(), "http" | "https")
        || hostname(parts.netloc).as_deref() != Some(GOOGLE_SHEETS_HOST)
    {
        return Err(not_a_link());
    }
    let sheet_id: &str = sheet_path_id(parts.path).ok_or_else(not_a_link)?;
    if sheet_id == PUBLISHED_SEGMENT {
        return Err(SpreadsheetReadError::Invalid(
            "A 'Publish to the web' link (/d/e/...) has no export endpoint; use the sheet's share link instead."
                .to_owned(),
        ));
    }
    Ok((sheet_id.to_owned(), gid_from(parts.query, parts.fragment)?))
}

fn export_url(sheet_id: &str, format: GoogleExportFormat, gid: Option<&str>) -> String {
    let url: String = format!(
        "https://{GOOGLE_SHEETS_HOST}/spreadsheets/d/{sheet_id}/export?format={}",
        format.value()
    );
    match gid {
        Some(gid) => format!("{url}&gid={gid}"),
        None => url,
    }
}

/// The export URL of a Google Sheet link.
///
/// Accepts a share or edit link (`/u/N/` included), a link without the
/// scheme, a link with `?gid=` or `#gid=` (the tab; the first tab without
/// it), or the bare sheet ID. The `.xlsx` export ignores the tab.
///
/// # Errors
///
/// [`SpreadsheetReadError::Invalid`], Python's `ValueError` with its
/// message: not a Google Sheets link, a "Publish to the web" link
/// (`/d/e/...`), or a `gid` that is not a number.
pub fn google_sheet_export_url(
    url: &str,
    format: GoogleExportFormat,
) -> Result<String, SpreadsheetReadError> {
    let (sheet_id, gid) = parse_sheet_link(url)?;
    Ok(export_url(&sheet_id, format, gid.as_deref()))
}

/// `_receive`: the body, if the answer is a 2xx of `media_type` and within
/// `max_bytes`.
async fn receive(
    client: &dyn SheetExportClient,
    export_url: &str,
    media_type: &str,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, SpreadsheetReadError> {
    let mut response = client
        .get(export_url)
        .await
        .map_err(SpreadsheetReadError::Io)?;
    let content_type: String = response.header("content-type").unwrap_or_default();
    let received: String = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim_matches(python_space)
        .to_lowercase();
    let status: u16 = response.status();
    if !(200..300).contains(&status) || received != media_type {
        let mut details: Details = Details::new();
        details.insert("export_url".to_owned(), json!(export_url));
        details.insert("status_code".to_owned(), json!(status));
        details.insert("content_type".to_owned(), json!(content_type));
        return Err(GoogleSheetAccessError {
            details,
            ..GoogleSheetAccessError::default()
        }
        .into());
    }
    let mut body: Vec<u8> = Vec::new();
    let Some(max) = max_bytes else {
        while let Some(chunk) = response.chunk().await.map_err(SpreadsheetReadError::Io)? {
            body.extend_from_slice(&chunk);
        }
        return Ok(body);
    };
    let declared: String = response.header("content-length").unwrap_or_default();
    let mut size: usize =
        if !declared.is_empty() && declared.bytes().all(|byte| byte.is_ascii_digit()) {
            declared.parse().unwrap_or(usize::MAX)
        } else {
            0
        };
    if size <= max {
        while let Some(chunk) = response.chunk().await.map_err(SpreadsheetReadError::Io)? {
            body.extend_from_slice(&chunk);
            if body.len() > max {
                break;
            }
        }
        size = body.len();
    }
    if size > max {
        return Err(too_large(
            format!("The export passed the download limit of {max} bytes."),
            &json!({"limit": "download_bytes", "max": max, "actual": size, "export_url": export_url}),
        ));
    }
    Ok(body)
}

/// `_parse_csv`: the body decoded as `utf-8-sig`, split by `csv.reader`
/// and numbered as the sheet numbers it.
fn parse_csv(
    body: &[u8],
    max_rows: Option<usize>,
) -> Result<Vec<(u32, GoogleSheetRow)>, SpreadsheetReadError> {
    let body: &[u8] = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    let text: &str = std::str::from_utf8(body).map_err(|error| {
        SpreadsheetReadError::Invalid(format!("the CSV export is not UTF-8: {error}"))
    })?;
    let mut records = read_records(text)
        .map_err(|error| SpreadsheetReadError::Invalid(error.to_string()))?
        .into_iter();
    let Some(header) = records.next() else {
        return Ok(Vec::new());
    };
    let mut rows: Vec<(u32, GoogleSheetRow)> = Vec::new();
    for (offset, record) in records.enumerate() {
        let number: u32 = u32::try_from(offset + 2).unwrap_or(u32::MAX);
        let mut cells: Vec<String> = record.into_iter().take(header.len()).collect();
        if cells.iter().all(String::is_empty) {
            continue;
        }
        if let Some(max) = max_rows
            && rows.len() >= max
        {
            return Err(too_many_rows(None, max, rows.len(), number));
        }
        cells.resize(header.len(), String::new());
        rows.push((number, header.iter().cloned().zip(cells).collect()));
    }
    Ok(rows)
}

/// `_read_csv_rows`: the limits checked, the tab downloaded and parsed on
/// the blocking pool.
async fn read_csv_rows(
    client: &dyn SheetExportClient,
    url: &str,
    limits: GoogleCsvLimits,
) -> Result<Vec<(u32, GoogleSheetRow)>, SpreadsheetReadError> {
    check_limit("max_bytes", limits.max_bytes, usize::to_string)?;
    check_limit("max_rows", limits.max_rows, usize::to_string)?;
    let export: String = google_sheet_export_url(url, GoogleExportFormat::Csv)?;
    let body: Vec<u8> = receive(client, &export, CSV_MEDIA_TYPE, limits.max_bytes).await?;
    blocking(move || parse_csv(&body, limits.max_rows)).await
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, SpreadsheetReadError> + Send + 'static,
) -> Result<T, SpreadsheetReadError> {
    match tokio::task::spawn_blocking(job).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(SpreadsheetReadError::Io(std::io::Error::other(error))),
    }
}

/// Read one tab of a Google Sheet as rows of text.
///
/// The CSV export carries the **formatted** text (`"R$ 1.234,56"`,
/// `"04/10/2026"`, in the sheet's locale); the `.xlsx` readers carry the
/// values. Blank rows are skipped, short rows padded with `""`.
///
/// # Errors
///
/// - [`SpreadsheetReadError::Invalid`]: a link that is not a sheet's, a
///   limit that is not positive, a body that is not UTF-8 CSV;
/// - [`GoogleSheetAccessError`] (502): the export answered with an error
///   or another document (the sheet is not shared);
/// - [`SpreadsheetTooLargeError`](crate::exceptions::SpreadsheetTooLargeError) (413): past `max_bytes` or `max_rows`;
/// - [`SpreadsheetReadError::Io`]: the request failed.
pub async fn read_google_sheet(
    client: &dyn SheetExportClient,
    url: &str,
    limits: GoogleCsvLimits,
) -> Result<Vec<GoogleSheetRow>, SpreadsheetReadError> {
    let rows: Vec<(u32, GoogleSheetRow)> = read_csv_rows(client, url, limits).await?;
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}

fn google_row_error(number: u32, errors: &[Value]) -> SpreadsheetReadError {
    let mut params: MessageParams = MessageParams::new();
    params.insert("row".to_owned(), number.to_string());
    GoogleSheetRowError {
        message: Some(format!(
            "Row {number} of the Google Sheet failed validation."
        )),
        message_params: params,
        details: json!({"row": number, "errors": errors})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..GoogleSheetRowError::default()
    }
    .into()
}

/// Read one tab and parse each row into `T`.
///
/// Every cell is a string, so the schema parses `"12.5"` as Pydantic's lax
/// mode does; with `omit_blank` an empty cell is left out and the field's
/// default applies.
///
/// # Errors
///
/// As [`read_google_sheet`], plus [`GoogleSheetRowError`] (422) for the
/// first row that fails.
pub async fn read_google_sheet_as<T: FromInput + Send + 'static>(
    client: &dyn SheetExportClient,
    url: &str,
    omit_blank: bool,
    limits: GoogleCsvLimits,
) -> Result<Vec<T>, SpreadsheetReadError> {
    let rows: Vec<(u32, GoogleSheetRow)> = read_csv_rows(client, url, limits).await?;
    blocking(move || {
        let payloads = rows.into_iter().map(|(number, row)| {
            let payload: Map<String, Value> = row
                .into_iter()
                .filter(|(_, value)| !omit_blank || !value.is_empty())
                .map(|(key, value)| (key, Value::String(value)))
                .collect();
            (number, payload)
        });
        validate_rows(payloads, google_row_error)
    })
    .await
}

/// Download the whole workbook as `.xlsx` bytes, for [`read_xlsx`] and
/// friends.
///
/// [`read_xlsx`]: super::read_xlsx
///
/// # Errors
///
/// As [`read_google_sheet`], with `max_bytes` (default
/// [`DEFAULT_GOOGLE_SHEET_MAX_DOWNLOAD_BYTES`]) the only limit.
pub async fn download_google_sheet_xlsx(
    client: &dyn SheetExportClient,
    url: &str,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, SpreadsheetReadError> {
    check_limit("max_bytes", max_bytes, usize::to_string)?;
    let (sheet_id, _) = parse_sheet_link(url)?;
    let export: String = export_url(&sheet_id, GoogleExportFormat::Xlsx, None);
    receive(client, &export, XLSX_MEDIA_TYPE, max_bytes).await
}

/// Download the workbook and read every tab, typed: the `.xlsx` export
/// through [`read_xlsx_sheets_async`](super::read_xlsx_sheets_async).
///
/// # Errors
///
/// As [`download_google_sheet_xlsx`] and
/// [`read_xlsx_sheets`](super::read_xlsx_sheets); an export that is not a
/// workbook answers [`GoogleSheetAccessError`] with the reason.
pub async fn read_google_sheet_xlsx(
    client: &dyn SheetExportClient,
    url: &str,
    max_bytes: Option<usize>,
    limits: XlsxLimits,
) -> Result<IndexMap<String, Vec<XlsxRow>>, SpreadsheetReadError> {
    check_limit("max_rows", limits.max_rows, usize::to_string)?;
    check_limit(
        "max_uncompressed_bytes",
        limits.max_uncompressed_bytes,
        u64::to_string,
    )?;
    check_limit(
        "max_compression_ratio",
        limits.max_compression_ratio,
        |ratio| super::cells::python_float(*ratio),
    )?;
    let body: Vec<u8> = download_google_sheet_xlsx(client, url, max_bytes).await?;
    match read_xlsx_sheets_async(XlsxSource::Bytes(body), limits, None).await {
        Err(SpreadsheetReadError::App(error)) if error.code == "SPREADSHEET_INVALID" => {
            let (sheet_id, _) = parse_sheet_link(url)?;
            let mut details: Details = Details::new();
            details.insert(
                "export_url".to_owned(),
                json!(export_url(&sheet_id, GoogleExportFormat::Xlsx, None)),
            );
            details.insert(
                "reason".to_owned(),
                error.details.get("reason").cloned().unwrap_or(Value::Null),
            );
            Err(GoogleSheetAccessError {
                details,
                ..GoogleSheetAccessError::default()
            }
            .into())
        }
        other => other,
    }
}
