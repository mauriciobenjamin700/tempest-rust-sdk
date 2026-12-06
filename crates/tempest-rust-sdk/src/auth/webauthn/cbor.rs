//! The CBOR subset of `fido2.cbor`, byte for byte.
//!
//! Decoding accepts what `fido2` accepts and nothing else: integers, byte
//! and text strings, arrays, maps and major type 7 read as `ai == 21`
//! (`true`; every other simple value or float is `false` and its payload is
//! not consumed). A short byte string is truncated, as a Python slice is.
//! Encoding is `fido2`'s canonical form: map keys sorted by major type,
//! then encoded length, then bytes. Re-encoding what was decoded is how
//! `fido2` builds the `AttestedCredentialData` it stores, so the stored row
//! depends on both halves.

/// A decoded CBOR item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cbor {
    /// Major types 0 and 1.
    Int(i128),
    /// Major type 2.
    Bytes(Vec<u8>),
    /// Major type 3.
    Text(String),
    /// Major type 4.
    Array(Vec<Cbor>),
    /// Major type 5, in insertion order; a repeated key keeps its first
    /// position and its last value, as a Python `dict`.
    Map(Vec<(Cbor, Cbor)>),
    /// Major type 7.
    Bool(bool),
}

/// Why a CBOR item does not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CborError;

impl Cbor {
    /// The value under integer key `key` of a map: Python's `cose.get(key)`.
    pub(crate) fn get(&self, key: i128) -> Option<&Cbor> {
        let Self::Map(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(candidate, _)| *candidate == Self::Int(key))
            .map(|(_, value)| value)
    }

    /// The value under text key `key` of a map: Python's `data[key]`.
    pub(crate) fn get_text(&self, key: &str) -> Option<&Cbor> {
        let Self::Map(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(candidate, _)| matches!(candidate, Self::Text(text) if text == key))
            .map(|(_, value)| value)
    }
}

fn length(additional: u8, data: &[u8]) -> Result<(u64, &[u8]), CborError> {
    let width: usize = match additional {
        0..=23 => return Ok((u64::from(additional), data)),
        24 => 1,
        25 => 2,
        26 => 4,
        27 => 8,
        _ => return Err(CborError),
    };
    let head: &[u8] = data.get(..width).ok_or(CborError)?;
    let value: u64 = head
        .iter()
        .fold(0, |acc, byte| (acc << 8) | u64::from(*byte));
    Ok((value, &data[width..]))
}

fn take(len: u64, data: &[u8]) -> (&[u8], &[u8]) {
    let len: usize = usize::try_from(len).unwrap_or(usize::MAX).min(data.len());
    data.split_at(len)
}

fn hashable(key: &Cbor) -> bool {
    !matches!(key, Cbor::Array(_) | Cbor::Map(_))
}

/// Decode one item from the start of `data`; the rest comes back too.
/// Python's `cbor.decode_from`.
pub(crate) fn decode_from(data: &[u8]) -> Result<(Cbor, &[u8]), CborError> {
    let (&first, data) = data.split_first().ok_or(CborError)?;
    let additional: u8 = first & 0b1_1111;
    match first >> 5 {
        0 => {
            let (value, rest) = length(additional, data)?;
            Ok((Cbor::Int(i128::from(value)), rest))
        }
        1 => {
            let (value, rest) = length(additional, data)?;
            Ok((Cbor::Int(-1 - i128::from(value)), rest))
        }
        2 => {
            let (len, data) = length(additional, data)?;
            let (bytes, rest) = take(len, data);
            Ok((Cbor::Bytes(bytes.to_vec()), rest))
        }
        3 => {
            let (len, data) = length(additional, data)?;
            let (bytes, rest) = take(len, data);
            let text: String = String::from_utf8(bytes.to_vec()).map_err(|_| CborError)?;
            Ok((Cbor::Text(text), rest))
        }
        4 => {
            let (len, mut data) = length(additional, data)?;
            let mut values: Vec<Cbor> = Vec::new();
            for _ in 0..len {
                let (value, rest) = decode_from(data)?;
                values.push(value);
                data = rest;
            }
            Ok((Cbor::Array(values), data))
        }
        5 => {
            let (len, mut data) = length(additional, data)?;
            let mut entries: Vec<(Cbor, Cbor)> = Vec::new();
            for _ in 0..len {
                let (key, rest) = decode_from(data)?;
                let (value, rest) = decode_from(rest)?;
                if !hashable(&key) {
                    return Err(CborError);
                }
                match entries.iter_mut().find(|(known, _)| *known == key) {
                    Some(entry) => entry.1 = value,
                    None => entries.push((key, value)),
                }
                data = rest;
            }
            Ok((Cbor::Map(entries), data))
        }
        7 => Ok((Cbor::Bool(additional == 21), data)),
        _ => Err(CborError),
    }
}

