//! One meaning for "this path is exempt", shared by every middleware.

/// Decides whether a request path is exempt from a middleware.
///
/// A path is exempt when it **equals** one of `paths` or **starts with**
/// one of `prefixes`. Prefix matching is textual: `/api/sse` covers
/// `/api/sse/stream` and `/api/sse-legacy` alike. An exemption is a hole,
/// so equality stays equality: `/health` does not exempt `/health/deep`.
#[derive(Debug, Clone, Default)]
pub(crate) struct PathExemption {
    exact: Vec<String>,
    prefixes: Vec<String>,
}

impl PathExemption {
    /// An exemption from exact paths and prefixes.
    pub(crate) const fn new(paths: Vec<String>, prefixes: Vec<String>) -> Self {
        Self {
            exact: paths,
            prefixes,
        }
    }

    /// Whether `path` is exempt.
    pub(crate) fn matches(&self, path: &str) -> bool {
        self.exact.iter().any(|exact| exact == path)
            || self
                .prefixes
                .iter()
                .any(|prefix| path.starts_with(prefix.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::PathExemption;

    #[test]
    fn paths_by_equality_prefixes_by_prefix() {
        let exemption: PathExemption =
            PathExemption::new(vec!["/health".to_owned()], vec!["/api/sse".to_owned()]);
        assert!(exemption.matches("/health"));
        assert!(!exemption.matches("/health/deep"));
        assert!(exemption.matches("/api/sse/stream"));
        assert!(exemption.matches("/api/sse-legacy"));
        assert!(!exemption.matches("/api"));
        assert!(!PathExemption::default().matches("/"));
    }
}
