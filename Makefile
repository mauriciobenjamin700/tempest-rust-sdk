.PHONY: check fmt fmt-check lint test doc audit-crates

check: fmt-check lint test doc

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

lint:
	cargo clippy --workspace --all-targets --all-features -- -D warnings

test:
	cargo test --workspace --all-features

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps

audit-crates:
	python3 scripts/audit_crates.py
