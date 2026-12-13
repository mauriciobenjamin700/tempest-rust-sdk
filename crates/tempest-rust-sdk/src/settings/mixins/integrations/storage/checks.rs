//! The production rules of `StorageSettings`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{
    DEV_LOCAL_STORAGE_SIGNING_SECRET, MINIO_DEFAULT_CREDENTIAL, StorageBackend, StorageSettings,
};
use crate::python::{repr_str, strip};

/// IPv4 networks a private `STORAGE_ENDPOINT` lives in, as `(network,
/// prefix)`: RFC 1918, loopback and link-local.
const PRIVATE_V4: [(Ipv4Addr, u32); 5] = [
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
];

/// IPv6 networks a private `STORAGE_ENDPOINT` lives in: loopback, ULA and
/// link-local.
const PRIVATE_V6: [(Ipv6Addr, u32); 3] = [
    (Ipv6Addr::LOCALHOST, 128),
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),
];

/// Whether `address` lies in one of the private networks (unwrapping
/// IPv4-mapped IPv6 addresses like `::ffff:10.0.0.1`).
fn in_private_network(address: IpAddr) -> bool {
    let address: IpAddr = match address {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(_) => address,
    };
    match address {
        IpAddr::V4(address) => PRIVATE_V4.iter().any(|(network, prefix)| {
            let mask: u32 = u32::MAX << (32 - prefix);
            u32::from(address) & mask == u32::from(*network)
        }),
        IpAddr::V6(address) => PRIVATE_V6.iter().any(|(network, prefix)| {
            let mask: u128 = u128::MAX << (128 - prefix);
            u128::from(address) & mask == u128::from(*network)
        }),
    }
}

/// Python's `ipaddress.ip_address(host)`, scoped IPv6 (`fe80::1%eth0`)
/// included.
fn ip_address(host: &str) -> Option<IpAddr> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return Some(address);
    }
    let (address, scope) = host.split_once('%')?;
    if scope.is_empty() || scope.contains('%') {
        return None;
    }
    address.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
}

/// Whether a `host[:port]` endpoint is reachable only privately.
fn private_endpoint(endpoint: &str) -> bool {
    let lowered: String = strip(endpoint).to_lowercase();
    let without_scheme: &str = lowered
        .split_once("://")
        .map_or(lowered.as_str(), |(_, rest)| rest);
    let value: &str = without_scheme
        .split_once('/')
        .map_or(without_scheme, |(head, _)| head);
    let mut bare_ipv6: bool = false;
    let host: &str = if let Some(bracketed) = value.strip_prefix('[') {
        bracketed
            .split_once(']')
            .map_or(bracketed, |(head, _)| head)
    } else if value.matches(':').count() == 1 {
        value.split_once(':').map_or(value, |(head, _)| head)
    } else {
        bare_ipv6 = value.contains(':');
        value
    };
    match ip_address(host) {
        Some(address) => in_private_network(address),
        None => !bare_ipv6 && !host.is_empty() && !host.contains('.'),
    }
}

/// The scheme `urllib.parse.urlsplit` reads off `url`, lowercased; `""`
/// when it finds none.
fn url_scheme(url: &str) -> String {
    let cleaned: String = url
        .trim_start_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    let Some((scheme, _)) = cleaned.split_once(':') else {
        return String::new();
    };
    let valid: bool = scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character));
    if valid {
        scheme.to_ascii_lowercase()
    } else {
        String::new()
    }
}

impl StorageSettings {
    /// Whether a `host[:port]` endpoint is reachable only privately: a
    /// single-label hostname (a Docker service name, `localhost`), or an
    /// IP in RFC 1918, loopback, link-local or IPv6 ULA. A scheme and a
    /// path are ignored; an IPv6 address may come bracketed
    /// (`[fd00::1]:9000`).
    #[must_use]
    pub fn is_private_endpoint(endpoint: &str) -> bool {
        private_endpoint(endpoint)
    }

