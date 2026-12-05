#!/usr/bin/env bash
# Run a command with a disposable Redis and TEMPEST_TEST_REDIS_URL pointing at it (D27).
#
# The container is named after the worktree, published on a random loopback
# port and removed when the command ends, pass or fail. A Redis already
# running on the machine is never used: the tests flush their databases.
set -euo pipefail

name="trs-redis-$(basename "$PWD")"
docker rm -f "$name" >/dev/null 2>&1 || true
docker run -d --rm --name "$name" -p 127.0.0.1::6379 redis:7-alpine >/dev/null
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT

port="$(docker port "$name" 6379/tcp | head -n 1 | awk -F: '{print $NF}')"
for _ in $(seq 1 100); do
    if docker exec "$name" redis-cli ping >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done

export TEMPEST_TEST_REDIS_URL="redis://127.0.0.1:${port}"
"$@"
