"""Fail when a source, test or script file passes 1000 lines.

A file that long is hard to change and to review: split it by
responsibility. Covers every ``.rs`` under ``crates/`` and every ``.py``
under ``scripts/``; ``target/`` is skipped.

    python3 scripts/check_sizes.py
"""

import pathlib
import sys

ROOT: pathlib.Path = pathlib.Path(__file__).resolve().parent.parent
"""The repository root."""

LIMIT: int = 1000
"""The most lines a file may have."""

PATTERNS: tuple[tuple[str, str], ...] = (("crates", "*.rs"), ("scripts", "*.py"))
"""Each ``(directory, glob)`` the check walks."""


def oversized() -> list[tuple[int, pathlib.Path]]:
    """List the files over :data:`LIMIT`.

    Returns:
        list[tuple[int, pathlib.Path]]: ``(lines, path)``, largest first.
    """
    found: list[tuple[int, pathlib.Path]] = []
    for directory, glob in PATTERNS:
        for path in (ROOT / directory).rglob(glob):
            if "target" in path.relative_to(ROOT).parts:
                continue
            lines: int = len(path.read_text(encoding="utf-8").splitlines())
            if lines > LIMIT:
                found.append((lines, path.relative_to(ROOT)))
    return sorted(found, reverse=True)


def main() -> int:
    """Print the offenders and return the exit code.

    Returns:
        int: ``0`` when every file fits, ``1`` otherwise.
    """
    offenders: list[tuple[int, pathlib.Path]] = oversized()
    for lines, path in offenders:
        print(f"{path}: {lines} lines (limit {LIMIT})")
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(main())
