"""Fail when re-recording the Python fixtures changes any of them.

The fixtures are the Python SDK's answers, recorded by
``scripts/python_fixtures.py``; a contract test is only as good as their
reproducibility. This snapshots every generated file, records again and
compares byte for byte, so a broken or non-deterministic recorder fails the
gate instead of going unnoticed. Needs ``uv`` and the Python SDK checked out
at the pinned ``v1.14.0`` copy ``scripts/python_sdk.sh`` exports from
``../tempest-fastapi-sdk``, so later commits there never leak in.

    python3 scripts/check_fixtures.py
"""

import pathlib
import subprocess
import sys

ROOT: pathlib.Path = pathlib.Path(__file__).resolve().parent.parent
"""The repository root."""

CRATE: pathlib.Path = ROOT / "crates" / "tempest-rust-sdk"
"""The crate whose fixtures are recorded."""

GENERATED: tuple[pathlib.Path, ...] = (
    CRATE / "tests" / "fixtures",
    CRATE / "src" / "openapi" / "error_response_schema.json",
    CRATE / "src" / "openapi" / "swagger_oauth2_redirect.html",
    CRATE / "src" / "exceptions" / "builtin_translations.json",
    CRATE / "src" / "auth" / "webauthn" / "public_suffix_list.dat",
    CRATE / "src" / "text" / "unicode_tables.json",
    CRATE / "src" / "geo" / "data",
    CRATE / "src" / "locations" / "br_locations.json",
    CRATE / "src" / "integrations" / "payment" / "stripe" / "events.rs",
    CRATE / "src" / "integrations" / "payment" / "openpix" / "schemas",
    CRATE / "src" / "integrations" / "payment" / "openpix" / "client",
    CRATE / "tests" / "payment_calls" / "openpix",
    CRATE / "src" / "integrations" / "payment" / "mercado_pago" / "schemas",
    CRATE / "src" / "integrations" / "payment" / "mercado_pago" / "client",
    CRATE / "tests" / "payment_calls" / "mercado_pago",
    CRATE / "src" / "email" / "templates",
    CRATE / "src" / "admin" / "assets",
)
"""Every file or directory ``python_fixtures.py`` writes."""


def snapshot() -> dict[pathlib.Path, bytes]:
    """Read every generated file.

    Returns:
        dict[pathlib.Path, bytes]: Path relative to the root to its bytes.
    """
    files: dict[pathlib.Path, bytes] = {}
    for target in GENERATED:
        paths: list[pathlib.Path] = sorted(target.rglob("*")) if target.is_dir() else [target]
        for path in paths:
            if path.is_file():
                files[path.relative_to(ROOT)] = path.read_bytes()
    return files


def main() -> int:
    """Record again and report every file that changed.

    Returns:
        int: ``0`` when the recording reproduces, ``1`` otherwise.
    """
    before: dict[pathlib.Path, bytes] = snapshot()
    recorded: subprocess.CompletedProcess[bytes] = subprocess.run(
        [
            "scripts/with_redis.sh",
            "scripts/with_minio.sh",
            "scripts/with_rabbitmq.sh",
            "scripts/with_postgres.sh",
            "scripts/with_pgvector.sh",
            "scripts/python_sdk.sh",
            "scripts/python_fixtures.py",
        ],
        cwd=ROOT,
        capture_output=True,
        start_new_session=True,
        check=False,
    )
    if recorded.returncode != 0:
        sys.stderr.write(recorded.stderr.decode("utf-8", "replace"))
        print("python_fixtures.py failed")
        return 1
    after: dict[pathlib.Path, bytes] = snapshot()
    changed: list[pathlib.Path] = sorted(
        path for path in before.keys() | after.keys() if before.get(path) != after.get(path)
    )
    for path in changed:
        print(f"{path}: changed when recorded again")
    return 1 if changed else 0


if __name__ == "__main__":
    sys.exit(main())
