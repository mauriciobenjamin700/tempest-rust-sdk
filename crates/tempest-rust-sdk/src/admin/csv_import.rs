//! The two-step CSV import: the reader, the signed payload that carries
//! the previewed file to the confirmation, and what a pass found. The
//! port of `tempest_fastapi_sdk.admin.csv_import`; the pass itself runs in
//! the router.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};

use super::session::{AdminClock, TimestampSigner};
use crate::encoding::encode_base64;
use crate::python::dumps_compact;

/// Largest CSV, in bytes, the import page accepts: Python's
/// `ADMIN_IMPORT_MAX_BYTES`. The preview carries the whole file to the
/// confirmation as one signed hidden field, so the cap also bounds that
/// request.
pub const ADMIN_IMPORT_MAX_BYTES: usize = 512 * 1024;

/// How long a preview can be confirmed before the file must be sent
/// again: Python's `ADMIN_IMPORT_PREVIEW_MAX_AGE_SECONDS`.
pub const ADMIN_IMPORT_PREVIEW_MAX_AGE_SECONDS: i64 = 3600;

/// Rows of the file shown in the preview table; the counts cover all of
/// them. Python's `ADMIN_IMPORT_PREVIEW_ROWS`.
pub const ADMIN_IMPORT_PREVIEW_ROWS: usize = 20;

/// The signer salt of the payload: Python's `_IMPORT_SALT`.
const IMPORT_SALT: &str = "tempest-admin-import";

/// Longest field the reader takes: CPython's `csv.field_size_limit()`.
/// Ported from CPython's `_csv` `field_limit`.
const CSV_FIELD_LIMIT: usize = 128 * 1024;

/// One CSV data row as `csv.DictReader` yields it: the header name to the
/// cell, `None` for a header the row is too short to reach.
pub(crate) type CsvRow = IndexMap<String, Option<String>>;

/// The file is not parseable CSV: CPython's `csv.Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CsvError(pub(crate) String);

/// The states of CPython's `_csv` reader for the `excel` dialect.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    StartRecord,
    StartField,
    InField,
    InQuotedField,
    QuoteInQuotedField,
    EatCrnl,
}

/// One character, or the end of a line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Char(char),
    Eol,
}

/// CPython's `_csv` reader state machine, `excel` dialect.
struct Reader {
    state: State,
    field: String,
    quoted_field: bool,
    fields: Vec<String>,
}

impl Reader {
    fn save_field(&mut self) {
        self.fields.push(std::mem::take(&mut self.field));
    }

    fn add_char(&mut self, character: char) -> Result<(), CsvError> {
        if self.field.chars().count() >= CSV_FIELD_LIMIT {
            return Err(CsvError(format!(
                "field larger than field limit ({CSV_FIELD_LIMIT})"
            )));
        }
        self.field.push(character);
        Ok(())
    }

    fn line_end(input: Input) -> bool {
        matches!(input, Input::Eol | Input::Char('\n' | '\r'))
    }

    fn after_line(input: Input) -> State {
        if input == Input::Eol {
            State::StartRecord
        } else {
            State::EatCrnl
        }
    }

