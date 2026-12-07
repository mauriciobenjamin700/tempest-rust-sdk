//! The global `tempest`: the SDK's commands, without a project's settings
//! or user entity (`cargo install tempest-rust-sdk --features cli`).

use std::process::ExitCode;

use tempest_rust_sdk::cli::Tempest;

fn main() -> ExitCode {
    Tempest::new().run()
}
