#!/usr/bin/env bash
# Run a command with a disposable PostgreSQL and TEMPEST_TEST_POSTGRES_URL pointing at it (D67).
#
# The container is named after the worktree, published on a random loopback
# port and removed when the command ends, pass or fail. A PostgreSQL already
# running on the machine is never used: the tests create and drop types and
# tables. The data directory is a tmpfs with fsync off, so a run leaves
# nothing behind and does not wait on the disk. The image is pinned by digest.
set -euo pipefail

image="postgres@sha256:cc4e2396139bef278ab10859a6c70354cdf388d845381a01ca0aadce12f104c0"
name="trs-postgres-$(basename "$PWD")"
docker rm -f "$name" >/dev/null 2>&1 || true
docker run -d --rm --name "$name" -p 127.0.0.1::5432 \
    --tmpfs /var/lib/postgresql/data \
    -e POSTGRES_PASSWORD=tempest-test \
    "$image" -c fsync=off -c synchronous_commit=off -c full_page_writes=off >/dev/null
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT

port="$(docker port "$name" 5432/tcp | head -n 1 | awk -F: '{print $NF}')"
for _ in $(seq 1 300); do
    if docker exec "$name" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done

export TEMPEST_TEST_POSTGRES_URL="postgresql://postgres:tempest-test@127.0.0.1:${port}/postgres"
"$@"
