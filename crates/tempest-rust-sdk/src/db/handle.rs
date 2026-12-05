//! A connection a repository borrows or owns.

/// The connection of a [`BaseRepository`](super::BaseRepository).
///
/// Borrowed for a transaction or a script that holds the connection;
/// owned when a request extractor builds the repository, so the chain
/// repository → service → controller can outlive the extractor.
/// `DatabaseConnection` is a pool handle, so owning it is a cheap clone.
#[derive(Debug)]
pub(crate) enum ConnectionHandle<'c, C> {
    Borrowed(&'c C),
    Owned(C),
}

impl<C> ConnectionHandle<'_, C> {
    /// The connection.
    pub(crate) const fn get(&self) -> &C {
        match self {
            Self::Borrowed(connection) => connection,
            Self::Owned(connection) => connection,
        }
    }
}
