//! Where the alert recipients come from.

use std::collections::HashSet;
use std::sync::Arc;

use super::protocols::AlertRecipientsProvider;
use crate::core::BoxError;
use crate::python::strip;

/// Recipients fixed at boot, typically `ALERT_EMAILS`.
///
/// Each address is stripped of Python's white space; blank entries are
/// dropped and duplicates collapse, keeping the first spelling, so a
/// trailing comma in the `.env` costs nothing.
///
/// ```
/// use tempest_rust_sdk::alerts::{AlertRecipientsProvider, static_recipients};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let provider: AlertRecipientsProvider =
///     static_recipients(&[" ops@example.com ", "", "ops@example.com"]);
/// assert_eq!(provider().await.unwrap(), vec!["ops@example.com".to_owned()]);
/// # });
/// ```
#[must_use]
pub fn static_recipients<S: AsRef<str>>(emails: &[S]) -> AlertRecipientsProvider {
    let mut seen: HashSet<&str> = HashSet::new();
    let fixed: Arc<Vec<String>> = Arc::new(
        emails
            .iter()
            .map(|email| strip(email.as_ref()))
            .filter(|email| !email.is_empty() && seen.insert(email))
            .map(ToOwned::to_owned)
            .collect(),
    );
    Arc::new(move || {
        let fixed: Arc<Vec<String>> = Arc::clone(&fixed);
        Box::pin(async move { Ok::<Vec<String>, BoxError>(fixed.as_ref().clone()) })
    })
}
