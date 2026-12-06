//! Credential verifiers [`SessionAuth`](super::SessionAuth) accepts in
//! place of a user table: Python's
//! `tempest_fastapi_sdk.sessions.authenticator`.

use std::fmt;

use sha1::Sha1;
use sha2::{Digest, Sha256};
use uuid::{Builder, Uuid};

use crate::core::BoxFuture;
use crate::exceptions::{AppError, UnauthorizedException};
use crate::python::compare_digest;

/// `UUIDv5` namespace of a fixed credential's default `user_id`:
/// `uuid5(NAMESPACE_URL, ".../sessions/static-credential")`.
///
/// Ported from `tempest_fastapi_sdk.sessions.authenticator`'s
/// `STATIC_CREDENTIAL_NAMESPACE`.
pub const STATIC_CREDENTIAL_NAMESPACE: Uuid =
    Uuid::from_u128(0x2be0_f72e_e136_54b1_a724_b156_5343_3825);

/// Verifies a username and password and names the session owner:
/// Python's `SessionAuthenticator` protocol.
///
/// Implement it to back [`SessionAuth`](super::SessionAuth) with something
/// other than a user table: an environment credential, an LDAP bind, an
/// upstream API.
pub trait SessionAuthenticator: Send + Sync {
    /// The id the new session belongs to, or the `401` that refuses the
    /// pair.
    fn authenticate<'a>(
        &'a self,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, Result<Uuid, AppError>>;
}

/// `StaticCredentialAuthenticator` got an empty username or password:
/// Python's `ValueError`, with its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyCredentialError;

impl fmt::Display for EmptyCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StaticCredentialAuthenticator needs a non-empty username and password")
    }
}

impl std::error::Error for EmptyCredentialError {}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

/// Python's `uuid5(namespace, name)`.
fn uuid5(namespace: Uuid, name: &str) -> Uuid {
    let mut hasher: Sha1 = Sha1::new();
    hasher.update(namespace.as_bytes());
    hasher.update(name.as_bytes());
    let hash: [u8; 20] = hasher.finalize().into();
    let mut bytes: [u8; 16] = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    Builder::from_sha1_bytes(bytes).into_uuid()
}

/// Accepts exactly one username and password, compared in constant time:
/// Python's `StaticCredentialAuthenticator`.
///
/// Both halves are always compared, each as a SHA-256 digest, so a wrong
/// username costs what a wrong password costs and the `401` does not say
/// which half failed. Only the digests are kept.
///
/// ```
/// use tempest_rust_sdk::sessions::{SessionAuthenticator, StaticCredentialAuthenticator};
///
/// let root = StaticCredentialAuthenticator::new("root", "s3cret", None).unwrap();
/// let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
/// assert_eq!(runtime.block_on(root.authenticate("root", "s3cret")).unwrap(), root.user_id);
/// assert_eq!(runtime.block_on(root.authenticate("root", "nope")).unwrap_err().status_code, 401);
/// assert!(StaticCredentialAuthenticator::new("root", "", None).is_err());
/// ```
pub struct StaticCredentialAuthenticator {
    username_digest: [u8; 32],
    password_digest: [u8; 32],
    /// Owner of every session this credential opens.
    pub user_id: Uuid,
}

impl fmt::Debug for StaticCredentialAuthenticator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StaticCredentialAuthenticator")
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

impl StaticCredentialAuthenticator {
    /// Accept `username` / `password`. `user_id` `None` derives
    /// `uuid5(STATIC_CREDENTIAL_NAMESPACE, username)`, stable across
    /// restarts and replicas.
    ///
    /// # Errors
    ///
    /// [`EmptyCredentialError`] when either is empty: an empty environment
    /// variable would otherwise accept an empty login form.
    pub fn new(
        username: &str,
        password: &str,
        user_id: Option<Uuid>,
    ) -> Result<Self, EmptyCredentialError> {
        if username.is_empty() || password.is_empty() {
            return Err(EmptyCredentialError);
        }
        Ok(Self {
            username_digest: digest(username),
            password_digest: digest(password),
            user_id: user_id.unwrap_or_else(|| uuid5(STATIC_CREDENTIAL_NAMESPACE, username)),
        })
    }
}

impl SessionAuthenticator for StaticCredentialAuthenticator {
    fn authenticate<'a>(
        &'a self,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, Result<Uuid, AppError>> {
        Box::pin(async move {
            let username_ok: bool = compare_digest(&digest(username), &self.username_digest);
            let password_ok: bool = compare_digest(&digest(password), &self.password_digest);
            if username_ok & password_ok {
                Ok(self.user_id)
            } else {
                Err(UnauthorizedException {
                    message: Some("invalid username or password".to_owned()),
                    ..Default::default()
                }
                .into())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::uuid5;

    #[test]
    fn uuid5_matches_the_rfc_example() {
        assert_eq!(
            uuid5(
                Uuid::from_u128(0x6ba7_b810_9dad_11d1_80b4_00c0_4fd4_30c8),
                "python.org"
            ),
            Uuid::parse_str("886313e1-3b8a-5372-9b90-0c9aee199e5d").unwrap()
        );
    }
}
