"""Read ``client.py`` through its syntax tree and write its methods in Rust."""

import ast
import dataclasses
import re
from typing import Any

from pydantic import BaseModel

from payment_codegen.providers import Provider
from payment_codegen.schemas import Schemas
from payment_codegen.text import (
    UnknownConstructError,
    doc,
    identifier,
    literal,
    paragraphs_of,
    pascal,
    prose,
)
from payment_codegen.writes import Key, Writes, check_writes

ARGUMENTS: dict[str, tuple[str, str, str]] = {
    "str": ("&str", "String", ""),
    "EmailStr": ("&str", "String", ""),
    "int": ("i64", "i64", ""),
    "float": ("f64", "f64", ""),
    "bool": ("bool", "bool", ""),
    "UUID": ("Uuid", "Uuid", "use uuid::Uuid;"),
    "datetime": ("DateTime<Utc>", "DateTime<Utc>", "use chrono::{DateTime, Utc};"),
}
"""Annotation of a path, query, header or form argument to its Rust type as a
method argument, as a field of the optional ones, and the ``use`` it needs."""

PLACES: dict[str, str] = {"params": "query", "headers": "header", "data": "form"}
"""The local dictionary of the Python method to the ``Call`` method."""

_SECTION: re.Pattern[str] = re.compile(r"^(Args|Returns|Raises):$", re.MULTILINE)


@dataclasses.dataclass
class Argument:
    """An argument sent in the query, a header or a form.

    Attributes:
        name (str): The Python name.
        annotation (str): The Python annotation, ``None`` taken out.
        required (bool): Whether it has no default.
        place (str): The ``Call`` method: ``query``, ``header`` or ``form``.
        wire (str): Its name in the request.
    """

    name: str
    annotation: str
    required: bool
    place: str
    wire: str


@dataclasses.dataclass
class Operation:
    """One method of the client.

    Attributes:
        name (str): The method.
        route (str): The path, a ``{name}`` per path argument.
        collapsed (bool): Whether Python writes the route with two leading
            slashes, which makes ``httpx`` drop its first segment.
        method (str): The HTTP method.
        segments (list[tuple[str, str]]): Path arguments and annotations.
        arguments (list[Argument]): The others, in the order they are sent.
        files (list[tuple[str, str]]): File arguments and their form names.
        body (str): The annotation of the body, or nothing.
        body_required (bool): Whether the body has no default.
        returns (str): The annotation of the result.
        summary (str): The docstring up to its first section.
        notes (dict[str, str]): Argument to its documentation.
        statuses (str): The error statuses the document lists.
    """

    name: str
    route: str = ""
    collapsed: bool = False
    method: str = ""
    segments: list[tuple[str, str]] = dataclasses.field(default_factory=list)
    arguments: list[Argument] = dataclasses.field(default_factory=list)
    files: list[tuple[str, str]] = dataclasses.field(default_factory=list)
    body: str = ""
    body_required: bool = True
    returns: str = ""
    summary: str = ""
    notes: dict[str, str] = dataclasses.field(default_factory=dict)
    statuses: str = ""

    @property
    def optional(self) -> list[Argument]:
        """The arguments that go in the ``Params`` struct."""
        return [argument for argument in self.arguments if not argument.required]

    @property
    def params(self) -> str:
        """The name of the ``Params`` struct."""
        return f"{pascal(self.name)}Params"


def _source(node: ast.AST | None) -> str:
    """Write a node back as one line of source.

    Args:
        node (ast.AST | None): The node.

    Returns:
        str: The source, empty for ``None``.
    """
    return ast.unparse(node) if node is not None else ""


