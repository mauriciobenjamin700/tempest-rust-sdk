//! What the speech backends share over HTTP: the size of an upload, the
//! refusals, the reading of a transcript and the audio in pieces.

use axum::body::Bytes;
use serde_json::{Map, Value};

use super::{
    GenAiError, GenAiFuture, PcmAligner, StreamSource, Transcription, TranscriptionSegment,
};
use crate::core::BoxFuture;
use crate::exceptions::{Details, FileTooLargeException, ValidationException};
use crate::http_client::{ByteStream, FilePart, HttpClientError, RequestBody};
use crate::python::{is_truthy, parse_float, str_value, strip};

/// The largest audio sent when the caller does not say: 25 MiB, what the
/// `OpenAI` API takes.
pub(super) const DEFAULT_MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;

/// The file name when the caller gives none.
const DEFAULT_FILENAME: &str = "audio";

/// A `422` with its `details`.
pub(super) fn refused(message: impl Into<String>, details: Details) -> GenAiError {
    GenAiError::Refused(Box::new(
        ValidationException {
            message: Some(message.into()),
            details,
            ..ValidationException::default()
        }
        .into(),
    ))
}

/// A `413` with its `details`.
pub(super) fn too_large(message: impl Into<String>, details: Details) -> GenAiError {
    GenAiError::Refused(Box::new(
        FileTooLargeException {
            message: Some(message.into()),
            details,
            ..FileTooLargeException::default()
        }
        .into(),
    ))
}

/// Refuse `audio` over `max_bytes`, before it is sent.
pub(super) fn check_size(audio: &Bytes, max_bytes: usize) -> Result<(), GenAiError> {
    if audio.len() <= max_bytes {
        return Ok(());
    }
    Err(too_large(
        format!("audio is larger than {max_bytes} bytes"),
        Details::from_iter([("max_bytes".to_owned(), Value::from(max_bytes))]),
    ))
}

/// The last part of `filename`: a path of the caller's machine is not for
/// the server to see.
fn base_name(filename: Option<&str>) -> &str {
    filename
        .and_then(|name| name.rsplit(['/', '\\']).next())
        .filter(|name| !matches!(*name, "" | "." | ".."))
        .unwrap_or(DEFAULT_FILENAME)
}

/// The form of a transcription: `fields`, then the file.
pub(super) fn transcription_form(
    fields: Vec<(String, String)>,
    filename: Option<&str>,
    audio: Bytes,
) -> RequestBody {
    RequestBody::Multipart {
        data: fields,
        files: vec![("file".to_owned(), FilePart::new(base_name(filename), audio))],
    }
}

/// Python's `float(value or 0.0)`; what is not a number is `0`.
pub(super) fn seconds(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or_default(),
        Some(Value::String(text)) => parse_float(text).unwrap_or_default(),
        _ => 0.0,
    }
}

/// Python's `str(value or "").strip()`.
pub(super) fn stripped(value: Option<&Value>) -> String {
    value
        .filter(|value| is_truthy(value))
        .map(|value| strip(&str_value(value)).to_owned())
        .unwrap_or_default()
}

/// The objects in the list `name` of `body`.
pub(super) fn objects<'a>(
    body: &'a Map<String, Value>,
    name: &str,
) -> impl Iterator<Item = &'a Map<String, Value>> {
    body.get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// The text, the duration and the spans of a `verbose_json` body.
pub(super) fn read_transcription(body: &Map<String, Value>) -> Transcription {
    Transcription {
        text: stripped(body.get("text")),
        duration: seconds(body.get("duration")),
        segments: objects(body, "segments")
            .map(|segment| TranscriptionSegment {
                start: seconds(segment.get("start")),
                end: seconds(segment.get("end")),
                text: stripped(segment.get("text")),
            })
            .collect(),
        ..Transcription::default()
    }
}

/// How a backend reads what the transport reports.
type Translate = Box<dyn Fn(HttpClientError) -> GenAiError + Send + Sync>;

/// Where an [`AudioStream`] is.
enum State {
    /// The request; it goes out when this is first awaited.
    Opening(BoxFuture<'static, Result<ByteStream, HttpClientError>>),
    /// Reading the audio. Dropping it closes the connection.
    Reading(Box<ByteStream>),
    /// Nothing is left.
    Ended,
}

/// The audio as the server flushes it. A connection that breaks before the
/// end is an error, and so is one that ends in the middle of a sample.
pub(super) struct AudioStream {
    state: State,
    aligner: Option<PcmAligner>,
    translate: Translate,
}

impl AudioStream {
    /// The audio `request` answers, cut in whole samples when `aligned`.
    pub(super) fn new(
        request: impl Future<Output = Result<ByteStream, HttpClientError>> + Send + 'static,
        aligned: bool,
        translate: impl Fn(HttpClientError) -> GenAiError + Send + Sync + 'static,
    ) -> Self {
        Self {
            state: State::Opening(Box::pin(request)),
            aligner: aligned.then(PcmAligner::default),
            translate: Box::new(translate),
        }
    }

    /// The end of the audio, unless half a sample is waiting.
    fn finish(&mut self) -> Result<Option<Bytes>, GenAiError> {
        self.state = State::Ended;
        match self.aligner.take().and_then(|aligner| aligner.pending()) {
            None => Ok(None),
            Some(_) => Err(GenAiError::Failed(
                "the audio ended in the middle of a sample".into(),
            )),
        }
    }
}

impl StreamSource<Bytes> for AudioStream {
    fn next(&mut self) -> GenAiFuture<'_, Option<Bytes>> {
        Box::pin(async move {
            loop {
                match &mut self.state {
                    State::Opening(request) => {
                        let audio: ByteStream = request.await.map_err(&self.translate)?;
                        self.state = State::Reading(Box::new(audio));
                    }
                    State::Reading(audio) => {
                        let Some(chunk) = audio.next_chunk().await else {
                            return self.finish();
                        };
                        let chunk: Bytes = chunk.map_err(&self.translate)?;
                        let piece: Bytes = match &mut self.aligner {
                            Some(aligner) => aligner.feed(&chunk),
                            None => chunk,
                        };
                        if !piece.is_empty() {
                            return Ok(Some(piece));
                        }
                    }
                    State::Ended => return Ok(None),
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::base_name;

    #[test]
    fn only_the_last_part_of_a_path_is_sent() {
        for (given, sent) in [
            (None, "audio"),
            (Some(""), "audio"),
            (Some("/srv/clips/"), "audio"),
            (Some("a/.."), "audio"),
            (Some("/home/ana/clip.wav"), "clip.wav"),
            (Some(r"C:\ana\clip.wav"), "clip.wav"),
        ] {
            assert_eq!(base_name(given), sent, "{given:?}");
        }
    }
}
