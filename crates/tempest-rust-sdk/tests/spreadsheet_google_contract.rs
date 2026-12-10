//! Contract tests: the Google Sheets readers parse links, split CSV and
//! answer each canned export response as the Python SDK does.
//!
//! `tests/fixtures/spreadsheet_google.json` is recorded by
//! `scripts/python_spreadsheet_google_fixtures.py` against an
//! `httpx.MockTransport`. [`Canned`] is the same transport on this side: a
//! [`SheetExportClient`] that answers with the recorded status, headers
//! and body chunks and keeps the URLs it was asked for.
#![cfg(feature = "spreadsheet")]

use std::sync::Mutex;

use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::spreadsheet::{
    ExportFuture, GoogleCsvLimits, GoogleExportFormat, GoogleSheetRow, SheetExportClient,
    SheetExportResponse, SpreadsheetReadError, XlsxRow, download_google_sheet_xlsx,
    google_sheet_export_url, read_csv_records, read_google_sheet, read_google_sheet_as,
    read_google_sheet_xlsx,
};

mod spreadsheet_support;

use spreadsheet_support::{base64, error_of, limits_of, rows_of};

const FIXTURES: &str = include_str!("fixtures/spreadsheet_google.json");

/// The row schema; `Sale` of the recorder.
#[derive(Debug, Serialize, Schema)]
struct Sale {
    produto: String,
    total: f64,
    #[schema(default = 0)]
    quantidade: i64,
}

/// A recorded answer, served chunk by chunk.
struct CannedResponse {
    status: u16,
    headers: Vec<(String, String)>,
    chunks: std::vec::IntoIter<Vec<u8>>,
}

impl SheetExportResponse for CannedResponse {
    fn status(&self) -> u16 {
        self.status
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    }

    fn chunk(&mut self) -> ExportFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        let next: Option<Vec<u8>> = self.chunks.next();
        Box::pin(async move { Ok(next) })
    }
}

/// The mock transport: one canned answer for every request.
struct Canned {
    answer: Value,
    requested: Mutex<Vec<String>>,
}

impl SheetExportClient for Canned {
    fn get<'a>(
        &'a self,
        url: &'a str,
    ) -> ExportFuture<'a, std::io::Result<Box<dyn SheetExportResponse + 'a>>> {
        self.requested.lock().unwrap().push(url.to_owned());
        let response: CannedResponse = CannedResponse {
            status: u16::try_from(self.answer["status"].as_u64().unwrap()).unwrap(),
            headers: self.answer["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
                .collect(),
            chunks: self.answer["chunks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|chunk| base64(chunk.as_str().unwrap()))
                .collect::<Vec<Vec<u8>>>()
                .into_iter(),
        };
        Box::pin(async move { Ok(Box::new(response) as Box<dyn SheetExportResponse + 'a>) })
    }
}

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).unwrap()
}

fn bytes_limit(call: &Value, default: Option<usize>) -> Option<usize> {
    match call.get("max_bytes") {
        None => default,
        Some(value) => value.as_u64().map(|bytes| usize::try_from(bytes).unwrap()),
    }
}

fn csv_limits(call: &Value) -> GoogleCsvLimits {
    let defaults: GoogleCsvLimits = GoogleCsvLimits::default();
    GoogleCsvLimits {
        max_bytes: bytes_limit(call, defaults.max_bytes),
        max_rows: match call.get("max_rows") {
            None => defaults.max_rows,
            Some(value) => value.as_u64().map(|rows| usize::try_from(rows).unwrap()),
        },
    }
}

fn text_rows(rows: &[GoogleSheetRow]) -> Value {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|(key, value)| json!([key, value]))
                .collect::<Vec<Value>>()
        })
        .collect()
}

fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text: String = String::new();
    for group in bytes.chunks(3) {
        let buffer: u32 = group.iter().enumerate().fold(0, |buffer, (index, byte)| {
            buffer | (u32::from(*byte) << (16 - 8 * index))
        });
        for index in 0..4 {
            if index <= group.len() {
                text.push(char::from(
                    ALPHABET[((buffer >> (18 - 6 * index)) & 63) as usize],
                ));
            } else {
                text.push('=');
            }
        }
    }
    text
}

