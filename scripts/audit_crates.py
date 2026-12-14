"""Audit every crate the plan depends on against the support rule (D9).

A crate passes when it has a stable (non pre-release, non yanked) version and
its last release on crates.io is at most ``MAX_AGE_DAYS`` old. Exits with
status 1 listing every crate that fails, so ``make audit-crates`` fails too.

Usage:
    python3 scripts/audit_crates.py
"""

import datetime
import json
import sys
import urllib.request

MAX_AGE_DAYS: int = 365

PLANNED_CRATES: list[str] = [
    "axum", "tokio", "tower", "tower-http", "sea-orm", "sea-orm-migration",
    "serde", "serde_json", "utoipa", "utoipa-axum",
    "tracing", "tracing-subscriber", "thiserror", "clap", "jsonwebtoken",
    "argon2", "bcrypt", "totp-rs", "lettre", "minijinja", "askama", "redis",
    "lapin", "rdkafka", "async-nats", "apalis", "reqwest", "reqwest-middleware",
    "openidconnect", "p256", "ed25519-dalek", "rsa", "rmcp", "rust_xlsxwriter", "zip",
    "opentelemetry", "tracing-opentelemetry",
    "aws-sdk-s3", "object_store", "aes-gcm", "sha2", "image", "geo", "h3o",
    "kurrentdb", "uuid", "chrono", "syn", "quote", "proc-macro2", "indexmap",
    "speedate", "strum", "utoipa-gen", "fancy-regex", "regex", "hmac", "getrandom",
    "http-body", "sha1", "mail-parser", "opentelemetry_sdk", "opentelemetry-otlp",
    "md-5", "multer", "quick-xml", "unicode-normalization", "futures-core",
    "tokio-tungstenite", "futures-util", "rpassword", "jiff", "flate2", "sqlparser",
]


def audit(name: str, today: datetime.date) -> str | None:
    """Check one crate against the support rule.

    Args:
        name (str): The crate name on crates.io.
        today (datetime.date): The reference date for the age check.

    Returns:
        str | None: The reason the crate fails, or ``None`` when it passes.
    """
    request: urllib.request.Request = urllib.request.Request(
        f"https://crates.io/api/v1/crates/{name}",
        headers={"User-Agent": "tempest-rust-sdk-crate-audit"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        payload: dict[str, object] = json.load(response)
    crate: dict[str, object] = payload["crate"]  # type: ignore[assignment]
    stable: object = crate.get("max_stable_version")
    if not stable:
        return "no stable version"
    updated: datetime.date = datetime.date.fromisoformat(str(crate["updated_at"])[:10])
    age: int = (today - updated).days
    if age > MAX_AGE_DAYS:
        return f"last release {updated} ({age} days ago)"
    return None


def main() -> None:
    """Audit every planned crate and exit 1 if any fails."""
    today: datetime.date = datetime.date.today()
    failures: list[str] = []
    for name in PLANNED_CRATES:
        reason: str | None = audit(name, today)
        print(f"{'FAIL' if reason else 'ok  '} {name}{f': {reason}' if reason else ''}")
        if reason:
            failures.append(name)
    if failures:
        print(f"\n{len(failures)} crate(s) fail the support rule: {', '.join(failures)}")
        sys.exit(1)


if __name__ == "__main__":
    main()
