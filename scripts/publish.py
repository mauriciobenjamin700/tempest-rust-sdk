"""Publish both crates to crates.io and tag the release, from this machine.

The repository lives outside the ``7rc`` organization, so nothing here
depends on GitHub Actions. ``make publish`` runs it from a clean checkout of
``origin/main`` whose workspace version already holds the release.

Every check runs before anything leaves the machine: clean tree, ``HEAD`` on
``origin/main``, a ``CHANGELOG.md`` entry for the version, a tag that does
not exist yet, and the full ``make check`` gate. Then
``cargo publish --workspace`` uploads ``tempest-rust-sdk-macros`` and
``tempest-rust-sdk`` in dependency order, and the annotated ``vX.Y.Z`` tag is
pushed last. ``--dry-run`` packages and builds both crates against each other
without uploading, and needs no token.

A crates.io release cannot be deleted or replaced, only yanked: that is why
the gate runs every time, including on the dry run.

Cargo builds each package from its own archive before the upload, with every
feature on: a file the archive lacks only fails there, never in the checkout.

The main crate excludes ``/tests/`` (7 MB of contract fixtures no consumer
needs), so cargo prints one ``ignoring test`` warning per test target while
packaging. They are expected.

    python3 scripts/publish.py [--dry-run]
"""

import argparse
import os
import pathlib
import re
import sys
import tomllib
from collections.abc import Sequence
from typing import Any

from deploy_docs import ROOT, RefusedError, require_main, run

CREDENTIALS: tuple[pathlib.Path, ...] = (
    pathlib.Path.home() / ".cargo" / "credentials.toml",
    pathlib.Path.home() / ".cargo" / "credentials",
)
"""Where ``cargo login`` stores the crates.io token."""

TOKEN_ENV: str = "CARGO_REGISTRY_TOKEN"
"""Environment variable cargo reads the token from, before the files."""


def workspace_version() -> str:
    """Read the version every crate of the workspace inherits.

    Returns:
        str: ``workspace.package.version`` from the root ``Cargo.toml``.
    """
    manifest: dict[str, Any] = tomllib.loads((ROOT / "Cargo.toml").read_text())
    version: str = manifest["workspace"]["package"]["version"]
    return version


def require_changelog(version: str) -> None:
    """Require a ``CHANGELOG.md`` heading for the version.

    Args:
        version (str): The release, without the ``v``.

    Raises:
        RefusedError: If no ``## [X.Y.Z] — date`` heading exists.
    """
    heading: re.Pattern[str] = re.compile(
        rf"^## \[{re.escape(version)}\] — \d{{4}}-\d{{2}}-\d{{2}}$", re.MULTILINE
    )
    if not heading.search((ROOT / "CHANGELOG.md").read_text()):
        raise RefusedError(
            f"CHANGELOG.md has no `## [{version}] — YYYY-MM-DD` heading."
        )


def require_new_tag(tag: str) -> None:
    """Require a tag that exists neither locally nor on ``origin``.

    Args:
        tag (str): The release tag, ``vX.Y.Z``.

    Raises:
        RefusedError: If the tag already exists.
    """
    local: str = run(["git", "tag", "--list", tag], capture=True)
    remote: str = run(["git", "ls-remote", "--tags", "origin", tag], capture=True)
    if local or remote:
        raise RefusedError(f"Tag {tag} already exists: bump the workspace version.")


def require_token() -> None:
    """Require a crates.io token before a real upload.

    Raises:
        RefusedError: If neither ``cargo login`` nor the environment set one.
    """
    if os.environ.get(TOKEN_ENV) or any(path.is_file() for path in CREDENTIALS):
        return
    raise RefusedError(
        f"No crates.io token: run `cargo login` or export {TOKEN_ENV} first."
    )


def publish(*, dry_run: bool) -> None:
    """Check the release, upload both crates and push the tag.

    Args:
        dry_run (bool): Package and build without uploading or tagging.

    Raises:
        RefusedError: If a check refuses or a command fails.
    """
    head: str = require_main()
    version: str = workspace_version()
    tag: str = f"v{version}"
    print(f"  releasing {tag} from {head[:12]}")
    require_changelog(version)
    require_new_tag(tag)
    if not dry_run:
        require_token()
    run(["make", "check"])
    run(
        [
            "cargo",
            "publish",
            "--workspace",
            "--all-features",
            *(["--dry-run"] if dry_run else []),
        ]
    )
    if dry_run:
        print(f"  DRY_RUN: nothing uploaded, {tag} not created")
        return
    run(["git", "tag", "--annotate", tag, "--message", f"Release {tag}"])
    run(["git", "push", "origin", tag])
    print(f"  published {tag}: https://crates.io/crates/tempest-rust-sdk/{version}")


def main(argv: Sequence[str] | None = None) -> int:
    """Publish the release, or explain why not.

    Args:
        argv (Sequence[str] | None): Arguments; ``sys.argv[1:]`` when None.

    Returns:
        int: ``0`` on success, ``1`` when a check refused.
    """
    parser: argparse.ArgumentParser = argparse.ArgumentParser(
        description="Publish both crates to crates.io and tag the release."
    )
    parser.add_argument("--dry-run", action="store_true")
    args: argparse.Namespace = parser.parse_args(
        list(sys.argv[1:] if argv is None else argv)
    )
    try:
        publish(dry_run=args.dry_run)
    except RefusedError as error:
        print(f"\nREFUSED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