async fn outcome(call: &Value, client: &Canned) -> Value {
    let url: &str = call["url"].as_str().unwrap();
    let result: Result<Value, SpreadsheetReadError> = match call["call"].as_str().unwrap() {
        "read_google_sheet" => read_google_sheet(client, url, csv_limits(call))
            .await
            .map(|rows| json!({"rows": text_rows(&rows)})),
        "read_google_sheet_as" => {
            let omit_blank: bool = call
                .get("omit_blank")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            read_google_sheet_as::<Sale>(client, url, omit_blank, csv_limits(call))
                .await
                .map(|models| json!({"models": models}))
        }
        "download_google_sheet_xlsx" => download_google_sheet_xlsx(
            client,
            url,
            bytes_limit(
                call,
                Some(tempest_rust_sdk::spreadsheet::DEFAULT_GOOGLE_SHEET_MAX_DOWNLOAD_BYTES),
            ),
        )
        .await
        .map(|bytes| json!({"bytes": encode_base64(&bytes)})),
        "read_google_sheet_xlsx" => read_google_sheet_xlsx(
            client,
            url,
            bytes_limit(
                call,
                Some(tempest_rust_sdk::spreadsheet::DEFAULT_GOOGLE_SHEET_MAX_DOWNLOAD_BYTES),
            ),
            limits_of(call),
        )
        .await
        .map(|sheets| {
            let sheets: Vec<Value> = sheets
                .iter()
                .map(|(title, rows): (&String, &Vec<XlsxRow>)| json!([title, rows_of(rows)]))
                .collect();
            json!({"sheets": sheets})
        }),
        other => panic!("unknown call {other}"),
    };
    result.unwrap_or_else(error_of)
}

const OUTCOME_KEYS: [&str; 6] = ["rows", "models", "bytes", "sheets", "error", "value_error"];

#[tokio::test]
async fn every_call_matches_python() {
    let fixtures: Value = fixtures();
    let calls: &Vec<Value> = fixtures["calls"].as_array().unwrap();
    assert!(calls.len() > 20);
    for call in calls {
        let client: Canned = Canned {
            answer: call["answer"].clone(),
            requested: Mutex::new(Vec::new()),
        };
        let mut actual: Value = outcome(call, &client).await;
        actual["requested"] = json!(client.requested.lock().unwrap().clone());
        let mut expected: serde_json::Map<String, Value> = OUTCOME_KEYS
            .iter()
            .filter_map(|key| {
                call.get(*key)
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect();
        assert_eq!(expected.len(), 1, "call {call:?}");
        expected.insert("requested".to_owned(), call["requested"].clone());
        assert_eq!(actual, Value::Object(expected), "call {}", call["call"]);
    }
}

#[test]
fn every_link_matches_python() {
    let fixtures: Value = fixtures();
    let links: &Vec<Value> = fixtures["links"].as_array().unwrap();
    assert!(links.len() > 40);
    for link in links {
        let format: GoogleExportFormat = match link["format"].as_str().unwrap() {
            "csv" => GoogleExportFormat::Csv,
            _ => GoogleExportFormat::Xlsx,
        };
        let actual: Value = match google_sheet_export_url(link["input"].as_str().unwrap(), format) {
            Ok(url) => json!({"url": url}),
            Err(SpreadsheetReadError::Invalid(message)) => json!({"value_error": message}),
            Err(other) => panic!("unexpected {other}"),
        };
        let key: &str = if link.get("url").is_some() {
            "url"
        } else {
            "value_error"
        };
        assert_eq!(actual, json!({key: link[key]}), "link {link:?}");
    }
}

#[test]
fn csv_splits_as_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["csv"].as_array().unwrap() {
        let body: Vec<u8> = base64(case["body"].as_str().unwrap());
        let body: &[u8] = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&body);
        let records: Vec<Vec<String>> =
            read_csv_records(std::str::from_utf8(body).unwrap()).unwrap();
        assert_eq!(json!(records), case["records"], "case {case:?}");
    }
    for case in fixtures["long_fields"].as_array().unwrap() {
        let length: usize = usize::try_from(case["length"].as_u64().unwrap()).unwrap();
        let text: String = format!("{}\n", "a".repeat(length));
        let actual: Value = match read_csv_records(&text) {
            Ok(records) => json!({"lengths": records
                .iter()
                .map(|record| record.iter().map(String::len).collect::<Vec<usize>>())
                .collect::<Vec<Vec<usize>>>()}),
            Err(error) => json!({"csv_error": error.to_string()}),
        };
        let key: &str = if case.get("lengths").is_some() {
            "lengths"
        } else {
            "csv_error"
        };
        assert_eq!(actual, json!({key: case[key]}), "length {length}");
    }
}

/// `reqwest::Client` as a [`SheetExportClient`]: status, headers and the
/// body in chunks, from a one-shot local server.
#[cfg(feature = "http")]
#[tokio::test]
async fn reqwest_serves_the_export_seam() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener: tokio::net::TcpListener =
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: std::net::SocketAddr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request: Vec<u8> = vec![0; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/csv; charset=utf-8\r\nContent-Length: 8\r\nConnection: close\r\n\r\na,b\r\n1,2")
            .await
            .unwrap();
    });
    let client: reqwest::Client = reqwest::Client::new();
    let url: String = format!("http://{address}/export");
    let mut response = SheetExportClient::get(&client, &url).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.header("CONTENT-TYPE").as_deref(),
        Some("text/csv; charset=utf-8")
    );
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        body.extend_from_slice(&chunk);
    }
    assert_eq!(body, b"a,b\r\n1,2");
    server.await.unwrap();
}
