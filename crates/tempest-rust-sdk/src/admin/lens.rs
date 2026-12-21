//! Named list-view presets rendered as tabs: Python's
//! `tempest_fastapi_sdk.admin.Lens`.

use serde_json::Value as Json;

use crate::db::Filters;

/// A named, saved list-view preset (Nova-style lens): Python's `Lens`.
///
/// A lens bundles a set of filters and an optional ordering under a
/// label. On the list view lenses render as tabs; clicking one applies its
/// filters (joined by `AND` with the user's search and filters, which win
/// on the same key) and its ordering, unless the user clicked a column sort. A
/// "support triage" lens might pin `{"status": "open", "priority__gte": 3}`
/// sorted by oldest first, so an operator reaches the working set in one
/// click.
///
/// The filters follow the [`BaseRepository`](crate::db::BaseRepository)
/// conventions: a list is `IN`, `null` is `IS NULL`, and a
/// `<column>__<op>` key applies an operator. A key with an unknown column
/// or operator makes [`AdminModel::new`](super::AdminModel::new) fail.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::admin::AdminLens;
///
/// let triage = AdminLens::new("Support triage")
///     .with_filter("status", json!("open"))
///     .with_filter("priority__gte", json!(3))
///     .with_order_by("created_at")
///     .with_label("Triage");
/// assert_eq!(triage.slug(), "support-triage");
/// assert_eq!(triage.get_label(), "Triage");
/// ```
#[derive(Debug, Clone, Default)]
pub struct AdminLens {
    /// The lens identifier; its [`slug`](Self::slug) is the `?lens=` value.
    pub name: String,
    /// Column (or `<column>__<op>`) to the value the tab's rows must match.
    pub filters: Filters,
    /// Column to order by, `-column` for descending.
    pub order_by: Option<String>,
    /// Tab label; `None` is the name.
    pub label: Option<String>,
}

impl AdminLens {
    /// A lens named `name`, with no filter nor ordering.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// The same lens also matching `key` against `value`.
    #[must_use]
    pub fn with_filter(mut self, key: impl Into<String>, value: Json) -> Self {
        self.filters.insert(key.into(), value);
        self
    }

    /// The same lens ordered by `column` (`-column` for descending).
    #[must_use]
    pub fn with_order_by(mut self, column: impl Into<String>) -> Self {
        self.order_by = Some(column.into());
        self
    }

    /// The same lens under the tab label `label`.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The `?lens=` value: the name lowercased, every run of
    /// non-alphanumeric characters turned into one hyphen.
    #[must_use]
    pub fn slug(&self) -> String {
        let spaced: String = self
            .name
            .chars()
            .map(|character| {
                if character.is_alphanumeric() {
                    character
                } else {
                    ' '
                }
            })
            .collect();
        spaced
            .split_whitespace()
            .collect::<Vec<&str>>()
            .join("-")
            .to_lowercase()
    }

    /// The tab label: the label, else the name.
    #[must_use]
    pub fn get_label(&self) -> String {
        self.label
            .clone()
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| self.name.clone())
    }
}
