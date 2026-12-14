//! The refusals of the routes, written as FastAPI writes them.

use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, LOCATION};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value as Json, json};

use crate::exceptions::AppError;

/// A refusal as FastAPI writes it: `HTTPException`, a `422`, or a `500`.
#[derive(Debug)]
pub(crate) enum AdminError {
    Http {
        status: StatusCode,
        detail: String,
        location: Option<String>,
    },
    Validation(Vec<Json>),
    Internal,
}

impl AdminError {
    pub(crate) fn http(status: StatusCode, detail: &str) -> Self {
        Self::Http {
            status,
            detail: detail.to_owned(),
            location: None,
        }
    }

    pub(crate) fn see_other(detail: &str, location: String) -> Self {
        Self::Http {
            status: StatusCode::SEE_OTHER,
            detail: detail.to_owned(),
            location: Some(location),
        }
    }

    pub(crate) fn missing(location: &str, name: &str) -> Json {
        json!({"type": "missing", "loc": [location, name], "msg": "Field required", "input": null})
    }
}

impl From<AppError> for AdminError {
    fn from(error: AppError) -> Self {
        tracing::error!(status = error.status_code, message = %error.message, "admin route failed");
        Self::Internal
    }
}

fn json_response(status: StatusCode, body: &Json) -> Response {
    let mut response: Response =
        Response::new(Body::from(crate::python::dumps_compact(body, false)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        match self {
            Self::Http {
                status,
                detail,
                location,
            } => {
                let mut response: Response = json_response(status, &json!({"detail": detail}));
                if let Some(target) =
                    location.and_then(|target| HeaderValue::from_str(&target).ok())
                {
                    response.headers_mut().insert(LOCATION, target);
                }
                response
            }
            Self::Validation(items) => {
                json_response(StatusCode::UNPROCESSABLE_ENTITY, &json!({"detail": items}))
            }
            Self::Internal => {
                let mut response: Response = Response::new(Body::from("Internal Server Error"));
                *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                response.headers_mut().insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                );
                response
            }
        }
    }
}

pub(crate) type AdminResult = Result<Response, AdminError>;
