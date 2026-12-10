//! Lifecycle signals of the repository's writes: Python's
//! `tempest_fastapi_sdk.db.signals`.
//!
//! Four signals fire around the unit-of-work writes, for every repository
//! of the entity:
//!
//! - [`RepositorySignalEnum::PreSave`] before an insert or an update; an
//!   `Err` vetoes the write and comes back to the caller;
//! - [`RepositorySignalEnum::PostSave`] after it is stored;
//! - [`RepositorySignalEnum::PreDelete`] before a single-row `delete`,
//!   with the row as it is;
//! - [`RepositorySignalEnum::PostDelete`] after it is gone.
//!
//! `add`, `add_all`, `update`, `update_many`, `soft_delete`, `restore` and
//! `delete` fire them. The set-based writes (`bulk_update`,
//! `update_returning`, `bulk_create_values`, `bulk_upsert`, `delete_many`,
//! `delete_batch`) issue one statement and never load the rows, so they
//! do not, as in Python.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::core::BoxFuture;
use crate::db::model::TempestModel;
use crate::exceptions::AppError;

/// A repository lifecycle signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RepositorySignalEnum {
    /// `"pre_save"`: before an insert or update.
    PreSave,
    /// `"post_save"`: after it is stored.
    PostSave,
    /// `"pre_delete"`: before a single-row delete.
    PreDelete,
    /// `"post_delete"`: after it.
    PostDelete,
}

impl RepositorySignalEnum {
    /// The four signals, in Python's order.
    pub const MEMBERS: [Self; 4] = [
        Self::PreSave,
        Self::PostSave,
        Self::PreDelete,
        Self::PostDelete,
    ];

    /// The Python value.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::PreSave => "pre_save",
            Self::PostSave => "post_save",
            Self::PreDelete => "pre_delete",
            Self::PostDelete => "post_delete",
        }
    }
}

impl fmt::Display for RepositorySignalEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// What a handler receives.
///
/// Python passes the ORM instance; a SeaORM row is either the active
/// model about to be written or the stored model.
pub enum SignalInstance<E: TempestModel> {
    /// The record about to be inserted or updated ([`RepositorySignalEnum::PreSave`]).
    Unsaved(E::ActiveModel),
    /// The stored record (every other signal).
    Stored(E::Model),
}

impl<E: TempestModel> fmt::Debug for SignalInstance<E>
where
    E::ActiveModel: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsaved(active) => formatter.debug_tuple("Unsaved").field(active).finish(),
            Self::Stored(model) => formatter.debug_tuple("Stored").field(model).finish(),
        }
    }
}

/// A signal handler: Python's `SignalHandler`, always `async`.
pub type SignalHandler<E> =
    Arc<dyn Fn(SignalInstance<E>) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// The handlers of one entity and signal, type-erased.
type Registry = HashMap<(TypeId, RepositorySignalEnum), Vec<Box<dyn Any + Send + Sync>>>;

/// The process-global registry.
static HANDLERS: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The registry, even after a panic in another thread.
fn registry() -> std::sync::MutexGuard<'static, Registry> {
    HANDLERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Register `handler` for `signal` on `E`; registering the same handler
/// (the same `Arc`) twice keeps one.
pub fn connect<E: TempestModel>(signal: RepositorySignalEnum, handler: SignalHandler<E>) {
    let mut registry = registry();
    let handlers = registry.entry((TypeId::of::<E>(), signal)).or_default();
    let known: bool = handlers.iter().any(|stored| {
        stored
            .downcast_ref::<SignalHandler<E>>()
            .is_some_and(|stored| Arc::ptr_eq(stored, &handler))
    });
    if !known {
        handlers.push(Box::new(handler));
    }
}

/// Remove `handler` from `signal` on `E`; an unknown one is ignored.
pub fn disconnect<E: TempestModel>(signal: RepositorySignalEnum, handler: &SignalHandler<E>) {
    if let Some(handlers) = registry().get_mut(&(TypeId::of::<E>(), signal)) {
        handlers.retain(|stored| {
            stored
                .downcast_ref::<SignalHandler<E>>()
                .is_none_or(|stored| !Arc::ptr_eq(stored, handler))
        });
    }
}

/// The handlers of `signal` on `E`, in registration order.
#[must_use]
pub fn handlers_for<E: TempestModel>(signal: RepositorySignalEnum) -> Vec<SignalHandler<E>> {
    registry()
        .get(&(TypeId::of::<E>(), signal))
        .map(|handlers| {
            handlers
                .iter()
                .filter_map(|stored| stored.downcast_ref::<SignalHandler<E>>().cloned())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `signal` on `E` has a handler.
#[must_use]
pub fn has_handlers<E: TempestModel>(signal: RepositorySignalEnum) -> bool {
    registry()
        .get(&(TypeId::of::<E>(), signal))
        .is_some_and(|handlers| !handlers.is_empty())
}

/// Run every handler of `signal` on `E`, in order, each with its own copy
/// of `instance`; the first `Err` stops and is returned.
///
/// # Errors
///
/// The first handler's error.
pub async fn emit<E: TempestModel>(
    signal: RepositorySignalEnum,
    instance: SignalInstance<E>,
) -> Result<(), AppError> {
    for handler in handlers_for::<E>(signal) {
        let copy: SignalInstance<E> = match &instance {
            SignalInstance::Unsaved(active) => SignalInstance::Unsaved(active.clone()),
            SignalInstance::Stored(model) => SignalInstance::Stored(model.clone()),
        };
        handler(copy).await?;
    }
    Ok(())
}

/// Drop every handler of every entity (tests).
pub fn clear_signals() {
    registry().clear();
}
