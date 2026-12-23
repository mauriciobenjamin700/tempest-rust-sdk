#!/usr/bin/env bash
# Check that every Cargo feature compiles alone and in the combinations that
# have cfg glue between them, with no warning (ROADMAP: from 0.1 the gate
# runs cargo hack --each-feature).
#
# cargo hack covers each feature on its own, with no default feature. The
# list below covers what that misses: pairs whose code only exists when both
# are on. A combination enters when a cfg(all(...)) is written for it.
#
# cargo check exits 0 on warnings, which is how an unused item behind
# admin-without-a-driver once went unseen; any warning fails this script.
set -euo pipefail

COMBINATIONS=(
    api,db
    api,sqlite
    api,auth
    settings,email
    settings,api
    api,cache
    api,http
    prometheus,settings
    auth,api,sqlite,settings
    auth,api,sqlite,settings,mfa
    auth,api,sqlite,settings,http
    auth,api,sqlite,settings,webauthn
    auth,api,sqlite,settings,mfa,cache,webauthn
    auth,api,http
    sessions,email,sqlite
    api,db,settings,email
    auth,api,postgres,settings,email
    cli,auth,api,sqlite
    storage,settings
    s3,settings
    queue,cache
    queue,otel
    tasks,cache
    tasks,settings
    tasks-redis,settings
    firebase,webpush
    spreadsheet,api
    spreadsheet,http
    admin,spreadsheet
    sse,auth
    db,sse
    sse,cache
    websocket,auth
    websocket,settings
    admin,s3
    admin,storage
    admin-sql,sqlite
    admin-sql,postgres
    geo,db
    geo,http
    geo,cache
    geo,http,cache
    geo,http,settings
    geo,http,spreadsheet
    geo,cache,sse
    geo,api
    geo,sse
    admin,geo
    http,db
    http,api
    http,api,db
    http,settings
    http,websocket
    google-drive,settings
    google-drive,admin
    google-drive,firebase
    testing,http
    testing,geo
    testing,geo,http
    testing,email
    testing,storage
    testing,s3
    testing,webpush
    testing,admin
    testing,openapi
    openpix,api
    openpix,settings
    testing,openpix
    genai-hosted,settings
    genai-hosted,otel
    api,sse
    api,sse,storage
    db,cache
    testing,sqlite,cache,api,sse
    genai-hosted,prometheus
    mercado-pago,api
    cli,mercado-pago
    mercado-pago,testing
    mercado-pago,api,testing
    mercado-pago,api,db
    admin,mercado-pago,testing
    cli,mercado-pago,api,testing
)

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

cargo hack check -p tempest-rust-sdk --each-feature --no-dev-deps 2>&1 | tee -a "$log" | grep --line-buffered -E '^(info: running|error)' || true
for features in "${COMBINATIONS[@]}"; do
    echo "info: running cargo check --features $features"
    cargo check -p tempest-rust-sdk --features "$features" 2>&1 | tee -a "$log" | grep --line-buffered -E '^error' || true
done

if grep -qE '^error' "$log"; then
    echo "features: a combination does not compile" >&2
    exit 1
fi
if grep -qE '^warning' "$log"; then
    grep -E -A3 '^warning' "$log" >&2
    echo "features: a combination emits warnings" >&2
    exit 1
fi
