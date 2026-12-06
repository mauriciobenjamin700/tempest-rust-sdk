//! What `httpx` does to a request before it leaves: the `base_url` merge,
//! the query string, form and multipart bodies, and the line splitting of
//! a streamed response.

use std::fmt::Write;

use axum::body::Bytes;
use reqwest::Url;

use crate::mimetypes::guess_type;

/// `urllib.parse.quote_plus(text, safe="")`: the UTF-8 bytes of `text`,
/// letters, digits and `_.-~` kept, space as `+`, the rest `%XX`.
pub(crate) fn quote_plus(text: &str) -> String {
    let mut quoted: String = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b' ' => quoted.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                quoted.push(char::from(byte));
            }
            other => {
                let _ = write!(quoted, "%{other:02X}");
            }
        }
    }
    quoted
}

/// `urllib.parse.urlencode(pairs)`: `name=value` pairs joined by `&`.
pub(crate) fn urlencode(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{}={}", quote_plus(name), quote_plus(value)))
        .collect::<Vec<String>>()
        .join("&")
}

/// The URL `httpx.AsyncClient(base_url=...)` requests for `url`.
///
/// An absolute URL (scheme and host) goes as given. A relative one is
/// appended to the base path, which always ends in `/`, with its leading
/// `/` removed: base `http://h/v1` and `/users` give `http://h/v1/users`.
/// Python's `HTTPClient` keys the circuit breaker on `base_url + url`
/// instead, so `"health"` against a base with a port is an `InvalidURL`
/// there; here it is `http://h:8000/health`.
pub(crate) fn merge_url(base: Option<&Url>, url: &str) -> Result<Url, String> {
    if let Ok(absolute) = Url::parse(url)
        && absolute.has_host()
    {
        return Ok(absolute);
    }
    let Some(base) = base else {
        return Err(format!(
            "Request URL is missing an 'http://' or 'https://' protocol: {url}"
        ));
    };
    let relative: &str = url.trim_start_matches('/');
    let without_fragment: &str = relative.split('#').next().unwrap_or_default();
    let (path, query): (&str, Option<&str>) = match without_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (without_fragment, None),
    };
    let mut merged: Url = base.clone();
    let mut base_path: String = base.path().to_owned();
    if !base_path.ends_with('/') {
        base_path.push('/');
    }
    merged.set_path(&format!("{base_path}{path}"));
    merged.set_query(query);
    merged.set_fragment(None);
    Ok(merged)
}

/// `params=` on an `httpx` request: the URL's own query is **replaced**,
/// and an empty list leaves no query at all.
pub(crate) fn apply_params(url: &mut Url, params: &[(String, String)]) {
    if params.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(&urlencode(params)));
    }
}

/// One file of a multipart body, in any shape `httpx` accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePart {
    /// The `filename` parameter. `None` leaves it out, and with it the
    /// guessed content type.
    pub filename: Option<String>,
    /// The file bytes.
    pub content: Bytes,
    /// The part's `Content-Type`. `None` guesses it from the filename
    /// (`application/octet-stream` when unknown), as `httpx` does with
    /// Python's built-in `mimetypes` table.
    pub content_type: Option<String>,
    /// Extra part headers. A `Content-Type` among them wins over
    /// [`content_type`](Self::content_type).
    pub headers: Vec<(String, String)>,
}

impl FilePart {
    /// A part named `filename` holding `content`, its type guessed.
    #[must_use]
    pub fn new(filename: &str, content: impl Into<Bytes>) -> Self {
        Self {
            filename: Some(filename.to_owned()),
            content: content.into(),
            content_type: None,
            headers: Vec::new(),
        }
    }
}

/// `httpx`'s `_format_form_param`: `"` as `%22`, `\` doubled, and the
/// control characters but ESC as `%XX`.
fn form_param(name: &str, value: &str) -> String {
    let mut escaped: String = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("%22"),
            '\\' => escaped.push_str("\\\\"),
            '\u{1b}' => escaped.push(character),
            control if u32::from(control) <= 0x1f => {
                let _ = write!(escaped, "%{:02X}", u32::from(control));
            }
            other => escaped.push(other),
        }
    }
    format!("{name}=\"{escaped}\"")
}

