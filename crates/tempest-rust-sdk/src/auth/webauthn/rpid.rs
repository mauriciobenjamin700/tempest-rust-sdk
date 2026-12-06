//! Which origins may complete a ceremony: the port of `fido2.rpid` and of
//! the predicate `WebAuthnService._build_origin_verifier` installs.
//!
//! With `AUTH_WEBAUTHN_ALLOWED_ORIGINS` the origin must be one of them,
//! compared as text. Without it, `fido2`'s default: `https://` (or
//! `http://localhost` and `http://*.localhost`), and a host equal to the
//! relying-party id or under it, unless the id is a public suffix. The
//! public suffix list is the copy `fido2` bundles, written next to this
//! file by the fixture recorder.

use std::collections::HashSet;

use serde_json::Value;

use crate::settings::split_scheme_host;

/// The public suffix list `fido2` ships (`fido2/public_suffix_list.dat`).
const PUBLIC_SUFFIX_LIST: &str = include_str!("public_suffix_list.dat");

/// The origin policy of a relying party.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OriginPolicy {
    /// `AUTH_WEBAUTHN_ALLOWED_ORIGINS`: exact text matches.
    Listed(Vec<String>),
    /// `fido2`'s `verify_rp_id(rp_id, origin)`.
    RelyingParty { rp_id: String, public_suffix: bool },
}

impl OriginPolicy {
    /// The policy of `rp_id` with `allowed` origins: the listed ones, or
    /// `fido2`'s default when the list is empty.
    pub(crate) fn new(rp_id: &str, allowed: &[String]) -> Self {
        if allowed.is_empty() {
            Self::RelyingParty {
                rp_id: rp_id.to_owned(),
                public_suffix: is_public_suffix(rp_id),
            }
        } else {
            Self::Listed(allowed.to_vec())
        }
    }

    /// Whether `origin` (the client data's, any JSON type) may complete a
    /// ceremony.
    pub(crate) fn allows(&self, origin: &Value) -> bool {
        let Value::String(origin) = origin else {
            return false;
        };
        match self {
            Self::Listed(allowed) => allowed.iter().any(|candidate| candidate == origin),
            Self::RelyingParty {
                rp_id,
                public_suffix,
            } => verify_rp_id(rp_id, *public_suffix, origin),
        }
    }
}

/// `fido2.rpid.verify_rp_id`.
fn verify_rp_id(rp_id: &str, public_suffix: bool, origin: &str) -> bool {
    if rp_id.is_empty() {
        return false;
    }
    let Ok((scheme, host)) = split_scheme_host(origin) else {
        return false;
    };
    let local: bool = scheme == "http"
        && host
            .as_deref()
            .is_some_and(|host| host == "localhost" || host.ends_with(".localhost"));
    if scheme != "https" && !local {
        return false;
    }
    let Some(host) = host else {
        return false;
    };
    host == rp_id || (host.ends_with(&format!(".{rp_id}")) && !public_suffix)
}

/// `fido2.rpid._is_public_suffix`: a rule, a wildcard parent, and the
/// exception rules that lift either.
fn is_public_suffix(domain: &str) -> bool {
    let mut suffixes: HashSet<&str> = HashSet::new();
    let mut wildcards: HashSet<&str> = HashSet::new();
    let mut exceptions: HashSet<&str> = HashSet::new();
    for line in PUBLIC_SUFFIX_LIST.lines() {
        let entry: &str = crate::python::strip(line);
        if entry.is_empty() || entry.starts_with("//") {
            continue;
        }
        if let Some(exception) = entry.strip_prefix('!') {
            exceptions.insert(exception);
        } else if let Some(wildcard) = entry.strip_prefix("*.") {
            wildcards.insert(wildcard);
        } else {
            suffixes.insert(entry);
        }
    }
    if exceptions.contains(domain) {
        return false;
    }
    if suffixes.contains(domain) {
        return true;
    }
    domain
        .split_once('.')
        .is_some_and(|(_, parent)| wildcards.contains(parent))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{OriginPolicy, is_public_suffix};

    #[test]
    fn the_default_policy_reads_the_public_suffix_list() {
        assert!(is_public_suffix("com"));
        assert!(is_public_suffix("github.io"));
        assert!(!is_public_suffix("example.com"));
        let policy: OriginPolicy = OriginPolicy::new("github.io", &[]);
        assert!(policy.allows(&json!("https://github.io")));
        assert!(!policy.allows(&json!("https://evil.github.io")));
    }

    #[test]
    fn the_default_policy_takes_https_and_local_http() {
        let policy: OriginPolicy = OriginPolicy::new("localhost", &[]);
        assert!(policy.allows(&json!("http://localhost:5173")));
        assert!(!policy.allows(&json!("ftp://localhost")));
        assert!(!policy.allows(&json!(42)));
        let listed: OriginPolicy = OriginPolicy::new("example.com", &["http://x".to_owned()]);
        assert!(listed.allows(&json!("http://x")));
        assert!(!listed.allows(&json!("https://example.com")));
    }
}
