# Install Rust

This is the first page for whoever has never used Rust. By the end of it you
have the compiler and `cargo` working. Then
[Your first API](first-project.md) creates the project.

The Linux commands were run on a clean Debian 12, and the outputs are the ones
that came out. The macOS and Windows installs follow Rust's official page,
untested by us.

## What cargo is

**cargo** is Rust's project tool. It comes with the language and covers almost
everything you do day to day:

| What you need to do | Command |
| --- | --- |
| create a project | `cargo new minha-api` |
| add a library | `cargo add axum` |
| compile and run | `cargo run` |
| only check that it compiles, faster | `cargo check` |
| run the tests | `cargo test` |

In Rust a library is called a **crate**, and the public catalog is
[crates.io](https://crates.io). If you come from Python, cargo plays the role
of `uv`, and `Cargo.toml` that of `pyproject.toml`. There is no virtual
environment: each project keeps what it compiled in its own `target/` folder.

## Install

=== "Linux"

    Rust uses the system's C compiler to put the executable together. On
    Debian and Ubuntu:

    ```bash
    sudo apt install -y build-essential curl
    ```

    Then the official installer, `rustup`:

    ```bash
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    ```

    It shows where it will install and asks how to proceed. Press Enter for the
    standard installation:

    ```text
    1) Proceed with standard installation (default - just press enter)
    2) Customize installation
    3) Cancel installation
    >
    ```

    At the end it prints the installed version:

    ```text
      stable-x86_64-unknown-linux-gnu installed - rustc 1.101.0 (4fe83d837 2026-12-22)


    Rust is installed now. Great!
    ```

=== "macOS"

    Apple's command line tools bring the C compiler:

    ```bash
    xcode-select --install
    ```

    The installer is the same as on Linux:

    ```bash
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    ```

=== "Windows"

    Download and run `rustup-init.exe` from <https://rustup.rs>. It tells you
    if the Visual Studio C++ Build Tools, which have the compiler, are missing,
    and offers to install them.

Close and reopen the terminal, or load cargo into the current one:

```bash
. "$HOME/.cargo/env"
```

Check it:

```bash
cargo --version
```

```text
cargo 1.101.0 (6b5fa4792 2026-12-16)
```

!!! warning "Needs Rust 1.94 or newer"
    Already had Rust installed? Update it with `rustup update stable`. On an
    older Rust, `cargo add` does not stop with an error: it warns and picks an
    old version of the SDK, and the examples here do not match it.

    ```text
    warning: ignoring tempest-rust-sdk@0.3.0 (which requires rustc 1.94) as it is incompatible with rustc 1.93.1
          Adding tempest-rust-sdk v0.1.0 to dependencies
    ```

## If something went wrong

??? failure "`cargo: command not found`"
    The terminal was opened before the install. Open another one, or run
    `. "$HOME/.cargo/env"`.

??? failure "``error: linker `cc` not found``"
    The C compiler is missing. On Debian and Ubuntu,
    `sudo apt install -y build-essential`; on macOS, `xcode-select --install`.

## Recap

- `rustup` installs Rust and `cargo`; `rustup update stable` updates them.
- Linux and macOS also need the system's C compiler.
- `cargo --version` confirms the install.

Next step: **[Your first API](first-project.md)**.

## Official documentation

| Subject | Link |
| --- | --- |
| Installing and `rustup` | <https://rust-lang.org/tools/install/> |
| The cargo book | <https://doc.rust-lang.org/cargo/> |
| Learning Rust | <https://doc.rust-lang.org/book/> |
| Rust in VS Code | <https://code.visualstudio.com/docs/languages/rust> |
