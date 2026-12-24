"""MkDocs hook: hide from the site the lines rustdoc hides from its reader.

A page of ``docs/`` is also a set of doctests (the ``docs_examples`` module of
``lib.rs``), so a Rust block starts with the ``# `` lines rustdoc needs to
compile it and drops from its own output. MkDocs knows nothing about them and
printed them: the reader saw a hundred lines of ``# mod product {`` before the
code, and copying the block gave something that does not compile.

The examples below run in ``make docs``.
"""

from __future__ import annotations

import re

RUST_BLOCK: re.Pattern[str] = re.compile(
    r"^(?P<fence>[ ]*```)rust\n(?P<code>.*?)^(?P=fence)$", re.DOTALL | re.MULTILINE
)


def visible_code(code: str) -> str:
    """Drop the lines rustdoc hides and unescape the ones it does not.

    The rule is rustdoc's: a line that is ``#`` or starts with ``# `` is
    hidden, ``##`` at the start stands for a literal ``#``, and an attribute
    (``#[derive(...)]``) is code.

    >>> visible_code("# mod product {\\n#[derive(Debug)]\\nstruct A;\\n# }\\n")
    '#[derive(Debug)]\\nstruct A;\\n'
    >>> visible_code("#\\n    # let hidden = 1;\\n    ## shown\\n")
    '    # shown\\n'

    Args:
        code (str): The body of a Rust fence.

    Returns:
        str: What the reader sees, with no blank lines left at the start.
    """
    kept: list[str] = []
    for line in code.splitlines(keepends=True):
        text: str = line.strip()
        if text == "#" or text.startswith("# "):
            continue
        kept.append(line.replace("##", "#", 1) if text.startswith("##") else line)
    return re.sub(r"\A(?:[ ]*\n)+", "", "".join(kept))


def on_page_markdown(markdown: str, **_: object) -> str:
    """Rewrite every Rust fence of a page before MkDocs renders it.

    >>> print(on_page_markdown("Text\\n\\n```rust\\n# fn main() {\\nrun();\\n# }\\n```"))
    Text
    <BLANKLINE>
    ```rust
    run();
    ```
    >>> on_page_markdown("```bash\\n# a shell comment\\n```")
    '```bash\\n# a shell comment\\n```'

    Args:
        markdown (str): The page source.
        **_ (object): The rest of the event (page, config, files), unused.

    Returns:
        str: The page source with the hidden lines gone.
    """
    return RUST_BLOCK.sub(
        lambda block: (
            f"{block['fence']}rust\n{visible_code(block['code'])}{block['fence']}"
        ),
        markdown,
    )
