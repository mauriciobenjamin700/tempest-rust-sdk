//! The typed client of the zap-api gateway: the port of
//! `tempest_fastapi_sdk.integrations.messaging.zap.client`.

use std::fmt;

use axum::body::Bytes;
use reqwest::Method;
use serde::de::DeserializeOwned;

use super::schemas::{
    AcceptedResponse, CheckNumberResponse, HistoryResponse, QrResponse, ReactionRequest,
    ReadRequest, RequestBody, SendAudioBase64Request, SendAudioRequest, SendDocumentBase64Request,
    SendDocumentRequest, SendImageBase64Request, SendImageRequest, SendTextRequest,
    SendVideoBase64Request, SendVideoRequest, SessionStartResponse, SessionStatusResponse,
    TypingRequest, UploadAudioForm, UploadDocumentForm, UploadImageForm, UploadVideoForm,
};
use crate::http_client::{
    FilePart, HttpClient, HttpClientError, HttpResponse, RequestBody as HttpBody, RequestOptions,
};
use crate::integrations::messaging::wire::describe;
use crate::python::{quote, repr_str};
use crate::schemas::ValidateError;

/// The server the gateway's OpenAPI document declares: the caller's own
/// origin. Point the [`HttpClient`] at the gateway instead.
pub const DEFAULT_BASE_URL: &str = "/";

/// The header that makes a retried send answer the original row.
const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";

/// Why a gateway call failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum ZapClientError {
    /// A path argument is empty, `"."` or `".."`, which would address another
    /// route: Python's `ValueError`, with the same message.
    InvalidPathSegment(String),
    /// The body breaks a constraint of the document, so nothing was sent:
    /// Python's `ValidationError`.
    InvalidBody(ValidateError),
    /// Transport or circuit breaker failure from [`HttpClient`].
    Http(HttpClientError),
    /// The gateway answered a status that is not `2xx`: Python's
    /// `httpx.HTTPStatusError`.
    Status(Box<HttpResponse>),
    /// The answer is not the documented body.
    Decode(serde_json::Error),
}

impl fmt::Display for ZapClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPathSegment(message) => formatter.write_str(message),
            Self::InvalidBody(error) => {
                write!(formatter, "invalid request body: {}", describe(error))
            }
            Self::Http(error) => error.fmt(formatter),
            Self::Status(response) => {
                write!(formatter, "HTTP {} from {}", response.status, response.url)
            }
            Self::Decode(error) => write!(formatter, "unexpected zap-api answer: {error}"),
        }
    }
}

impl std::error::Error for ZapClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// `value` percent-encoded into exactly one path segment.
///
/// A raw reserved character does not fail, it retargets the request:
/// `a#b` would address `a`, and `..` the parent route.
fn path_segment(value: &str) -> Result<String, ZapClientError> {
    if matches!(value, "" | "." | "..") {
        return Err(ZapClientError::InvalidPathSegment(format!(
            "invalid path segment: {}",
            repr_str(value)
        )));
    }
    Ok(quote(value, b""))
}

/// The idempotency header, when there is a key.
fn idempotency(key: Option<&str>) -> Vec<(String, String)> {
    key.map(|key| (IDEMPOTENCY_KEY_HEADER.to_owned(), key.to_owned()))
        .into_iter()
        .collect()
}

/// Every route of the zap-api `WhatsApp` gateway (version 1.0.0).
///
/// Build the transport with [`zap_http_client`](super::zap_http_client), which
/// sets the `x-api-key` header.
///
/// **A send is asynchronous.** It answers the outbox row that was enqueued,
/// not a delivery; the later statuses arrive on the webhook. A lost answer
/// leaves the caller unable to tell whether the message was enqueued, so pass
/// a fresh `idempotency_key` per message and reuse it when retrying **that**
/// message: the second call answers the original row with `deduped = true`.
/// Reusing an old key for a new message sends nothing.
///
/// # Errors
///
/// Every method fails with [`ZapClientError::Http`] on a transport failure,
/// [`ZapClientError::Status`] on any status that is not `2xx`, and
/// [`ZapClientError::Decode`] when the answer is not the documented body. One
/// that takes a request body also fails with [`ZapClientError::InvalidBody`],
/// and one that takes an identifier with
/// [`ZapClientError::InvalidPathSegment`], both before anything is sent.
#[derive(Debug, Clone)]
pub struct ZapClient {
    http: HttpClient,
}

impl ZapClient {
    /// A client over `http`, already pointed at the gateway.
    #[must_use]
    pub const fn new(http: HttpClient) -> Self {
        Self { http }
    }

