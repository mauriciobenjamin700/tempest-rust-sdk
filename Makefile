.PHONY: check fmt fmt-check lint features test fixtures doc audit-crates docs docs-serve docs-deploy publish size-check fixtures-check

check: fmt-check size-check lint features test doc docs fixtures-check

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

lint:
	cargo clippy --workspace --all-targets --all-features -- -D warnings

features:
	scripts/check_features.sh

test:
	scripts/with_redis.sh scripts/with_minio.sh scripts/with_rabbitmq.sh scripts/with_postgres.sh scripts/with_pgvector.sh cargo test --workspace --all-features

fixtures:
	scripts/with_redis.sh scripts/with_minio.sh scripts/with_rabbitmq.sh scripts/with_postgres.sh scripts/with_pgvector.sh scripts/python_sdk.sh scripts/python_fixtures.py

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps

size-check:
	python3 scripts/check_sizes.py

fixtures-check:
	python3 scripts/check_fixtures.py

audit-crates:
	python3 scripts/audit_crates.py

docs:
	@! grep -rnE '^```rust,' docs --include='*.md' || { echo 'fence ```rust,<attr> breaks pymdownx.superfences: use ```rust'; exit 1; }
	python3 -m doctest scripts/mkdocs_hooks.py
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs build --strict

docs-serve:
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs serve

docs-deploy:
	python3 scripts/deploy_docs.py $(if $(DRY_RUN),--dry-run)

publish:
	python3 scripts/publish.py $(if $(DRY_RUN),--dry-run)
