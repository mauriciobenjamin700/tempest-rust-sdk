//! What the speech backends share and that needs no HTTP: the languages and
//! the cutting of a PCM stream.

use std::fmt;

use axum::body::Bytes;

/// Bytes of a 16-bit sample.
const PCM_SAMPLE_WIDTH: usize = 2;

/// A language the audio backends know by name.
///
/// [`whisper_language`](Self::whisper_language) is the code that goes in the
/// `language` of [`TranscribeOptions`](super::TranscribeOptions) and
/// [`SynthesizeOptions`](super::SynthesizeOptions). Any other language goes
/// there as its own code.
///
/// ```
/// use tempest_rust_sdk::genai::{LanguageEnum, TranscribeOptions};
///
/// let options: TranscribeOptions = TranscribeOptions {
///     language: Some(LanguageEnum::PtBr.whisper_language().to_owned()),
///     ..TranscribeOptions::default()
/// };
/// assert_eq!(options.language.as_deref(), Some("pt"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageEnum {
    /// `pt-BR`: Brazilian Portuguese.
    PtBr,
    /// `en-US`: US English.
    EnUs,
}

impl LanguageEnum {
    /// Every member, in declaration order.
    pub const MEMBERS: &'static [Self] = &[Self::PtBr, Self::EnUs];

    /// The member's value: `pt-BR`.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::PtBr => "pt-BR",
            Self::EnUs => "en-US",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .iter()
            .copied()
            .find(|member| member.value() == value)
    }

    /// The code the speech APIs take, ISO 639-1: Python's
    /// `whisper_language`.
    #[must_use]
    pub const fn whisper_language(self) -> &'static str {
        match self {
            Self::PtBr => "pt",
            Self::EnUs => "en",
        }
    }
}

impl fmt::Display for LanguageEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// Cuts a stream of bytes again so that every piece holds whole 16-bit
/// samples: Python's `PCMAligner`.
///
/// The network may split a sample between two reads. The odd byte waits for
/// the next piece.
///
/// ```
/// use tempest_rust_sdk::genai::PcmAligner;
///
/// let mut aligner: PcmAligner = PcmAligner::default();
/// assert_eq!(aligner.feed(b"\x01\x02\x03").as_ref(), b"\x01\x02");
/// assert_eq!(aligner.pending(), Some(3));
/// assert_eq!(aligner.feed(b"\x04").as_ref(), b"\x03\x04");
/// assert_eq!(aligner.pending(), None);
/// ```
#[derive(Clone, Default)]
pub struct PcmAligner {
    pending: Option<u8>,
}

impl fmt::Debug for PcmAligner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PcmAligner")
            .field("pending", &self.pending.is_some())
            .finish()
    }
}

impl PcmAligner {
    /// The whole samples there are after `chunk`, possibly none.
    #[must_use]
    pub fn feed(&mut self, chunk: &[u8]) -> Bytes {
        let mut data: Vec<u8> = Vec::with_capacity(chunk.len() + 1);
        data.extend(self.pending.take());
        data.extend_from_slice(chunk);
        if !data.len().is_multiple_of(PCM_SAMPLE_WIDTH) {
            self.pending = data.pop();
        }
        Bytes::from(data)
    }

    /// The byte held back. At the end of the stream it is a sample that was
    /// cut.
    #[must_use]
    pub const fn pending(&self) -> Option<u8> {
        self.pending
    }
}