    /// Whether `STORAGE_SECURE=false` is the split-endpoint shape: a
    /// private `STORAGE_ENDPOINT`, a `STORAGE_PUBLIC_ENDPOINT`, and HTTPS
    /// on the public side (`STORAGE_PUBLIC_SECURE=true`, or unset with an
    /// `https://` public endpoint).
    #[must_use]
    pub fn private_plain_http_allowed(&self) -> bool {
        let Some(public) = self
            .storage_public_endpoint
            .as_deref()
            .filter(|public| !public.is_empty())
        else {
            return false;
        };
        if !private_endpoint(&self.storage_endpoint) {
            return false;
        }
        if let Some(secure) = self.storage_public_secure {
            return secure;
        }
        strip(public).to_lowercase().starts_with("https://")
    }

    /// What the local backend cannot ship to production with: the
    /// development or an empty signing secret, a public URL that is not
    /// `https`, a relative directory.
    #[must_use]
    pub fn local_storage_violations(&self) -> Vec<String> {
        let mut violations: Vec<String> = Vec::new();
        let signing_secret: &str = self.storage_local_signing_secret.get_secret_value();
        if signing_secret.is_empty() || signing_secret == DEV_LOCAL_STORAGE_SIGNING_SECRET {
            violations.push(
                "STORAGE_LOCAL_SIGNING_SECRET: empty or still the development placeholder"
                    .to_owned(),
            );
        }
        if url_scheme(&self.storage_local_public_url) != "https" {
            violations.push("STORAGE_LOCAL_PUBLIC_URL: local links over plain HTTP".to_owned());
        }
        if !self.storage_local_dir.starts_with('/') {
            violations.push("STORAGE_LOCAL_DIR: relative path (use an absolute one)".to_owned());
        }
        violations
    }

    /// Refuse the MinIO credentials and plain HTTP in production, or the
    /// local backend's development values.
    ///
    /// A local store without `STORAGE_LOCAL_ENCRYPTION_KEYS` is not
    /// refused: it logs a `WARN` each time the guard runs.
    pub(super) fn storage_violations(&self, mut violations: Vec<String>) -> Vec<String> {
        if !self.storage_enabled {
            return violations;
        }
        if self.storage_backend == StorageBackend::Local {
            violations.extend(self.local_storage_violations());
            if !self.storage_bucket_credentials.is_empty() {
                violations.push(
                    "STORAGE_BUCKET_CREDENTIALS: set, but STORAGE_BACKEND=local never reads it"
                        .to_owned(),
                );
            }
            if self.storage_local_encryption_keys.is_empty() {
                tracing::warn!(
                    "STORAGE_BACKEND=local in production without STORAGE_LOCAL_ENCRYPTION_KEYS: \
                     stored files stay in plaintext on the disk, its snapshots and its backups"
                );
            }
            return violations;
        }
        if self.storage_access_key == MINIO_DEFAULT_CREDENTIAL {
            violations.push("STORAGE_ACCESS_KEY: still the MinIO default credential".to_owned());
        }
        if self.storage_secret_key.get_secret_value() == MINIO_DEFAULT_CREDENTIAL {
            violations.push("STORAGE_SECRET_KEY: still the MinIO default credential".to_owned());
        }
        for (bucket, credential) in &self.storage_bucket_credentials {
            if credential.secret_key.get_secret_value() == MINIO_DEFAULT_CREDENTIAL {
                violations.push(format!(
                    "STORAGE_BUCKET_CREDENTIALS[{}]: still the MinIO default credential",
                    repr_str(bucket)
                ));
            }
        }
        if !self.storage_secure && !self.private_plain_http_allowed() {
            violations.push(
                "STORAGE_SECURE: storage traffic over plain HTTP (allowed only for a private \
                 STORAGE_ENDPOINT behind an HTTPS STORAGE_PUBLIC_ENDPOINT)"
                    .to_owned(),
            );
        }
        if self.storage_public_secure == Some(false) {
            violations.push("STORAGE_PUBLIC_SECURE: presigned URLs over plain HTTP".to_owned());
        }
        violations
    }
}
