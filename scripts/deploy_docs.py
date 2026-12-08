"""Build the bilingual docs site once and push that build to ``gh-pages``.

Ported from ``tempest-fastapi-sdk``'s ``scripts/deploy_docs.py``. The
repository lives outside the ``7rc`` organization, so nothing here depends on
GitHub Actions: ``make docs-deploy`` runs it from a clean checkout of
``origin/main`` and GitHub Pages serves the branch ("Deploy from a branch:
gh-pages /").

``mkdocs gh-deploy`` would build and push in one call, but then the tree that
reaches the branch is a second build nobody inspected. Here the site is built
once, with the same ``mkdocs build --strict`` as ``make docs``, both locales
are checked in that directory, and ``ghp-import`` (the library
``mkdocs gh-deploy`` uses underneath) commits exactly that directory to
``gh-pages``. ``--dry-run`` stops after the checks.

    python3 scripts/deploy_docs.py [--dry-run]
"""

import argparse
import pathlib
import shlex
import subprocess
import sys
import tempfile
from collections.abc import Sequence

ROOT: pathlib.Path = pathlib.Path(__file__).resolve().parent.parent
"""The repository root."""

PAGES_BRANCH: str = "gh-pages"
"""Branch GitHub Pages serves from."""

LOCALE_INDEXES: tuple[str, ...] = ("index.html", "en/index.html")
"""Pages both ``mkdocs-static-i18n`` locales must produce.

PT-BR at the site root, EN-US under ``/en/``.
"""

DOCS_ENV: tuple[str, ...] = (
    "uv",
    "run",
    "--isolated",
    "--no-project",
    "--with-requirements",
    "docs/requirements.txt",
)
"""The throwaway environment ``make docs`` builds in."""

GHP_IMPORT: str = "ghp-import>=2.1.0"
"""The requirement ``mkdocs`` itself pins for ``gh-deploy``."""


class RefusedError(Exception):
    """A check refused the deploy or the release; the message says why."""


def run(argv: Sequence[str], *, capture: bool = False) -> str:
    """Run a command at the repository root and stop on failure.

    Args:
        argv (Sequence[str]): The command.
        capture (bool): Capture and return stdout instead of streaming it.

    Returns:
        str: The stripped standard output when captured, else ``""``.

    Raises:
        RefusedError: If the command exits non-zero.
    """
    print(f"$ {shlex.join(argv)}", flush=True)
    completed: subprocess.CompletedProcess[str] = subprocess.run(
        list(argv), cwd=ROOT, capture_output=capture, text=True, check=False
    )
    if completed.returncode != 0:
        raise RefusedError(f"`{shlex.join(argv)}` exited {completed.returncode}.")
    return completed.stdout.strip() if capture else ""


def missing_locales(site: pathlib.Path) -> list[str]:
    """List the locale index pages absent from a built site.

    Args:
        site (pathlib.Path): The built site directory.

    Returns:
        list[str]: Each entry of ``LOCALE_INDEXES`` that was not built.
    """
    return [page for page in LOCALE_INDEXES if not (site / page).is_file()]


def require_main() -> str:
    """Require a clean tree whose ``HEAD`` is ``origin/main``.

    Returns:
        str: The ``HEAD`` commit, used in the ``gh-pages`` commit message.

    Raises:
        RefusedError: If the tree is dirty or ``HEAD`` is not ``origin/main``.
    """
    if run(["git", "status", "--porcelain"], capture=True):
        raise RefusedError("Working tree dirty. Deploy from a clean checkout of main.")
    run(["git", "fetch", "--quiet", "origin", "main"])
    head: str = run(["git", "rev-parse", "HEAD"], capture=True)
    main: str = run(["git", "rev-parse", "FETCH_HEAD"], capture=True)
    if head != main:
        raise RefusedError(
            f"HEAD is {head[:12]} but origin/main is {main[:12]}. "
            "The site publishes what is on main: push or pull first."
        )
    return head


def deploy(*, dry_run: bool) -> None:
    """Build the site once, check both locales, and push it to ``gh-pages``.

    Args:
        dry_run (bool): Build and check; skip the push.

    Raises:
        RefusedError: If a check refuses or a command fails.
    """
    head: str = require_main()
    with tempfile.TemporaryDirectory(prefix="tempest-rust-docs-site-") as scratch:
        site: pathlib.Path = pathlib.Path(scratch) / "site"
        run([*DOCS_ENV, "mkdocs", "build", "--strict", "--site-dir", str(site)])
        missing: list[str] = missing_locales(site)
        if missing:
            raise RefusedError(f"The build has no {missing}: a locale did not build.")
        pages: int = sum(1 for _ in site.rglob("*.html"))
        print(f"  built {pages} HTML pages, both locales")
        if dry_run:
            print(f"  DRY_RUN: skipping the push to {PAGES_BRANCH}")
            return
        run(
            [
                *DOCS_ENV,
                "--with",
                GHP_IMPORT,
                "ghp-import",
                "--no-jekyll",
                "--push",
                "--force",
                "--remote",
                "origin",
                "--branch",
                PAGES_BRANCH,
                "--message",
                f"docs: deploy {head[:12]}",
                str(site),
            ]
        )


def main(argv: Sequence[str] | None = None) -> int:
    """Deploy the docs, or explain why not.

    Args:
        argv (Sequence[str] | None): Arguments; ``sys.argv[1:]`` when None.

    Returns:
        int: ``0`` on success, ``1`` when a check refused.
    """
    parser: argparse.ArgumentParser = argparse.ArgumentParser(
        description="Build the docs site once and push it to gh-pages."
    )
    parser.add_argument("--dry-run", action="store_true")
    args: argparse.Namespace = parser.parse_args(
        list(sys.argv[1:] if argv is None else argv)
    )
    try:
        deploy(dry_run=args.dry_run)
    except RefusedError as error:
        print(f"\nREFUSED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