/// The multipart body `httpx` writes: every data field, then every file,
/// each opened by `--boundary`, then `--boundary--`.
pub(crate) fn multipart_body(
    boundary: &str,
    data: &[(String, String)],
    files: &[(String, FilePart)],
) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    for (name, value) in data {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; ");
        body.extend_from_slice(form_param("name", name).as_bytes());
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    for (name, part) in files {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; ");
        body.extend_from_slice(form_param("name", name).as_bytes());
        let filename: Option<&str> = part.filename.as_deref().filter(|name| !name.is_empty());
        if let Some(filename) = filename {
            body.extend_from_slice(b"; ");
            body.extend_from_slice(form_param("filename", filename).as_bytes());
        }
        let mut headers: Vec<(String, String)> = part.headers.clone();
        let content_type: Option<String> = part.content_type.clone().or_else(|| {
            filename.map(|name| {
                guess_type(name)
                    .0
                    .unwrap_or_else(|| "application/octet-stream".to_owned())
            })
        });
        let declared: bool = headers
            .iter()
            .any(|(header, _)| header.to_lowercase().contains("content-type"));
        if let Some(content_type) = content_type
            && !declared
        {
            headers.push(("Content-Type".to_owned(), content_type));
        }
        for (header, value) in headers {
            body.extend_from_slice(format!("\r\n{header}: {value}").as_bytes());
        }
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(&part.content);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// The characters `str.splitlines` ends a line on.
const NEWLINES: [char; 10] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];

/// `str.splitlines()`: `\r\n` is one break, and a final break does not open
/// an empty line.
fn splitlines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current: String = String::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if NEWLINES.contains(&character) {
            if character == '\r' && characters.peek() == Some(&'\n') {
                characters.next();
            }
            lines.push(std::mem::take(&mut current));
        } else {
            current.push(character);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// `httpx`'s `LineDecoder`: `splitlines` over text that arrives in pieces.
#[derive(Debug, Default)]
pub(crate) struct LineDecoder {
    buffer: String,
    trailing_cr: bool,
}

impl LineDecoder {
    /// The complete lines `text` finishes.
    pub(crate) fn decode(&mut self, text: &str) -> Vec<String> {
        let mut text: String = if self.trailing_cr {
            self.trailing_cr = false;
            format!("\r{text}")
        } else {
            text.to_owned()
        };
        if text.ends_with('\r') {
            self.trailing_cr = true;
            text.pop();
        }
        let Some(last) = text.chars().last() else {
            return Vec::new();
        };
        let trailing_newline: bool = NEWLINES.contains(&last);
        let mut lines: Vec<String> = splitlines(&text);
        if lines.len() == 1 && !trailing_newline {
            self.buffer.push_str(&lines[0]);
            return Vec::new();
        }
        if !self.buffer.is_empty() {
            let first: String = lines.first().cloned().unwrap_or_default();
            let joined: String = format!("{}{first}", std::mem::take(&mut self.buffer));
            if lines.is_empty() {
                lines.push(joined);
            } else {
                lines[0] = joined;
            }
        }
        if !trailing_newline {
            self.buffer = lines.pop().unwrap_or_default();
        }
        lines
    }

    /// The unfinished line, at the end of the body.
    pub(crate) fn flush(&mut self) -> Vec<String> {
        if self.buffer.is_empty() && !self.trailing_cr {
            return Vec::new();
        }
        self.trailing_cr = false;
        vec![std::mem::take(&mut self.buffer)]
    }
}

/// An incremental UTF-8 decoder with `errors="replace"`: a sequence cut by
/// a chunk boundary waits for the next chunk.
#[derive(Debug, Default)]
pub(crate) struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    /// The text `chunk` completes.
    pub(crate) fn decode(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut text: String = String::new();
        let mut rest: &[u8] = &self.pending;
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let (valid, after) = rest.split_at(error.valid_up_to());
                    text.push_str(&String::from_utf8_lossy(valid));
                    let Some(length) = error.error_len() else {
                        rest = after;
                        break;
                    };
                    text.push('\u{fffd}');
                    rest = &after[length..];
                }
            }
        }
        self.pending = rest.to_vec();
        text
    }

    /// What is left at the end of the body: a cut sequence becomes one
    /// replacement character.
    pub(crate) fn flush(&mut self) -> String {
        let rest: Vec<u8> = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&rest).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{LineDecoder, Utf8Decoder, quote_plus};

    #[test]
    fn quote_plus_keeps_the_unreserved_set() {
        assert_eq!(quote_plus("a b~*'é&="), "a+b~%2A%27%C3%A9%26%3D");
    }

    #[test]
    fn a_crlf_split_across_chunks_is_one_break() {
        let mut decoder: LineDecoder = LineDecoder::default();
        assert_eq!(decoder.decode("a\r"), Vec::<String>::new());
        assert_eq!(decoder.decode("\nb"), vec!["a".to_owned()]);
        assert_eq!(decoder.flush(), vec!["b".to_owned()]);
    }

    #[test]
    fn a_cut_utf8_sequence_waits_for_the_next_chunk() {
        let mut decoder: Utf8Decoder = Utf8Decoder::default();
        let bytes: &[u8] = "é".as_bytes();
        assert_eq!(decoder.decode(&bytes[..1]), "");
        assert_eq!(decoder.decode(&bytes[1..]), "é");
        assert_eq!(decoder.decode(b"\xffa"), "\u{fffd}a");
        assert_eq!(decoder.decode(b"\xe2\x82"), "");
        assert_eq!(decoder.flush(), "\u{fffd}");
    }
}
