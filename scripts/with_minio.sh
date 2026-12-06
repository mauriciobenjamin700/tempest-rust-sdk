#!/usr/bin/env bash
# Run a command with a disposable MinIO and TEMPEST_TEST_MINIO_* pointing at it (D38).
#
# The container is named after the worktree, published on a random loopback
# port and removed when the command ends, pass or fail. A MinIO already
# running on the machine is never used: the tests create and delete buckets.
# The image is pinned by digest: Docker Hub's minio/minio is gone, Chainguard
# publishes the upstream build.
set -euo pipefail

image="cgr.dev/chainguard/minio@sha256:3afa53f93cbc0f3301d3d0fb455a66462b0195f0010d587c2f589dcec0a6627e"
name="trs-minio-$(basename "$PWD")"
access_key="tempest-test"
secret_key="tempest-test-secret"
docker rm -f "$name" >/dev/null 2>&1 || true
docker run -d --rm --name "$name" -p 127.0.0.1::9000 \
    -e MINIO_ROOT_USER="$access_key" -e MINIO_ROOT_PASSWORD="$secret_key" \
    "$image" server /tmp/data >/dev/null
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT

port="$(docker port "$name" 9000/tcp | head -n 1 | awk -F: '{print $NF}')"
for _ in $(seq 1 100); do
    if curl -sf "http://127.0.0.1:${port}/minio/health/ready" >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done

export TEMPEST_TEST_MINIO_ENDPOINT="127.0.0.1:${port}"
export TEMPEST_TEST_MINIO_ACCESS_KEY="$access_key"
export TEMPEST_TEST_MINIO_SECRET_KEY="$secret_key"
"$@"
