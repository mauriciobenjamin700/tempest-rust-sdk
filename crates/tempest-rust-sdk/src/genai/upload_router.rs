//! `POST {prefix}/transcribe`: the one route of
//! [`make_genai_router`](super::make_genai_router) that reads a form.

use std::sync::Arc;

use axum::extract::multipart::{Field, Multipart, MultipartError};
use axum::extract::{DefaultBodyLimit, FromRequest, RawQuery, Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, post};
use axum::{Json, body::Bytes};
use serde_json::{Map, Value, json};

use super::router::{Serving, check_at_most};
use super::{GenAiRequestLimits, SpeechTranscriber, TranscribeOptions, Transcription};
use crate::api::extract::reject;
use crate::exceptions::{AppError, Details, UploadTooLargeException};
use crate::schemas::input::query_pairs;
use crate::schemas::{Loc, ValidateError, ValidationErrorItem};

/// What the form may weigh besides the recording and the prompt: the
/// boundaries, the headers of the parts and the fields nobody reads.
const FORM_OVERHEAD_BYTES: usize = 64 * 1024;

/// Most bytes of a character in UTF-8.
const MAX_CHAR_BYTES: usize = 4;

/// The value of `file`.
enum Posted {
    /// A file: its name and its bytes.
    Audio(String, Bytes),
    /// A text field, which is refused.
    Text(String),
}

/// What the route reads of the form. The last value of a name wins.
#[derive(Default)]
struct Form {
    file: Option<Posted>,
    prompt: Option<String>,
}

/// The `422` of a `file` that is missing or is not a file.
fn bad_file(posted: Option<String>) -> Response {
    let mut item: ValidationErrorItem = ValidationErrorItem {
        error_type: "missing".to_owned(),
        loc: vec![Loc::from("body"), Loc::from("file")],
        msg: "Field required".to_owned(),
        input: Value::Null,
        ctx: None,
    };
    if let Some(text) = posted {
        "value_error".clone_into(&mut item.error_type);
        "Value error, Expected UploadFile, received: <class 'str'>".clone_into(&mut item.msg);
        item.input = Value::from(text);
        item.ctx = Some(Map::from_iter([("error".to_owned(), json!({}))]));
    }
    reject(ValidateError::Fields(vec![item]))
}

/// The `400` of a form that cannot be read.
fn bad_form(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": message}))).into_response()
}

fn too_large(limits: &GenAiRequestLimits) -> Response {
    let max_bytes: usize = limits.max_upload_bytes.get();
    let error: AppError = UploadTooLargeException {
        message: Some(format!("audio is larger than {max_bytes} bytes")),
        details: Details::from_iter([("max_bytes".to_owned(), Value::from(max_bytes))]),
        ..UploadTooLargeException::default()
    }
    .into();
    error.into_response()
}

/// The answer to a body that broke, or that is over the ceiling of the
/// whole form.
fn broken(error: &MultipartError, limits: &GenAiRequestLimits) -> Response {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        too_large(limits)
    } else {
        bad_form("Invalid multipart data.")
    }
}

/// The bytes of `field`, or `None` as soon as they pass `most`.
async fn read_capped(
    field: &mut Field<'_>,
    most: usize,
) -> Result<Option<Vec<u8>>, MultipartError> {
    let mut data: Vec<u8> = Vec::new();
    while let Some(chunk) = field.chunk().await? {
        if chunk.len() > most - data.len() {
            return Ok(None);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Some(data))
}

/// Read the form, stopping at the first part over its ceiling.
async fn read_form(request: Request, limits: &GenAiRequestLimits) -> Result<Form, Response> {
    let mut form: Form = Form::default();
    if !is_multipart(request.headers()) {
        return Ok(form);
    }
    let mut parts: Multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| bad_form("Missing boundary in multipart."))?;
    let max_prompt: usize = limits.max_prompt_chars.get();
    let failed = |error: MultipartError| broken(&error, limits);
    while let Some(mut part) = parts.next_field().await.map_err(failed)? {
        match (part.name(), part.file_name().map(str::to_owned)) {
            (Some("file"), Some(filename)) => {
                let audio: Vec<u8> = read_capped(&mut part, limits.max_upload_bytes.get())
                    .await
                    .map_err(failed)?
                    .ok_or_else(|| too_large(limits))?;
                form.file = Some(Posted::Audio(filename, Bytes::from(audio)));
            }
            (Some("file"), None) => {
                let text: Vec<u8> = read_capped(&mut part, FORM_OVERHEAD_BYTES)
                    .await
                    .map_err(failed)?
                    .unwrap_or_default();
                form.file = Some(Posted::Text(String::from_utf8_lossy(&text).into_owned()));
            }
            (Some("prompt"), None) => {
                let most: usize = max_prompt.saturating_mul(MAX_CHAR_BYTES);
                let prompt: String = match read_capped(&mut part, most).await.map_err(failed)? {
                    Some(text) => String::from_utf8_lossy(&text).into_owned(),
                    None => return Err(prompt_too_long(limits)),
                };
                form.prompt = Some(prompt).filter(|prompt| !prompt.is_empty());
            }
            _ => {}
        }
    }
    Ok(form)
}

fn prompt_too_long(limits: &GenAiRequestLimits) -> Response {
    match check_at_most("prompt", usize::MAX, limits.max_prompt_chars) {
        Err(error) => error.into_response(),
        Ok(()) => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}

fn is_multipart(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("multipart/form-data"))
}

/// `POST {prefix}/transcribe`.
async fn transcribe(
    State(serving): State<Serving<dyn SpeechTranscriber>>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Result<Json<Transcription>, Response> {
    let form: Form = read_form(request, &serving.limits).await?;
    let (filename, audio): (String, Bytes) = match form.file {
        Some(Posted::Audio(filename, audio)) => (filename, audio),
        Some(Posted::Text(text)) => return Err(bad_file(Some(text))),
        None => return Err(bad_file(None)),
    };
    if let Some(prompt) = &form.prompt {
        serving
            .limits
            .check_text("prompt", prompt)
            .map_err(AppError::into_response)?;
    }
    let language: Option<String> = query_pairs(query.as_deref().unwrap_or_default())
        .into_iter()
        .rev()
        .find_map(|(name, value)| (name == "language").then_some(value));
    let options: TranscribeOptions = TranscribeOptions {
        language,
        prompt: form.prompt,
        temperature: None,
        filename: Some(filename).filter(|name| !name.is_empty()),
    };
    serving
        .backend
        .transcribe(audio, options)
        .await
        .map(Json)
        .map_err(IntoResponse::into_response)
}

/// The route, with a ceiling for the whole body in place of axum's 2 MB.
pub(super) fn transcribe_route(
    backend: Arc<dyn SpeechTranscriber>,
    limits: GenAiRequestLimits,
) -> MethodRouter {
    let prompt_bytes: usize = limits.max_prompt_chars.get().saturating_mul(MAX_CHAR_BYTES);
    let most: usize = limits
        .max_upload_bytes
        .get()
        .saturating_add(prompt_bytes)
        .saturating_add(FORM_OVERHEAD_BYTES);
    post(transcribe)
        .layer(DefaultBodyLimit::max(most))
        .with_state(Serving { backend, limits })
}