    /// Issue a request and refuse any status but `2xx`.
    async fn call(
        &self,
        method: Method,
        path: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, ZapClientError> {
        let response: HttpResponse = self
            .http
            .request(method, path, options)
            .await
            .map_err(ZapClientError::Http)?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(ZapClientError::Status(Box::new(response)))
        }
    }

    /// Issue a request with no body and decode the answer.
    async fn fetch<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
    ) -> Result<T, ZapClientError> {
        self.call(method, path, RequestOptions::default())
            .await?
            .json()
            .map_err(ZapClientError::Decode)
    }

    /// `GET` a path answering bytes.
    async fn fetch_bytes(&self, path: &str) -> Result<Bytes, ZapClientError> {
        self.call(Method::GET, path, RequestOptions::default())
            .await
            .map(|response| response.content)
    }

    /// `POST` a checked JSON body.
    async fn post(
        &self,
        path: &str,
        body: &impl RequestBody,
        idempotency_key: Option<&str>,
    ) -> Result<HttpResponse, ZapClientError> {
        let options: RequestOptions = RequestOptions {
            body: Some(HttpBody::Json(
                body.wire_body().map_err(ZapClientError::InvalidBody)?,
            )),
            headers: idempotency(idempotency_key),
            ..RequestOptions::default()
        };
        self.call(Method::POST, path, options).await
    }

    /// `POST` a message to the outbox.
    async fn enqueue(
        &self,
        path: &str,
        body: &impl RequestBody,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.post(path, body, idempotency_key)
            .await?
            .json()
            .map_err(ZapClientError::Decode)
    }

    /// `POST` a file and its text parts to the outbox.
    async fn upload(
        &self,
        path: &str,
        data: Vec<(String, String)>,
        file: &Bytes,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        let options: RequestOptions = RequestOptions {
            body: Some(HttpBody::Multipart {
                data,
                files: vec![("file".to_owned(), FilePart::new("upload", file.clone()))],
            }),
            headers: idempotency(idempotency_key),
            ..RequestOptions::default()
        };
        self.call(Method::POST, path, options)
            .await?
            .json()
            .map_err(ZapClientError::Decode)
    }

    /// Liveness probe: succeeds while the process is up, even with `WhatsApp`
    /// disconnected. Gate traffic on [`ready`](Self::ready) instead.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn health(&self) -> Result<(), ZapClientError> {
        self.fetch_bytes("/health").await.map(|_| ())
    }

    /// Whether a number is registered on `WhatsApp`.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn check_number(&self, number: &str) -> Result<CheckNumberResponse, ZapClientError> {
        let path: String = format!("/message/check-number/{}", path_segment(number)?);
        self.fetch(Method::GET, &path).await
    }

    /// The stored conversation with a number, newest message first.
    ///
    /// `chat` is the phone digits or the JID the webhook delivers. `limit`
    /// goes to the query only when given.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn get_history(
        &self,
        chat: &str,
        limit: Option<u32>,
    ) -> Result<HistoryResponse, ZapClientError> {
        let path: String = format!("/message/history/{}", path_segment(chat)?);
        let options: RequestOptions = RequestOptions {
            params: limit.map(|limit| vec![("limit".to_owned(), limit.to_string())]),
            ..RequestOptions::default()
        };
        self.call(Method::GET, &path, options)
            .await?
            .json()
            .map_err(ZapClientError::Decode)
    }

    /// Enqueue an emoji reaction; an empty `emoji` removes one sent before.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn react(
        &self,
        body: &ReactionRequest,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/react", body, idempotency_key).await
    }

    /// Mark inbound messages as read (blue ticks), visible to the other side.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn mark_read(&self, body: &ReadRequest) -> Result<(), ZapClientError> {
        self.post("/message/read", body, None).await.map(|_| ())
    }

    /// Enqueue an audio file the gateway fetches by URL.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_audio(
        &self,
        body: &SendAudioRequest,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-audio", body, idempotency_key)
            .await
    }

    /// Enqueue an audio file sent as base64.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_audio_base64(
        &self,
        body: &SendAudioBase64Request,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-audio-base64", body, idempotency_key)
            .await
    }

    /// Enqueue a document the gateway fetches by URL.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_document(
        &self,
        body: &SendDocumentRequest,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-document", body, idempotency_key)
            .await
    }

    /// Enqueue a document sent as base64.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_document_base64(
        &self,
        body: &SendDocumentBase64Request,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-document-base64", body, idempotency_key)
            .await
    }

    /// Enqueue an image the gateway fetches by URL.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_image(
        &self,
        body: &SendImageRequest,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-image", body, idempotency_key)
            .await
    }

    /// Enqueue an image sent as base64.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_image_base64(
        &self,
        body: &SendImageBase64Request,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-image-base64", body, idempotency_key)
            .await
    }

    /// Enqueue a text message.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_text(
        &self,
        body: &SendTextRequest,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-text", body, idempotency_key)
            .await
    }

    /// Enqueue a video the gateway fetches by URL.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_video(
        &self,
        body: &SendVideoRequest,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-video", body, idempotency_key)
            .await
    }

    /// Enqueue a video sent as base64.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn send_video_base64(
        &self,
        body: &SendVideoBase64Request,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.enqueue("/message/send-video-base64", body, idempotency_key)
            .await
    }

    /// Show a typing or recording indicator, or clear it. `WhatsApp` expires
    /// it on its own.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn set_typing(&self, body: &TypingRequest) -> Result<(), ZapClientError> {
        self.post("/message/typing", body, None).await.map(|_| ())
    }

    /// Upload an audio file and enqueue it: the route for a file only the caller has.
    /// The gateway cuts it off past its `MEDIA_MAX_BYTES` (16 MB by default).
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn upload_audio(
        &self,
        form: &UploadAudioForm,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.upload(
            "/message/upload-audio",
            form.text_parts(),
            &form.file,
            idempotency_key,
        )
        .await
    }

    /// Upload a document and enqueue it: the route for a file only the caller has.
    /// The gateway cuts it off past its `MEDIA_MAX_BYTES` (16 MB by default).
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn upload_document(
        &self,
        form: &UploadDocumentForm,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.upload(
            "/message/upload-document",
            form.text_parts(),
            &form.file,
            idempotency_key,
        )
        .await
    }

    /// Upload an image and enqueue it: the route for a file only the caller has.
    /// The gateway cuts it off past its `MEDIA_MAX_BYTES` (16 MB by default).
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn upload_image(
        &self,
        form: &UploadImageForm,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.upload(
            "/message/upload-image",
            form.text_parts(),
            &form.file,
            idempotency_key,
        )
        .await
    }

    /// Upload a video and enqueue it: the route for a file only the caller has.
    /// The gateway cuts it off past its `MEDIA_MAX_BYTES` (16 MB by default).
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn upload_video(
        &self,
        form: &UploadVideoForm,
        idempotency_key: Option<&str>,
    ) -> Result<AcceptedResponse, ZapClientError> {
        self.upload(
            "/message/upload-video",
            form.text_parts(),
            &form.file,
            idempotency_key,
        )
        .await
    }

    /// The media bytes of a stored message, by the `messageId` of the webhook.
    ///
    /// The gateway downloads media while the message is in memory and
    /// `WhatsApp` never serves it again: a failed or oversized download is a
    /// `404` here.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn get_message_media(&self, message_id: &str) -> Result<Bytes, ZapClientError> {
        let path: String = format!("/message/{}/media", path_segment(message_id)?);
        self.fetch_bytes(&path).await
    }

    /// The gateway's Prometheus metrics, in the text exposition format.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn metrics(&self) -> Result<Bytes, ZapClientError> {
        self.fetch_bytes("/metrics").await
    }

    /// Readiness probe: a `503` until the `WhatsApp` session is connected.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn ready(&self) -> Result<(), ZapClientError> {
        self.fetch_bytes("/ready").await.map(|_| ())
    }

    /// Log out for good: pairing again takes a new QR scan.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn disconnect_session(&self) -> Result<SessionStatusResponse, ZapClientError> {
        self.fetch(Method::DELETE, "/session/disconnect").await
    }

    /// The authenticated URL of the current pairing QR.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn get_session_qr(&self) -> Result<QrResponse, ZapClientError> {
        self.fetch(Method::GET, "/session/qr").await
    }

    /// The pairing QR as a PNG.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn get_session_qr_image(&self) -> Result<Bytes, ZapClientError> {
        self.fetch_bytes("/session/qr/image").await
    }

    /// Start the `WhatsApp` connection. While connected it answers the
    /// current status.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn start_session(&self) -> Result<SessionStartResponse, ZapClientError> {
        self.fetch(Method::POST, "/session/start").await
    }

    /// The current state of the session.
    ///
    /// # Errors
    ///
    /// See [`ZapClient`].
    pub async fn get_session_status(&self) -> Result<SessionStatusResponse, ZapClientError> {
        self.fetch(Method::GET, "/session/status").await
    }
}