    fn process(&mut self, input: Input) -> Result<(), CsvError> {
        match self.state {
            State::StartRecord => match input {
                Input::Eol => return Ok(()),
                Input::Char('\n' | '\r') => {
                    self.state = State::EatCrnl;
                    return Ok(());
                }
                Input::Char(_) => {
                    self.state = State::StartField;
                    return self.process(input);
                }
            },
            State::StartField => {
                if Self::line_end(input) {
                    self.save_field();
                    self.state = Self::after_line(input);
                } else if input == Input::Char('"') {
                    self.quoted_field = true;
                    self.state = State::InQuotedField;
                } else if input == Input::Char(',') {
                    self.save_field();
                } else if let Input::Char(character) = input {
                    self.add_char(character)?;
                    self.state = State::InField;
                }
            }
            State::InField => {
                if Self::line_end(input) {
                    self.save_field();
                    self.state = Self::after_line(input);
                } else if input == Input::Char(',') {
                    self.save_field();
                    self.state = State::StartField;
                } else if let Input::Char(character) = input {
                    self.add_char(character)?;
                }
            }
            State::InQuotedField => match input {
                Input::Eol => {}
                Input::Char('"') => self.state = State::QuoteInQuotedField,
                Input::Char(character) => self.add_char(character)?,
            },
            State::QuoteInQuotedField => {
                if input == Input::Char('"') {
                    self.add_char('"')?;
                    self.state = State::InQuotedField;
                } else if input == Input::Char(',') {
                    self.save_field();
                    self.state = State::StartField;
                } else if Self::line_end(input) {
                    self.save_field();
                    self.state = Self::after_line(input);
                } else if let Input::Char(character) = input {
                    self.add_char(character)?;
                    self.state = State::InField;
                }
            }
            State::EatCrnl => match input {
                Input::Char('\n' | '\r') => {}
                Input::Eol => self.state = State::StartRecord,
                Input::Char(_) => {
                    return Err(CsvError(
                        "new-line character seen in unquoted field - do you need to open the \
                         file with newline=''?"
                            .to_owned(),
                    ));
                }
            },
        }
        Ok(())
    }
}

/// Every record of `text`, as `csv.reader(io.StringIO(text))` yields
/// them: a blank line is an empty record.
fn records(text: &str) -> Result<Vec<Vec<String>>, CsvError> {
    let mut reader = Reader {
        state: State::StartRecord,
        field: String::new(),
        quoted_field: false,
        fields: Vec::new(),
    };
    let mut records: Vec<Vec<String>> = Vec::new();
    for line in text.split_inclusive('\n') {
        for character in line.chars() {
            reader.process(Input::Char(character))?;
        }
        reader.process(Input::Eol)?;
        if reader.state == State::StartRecord {
            records.push(std::mem::take(&mut reader.fields));
            reader.quoted_field = false;
        }
    }
    if !reader.field.is_empty() || reader.state == State::InQuotedField {
        reader.save_field();
        records.push(reader.fields);
    }
    Ok(records)
}

/// The header and the data rows of `text`, as `csv.DictReader` reads
/// them: blank records skipped, a short row's missing cells `None`, cells
/// past the header dropped.
///
/// # Errors
///
/// [`CsvError`] when the text is not parseable CSV.
pub(crate) fn read_rows(text: &str) -> Result<Vec<CsvRow>, CsvError> {
    let mut records = records(text)?.into_iter();
    let header: Vec<String> = records.next().unwrap_or_default();
    Ok(records
        .filter(|record| !record.is_empty())
        .map(|record| {
            let mut row: CsvRow = IndexMap::new();
            for (index, name) in header.iter().enumerate() {
                row.insert(name.clone(), record.get(index).cloned());
            }
            row
        })
        .collect())
}

/// What one pass over the CSV found: Python's `ImportOutcome`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct ImportOutcome {
    /// Data rows read, the header excluded.
    pub(crate) total: usize,
    /// Rows that validated and inserted.
    pub(crate) accepted: usize,
    /// The first accepted rows, as read.
    pub(crate) sample: Vec<IndexMap<String, String>>,
    /// `{"row": n, "errors": {field: message}}` per refused row, `n`
    /// counting the header as row 1 and `""` naming a row-level error.
    pub(crate) errors: Vec<Value>,
    /// Whether the rows were committed.
    pub(crate) committed: bool,
}

/// The signer of the import payload: itsdangerous'
/// `URLSafeTimedSerializer(secret_key, salt="tempest-admin-import")`.
fn signer(secret_key: &str, clock: AdminClock) -> TimestampSigner {
    TimestampSigner::new(secret_key, IMPORT_SALT, clock)
}

