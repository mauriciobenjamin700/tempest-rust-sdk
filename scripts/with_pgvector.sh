#!/usr/bin/env bash
# Run a command with a disposable PostgreSQL that has the pgvector extension,
# and TEMPEST_TEST_PGVECTOR_URL pointing at it (D124).
#
# Same rules as with_postgres.sh: the container is named after the worktree,
# published on a random loopback port, keeps its data in a tmpfs and is
# removed when the command ends. The image (PostgreSQL 17, pgvector 0.8.7) is
# pinned by digest.
set -euo pipefail

image="pgvector/pgvector@sha256:b513c48566e4777cd3370451400000c78eda6a08131d68f4c31d4a76f27bd8fd"
name="trs-pgvector-$(basename "$PWD")"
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

export TEMPEST_TEST_PGVECTOR_URL="postgresql://postgres:tempest-test@127.0.0.1:${port}/postgres"
"$@"
