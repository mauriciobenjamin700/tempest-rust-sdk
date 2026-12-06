#!/bin/sh
set -eu
TAG="v0.385.0"
SOURCE="${TEMPEST_FASTAPI_SDK:-../tempest-fastapi-sdk}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PINNED="$ROOT/target/python-sdk/$TAG"
if [ ! -f "$PINNED/pyproject.toml" ]; then
    rm -rf "$PINNED.partial"
    mkdir -p "$PINNED.partial"
    git -C "$SOURCE" archive "$TAG" | tar -x -C "$PINNED.partial"
    mv "$PINNED.partial" "$PINNED"
fi
exec uv run -q --all-extras --locked --project "$PINNED" python "$@"
