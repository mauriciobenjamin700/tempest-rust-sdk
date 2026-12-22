"""Rust names and rustdoc text."""

import re
import textwrap

KEYWORDS: frozenset[str] = frozenset(
    "abstract as async await become box break const continue do dyn else enum extern false "
    "final fn for gen if impl in let loop macro match mod move mut override priv pub ref "
    "return static struct trait true try type typeof unsafe unsized use virtual where while "
    "yield".split()
)
"""The words a Rust name needs ``r#`` for."""

UNUSABLE: frozenset[str] = frozenset({"self", "super", "crate", "Self", "extra", "new"})
"""The names a generated field cannot have, not even with ``r#``."""

WIDTH: int = 76
"""The columns of a documentation line, without the ``///``."""

_SPAN: re.Pattern[str] = re.compile(
    r"(`[^`]+`|\[[^\[\]<]+\]\(https?://[^\s()]+\)|https?://[^\s<>\[\]()`\"']+"
    r"|\*\*[^*<\[]+\*\*|(?<!\w)\*[^*<\[\s][^*<\[]*\*(?!\w))"
)
"""What :func:`prose` keeps as written: code, links and emphasis."""


class UnknownConstructError(Exception):
    """The Python module has something the generator was not taught."""


def identifier(name: str) -> str:
    """Spell a Python name as a Rust one.

    Args:
        name (str): A ``snake_case`` name.

    Returns:
        str: The same name, with ``r#`` when it is a keyword.

    Raises:
        UnknownConstructError: When Rust has no way to write it.
    """
    if name in UNUSABLE or not re.fullmatch(r"[a-z_][a-z0-9_]*", name):
        raise UnknownConstructError(f"no Rust spelling for the name {name!r}")
    return f"r#{name}" if name in KEYWORDS else name


def pascal(name: str) -> str:
    """Turn ``UPPER_SNAKE`` or ``snake_case`` into ``PascalCase``.

    Args:
        name (str): The name.

    Returns:
        str: ``BR_CPF`` as ``BrCpf``.

    Raises:
        UnknownConstructError: When the result is not a Rust identifier.
    """
    joined: str = "".join(part[:1].upper() + part[1:].lower() for part in name.split("_"))
    if not re.fullmatch(r"[A-Z][A-Za-z0-9]*", joined) or joined == "Self":
        raise UnknownConstructError(f"no Rust variant for the name {name!r}")
    return joined


def literal(text: str) -> str:
    """Write a Rust string literal.

    Args:
        text (str): The value.

    Returns:
        str: The literal, quotes included.
    """
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def prose(text: str) -> str:
    """Escape one paragraph so rustdoc prints it as plain text.

    Args:
        text (str): The paragraph as the document wrote it.

    Returns:
        str: One line of Markdown: code, links and emphasis kept, a bare URL
        made a link, a heading made bold, and every other character Markdown
        or rustdoc would read escaped.
    """
    collapsed: str = " ".join(text.split())
    heading: re.Match[str] | None = re.fullmatch(r"#+ ([^*`]+)", collapsed)
    if heading:
        return f"**{heading[1]}**"
    pieces: list[str] = []
    for index, piece in enumerate(_SPAN.split(collapsed)):
        if index % 2 == 0:
            pieces.append(re.sub(r"([\\\[\]<>*`~|])", r"\\\1", piece))
        elif piece[0] in "`[*":
            pieces.append(piece)
        else:
            link: str = piece.rstrip(".,;:")
            pieces.append(f"<{link}>{piece[len(link) :]}")
    return "".join(pieces)


def _lines(paragraph: str, first: str, rest: str, width: int) -> list[str]:
    """Wrap an escaped paragraph, no line starting as a Markdown block.

    Args:
        paragraph (str): The text.
        first (str): What the first line starts with (``"- "`` for an item).
        rest (str): What the others start with.
        width (int): The columns available.

    Returns:
        list[str]: The lines.
    """
    wrapped: list[str] = textwrap.wrap(
        paragraph,
        width,
        initial_indent=first,
        subsequent_indent=rest,
        break_long_words=False,
        break_on_hyphens=False,
    )
    lines: list[str] = []
    for index, line in enumerate(wrapped):
        indent: str = first if index == 0 else rest
        body: str = line[len(indent) :]
        body = re.sub(r"^([-+#=])", r"\\\1", body)
        body = re.sub(r"^(\d+)([.)])(\s|$)", r"\1\\\2\3", body)
        lines.append(indent + body)
    return lines


def doc(paragraphs: list[str], indent: str = "", items: list[str] | None = None) -> list[str]:
    """Write a ``///`` block.

    Args:
        paragraphs (list[str]): Escaped paragraphs, the first one the summary.
        indent (str): What comes before each ``///``.
        items (list[str] | None): Escaped list items after the paragraphs.

    Returns:
        list[str]: The lines, a blank ``///`` between blocks.
    """
    width: int = WIDTH - len(indent)
    blocks: list[list[str]] = []
    for paragraph in paragraphs:
        listed: list[str] = re.split(r"(?:^| )- (?=[`\[])", paragraph)
        if len(listed) > 1 and not listed[0]:
            blocks.append([line for item in listed[1:] for line in _lines(item, "- ", "  ", width)])
        elif paragraph:
            blocks.append(_lines(paragraph, "", "", width))
    if items:
        blocks.append([line for item in items for line in _lines(item, "- ", "  ", width)])
    lines: list[str] = []
    for index, block in enumerate(blocks):
        if index:
            lines.append(f"{indent}///")
        lines.extend(f"{indent}/// {line}" for line in block)
    return lines


def paragraphs_of(text: str) -> list[str]:
    """Split a docstring into escaped paragraphs.

    Args:
        text (str): The dedented docstring, or part of it.

    Returns:
        list[str]: Its paragraphs, blank ones dropped.
    """
    return [prose(block) for block in re.split(r"\n\s*\n", text) if block.strip()]
