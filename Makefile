.PHONY: check fmt fmt-check lint features test fixtures doc audit-crates docs docs-serve docs-deploy publish size-check fixtures-check

check: fmt-check size-check lint features test doc docs fixtures-check

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

lint:
	cargo clippy --workspace --all-targets --all-features -- -D warnings

features:
	cargo check -p tempest-rust-sdk --no-default-features
	cargo check -p tempest-rust-sdk --features db
	cargo check -p tempest-rust-sdk --features api,db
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
	cargo check -p tempest-rust-sdk --features otel
	cargo check -p tempest-rust-sdk --features cache
	cargo check -p tempest-rust-sdk --features api,cache
	cargo check -p tempest-rust-sdk --features http
	cargo check -p tempest-rust-sdk --features api,http
	cargo check -p tempest-rust-sdk --features prometheus
	cargo check -p tempest-rust-sdk --features prometheus,settings
	cargo check -p tempest-rust-sdk --features auth,api,sqlite,settings
	cargo check -p tempest-rust-sdk --features auth,api,sqlite,settings,mfa
	cargo check -p tempest-rust-sdk --features auth,api,sqlite,settings,http
	cargo check -p tempest-rust-sdk --features webauthn
	cargo check -p tempest-rust-sdk --features auth,api,sqlite,settings,webauthn
	cargo check -p tempest-rust-sdk --features auth,api,sqlite,settings,mfa,cache,webauthn
	cargo check -p tempest-rust-sdk --features auth,api,http
	cargo check -p tempest-rust-sdk --features firebase
	cargo check -p tempest-rust-sdk --features sessions,email,sqlite
	cargo check -p tempest-rust-sdk --features api,db,settings,email
	cargo check -p tempest-rust-sdk --features auth,api,postgres,settings,email
	cargo check -p tempest-rust-sdk --features cli
	cargo check -p tempest-rust-sdk --features cli,auth,api,sqlite
	cargo check -p tempest-rust-sdk --features sessions
	cargo check -p tempest-rust-sdk --features rooms
	cargo check -p tempest-rust-sdk --features share
	cargo check -p tempest-rust-sdk --features storage
	cargo check -p tempest-rust-sdk --features storage,settings
	cargo check -p tempest-rust-sdk --features minio
	cargo check -p tempest-rust-sdk --features minio,settings
	cargo check -p tempest-rust-sdk --features queue
	cargo check -p tempest-rust-sdk --features queue,cache
	cargo check -p tempest-rust-sdk --features queue,otel
	cargo check -p tempest-rust-sdk --features tasks
	cargo check -p tempest-rust-sdk --features tasks,cache
	cargo check -p tempest-rust-sdk --features tasks,settings
	cargo check -p tempest-rust-sdk --features tasks-redis,settings
	cargo check -p tempest-rust-sdk --features webpush
	cargo check -p tempest-rust-sdk --features firebase,webpush
	cargo check -p tempest-rust-sdk --features admin
	cargo check -p tempest-rust-sdk --features sse
	cargo check -p tempest-rust-sdk --features sse,auth
	cargo check -p tempest-rust-sdk --features sse,cache
	cargo check -p tempest-rust-sdk --features websocket
	cargo check -p tempest-rust-sdk --features websocket,auth
	cargo check -p tempest-rust-sdk --features websocket,settings

test:
	scripts/with_redis.sh scripts/with_minio.sh scripts/with_rabbitmq.sh cargo test --workspace --all-features

fixtures:
	scripts/with_redis.sh scripts/with_minio.sh scripts/with_rabbitmq.sh scripts/python_sdk.sh scripts/python_fixtures.py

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
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs build --strict

docs-serve:
	uv run --isolated --no-project --with-requirements docs/requirements.txt mkdocs serve

docs-deploy:
	python3 scripts/deploy_docs.py $(if $(DRY_RUN),--dry-run)

publish:
	python3 scripts/publish.py $(if $(DRY_RUN),--dry-run)
