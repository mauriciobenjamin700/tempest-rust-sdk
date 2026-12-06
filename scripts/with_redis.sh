#!/usr/bin/env bash
# Run a command with a disposable Redis and TEMPEST_TEST_REDIS_URL pointing at it (D27).
#
# The container is named after the worktree, published on a random loopback
# port and removed when the command ends, pass or fail. A Redis already
# running on the machine is never used: the tests flush their databases.
#
# The server's wall clock is frozen at 2026-01-01T00:00:00Z (Unix time
# 1767225600) by libfaketime (D27, amendment of 2026-12-06): a TTL read back
# is the TTL the code asked for, on a loaded machine too, and no key expires
# in the middle of a scenario. The monotonic clock keeps running, so the
# event loop still ticks. The dumps of both recorders refuse a server whose
# TIME is not that instant. The image's entrypoint is skipped because it
# drops to the redis user, whom libfaketime's shared memory refuses; that is
# also why protected mode is turned off by hand, as the entrypoint would.
set -euo pipefail

image="trs-redis-frozen:7"
docker build -q -t "$image" - >/dev/null <<'DOCKERFILE'
FROM redis:7-alpine
RUN apk add --no-cache libfaketime
DOCKERFILE

name="trs-redis-$(basename "$PWD")"
docker rm -f "$name" >/dev/null 2>&1 || true
docker run -d --rm --name "$name" -p 127.0.0.1::6379 \
    --entrypoint redis-server \
    -e LD_PRELOAD=/usr/lib/faketime/libfaketime.so.1 \
    -e FAKETIME="2026-01-01 00:00:00" \
    -e FAKETIME_DONT_FAKE_MONOTONIC=1 \
    "$image" --protected-mode no >/dev/null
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
