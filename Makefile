.PHONY: check fmt fmt-check lint test doc audit-crates docs docs-serve

check: fmt-check lint test doc docs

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

docs:
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs build --strict

docs-serve:
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs serve
