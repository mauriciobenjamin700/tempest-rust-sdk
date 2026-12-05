//! A `.env` parser with the semantics of `python-dotenv`, which
//! `pydantic-settings` uses to read the file.
//!
//! Ported from `python-dotenv` 1.2 (`dotenv/parser.py`,
//! `dotenv/variables.py` and `dotenv_values`): one binding per line,
//! `export` prefix, single or double quotes (a quoted value may span
//! lines), `#` comments, backslash escapes, and `${VAR}` / `${VAR:-default}`
//! interpolation. A line that does not parse is skipped, as Python skips it
//! with a warning. The cases are compared with fixtures recorded from
//! Python in `tests/settings_contract.rs`.

use std::io;
use std::path::Path;

use indexmap::IndexMap;

use crate::python::is_python_whitespace;

/// A line that does not parse: the reader skips the rest of it.
struct Malformed;

/// Python's `[^\S\r\n]`: whitespace that does not end a line.
fn is_inline_space(character: char) -> bool {
    is_python_whitespace(character) && character != '\r' && character != '\n'
}

/// A cursor over the file, as `python-dotenv`'s `Reader`.
struct Reader {
    chars: Vec<char>,
    position: usize,
}

impl Reader {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn has_next(&self) -> bool {
        self.position < self.chars.len()
    }

    fn skip_while(&mut self, predicate: impl Fn(char) -> bool) -> String {
        let start: usize = self.position;
        while self.peek().is_some_and(&predicate) {
            self.position += 1;
        }
        self.chars[start..self.position].iter().collect()
    }

    /// `(?:export[^\S\r\n]+)?`
    fn skip_export(&mut self) {
        let word: [char; 6] = ['e', 'x', 'p', 'o', 'r', 't'];
        let end: usize = self.position + word.len();
        if self.chars.get(self.position..end) == Some(&word[..])
            && self.chars.get(end).copied().is_some_and(is_inline_space)
        {
            self.position = end;
            self.skip_while(is_inline_space);
        }
    }

    /// A key: `'([^']+)'` or `([^=\#\s]+)`; `None` for a comment line.
    fn key(&mut self) -> Result<Option<String>, Malformed> {
        match self.peek() {
            Some('#') => Ok(None),
            Some('\'') => {
                let start: usize = self.position;
                self.position += 1;
                let key: String = self.skip_while(|character| character != '\'');
                if key.is_empty() || self.peek() != Some('\'') {
                    self.position = start;
                    return Err(Malformed);
                }
                self.position += 1;
                Ok(Some(key))
            }
            _ => {
                let key: String = self.skip_while(|character| {
                    character != '=' && character != '#' && !is_python_whitespace(character)
                });
                if key.is_empty() {
                    return Err(Malformed);
                }
                Ok(Some(key))
            }
        }
    }

    /// The body of a quoted value: any character, a backslash escaping the
    /// next one, until the closing `quote`. The reader stays put when the
    /// quote never closes.
    fn quoted(&mut self, quote: char) -> Result<String, Malformed> {
        let start: usize = self.position;
        let mut index: usize = start + 1;
        loop {
            match self.chars.get(index) {
                Some('\\') if index + 1 < self.chars.len() => index += 2,
                Some(&character) if character == quote => break,
                Some(&character) if character != '\\' => index += 1,
                _ => return Err(Malformed),
            }
        }
        let body: String = self.chars[start + 1..index].iter().collect();
        self.position = index + 1;
        Ok(body)
    }

    /// A value after `=`.
    fn value(&mut self) -> Result<String, Malformed> {
        match self.peek() {
            Some('\'') => Ok(decode_escapes(&self.quoted('\'')?, &['\\', '\''])),
            Some('"') => Ok(decode_escapes(
                &self.quoted('"')?,
                &['\\', '\'', '"', 'a', 'b', 'f', 'n', 'r', 't', 'v'],
            )),
            None | Some('\n' | '\r') => Ok(String::new()),
            Some(_) => {
                let part: String =
                    self.skip_while(|character| character != '\r' && character != '\n');
                Ok(strip_inline_comment(&part)
                    .trim_end_matches(is_python_whitespace)
                    .to_owned())
            }
        }
    }

    /// `(?:[^\S\r\n]*#[^\r\n]*)?`
    fn skip_comment(&mut self) {
        let start: usize = self.position;
        self.skip_while(is_inline_space);
        if self.peek() == Some('#') {
            self.skip_while(|character| character != '\r' && character != '\n');
        } else {
            self.position = start;
        }
    }

    /// `[^\S\r\n]*(?:\r\n|\n|\r|$)`
    fn end_of_line(&mut self) -> Result<(), Malformed> {
        self.skip_while(is_inline_space);
        match self.peek() {
            None => Ok(()),
            Some('\r') => {
                self.position += 1;
                if self.peek() == Some('\n') {
                    self.position += 1;
                }
                Ok(())
            }
            Some('\n') => {
                self.position += 1;
                Ok(())
            }
            Some(_) => Err(Malformed),
        }
    }

    /// `[^\r\n]*(?:\r|\n|\r\n)?`: the `\r` alternative comes first, so a
    /// `\r\n` leaves the `\n` for the next binding to skip as whitespace.
    fn skip_rest_of_line(&mut self) {
        self.skip_while(|character| character != '\r' && character != '\n');
        if self.has_next() {
            self.position += 1;
        }
    }

