//! The JSON a model wrote, read the way Python's `json` reads it: same
//! values, same error message and position. The message goes back to the
//! model, so it is part of the contract.

use std::fmt;

use serde_json::{Map, Number, Value};

/// How deep arrays and objects may nest. The text is written by a model,
/// and the decoder recurses.
const MAX_DEPTH: usize = 128;

const NOT_A_VALUE: &str = "Expecting value";
const BAD_UNICODE_ESCAPE: &str = "Invalid \\uXXXX escape";

/// Python's `json.JSONDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JsonTextError {
    message: &'static str,
    line: usize,
    column: usize,
    position: usize,
}

impl fmt::Display for JsonTextError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: line {} column {} (char {})",
            self.message, self.line, self.column, self.position
        )
    }
}

/// A value and the position after it, or a message and where it happened.
type Decoded<T> = Result<(T, usize), (&'static str, usize)>;

/// The text being read, by character: positions count characters, as in
/// Python.
pub(super) struct JsonText {
    characters: Vec<char>,
}

impl JsonText {
    pub(super) fn new(text: &str) -> Self {
        Self {
            characters: text.chars().collect(),
        }
    }

    pub(super) fn get(&self, position: usize) -> Option<char> {
        self.characters.get(position).copied()
    }

    pub(super) fn len(&self) -> usize {
        self.characters.len()
    }

    /// Python's `JSONDecoder().raw_decode(text, position)`.
    pub(super) fn raw_decode(&self, position: usize) -> Result<(Value, usize), JsonTextError> {
        self.value(position, 0)
            .map_err(|(message, position)| self.error(message, position))
    }

    fn error(&self, message: &'static str, position: usize) -> JsonTextError {
        let before: &[char] = &self.characters[..position.min(self.characters.len())];
        let last_break: Option<usize> = before.iter().rposition(|character| *character == '\n');
        JsonTextError {
            message,
            line: before
                .iter()
                .filter(|character| **character == '\n')
                .count()
                + 1,
            column: last_break.map_or(position + 1, |index| position - index),
            position,
        }
    }

    fn skip_whitespace(&self, mut position: usize) -> usize {
        while matches!(self.get(position), Some(' ' | '\t' | '\n' | '\r')) {
            position += 1;
        }
        position
    }

    fn literal(&self, position: usize, word: &str) -> bool {
        word.chars()
            .enumerate()
            .all(|(offset, character)| self.get(position + offset) == Some(character))
    }

    fn value(&self, position: usize, depth: usize) -> Decoded<Value> {
        if depth > MAX_DEPTH {
            return Err(("Nested too deeply", position));
        }
        match self.get(position) {
            Some('{') => self.object(position + 1, depth),
            Some('[') => self.array(position + 1, depth),
            Some('"') => self
                .string(position + 1)
                .map(|(text, end)| (Value::String(text), end)),
            Some('n') if self.literal(position, "null") => Ok((Value::Null, position + 4)),
            Some('t') if self.literal(position, "true") => Ok((Value::Bool(true), position + 4)),
            Some('f') if self.literal(position, "false") => Ok((Value::Bool(false), position + 5)),
            _ => self.number(position),
        }
    }

    fn digits(&self, mut position: usize) -> usize {
        while self
            .get(position)
            .is_some_and(|character| character.is_ascii_digit())
        {
            position += 1;
        }
        position
    }

    fn number(&self, start: usize) -> Decoded<Value> {
        let first: usize = start + usize::from(self.get(start) == Some('-'));
        let mut end: usize = match self.get(first) {
            Some('0') => first + 1,
            Some('1'..='9') => self.digits(first),
            _ => return Err((NOT_A_VALUE, start)),
        };
        let mut integer: bool = true;
        if self.get(end) == Some('.') {
            let fraction: usize = self.digits(end + 1);
            if fraction > end + 1 {
                end = fraction;
                integer = false;
            }
        }
        if matches!(self.get(end), Some('e' | 'E')) {
            let sign: usize = usize::from(matches!(self.get(end + 1), Some('+' | '-')));
            let exponent: usize = self.digits(end + 1 + sign);
            if exponent > end + 1 + sign {
                end = exponent;
                integer = false;
            }
        }
        let text: String = self.characters[start..end].iter().collect();
        let whole: Option<Number> = if integer {
            text.parse::<i64>()
                .map(Number::from)
                .or_else(|_| text.parse::<u64>().map(Number::from))
                .ok()
        } else {
            None
        };
        whole
            .or_else(|| text.parse::<f64>().ok().and_then(Number::from_f64))
            .map(|number| (Value::Number(number), end))
            .ok_or((NOT_A_VALUE, start))
    }

    fn array(&self, start: usize, depth: usize) -> Decoded<Value> {
        let mut items: Vec<Value> = Vec::new();
        let mut position: usize = self.skip_whitespace(start);
        if self.get(position) == Some(']') {
            return Ok((Value::Array(items), position + 1));
        }
        loop {
            let (item, end) = self.value(position, depth + 1)?;
            items.push(item);
            position = self.skip_whitespace(end);
            match self.get(position) {
                Some(']') => return Ok((Value::Array(items), position + 1)),
                Some(',') => {}
                _ => return Err(("Expecting ',' delimiter", position)),
            }
            let comma: usize = position;
            position = self.skip_whitespace(position + 1);
            if self.get(position) == Some(']') {
                return Err(("Illegal trailing comma before end of array", comma));
            }
        }
    }

    fn object(&self, start: usize, depth: usize) -> Decoded<Value> {
        let mut entries: Map<String, Value> = Map::new();
        let mut position: usize = self.skip_whitespace(start);
        if self.get(position) == Some('}') {
            return Ok((Value::Object(entries), position + 1));
        }
        loop {
            if self.get(position) != Some('"') {
                return Err((
                    "Expecting property name enclosed in double quotes",
                    position,
                ));
            }
            let (key, end) = self.string(position + 1)?;
            position = self.skip_whitespace(end);
            if self.get(position) != Some(':') {
                return Err(("Expecting ':' delimiter", position));
            }
            let (item, end) = self.value(self.skip_whitespace(position + 1), depth + 1)?;
            entries.insert(key, item);
            position = self.skip_whitespace(end);
            match self.get(position) {
                Some('}') => return Ok((Value::Object(entries), position + 1)),
                Some(',') => {}
                _ => return Err(("Expecting ',' delimiter", position)),
            }
            let comma: usize = position;
            position = self.skip_whitespace(position + 1);
            if self.get(position) == Some('}') {
                return Err(("Illegal trailing comma before end of object", comma));
            }
        }
    }

    /// The four hexadecimal digits at `position`. As in `CPython`, they need
    /// one more character after them.
    fn code_unit(&self, position: usize) -> Result<u32, (&'static str, usize)> {
        let failure: (&'static str, usize) = (BAD_UNICODE_ESCAPE, position - 1);
        if position + 4 >= self.len() {
            return Err(failure);
        }
        self.characters[position..position + 4]
            .iter()
            .try_fold(0, |unit: u32, character: &char| {
                character.to_digit(16).map(|digit| unit * 16 + digit)
            })
            .ok_or(failure)
    }

    /// The string whose opening quote is before `start`. A surrogate
    /// without its pair is refused: Rust text cannot hold one.
    fn string(&self, start: usize) -> Decoded<String> {
        let unterminated: (&'static str, usize) = ("Unterminated string starting at", start - 1);
        let mut text: String = String::new();
        let mut position: usize = start;
        loop {
            match self.get(position).ok_or(unterminated)? {
                '"' => return Ok((text, position + 1)),
                '\\' => {
                    let escape: char = self.get(position + 1).ok_or(unterminated)?;
                    let plain: char = match escape {
                        '"' | '\\' | '/' => escape,
                        'b' => '\x08',
                        'f' => '\x0c',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            let (character, end) = self.unicode_escape(position + 2)?;
                            text.push(character);
                            position = end;
                            continue;
                        }
                        _ => return Err(("Invalid \\escape", position)),
                    };
                    text.push(plain);
                    position += 2;
                }
                '\0'..='\x1f' => return Err(("Invalid control character at", position)),
                character => {
                    text.push(character);
                    position += 1;
                }
            }
        }
    }

    fn unicode_escape(&self, digits: usize) -> Decoded<char> {
        let unit: u32 = self.code_unit(digits)?;
        let mut end: usize = digits + 4;
        let mut code: u32 = unit;
        if (0xd800..0xdc00).contains(&unit)
            && self.get(end) == Some('\\')
            && self.get(end + 1) == Some('u')
        {
            let low: u32 = self.code_unit(end + 2)?;
            if (0xdc00..0xe000).contains(&low) {
                code = 0x1_0000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                end += 6;
            }
        }
        char::from_u32(code)
            .map(|character| (character, end))
            .ok_or((BAD_UNICODE_ESCAPE, digits - 1))
    }
}

/// Python's `json.loads(text)`.
pub(super) fn loads(text: &str) -> Result<Value, JsonTextError> {
    let source: JsonText = JsonText::new(text);
    if source.get(0) == Some('\u{feff}') {
        return Err(source.error("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let (value, end) = source.raw_decode(source.skip_whitespace(0))?;
    let end: usize = source.skip_whitespace(end);
    if end == source.len() {
        Ok(value)
    } else {
        Err(source.error("Extra data", end))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::loads;

    #[test]
    fn nesting_is_refused_before_the_stack_ends() {
        let deep: String = "[".repeat(200_000);
        let error = loads(&deep).expect_err("too deep");
        assert_eq!(
            error.to_string(),
            "Nested too deeply: line 1 column 130 (char 129)"
        );
    }

    #[test]
    fn a_surrogate_pair_is_one_character_and_half_of_it_is_refused() {
        let pair: Value = loads("\"\\ud83d\\ude00\"").expect("a pair");
        assert_eq!(pair, json!("\u{1f600}"));
        assert_eq!(
            loads("\"\\ud83d\"").expect_err("half a pair").to_string(),
            "Invalid \\uXXXX escape: line 1 column 3 (char 2)"
        );
    }

    #[test]
    fn a_number_json_does_not_have_is_not_a_value() {
        for text in ["NaN", "Infinity", "-Infinity", "1e999"] {
            assert_eq!(
                loads(text).expect_err("not JSON").to_string(),
                "Expecting value: line 1 column 1 (char 0)"
            );
        }
    }
}
