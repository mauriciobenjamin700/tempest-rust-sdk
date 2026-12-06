#!/usr/bin/env bash
# Run a command with a disposable RabbitMQ and TEMPEST_TEST_AMQP_URL /
# TEMPEST_TEST_RABBITMQ_API pointing at it (D42).
#
# The container is named after the worktree, published on random loopback
# ports and removed when the command ends, pass or fail. A RabbitMQ already
# running on the machine is never used: the tests create and delete vhosts.
# The image carries the management plugin, whose HTTP API is how both SDKs
# read back the topology they declared. Pinned by digest (RabbitMQ 4.4.1).
set -euo pipefail

image="rabbitmq:4-management-alpine@sha256:74a59d9520d8b80f11871ba942e8a63645050b6500b5b74c22475c91ac4ad089"
name="trs-rabbitmq-$(basename "$PWD")"
user="tempest-test"
password="tempest-test-secret"
docker rm -f "$name" >/dev/null 2>&1 || true
docker run -d --rm --name "$name" -p 127.0.0.1::5672 -p 127.0.0.1::15672 \
    -e RABBITMQ_DEFAULT_USER="$user" -e RABBITMQ_DEFAULT_PASS="$password" \
    "$image" >/dev/null
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT

amqp_port="$(docker port "$name" 5672/tcp | head -n 1 | awk -F: '{print $NF}')"
api_port="$(docker port "$name" 15672/tcp | head -n 1 | awk -F: '{print $NF}')"
api="http://127.0.0.1:${api_port}"
ready=""
for _ in $(seq 1 600); do
    if curl -sf -u "$user:$password" "$api/api/health/checks/port-listener/5672" >/dev/null 2>&1; then
        ready="yes"
        break
    fi
    sleep 0.1
done
if [ -z "$ready" ]; then
    echo "RabbitMQ in $name never became ready" >&2
    exit 1
fi

export TEMPEST_TEST_AMQP_URL="amqp://${user}:${password}@127.0.0.1:${amqp_port}"
export TEMPEST_TEST_RABBITMQ_API="$api"
export TEMPEST_TEST_RABBITMQ_USER="$user"
export TEMPEST_TEST_RABBITMQ_PASSWORD="$password"
"$@"