/// Decode `data`, refusing anything after the item: Python's `cbor.decode`.
pub(crate) fn decode(data: &[u8]) -> Result<Cbor, CborError> {
    match decode_from(data)? {
        (value, []) => Ok(value),
        _ => Err(CborError),
    }
}

fn head(major: u8, value: u64, out: &mut Vec<u8>) {
    let major: u8 = major << 5;
    match value {
        0..=23 => out.push(major | u8::try_from(value).unwrap_or(0)),
        24..=0xFF => {
            out.push(major | 0x18);
            out.extend_from_slice(&value.to_be_bytes()[7..]);
        }
        0x100..=0xFFFF => {
            out.push(major | 0x19);
            out.extend_from_slice(&value.to_be_bytes()[6..]);
        }
        0x1_0000..=0xFFFF_FFFF => {
            out.push(major | 0x1a);
            out.extend_from_slice(&value.to_be_bytes()[4..]);
        }
        _ => {
            out.push(major | 0x1b);
            out.extend_from_slice(&value.to_be_bytes());
        }
    }
}

fn encode_into(value: &Cbor, out: &mut Vec<u8>) {
    match value {
        Cbor::Int(int) => {
            let (major, magnitude): (u8, i128) = if *int < 0 { (1, -1 - *int) } else { (0, *int) };
            head(major, u64::try_from(magnitude).unwrap_or(u64::MAX), out);
        }
        Cbor::Bool(flag) => out.push(if *flag { 0xf5 } else { 0xf4 }),
        Cbor::Text(text) => {
            head(3, text.len() as u64, out);
            out.extend_from_slice(text.as_bytes());
        }
        Cbor::Bytes(bytes) => {
            head(2, bytes.len() as u64, out);
            out.extend_from_slice(bytes);
        }
        Cbor::Array(values) => {
            head(4, values.len() as u64, out);
            for item in values {
                encode_into(item, out);
            }
        }
        Cbor::Map(entries) => {
            let mut encoded: Vec<(Vec<u8>, Vec<u8>)> = entries
                .iter()
                .map(|(key, item)| (encode(key), encode(item)))
                .collect();
            encoded.sort_by(|(left, _), (right, _)| {
                (left.first(), left.len(), left).cmp(&(right.first(), right.len(), right))
            });
            head(5, encoded.len() as u64, out);
            for (key, item) in encoded {
                out.extend_from_slice(&key);
                out.extend_from_slice(&item);
            }
        }
    }
}

/// Encode `value` in `fido2`'s canonical form: Python's `cbor.encode`.
pub(crate) fn encode(value: &Cbor) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    encode_into(value, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::{Cbor, decode, decode_from, encode};

    #[test]
    fn a_cose_key_round_trips_in_canonical_order() {
        let key: Cbor = Cbor::Map(vec![
            (Cbor::Int(-2), Cbor::Bytes(vec![1; 32])),
            (Cbor::Int(3), Cbor::Int(-7)),
            (Cbor::Int(1), Cbor::Int(2)),
            (Cbor::Int(-1), Cbor::Int(1)),
        ]);
        let encoded: Vec<u8> = encode(&key);
        assert_eq!(
            &encoded[..9],
            &[0xa4, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58]
        );
        assert_eq!(
            decode(&encoded).expect("decodes").get(3),
            Some(&Cbor::Int(-7))
        );
    }

    #[test]
    fn major_type_seven_is_true_only_for_twenty_one() {
        assert_eq!(decode(&[0xf5]), Ok(Cbor::Bool(true)));
        assert_eq!(decode(&[0xf6]), Ok(Cbor::Bool(false)));
        assert_eq!(
            decode_from(&[0xf9, 0x3c, 0x00]).map(|(_, rest)| rest.len()),
            Ok(2)
        );
    }

    #[test]
    fn a_short_byte_string_is_truncated_and_a_tag_refused() {
        assert_eq!(decode(&[0x43, 0x01]), Ok(Cbor::Bytes(vec![1])));
        assert!(decode(&[0xc1, 0x00]).is_err());
        assert!(decode(&[0x01, 0x02]).is_err());
        assert!(decode(&[0xa1, 0x80, 0x01]).is_err());
    }
}