class Client:
    """Every operation of one provider."""

    def __init__(self, source: str, provider: Provider, schemas: Schemas) -> None:
        """Read the module.

        Args:
            source (str): The text of the Python ``client`` module.
            provider (Provider): The reviewed tables.
            schemas (Schemas): The types of the same provider.
        """
        self.provider: Provider = provider
        self.schemas: Schemas = schemas
        self.base_url: str = ""
        self.summary: str = ""
        self.operations: list[Operation] = []
        for node in ast.parse(source).body:
            if isinstance(node, ast.AnnAssign) and _source(node.target) == "DEFAULT_BASE_URL":
                self.base_url = ast.literal_eval(node.value or ast.Constant(""))
            elif isinstance(node, ast.ClassDef):
                if node.name != provider.client or self.operations:
                    raise UnknownConstructError(f"class {node.name}")
                self.summary = ast.get_docstring(node) or ""
                self.operations = [
                    self._operation(method)
                    for method in node.body
                    if isinstance(method, ast.AsyncFunctionDef)
                ]
        if not self.base_url or not self.operations:
            raise UnknownConstructError(f"no client in {provider.name}")
        self.writes: Writes = check_writes(
            provider.name, {operation.name: operation.method for operation in self.operations}
        )
        for operation in self.operations:
            key: Key | None = self.writes.keyed.get(operation.name)
            if key and key.name not in self._names(operation, key.place):
                raise UnknownConstructError(f"{operation.name}: no {key.place} {key.name}")

    def _names(self, operation: Operation, place: str) -> set[str]:
        """What an operation can send in one place.

        Args:
            operation (Operation): The operation.
            place (str): ``query``, ``header``, ``form`` or ``body``.

        Returns:
            set[str]: The names in the request; for a body that is a union,
            the ones every shape has.
        """
        if place != "body":
            return {argument.wire for argument in operation.arguments if argument.place == place}
        shapes: tuple[type[BaseModel], ...] = self.schemas.unions.get(operation.body, ())
        if operation.body in self.schemas.models:
            shapes = (self.schemas.models[operation.body],)
        names: list[set[str]] = [
            {field.serialization_alias or name for name, field in shape.model_fields.items()}
            for shape in shapes
        ]
        return set.intersection(*names) if names else set()

    def repeats(self, operation: Operation, args: dict[str, Any]) -> bool:
        """Whether a call is sent again after a failure.

        Args:
            operation (Operation): The operation.
            args (dict[str, Any]): The JSON arguments, by Python name.

        Returns:
            bool: What the tables of :mod:`payment_codegen.writes` say.
        """
        key: Key | None = self.writes.keyed.get(operation.name)
        if key is None:
            return operation.name not in self.writes.once
        sent: dict[str, Any] = (
            args["body"]
            if key.place == "body"
            else {x.wire: args[x.name] for x in operation.arguments if x.name in args}
        )
        value: Any = sent.get(key.name)
        text: str = str(value).lower() if isinstance(value, bool) else str(value or "")
        return text == key.value if key.value else bool(text)

    def _operation(self, node: ast.AsyncFunctionDef) -> Operation:
        """Read one method.

        Args:
            node (ast.AsyncFunctionDef): The method.

        Returns:
            Operation: What it does.

        Raises:
            UnknownConstructError: For a statement not listed here.
        """
        if node.decorator_list or node.args.vararg or node.args.kwarg:
            raise UnknownConstructError(f"{node.name}: signature")
        operation: Operation = Operation(node.name, returns=_source(node.returns))
        path_types: dict[str, str] = {
            argument.arg: _source(argument.annotation) for argument in node.args.args[1:]
        }
        types: dict[str, tuple[str, bool]] = {
            argument.arg: (_source(argument.annotation), default is None)
            for argument, default in zip(node.args.kwonlyargs, node.args.kw_defaults, strict=True)
        }
        self._document(operation, ast.get_docstring(node) or "")
        for statement in node.body[1:]:
            if not self._statement(operation, statement, path_types, types):
                raise UnknownConstructError(f"{node.name}: {_source(statement)}")
        used: set[str] = {argument.name for argument in operation.arguments}
        used |= {name for name, _ in operation.files}
        if operation.body:
            used.add("body")
        if used != set(types) or [name for name, _ in operation.segments] != list(path_types):
            raise UnknownConstructError(f"{node.name}: an argument is not sent once")
        for place in PLACES.values():
            order: list[bool] = [x.required for x in operation.arguments if x.place == place]
            if order != sorted(order, reverse=True):
                raise UnknownConstructError(f"{node.name}: a required {place} after an optional")
        return operation

    def _document(self, operation: Operation, text: str) -> None:
        """Split a Google docstring.

        Args:
            operation (Operation): Where to keep it.
            text (str): The docstring, dedented.
        """
        parts: list[str] = _SECTION.split(text)
        operation.summary = parts[0]
        sections: dict[str, str] = dict(zip(parts[1::2], parts[2::2], strict=True))
        for match in re.finditer(
            r"^    (\w+) \(.*?\): (.*?)(?=^    \w+ \(|\Z)",
            sections.get("Args", ""),
            re.MULTILINE | re.DOTALL,
        ):
            operation.notes[match[1]] = re.sub(
                r"\s*Omitted from the \w+(?: \w+)? when None\.|\s*Omitted when None\.",
                "",
                " ".join(match[2].split()),
            )
        found: re.Match[str] | None = re.search(
            r"documents\s+((?:\d+|default)(?:,\s+(?:\d+|default))*)", sections.get("Raises", "")
        )
        operation.statuses = " ".join(found[1].split()) if found else ""

    def _statement(
        self,
        operation: Operation,
        node: ast.stmt,
        path_types: dict[str, str],
        types: dict[str, tuple[str, bool]],
    ) -> bool:
        """Read one statement of a method.

        Args:
            operation (Operation): What was read so far.
            node (ast.stmt): The statement.
            path_types (dict[str, str]): Annotation of each path argument.
            types (dict[str, tuple[str, bool]]): Annotation of the others and
                whether each is required.

        Returns:
            bool: Whether the statement is one the generator knows.
        """
        text: str = _source(node)
        if isinstance(node, ast.Assign) and _source(node.targets[0]) == "path":
            return self._route(operation, node.value, path_types)
        if text in {
            "params: dict[str, Any] = {}",
            "headers: dict[str, str] = {}",
            "data: dict[str, Any] = {}",
            "files: dict[str, Any] = {}",
            "response.raise_for_status()",
        }:
            return True
        if text in {"payload = _dump(body)", "payload = None if body is None else _dump(body)"}:
            annotation, operation.body_required = types["body"]
            operation.body = annotation.removesuffix(" | None")
            return operation.body_required == (text == "payload = _dump(body)")
        sent: re.Match[str] | None = re.fullmatch(
            r"(?:if (\w+) is not None:\n    )?(params|headers|data)\['([^']+)'\] = "
            r"(_param|str)\((\w+)\)",
            text,
        )
        if sent:
            guard, place, wire, convert, name = sent.groups()
            annotation, required = types[name]
            operation.arguments.append(
                Argument(name, annotation.removesuffix(" | None"), required, PLACES[place], wire)
            )
            return (guard is None) == required and (convert == "str") == (place == "headers")
        attached: re.Match[str] | None = re.fullmatch(r"files\['([^']+)'\] = (\w+)", text)
        if attached:
            operation.files.append((attached[2], attached[1]))
            return types[attached[2]] == ("bytes", True)
        if text.startswith("response = await self._client.request("):
            return self._request(operation, node)
        if isinstance(node, ast.Return):
            kinds: dict[str, str] = {
                "None": "return None",
                "bytes": "return response.content",
            }
            expected: str = f"return _validate({operation.returns}, response.json())"
            return text == kinds.get(operation.returns, expected)
        return False

    @staticmethod
    def _route(operation: Operation, value: ast.expr, path_types: dict[str, str]) -> bool:
        """Read the path of a request.

        Args:
            operation (Operation): Where to keep it.
            value (ast.expr): A string or an f-string.
            path_types (dict[str, str]): Annotation of each path argument.

        Returns:
            bool: Whether it is made of text and escaped arguments only.
        """
        pieces: list[ast.expr] = value.values if isinstance(value, ast.JoinedStr) else [value]
        route: str = ""
        for piece in pieces:
            if isinstance(piece, ast.Constant) and "{" not in str(piece.value):
                route += str(piece.value)
                continue
            found: re.Match[str] | None = re.fullmatch(
                r"_path_param\((\w+)\)",
                _source(piece.value) if isinstance(piece, ast.FormattedValue) else "",
            )
            if not found:
                return False
            operation.segments.append((found[1], path_types[found[1]]))
            route += "{" + found[1] + "}"
        operation.collapsed = route.startswith("//")
        operation.route = "/" + route.lstrip("/")
        return True

    @staticmethod
    def _request(operation: Operation, node: ast.stmt) -> bool:
        """Read the call that sends the request.

        Args:
            operation (Operation): Where to keep the method.
            node (ast.stmt): The assignment of the response.

        Returns:
            bool: Whether it sends exactly what the method prepared.
        """
        call: ast.expr = node.value.value  # type: ignore[attr-defined]
        if not isinstance(call, ast.Call) or not isinstance(call.args[0], ast.Constant):
            return False
        operation.method = str(call.args[0].value)
        prepared: set[str] = {f"{x.place}" for x in operation.arguments}
        expected: set[str] = {f"{key}={key}" for key, value in PLACES.items() if value in prepared}
        if operation.files:
            expected.add("files=files")
        if operation.body:
            expected.add("json=payload")
        passed: set[str] = {f"{x.arg}={_source(x.value)}" for x in call.keywords}
        return _source(call.args[1]) == "path" and passed == expected

    def bodies(self) -> set[str]:
        """The generated types sent as a body."""
        known: set[str] = {*self.schemas.models, *self.schemas.unions}
        return {operation.body for operation in self.operations if operation.body in known}

    def results(self, operation: Operation) -> set[str]:
        """The generated types an operation takes or answers.

        Args:
            operation (Operation): The operation.

        Returns:
            set[str]: Their names.
        """
        texts: str = " ".join(
            [
                operation.returns,
                operation.body,
                *(annotation for _, annotation in operation.segments),
                *(argument.annotation for argument in operation.arguments),
            ]
        )
        return {name for name in re.findall(r"\w+", texts) if name in self.schemas.items}

    def argument_enums(self) -> list[str]:
        """The enums sent as text, sorted."""
        annotations: set[str] = {
            annotation for x in self.operations for _, annotation in x.segments
        } | {argument.annotation for x in self.operations for argument in x.arguments}
        return sorted(annotations & set(self.schemas.enums))

    def module(self, operation: Operation) -> str:
        """The file an operation goes in.

        Args:
            operation (Operation): The operation.

        Returns:
            str: The module, from the first meaningful segment of the route.
        """
        segments: list[str] = [
            segment
            for segment in operation.route.split("/")
            if segment and not re.fullmatch(r"api|v\d+|\{\w+\}", segment)
        ]
        first: str = segments[0]
        if first in self.provider.nested:
            first = segments[1]
        return self.provider.modules.get(first, first).replace("-", "_")

    def _argument(self, annotation: str, uses: set[str]) -> tuple[str, str]:
        """The Rust types of a path, query, header or form argument.

        Args:
            annotation (str): The Python annotation.
            uses (set[str]): Where to record the ``use`` lines.

        Returns:
            tuple[str, str]: As a method argument, and as an optional field.
        """
        if annotation in self.schemas.enums:
            uses.add(f"use {self.schemas.path}::{annotation};")
            return annotation, annotation
        if annotation not in ARGUMENTS:
            raise UnknownConstructError(f"an argument of type {annotation}")
        argument, field, use = ARGUMENTS[annotation]
        if use:
            uses.add(use)
        return argument, field

    def _result(self, annotation: str, uses: set[str]) -> str:
        """The Rust type of a result.

        Args:
            annotation (str): The Python annotation.
            uses (set[str]): Where to record the ``use`` lines.

        Returns:
            str: The type.
        """
        if annotation == "None":
            return "()"
        if annotation == "bytes":
            uses.add("use axum::body::Bytes;")
            return "Bytes"
        if annotation == "Any":
            uses.add("use serde_json::Value;")
            return "Value"
        if annotation == "dict[str, Any]":
            uses.add("use serde_json::{Map, Value};")
            return "Map<String, Value>"
        listed: re.Match[str] | None = re.fullmatch(r"list\[(\w+)\]", annotation)
        if listed:
            return f"Vec<{self._result(listed[1], uses)}>"
        if annotation in self.schemas.items:
            uses.add(f"use {self.schemas.path}::{annotation};")
            return annotation
        raise UnknownConstructError(f"a result of type {annotation}")

    def params(self, operation: Operation, uses: set[str]) -> list[str]:
        """Declare the optional arguments of an operation.

        Args:
            operation (Operation): The operation, with at least one.
            uses (set[str]): Where to record the ``use`` lines.

        Returns:
            list[str]: The declaration, without the macro call.
        """
        if operation.params in self.schemas.items:
            raise UnknownConstructError(f"the name {operation.params} is taken")
        lines: list[str] = [
            f"    /// The optional arguments of `{self.provider.client}::{operation.name}`.",
            f"    {operation.params} {{",
        ]
        for argument in operation.optional:
            _, field = self._argument(argument.annotation, uses)
            note: str = operation.notes.get(argument.name, "") or f"`{argument.wire}`."
            lines += doc([prose(note)], "        ")
            lines.append(
                f"        {argument.place} {identifier(argument.name)}: {field}"
                f" = {literal(argument.wire)};"
            )
        lines.append("    }")
        return lines

    def method(self, operation: Operation, uses: set[str]) -> list[str]:
        """Write the method of an operation.

        Args:
            operation (Operation): The operation.
            uses (set[str]): Where to record the ``use`` lines.

        Returns:
            list[str]: The method, inside its ``impl`` block.
        """
        signature: list[str] = []
        noted: list[str] = []
        segments: list[str] = []
        for name, annotation in operation.segments:
            rust, _ = self._argument(annotation, uses)
            signature.append(f"{identifier(name)}: {rust}")
            segments.append(f"&{identifier(name)}")
            noted.append(name)
        chain: str = ""
        for argument in operation.arguments:
            if argument.required:
                rust, _ = self._argument(argument.annotation, uses)
                name = identifier(argument.name)
                signature.append(f"{name}: {rust}")
                chain += f".{argument.place}({literal(argument.wire)}, Some(&{name}))"
                noted.append(argument.name)
        for name, wire in operation.files:
            uses.add("use crate::http_client::FilePart;")
            signature.append(f"{identifier(name)}: &FilePart")
            chain += f".file({literal(wire)}, {identifier(name)})"
            noted.append(name)
        if operation.optional:
            signature.append(f"params: &{operation.params}")
            chain += ".params(params)"
        if operation.body:
            rust = self._result(operation.body, uses)
            if operation.body_required:
                signature.append(f"body: &{rust}")
                chain += ".object(body)" if rust == "Map<String, Value>" else ".body(body)"
            elif rust == "Map<String, Value>":
                raise UnknownConstructError(f"{operation.name}: an optional body with no schema")
            else:
                signature.append(f"body: Option<&{rust}>")
                uses.add("use crate::integrations::wire::WireField;")
                chain += ".optional_body(body.map(|body| body as &dyn WireField))"
        key: Key | None = self.writes.keyed.get(operation.name)
        sending: str = ""
        if operation.name in self.writes.once:
            chain += ".once()"
            sending = "Sent once, whatever the retry policy says."
        elif key:
            uses.add("use crate::integrations::payment::api::Key;")
            wanted: str = f", {literal(key.value)}" if key.value else ""
            kind: str = "Flag" if key.value else pascal(key.place)
            chain += f".once_without(&Key::{kind}({literal(key.name)}{wanted}))"
            sent: str = f"`{key.name}={key.value}`" if key.value else f"`{key.name}`"
            sending = f"Sent again after a failure only when {sent} is there."
        result: str = self._result(operation.returns, uses)
        items: list[str] = [
            f"`{name}`: {prose(operation.notes[name])}"
            for name in noted
            if operation.notes.get(name) and "The " + name + " value." != operation.notes[name]
        ]
        statuses: str = (
            f" The document lists {operation.statuses}." if operation.statuses else ""
        )
        lines: list[str] = doc(paragraphs_of(operation.summary), "    ", items)
        if sending:
            lines += ["    ///", *doc([sending], "    ")]
        lines += [
            "    ///",
            "    /// # Errors",
            "    ///",
            *doc([f"See [`{self.provider.client}`].{statuses}"], "    "),
            f"    pub async fn {identifier(operation.name)}(&self, {', '.join(signature)})"
            f" -> Result<{result}, PaymentClientError> {{",
            f"        let call: Call = Call::new(Method::{operation.method},"
            f" {literal(operation.route)}, &[{', '.join(segments)}]){chain};",
        ]
        ending: dict[str, str] = {
            "()": "self.api.send(call).await.map(|_| ())",
            "Bytes": "self.api.send(call).await.map(Answer::bytes)",
            "Map<String, Value>": "self.api.send(call).await?.object()",
        }
        if result == "Bytes":
            uses.add("use crate::integrations::payment::api::Answer;")
        lines += [
            "        " + ending.get(result, "self.api.send(call).await?.json()"),
            "    }",
            "",
        ]
        return lines
