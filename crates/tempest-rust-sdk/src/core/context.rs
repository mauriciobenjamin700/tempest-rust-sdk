//! The request id bound to the running request.

use std::future::Future;

tokio::task_local! {
    static REQUEST_ID: String;
}

/// The request id bound to the running request, if any.
///
/// Set by [`RequestIdMiddleware`](crate::api::RequestIdMiddleware) for the
/// whole handling of a request, and read by [`JsonFormatter`](super::JsonFormatter)
/// so every log line written below it carries the id.
///
/// The id lives in a tokio task-local, so a task spawned with
/// `tokio::spawn` does not inherit it: wrap the spawned future in
/// [`with_request_id`] to carry it over.
#[must_use]
pub fn get_request_id() -> Option<String> {
    REQUEST_ID.try_with(Clone::clone).ok()
}

/// Run `future` with `request_id` bound, the counterpart of Python's
/// `set_request_id` / `clear_request_id` pair.
///
/// A context variable can be set and reset; a task-local can only be
/// scoped, so the binding ends when `future` completes, which is what the
/// Python pair is used for.
///
/// ```
/// use tempest_rust_sdk::core::{get_request_id, with_request_id};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let seen: Option<String> = with_request_id("req-42".to_owned(), async { get_request_id() }).await;
/// assert_eq!(seen.as_deref(), Some("req-42"));
/// assert_eq!(get_request_id(), None);
/// # });
/// ```
pub fn with_request_id<F: Future>(
    request_id: String,
    future: F,
) -> impl Future<Output = F::Output> {
    REQUEST_ID.scope(request_id, future)
}