    /// One binding: `(key, value)`, with `None` as value for a bare key.
    fn binding(&mut self) -> Result<Option<(String, Option<String>)>, Malformed> {
        self.skip_while(is_python_whitespace);
        if !self.has_next() {
            return Ok(None);
        }
        self.skip_export();
        let key: Option<String> = self.key()?;
        self.skip_while(is_inline_space);
        let value: Option<String> = if self.peek() == Some('=') {
            self.position += 1;
            self.skip_while(is_inline_space);
            Some(self.value()?)
        } else {
            None
        };
        self.skip_comment();
        self.end_of_line()?;
        Ok(key.map(|key| (key, value)))
    }
}

/// `re.sub(r"\s+#.*", "", part)`: cut at the first run of whitespace that a
/// `#` follows.
fn strip_inline_comment(part: &str) -> &str {
    let chars: Vec<(usize, char)> = part.char_indices().collect();
    let mut index: usize = 0;
    while index < chars.len() {
        if is_python_whitespace(chars[index].1) {
            let mut end: usize = index;
            while end < chars.len() && is_python_whitespace(chars[end].1) {
                end += 1;
            }
            if end < chars.len() && chars[end].1 == '#' {
                return &part[..chars[index].0];
            }
            index = end;
        } else {
            index += 1;
        }
    }
    part
}

/// Replace each `\x` escape whose `x` is in `escapes` by what Python's
/// `unicode-escape` codec decodes it to; any other backslash stays.
fn decode_escapes(value: &str, escapes: &[char]) -> String {
    let mut decoded: String = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\\'
            && let Some(&next) = chars.peek()
            && escapes.contains(&next)
        {
            chars.next();
            decoded.push(match next {
                'a' => '\x07',
                'b' => '\x08',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'v' => '\x0b',
                other => other,
            });
        } else {
            decoded.push(character);
        }
    }
    decoded
}

/// Expand `${NAME}` and `${NAME:-default}` in `value`, as
/// `python-dotenv`'s `parse_variables` and `Variable.resolve`.
///
/// A name present with no value (a bare `KEY` line) expands to `""`, not
/// to the default. `$NAME` without braces stays literal.
fn interpolate(value: &str, lookup: &dyn Fn(&str) -> Option<Option<String>>) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut resolved: String = String::with_capacity(value.len());
    let mut index: usize = 0;
    while index < chars.len() {
        if chars[index] == '$'
            && chars.get(index + 1) == Some(&'{')
            && let Some((name, default, end)) = variable(&chars, index + 2)
        {
            let expanded: String = match lookup(&name) {
                Some(found) => found.unwrap_or_default(),
                None => default.unwrap_or_default(),
            };
            resolved.push_str(&expanded);
            index = end;
            continue;
        }
        resolved.push(chars[index]);
        index += 1;
    }
    resolved
}

/// Match `(?P<name>[^\}:]*)(?::-(?P<default>[^\}]*))?\}` from `start`:
/// the name, the default and the index past the closing brace.
fn variable(chars: &[char], start: usize) -> Option<(String, Option<String>, usize)> {
    let mut index: usize = start;
    while index < chars.len() && chars[index] != '}' && chars[index] != ':' {
        index += 1;
    }
    let name: String = chars[start..index].iter().collect();
    match chars.get(index) {
        Some('}') => Some((name, None, index + 1)),
        Some(':') if chars.get(index + 1) == Some(&'-') => {
            let default_start: usize = index + 2;
            let mut end: usize = default_start;
            while end < chars.len() && chars[end] != '}' {
                end += 1;
            }
            (end < chars.len()).then(|| {
                (
                    name,
                    Some(chars[default_start..end].iter().collect()),
                    end + 1,
                )
            })
        }
        _ => None,
    }
}

/// Parse `.env` text the way `dotenv_values` reads a file: bindings in
/// file order (a repeated key keeps its first position and its last
/// value), `None` for a key with no `=`, variables interpolated from the
/// bindings above and from `environment`.
///
/// The text is taken as a file opened in text mode reads it: `\r\n` and
/// `\r` are line ends, and a leading byte order mark is dropped.
#[must_use]
pub fn parse_dotenv(
    text: &str,
    environment: &IndexMap<String, String>,
) -> IndexMap<String, Option<String>> {
    let normalized: String = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut reader: Reader = Reader {
        chars: normalized
            .strip_prefix('\u{feff}')
            .unwrap_or(&normalized)
            .chars()
            .collect(),
        position: 0,
    };
    let mut values: IndexMap<String, Option<String>> = IndexMap::new();
    while reader.has_next() {
        let binding: Option<(String, Option<String>)> =
            reader.binding().unwrap_or_else(|Malformed| {
                reader.skip_rest_of_line();
                None
            });
        let Some((key, raw)) = binding else {
            continue;
        };
        let value: Option<String> = raw.map(|raw| {
            interpolate(&raw, &|name: &str| {
                values
                    .get(name)
                    .cloned()
                    .or_else(|| environment.get(name).map(|found| Some(found.clone())))
            })
        });
        values.insert(key, value);
    }
    values
}

/// Read and parse the `.env` file at `path`; an absent file reads as
/// empty, as `pydantic-settings` skips it.
///
/// # Errors
///
/// The [`io::Error`] of reading an existing file, or of a file that is not
/// UTF-8.
pub fn dotenv_values(
    path: &Path,
    environment: &IndexMap<String, String>,
) -> io::Result<IndexMap<String, Option<String>>> {
    if !path.is_file() {
        return Ok(IndexMap::new());
    }
    let text: String = std::fs::read_to_string(path)?;
    Ok(parse_dotenv(&text, environment))
}
