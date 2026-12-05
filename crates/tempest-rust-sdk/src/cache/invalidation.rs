//! Namespace and tag invalidation of [`Cached`](super::Cached) entries:
//! Python's `CacheInvalidator`.
//!
//! An entry can carry a **namespace** (one coarse bucket per cache) and
//! **tags** (fine labels, often per call). Each label is a Redis set of the
//! entry keys that carry it, so a mutation drops every dependent entry at
//! once instead of waiting out each TTL. The sets get the entry's TTL on
//! every write, so they expire after their newest member; deleting an entry
//! key that already expired is a harmless no-op.

use std::collections::BTreeSet;

use super::manager::{AsyncRedisManager, CacheError, RedisClient};

const NS_REGISTRY_INFIX: &str = "__ns__:";
const TAG_REGISTRY_INFIX: &str = "__tag__:";

/// The Redis set tracking the entries of a namespace:
/// `"users:" + "profiles"` gives `"users:__ns__:profiles"`.
#[must_use]
pub fn namespace_registry_key(key_prefix: &str, namespace: &str) -> String {
    format!("{key_prefix}{NS_REGISTRY_INFIX}{namespace}")
}

/// The Redis set tracking the entries carrying a tag:
/// `"users:" + "user:42"` gives `"users:__tag__:user:42"`.
#[must_use]
pub fn tag_registry_key(key_prefix: &str, tag: &str) -> String {
    format!("{key_prefix}{TAG_REGISTRY_INFIX}{tag}")
}

/// The keyword arguments of [`CacheInvalidator::new`].
#[derive(Debug, Clone, Default)]
pub struct CacheInvalidatorOptions {
    /// The `key_prefix` of the caches whose entries are dropped, so the
    /// registry names line up. Default `""`.
    pub key_prefix: String,
}

/// Drop [`Cached`](super::Cached) entries by namespace, tag or raw key.
///
/// Bind it to the same manager and `key_prefix` as the caches, and call it
/// from the service that performs the mutation. Every method answers how
/// many entry keys it deleted.
///
/// ```rust,no_run
/// use tempest_rust_sdk::cache::{AsyncRedisManager, CacheInvalidator, CacheInvalidatorOptions};
///
/// # async fn run(redis: AsyncRedisManager) -> Result<(), tempest_rust_sdk::cache::CacheError> {
/// let invalidator: CacheInvalidator = CacheInvalidator::new(
///     &redis,
///     CacheInvalidatorOptions { key_prefix: "users:".to_owned() },
/// );
/// let deleted: u64 = invalidator.invalidate_tag("user:42").await?;
/// # let _ = deleted;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct CacheInvalidator {
    client: RedisClient,
    key_prefix: String,
}

impl CacheInvalidator {
    /// An invalidator over `redis`.
    #[must_use]
    pub fn new(redis: &AsyncRedisManager, options: CacheInvalidatorOptions) -> Self {
        Self {
            client: redis.client_proxy(),
            key_prefix: options.key_prefix,
        }
    }

    /// Delete every entry written under `namespace`.
    ///
    /// # Errors
    ///
    /// [`CacheError`] when Redis fails or no client is live.
    pub async fn invalidate_namespace(&self, namespace: &str) -> Result<u64, CacheError> {
        self.purge(&[namespace_registry_key(&self.key_prefix, namespace)])
            .await
    }

    /// Delete every entry carrying `tag`.
    ///
    /// # Errors
    ///
    /// [`CacheError`] when Redis fails or no client is live.
    pub async fn invalidate_tag(&self, tag: &str) -> Result<u64, CacheError> {
        self.purge(&[tag_registry_key(&self.key_prefix, tag)]).await
    }

    /// Delete every entry carrying any of `tags`; an entry shared by
    /// several is deleted, and counted, once.
    ///
    /// # Errors
    ///
    /// [`CacheError`] when Redis fails or no client is live.
    pub async fn invalidate_tags(&self, tags: &[&str]) -> Result<u64, CacheError> {
        let registries: Vec<String> = tags
            .iter()
            .map(|tag| tag_registry_key(&self.key_prefix, tag))
            .collect();
        self.purge(&registries).await
    }

    /// Delete these fully qualified entry keys (`key_prefix` included), as
    /// [`default_key_builder`](super::default_key_builder) plus the prefix
    /// gives them. Answers Redis' `DEL` count.
    ///
    /// # Errors
    ///
    /// [`CacheError`] when Redis fails or no client is live.
    pub async fn invalidate_keys(&self, keys: &[&str]) -> Result<u64, CacheError> {
        if keys.is_empty() {
            return Ok(0);
        }
        self.client.query(redis::cmd("DEL").arg(keys)).await
    }

    async fn purge(&self, registries: &[String]) -> Result<u64, CacheError> {
        if registries.is_empty() {
            return Ok(0);
        }
        let members: BTreeSet<Vec<u8>> = self
            .client
            .query(redis::cmd("SUNION").arg(registries))
            .await?;
        if !members.is_empty() {
            self.client
                .query::<u64>(redis::cmd("DEL").arg(members.iter().collect::<Vec<_>>()))
                .await?;
        }
        self.client
            .query::<u64>(redis::cmd("DEL").arg(registries))
            .await?;
        Ok(u64::try_from(members.len()).unwrap_or(u64::MAX))
    }
}
