.PHONY: check fmt fmt-check lint features test doc audit-crates docs docs-serve

check: fmt-check lint features test doc docs

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

lint:
	cargo clippy --workspace --all-targets --all-features -- -D warnings

features:
	cargo check -p tempest-rust-sdk --no-default-features
	cargo check -p tempest-rust-sdk --features sqlite
	cargo check -p tempest-rust-sdk --features postgres
	cargo check -p tempest-rust-sdk --features api
	cargo check -p tempest-rust-sdk --features api,sqlite
	cargo check -p tempest-rust-sdk --features openapi
	cargo check -p tempest-rust-sdk --features testing
	cargo check -p tempest-rust-sdk --features auth
	cargo check -p tempest-rust-sdk --features api,auth
	cargo check -p tempest-rust-sdk --features settings
	cargo check -p tempest-rust-sdk --features mfa
	cargo check -p tempest-rust-sdk --features email
	cargo check -p tempest-rust-sdk --features settings,email
	cargo check -p tempest-rust-sdk --features settings,api
	cargo check -p tempest-rust-sdk --features auth,api,sqlite,settings
	cargo check -p tempest-rust-sdk --features auth,api,postgres,settings,email

test:
	cargo test --workspace --all-features

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps

audit-crates:
	python3 scripts/audit_crates.py

docs:
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs build --strict

docs-serve:
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs serve
