//! Python's `csv.reader` with the `excel` dialect, as `read_google_sheet`
//! uses it: the state machine of CPython's `Modules/_csv.c`, ported so a
//! Google export splits into the same records in both SDKs.
//!
//! The input is split into lines as `io.TextIOWrapper(newline="")` splits
//! it (on `\n`, `\r` and `\r\n`, terminators kept), and every line is fed
//! character by character followed by an end-of-line marker. A quoted
//! field spans lines; a quote inside an unquoted field is a character; a
//! character after a closing quote joins the field (`strict=False`).
//! `parse_gmaps_csv` reads through an `io.StringIO`, which splits on `\n`
//! only: [`read_newline_records`].

/// Characters one field may hold: `csv.field_size_limit()`'s default.
pub const CSV_FIELD_SIZE_LIMIT: usize = 131_072;

/// The parser states of `_csv.c`, without the escape and `QUOTE_NONE`
/// states the `excel` dialect never enters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    StartRecord,
    StartField,
    InField,
    InQuotedField,
    QuoteInQuotedField,
    EatCrnl,
}

/// One character of a line, or the end of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Char(char),
    Eol,
}

/// What `csv.reader` raises: `_csv.Error` with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvError(pub String);

impl std::fmt::Display for CsvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CsvError {}

struct Parser {
    state: State,
    field: String,
    field_len: usize,
    fields: Vec<String>,
}

impl Parser {
    fn save_field(&mut self) {
        self.fields.push(std::mem::take(&mut self.field));
        self.field_len = 0;
    }

    fn add_char(&mut self, character: char) -> Result<(), CsvError> {
        if self.field_len >= CSV_FIELD_SIZE_LIMIT {
            return Err(CsvError(format!(
                "field larger than field limit ({CSV_FIELD_SIZE_LIMIT})"
            )));
        }
        self.field.push(character);
        self.field_len += 1;
        Ok(())
    }

    fn end_of_line(&mut self, input: Input) {
        self.save_field();
        self.state = if input == Input::Eol {
            State::StartRecord
        } else {
            State::EatCrnl
        };
    }

    /// `parse_process_char` for the `excel` dialect.
    fn process(&mut self, input: Input) -> Result<(), CsvError> {
        let newline = |input: Input| matches!(input, Input::Char('\n' | '\r'));
        match self.state {
            State::StartRecord => {
                if input == Input::Eol {
                    return Ok(());
                }
                if newline(input) {
                    self.state = State::EatCrnl;
                    return Ok(());
                }
                self.state = State::StartField;
                self.process(input)
            }
            State::StartField => match input {
                Input::Eol | Input::Char('\n' | '\r') => {
                    self.end_of_line(input);
                    Ok(())
                }
                Input::Char('"') => {
                    self.state = State::InQuotedField;
                    Ok(())
                }
                Input::Char(',') => {
                    self.save_field();
                    Ok(())
                }
                Input::Char(character) => {
                    self.add_char(character)?;
                    self.state = State::InField;
                    Ok(())
                }
            },
            State::InField => match input {
                Input::Eol | Input::Char('\n' | '\r') => {
                    self.end_of_line(input);
                    Ok(())
                }
                Input::Char(',') => {
                    self.save_field();
                    self.state = State::StartField;
                    Ok(())
                }
                Input::Char(character) => self.add_char(character),
            },
            State::InQuotedField => match input {
                Input::Eol => Ok(()),
                Input::Char('"') => {
                    self.state = State::QuoteInQuotedField;
                    Ok(())
                }
                Input::Char(character) => self.add_char(character),
            },
            State::QuoteInQuotedField => match input {
                Input::Char('"') => {
                    self.add_char('"')?;
                    self.state = State::InQuotedField;
                    Ok(())
                }
                Input::Char(',') => {
                    self.save_field();
                    self.state = State::StartField;
                    Ok(())
                }
                Input::Eol | Input::Char('\n' | '\r') => {
                    self.end_of_line(input);
                    Ok(())
                }
                Input::Char(character) => {
                    self.add_char(character)?;
                    self.state = State::InField;
                    Ok(())
                }
            },
            State::EatCrnl => match input {
                Input::Char('\n' | '\r') => Ok(()),
                Input::Eol => {
                    self.state = State::StartRecord;
                    Ok(())
                }
                Input::Char(_) => Err(CsvError(
                    "new-line character seen in unquoted field - do you need to open the file with newline=''?"
                        .to_owned(),
                )),
            },
        }
    }
}

/// The lines of `text` as `TextIOWrapper(newline="")` yields them.
#[cfg(feature = "spreadsheet")]
fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = Vec::new();
    let bytes: &[u8] = text.as_bytes();
    let mut start: usize = 0;
    let mut index: usize = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                lines.push(&text[start..=index]);
                start = index + 1;
            }
            b'\r' => {
                let end: usize = if bytes.get(index + 1) == Some(&b'\n') {
                    index + 1
                } else {
                    index
                };
                lines.push(&text[start..=end]);
                index = end;
                start = end + 1;
            }
            _ => {}
        }
        index += 1;
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Every record of `text`, as `list(csv.reader(...))` gives them; an
/// empty line is an empty record.
///
/// # Errors
///
/// [`CsvError`] with `_csv.Error`'s message: a field past
/// [`CSV_FIELD_SIZE_LIMIT`] characters.
#[cfg(feature = "spreadsheet")]
pub fn read_records(text: &str) -> Result<Vec<Vec<String>>, CsvError> {
    read_lines(lines(text))
}

/// Every record of `text`, as `list(csv.reader(io.StringIO(text)))` gives
/// them: only `\n` ends a line, so a lone `\r` outside quotes is an error.
///
/// # Errors
///
/// As [`read_records`], plus the stray `\r`.
#[cfg(all(feature = "geo", feature = "http"))]
pub(crate) fn read_newline_records(text: &str) -> Result<Vec<Vec<String>>, CsvError> {
    read_lines(text.split_inclusive('\n'))
}

fn read_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Result<Vec<Vec<String>>, CsvError> {
    let mut parser: Parser = Parser {
        state: State::StartRecord,
        field: String::new(),
        field_len: 0,
        fields: Vec::new(),
    };
    let mut records: Vec<Vec<String>> = Vec::new();
    for line in lines {
        for character in line.chars() {
            parser.process(Input::Char(character))?;
        }
        parser.process(Input::Eol)?;
        if parser.state == State::StartRecord {
            records.push(std::mem::take(&mut parser.fields));
        }
    }
    if parser.field_len != 0 || parser.state == State::InQuotedField {
        parser.save_field();
        records.push(std::mem::take(&mut parser.fields));
    }
    Ok(records)
}