/// Sign the CSV for the confirmation step, bound to the model and the
/// operator: Python's `sign_import_payload`. The JSON is zlib-compressed
/// when that makes it shorter, as itsdangerous' `URLSafeSerializer` does.
pub(crate) fn sign_import_payload(
    secret_key: &str,
    clock: AdminClock,
    slug: &str,
    principal_id: &str,
    text: &str,
) -> String {
    let payload: Value = json!({"slug": slug, "principal": principal_id, "csv": text});
    let encoded: String = dumps_compact(&payload, true);
    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
    let compressed: Option<Vec<u8>> = zlib
        .write_all(encoded.as_bytes())
        .ok()
        .and_then(|()| zlib.finish().ok());
    let body: String = match compressed {
        Some(compressed) if compressed.len() < encoded.len().saturating_sub(1) => {
            format!(".{}", encode_base64(&compressed))
        }
        _ => encode_base64(encoded.as_bytes()),
    };
    signer(secret_key, clock).sign(&body)
}

/// The CSV a confirmation token carries, or `None` when it is forged,
/// older than [`ADMIN_IMPORT_PREVIEW_MAX_AGE_SECONDS`], or issued for
/// another model or operator: Python's `read_import_payload`.
pub(crate) fn read_import_payload(
    secret_key: &str,
    clock: AdminClock,
    token: &str,
    slug: &str,
    principal_id: &str,
) -> Option<String> {
    let body: String =
        signer(secret_key, clock).unsign(token, ADMIN_IMPORT_PREVIEW_MAX_AGE_SECONDS)?;
    let (compressed, encoded) = match body.strip_prefix('.') {
        Some(rest) => (true, rest),
        None => (false, body.as_str()),
    };
    let mut bytes: Vec<u8> = super::session::base64_decode(encoded)?;
    if compressed {
        let mut inflated: Vec<u8> = Vec::new();
        ZlibDecoder::new(bytes.as_slice())
            .read_to_end(&mut inflated)
            .ok()?;
        bytes = inflated;
    }
    let payload: Value = serde_json::from_slice(&bytes).ok()?;
    if payload.get("slug").and_then(Value::as_str) != Some(slug)
        || payload.get("principal").and_then(Value::as_str) != Some(principal_id)
    {
        return None;
    }
    payload
        .get("csv")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};

    use super::{CsvError, read_import_payload, read_rows, records, sign_import_payload};
    use crate::admin::session::AdminClock;

    #[test]
    fn the_reader_follows_cpython() {
        assert_eq!(
            records("a,\"b,\"\"c\"\"\"\r\n\n\"x\ny\",z").expect("csv"),
            [
                vec!["a".to_owned(), "b,\"c\"".to_owned()],
                Vec::new(),
                vec!["x\ny".to_owned(), "z".to_owned()],
            ]
        );
        assert_eq!(
            records("\"ab\"c,d\n").expect("csv"),
            [vec!["abc".to_owned(), "d".to_owned()]]
        );
        assert!(matches!(records("a\rb\n"), Err(CsvError(_))));
        let rows = read_rows("title,qty\nA\n\nB,2,extra\n").expect("csv");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["qty"], None);
        assert_eq!(rows[1]["qty"].as_deref(), Some("2"));
    }

    #[test]
    fn a_payload_reads_back_only_for_its_model_and_operator() {
        let clock: AdminClock = Arc::new(|| {
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
                .single()
                .expect("instant")
        });
        let text: String = "title\n".repeat(40);
        let token: String = sign_import_payload("k", Arc::clone(&clock), "items", "ana", &text);
        assert_eq!(
            read_import_payload("k", Arc::clone(&clock), &token, "items", "ana").as_deref(),
            Some(text.as_str())
        );
        assert_eq!(
            read_import_payload("k", Arc::clone(&clock), &token, "items", "bob"),
            None
        );
        assert_eq!(
            read_import_payload("other", clock, &token, "items", "ana"),
            None
        );
    }
}
