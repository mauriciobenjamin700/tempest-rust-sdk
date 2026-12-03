//! Shared axum + `SeaORM` building blocks: a Rust port of the conventions in
//! [`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/).
//!
//! The crate is in planning. The parity map between the Python modules and
//! the Cargo features of this crate lives in `docs/internal/parity-map.md`,
//! and the release order in `ROADMAP.md`.

/// The version of this crate, as declared in `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_matches_manifest() {
        assert_eq!(VERSION, "0.0.0");
    }
}
