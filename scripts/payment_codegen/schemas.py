"""Read ``schemas.py`` through Pydantic and declare it in Rust."""

import dataclasses
import datetime
import decimal
import enum
import inspect
import json
import types
import typing
import uuid
from typing import Any

import annotated_types
from pydantic import BaseModel, EmailStr
from pydantic.fields import FieldInfo

from payment_codegen.providers import SUSPECT, Provider
from payment_codegen.text import (
    UnknownConstructError,
    doc,
    identifier,
    literal,
    paragraphs_of,
    pascal,
)

SCALARS: dict[Any, tuple[str, str]] = {
    str: ("String", ""),
    int: ("i64", ""),
    float: ("f64", ""),
    bool: ("bool", ""),
    Any: ("Value", "use serde_json::Value;"),
    datetime.datetime: ("DateTime<Utc>", "use chrono::{DateTime, Utc};"),
    datetime.date: ("NaiveDate", "use chrono::NaiveDate;"),
    uuid.UUID: ("Uuid", "use uuid::Uuid;"),
    decimal.Decimal: ("Decimal", "use crate::decimal::Decimal;"),
    EmailStr: ("EmailStr", "use crate::schemas::EmailStr;"),
}
"""Python annotation to the Rust type and the ``use`` it needs."""

UNION_LABELS: dict[str, str] = {
    "String": "constrained-str",
    "i64": "int",
    "DateTime<Utc>": "datetime",
    "Vec<Map<String, Value>>": "list[dict[constrained-str,any]]",
}
"""Rust type of a union member to what pydantic-core calls it in an error."""

UNION_VARIANTS: dict[str, str] = {
    "String": "Text",
    "i64": "Integer",
    "DateTime<Utc>": "DateTime",
    "Vec<Map<String, Value>>": "Items",
}
"""Rust type of a union member to its variant."""


@dataclasses.dataclass
class Item:
    """One Rust declaration.

    Attributes:
        name (str): The type.
        macro (str): The macro that declares it.
        lines (list[str]): The declaration, without the macro call.
        uses (set[str]): The ``use`` lines it needs.
        depends (set[str]): The other generated types it names.
    """

    name: str
    macro: str
    lines: list[str]
    uses: set[str]
    depends: set[str]


class Schemas:
    """Every type of one provider, and the Rust that declares it."""

    def __init__(self, module: types.ModuleType, provider: Provider) -> None:
        """Read the module.

        Args:
            module (types.ModuleType): The Python ``schemas`` module.
            provider (Provider): The reviewed tables.
        """
        self.provider: Provider = provider
        self.path: str = f"crate::integrations::payment::{provider.name}::schemas"
        self.enums: dict[str, type[enum.Enum]] = {}
        self.models: dict[str, type[BaseModel]] = {}
        self.unions: dict[str, tuple[type[BaseModel], ...]] = {}
        self.patterns: dict[str, str] = {}
        self.items: dict[str, Item] = {}
        self.classified: set[str] = set()
        for name in module.__all__:
            value: Any = getattr(module, name)
            if isinstance(value, types.UnionType):
                self.unions[name] = typing.get_args(value)
            elif not inspect.isclass(value):
                raise UnknownConstructError(f"{name} is neither a class nor a union")
            elif issubclass(value, enum.Enum):
                self.enums[name] = value
            elif issubclass(value, BaseModel):
                self.models[name] = value
            else:
                raise UnknownConstructError(f"{name} is not a schema")

    def reachable(self, names: set[str]) -> set[str]:
        """Every generated type ``names`` lead to, themselves included.

        Args:
            names (set[str]): Where to start.

        Returns:
            set[str]: The closure over :attr:`Item.depends`.
        """
        seen: set[str] = set()
        pending: list[str] = sorted(names)
        while pending:
            name: str = pending.pop()
            if name not in seen:
                seen.add(name)
                pending.extend(self.items[name].depends)
        return seen

    def build(self, sent: set[str]) -> None:
        """Declare every type.

        Args:
            sent (set[str]): The types the client takes as a body. They and
                what they contain get a constructor and setters.
        """
        self._declare(set())
        self._declare(self.reachable(sent))
        unused: set[str] = (self.provider.secrets | self.provider.public) - self.classified
        if unused:
            raise UnknownConstructError(f"no field matches {sorted(unused)}")

    def _declare(self, builders: set[str]) -> None:
        """Declare every type.

        Args:
            builders (set[str]): The types that get a constructor.
        """
        self.items = {}
        self.patterns = {}
        for name, members in self.enums.items():
            self._enum(name, members)
        for name, variants in self.unions.items():
            self._model_union(name, variants)
        for name, model in self.models.items():
            self._model(name, model, name in builders)

    def _enum(self, name: str, members: type[enum.Enum]) -> None:
        """Declare a string enum.

        Args:
            name (str): The type.
            members (type[enum.Enum]): The Python enum.
        """
        variants: dict[str, str] = {}
        for member in members:
            variant: str = pascal(member.name)
            if not isinstance(member.value, str) or variant in variants:
                raise UnknownConstructError(f"{name}.{member.name} has no variant of its own")
            variants[variant] = member.value
        lines: list[str] = doc(paragraphs_of(inspect.cleandoc(members.__doc__ or "")), "    ")
        lines += ["    #[non_exhaustive]", f"    {name} {{"]
        for variant, value in variants.items():
            lines += [f"        /// `{value}`.", f"        {variant} => {literal(value)},"]
        lines.append("    }")
        self.items[name] = Item(name, "wire_enum", lines, set(), set())

    def _model_union(self, name: str, variants: tuple[type[BaseModel], ...]) -> None:
        """Declare a union of models, a body with several shapes.

        Args:
            name (str): The type.
            variants (tuple[type[BaseModel], ...]): Its members.
        """
        members: list[tuple[str, str, str]] = [
            (variant.__name__.removeprefix(name), variant.__name__, variant.__name__)
            for variant in variants
        ]
        summary: str = f"One of the {len(variants)} shapes of `{name}`."
        self._union(name, summary, members, set(), {variant.__name__ for variant in variants})

    def _union(
        self,
        name: str,
        summary: str,
        members: list[tuple[str, str, str]],
        uses: set[str],
        depends: set[str],
    ) -> None:
        """Declare a union.

        Args:
            name (str): The type.
            summary (str): Its documentation.
            members (list[tuple[str, str, str]]): Variant, Rust type and
                pydantic-core label of each member.
            uses (set[str]): The ``use`` lines of the types.
            depends (set[str]): The generated types among them.
        """
        lines: list[str] = [*doc([summary], "    "), f"    {name} {{"]
        for variant, rust, label in members:
            lines += [f"        /// A `{rust}`.", f"        {variant}({rust}) = {literal(label)};"]
        lines.append("    }")
        self.items[name] = Item(name, "wire_union", lines, uses, depends)

    def _type(self, annotation: Any, owner: str, field: str, item: Item) -> str:
        """The Rust type of an annotation, ``None`` already taken out.

        Args:
            annotation (Any): The resolved annotation.
            owner (str): The model, to name a union and to report an error.
            field (str): The field, for the same.
            item (Item): Where to record the types used.

        Returns:
            str: The type.

        Raises:
            UnknownConstructError: For any annotation not listed here.
        """
        origin: Any = typing.get_origin(annotation)
        arguments: tuple[Any, ...] = typing.get_args(annotation)
        if origin is None and annotation in SCALARS:
            rust, use = SCALARS[annotation]
            if use:
                item.uses.add(use)
            return rust
        if annotation is bytes:
            return "String"
        if inspect.isclass(annotation) and annotation.__name__ in {**self.enums, **self.models}:
            item.depends.add(annotation.__name__)
            return annotation.__name__
        if origin is list:
            return f"Vec<{self._type(arguments[0], owner, field, item)}>"
        if origin is dict and arguments[0] is str:
            if arguments[1] is Any:
                item.uses.add("use serde_json::{Map, Value};")
                return "Map<String, Value>"
            item.uses.add("use indexmap::IndexMap;")
            return f"IndexMap<String, {self._type(arguments[1], owner, field, item)}>"
        if origin in (types.UnionType, typing.Union):
            return self._field_union(arguments, owner, field, item)
        raise UnknownConstructError(f"{owner}.{field}: annotation {annotation!r}")

    def _field_union(self, members: tuple[Any, ...], owner: str, field: str, item: Item) -> str:
        """The Rust type of a union field.

        Args:
            members (tuple[Any, ...]): The members.
            owner (str): The model.
            field (str): The field.
            item (Item): Where to record the types used.

        Returns:
            str: ``OpenEnum<E>`` for ``E | str``, else a union of its own.
        """
        if len(members) == 2 and members[1] is str and members[0].__name__ in self.enums:
            item.uses.add("use crate::integrations::wire::OpenEnum;")
            return f"OpenEnum<{self._type(members[0], owner, field, item)}>"
        name: str = owner + pascal(field)
        if name in self.enums or name in self.models:
            raise UnknownConstructError(f"{owner}.{field}: the name {name} is taken")
        union: Item = Item(name, "wire_union", [], set(), set())
        variants: list[tuple[str, str, str]] = []
        for member in members:
            rust: str = self._type(member, owner, field, union)
            if rust not in UNION_LABELS:
                raise UnknownConstructError(f"{owner}.{field}: a union with {rust}")
            variants.append((UNION_VARIANTS[rust], rust, UNION_LABELS[rust]))
        summary: str = f"The value of `{field}` in `{owner}`."
        self._union(name, summary, variants, union.uses, union.depends)
        item.depends.add(name)
        return name

    def _rule(self, owner: str, field: str, metadata: list[Any]) -> str:
        """The constraints of a field.

        Args:
            owner (str): The model.
            field (str): The field.
            metadata (list[Any]): ``FieldInfo.metadata``.

        Returns:
            str: The ``rule(..)`` option, or nothing.
        """
        low: int | None = None
        high: int | None = None
        calls: str = ""
        for entry in metadata:
            pattern: str | None = getattr(entry, "pattern", None)
            if isinstance(entry, annotated_types.MinLen):
                low = entry.min_length
            elif isinstance(entry, annotated_types.MaxLen):
                high = entry.max_length
            elif isinstance(entry, annotated_types.Ge) and isinstance(entry.ge, int):
                calls += f".ge({entry.ge})"
            elif isinstance(entry, annotated_types.Ge) and isinstance(entry.ge, float):
                calls += f".ge_float({entry.ge!r})"
            elif isinstance(entry, annotated_types.Le) and isinstance(entry.le, int):
                calls += f".le({entry.le})"
            elif pattern is not None and vars(entry) == {"pattern": pattern}:
                constant: str = self.patterns.setdefault(
                    pattern, f"PATTERN_{len(self.patterns) + 1}"
                )
                calls += f".matching(&{constant})"
            else:
                raise UnknownConstructError(f"{owner}.{field}: constraint {entry!r}")
        base: str = "Rule::ANY"
        if low is not None and high is not None:
            base = f"Rule::length({low}, {high})"
        elif low is not None:
            base = f"Rule::at_least({low})"
        elif high is not None:
            base = f"Rule::at_most({high})"
        return f", rule({base}{calls})" if metadata else ""

    def _secret(self, owner: str, field: str) -> bool:
        """Whether ``Debug`` hides a field.

        Args:
            owner (str): The model.
            field (str): The field.

        Returns:
            bool: Whether the provider's table calls it a secret.

        Raises:
            UnknownConstructError: When the name looks like a credential and
                neither table has it.
        """
        for table, secret in ((self.provider.public, False), (self.provider.secrets, True)):
            for key in (f"{owner}.{field}", f"*.{field}"):
                if key in table:
                    self.classified.add(key)
                    return secret
        if SUSPECT.search(field):
            raise UnknownConstructError(f"{owner}.{field} may be a secret: classify it")
        return False

    def _field_doc(self, wire: str, info: FieldInfo) -> list[str]:
        """Document a field.

        Args:
            wire (str): Its name in the JSON.
            info (FieldInfo): The Pydantic field.

        Returns:
            list[str]: The ``///`` lines.
        """
        paragraphs: list[str] = paragraphs_of(info.description or "")
        if not paragraphs:
            paragraphs = [f"`{wire}`, undocumented by the provider."]
        examples: list[Any] = list(info.examples or [])
        if examples:
            shown: str = json.dumps(examples[0], ensure_ascii=False, default=str)
            if "`" not in shown and "\\" not in shown and len(shown) <= 60:
                paragraphs.append(f"Example: `{shown}`.")
        return doc(paragraphs, "        ")

    def _model(self, name: str, model: type[BaseModel], builder: bool) -> None:
        """Declare a model.

        Args:
            name (str): The type.
            model (type[BaseModel]): The Pydantic model.
            builder (bool): Whether it is sent, and so needs a constructor.
        """
        config: dict[str, Any] = dict(model.model_config)
        if config.get("extra") not in ("allow", "ignore") or not config["str_strip_whitespace"]:
            raise UnknownConstructError(f"{name}: configuration {config}")
        if model.__pydantic_decorators__ != BaseModel.__pydantic_decorators__:
            raise UnknownConstructError(f"{name} has validators")
        item: Item = Item(name, "wire_model", [], set(), set())
        required: list[tuple[str, str]] = []
        others: list[str] = []
        body: list[str] = []
        for field, info in model.model_fields.items():
            rust_name: str = identifier(field)
            alias: Any = info.serialization_alias
            if alias != info.validation_alias or (alias and not config.get("populate_by_name")):
                raise UnknownConstructError(f"{name}.{field}: alias {info!r}")
            wire: str = alias or field
            annotation: Any = info.annotation
            members: tuple[Any, ...] = ()
            if typing.get_origin(annotation) in (types.UnionType, typing.Union):
                members = typing.get_args(annotation)
            nullable: bool = type(None) in members
            if nullable:
                kept: tuple[Any, ...] = tuple(x for x in members if x is not type(None))
                annotation = kept[0] if len(kept) == 1 else typing.Union[kept]  # noqa: UP007
            if annotation is bytes and "base64" not in (info.description or ""):
                raise UnknownConstructError(f"{name}.{field}: bytes that are not base64 text")
            rust: str = self._type(annotation, name, field, item)
            kind: str
            if info.is_required():
                kind = "required"
                rust = f"Option<{rust}>" if nullable else rust
                required.append((rust_name, rust))
            elif info.default_factory is list and rust.startswith("Vec<") and not nullable:
                kind = "unset_list" if builder else "list"
                rust = rust.removeprefix("Vec<").removesuffix(">")
            elif info.default is None and info.default_factory is None and nullable:
                kind = "optional"
            else:
                raise UnknownConstructError(f"{name}.{field}: default {info!r}")
            if kind != "required":
                others.append(rust_name)
            rule: str = self._rule(name, field, info.metadata)
            if rule:
                item.uses.add("use crate::integrations::wire::Rule;")
            secret: str = ", secret()" if self._secret(name, field) else ""
            body += self._field_doc(wire, info)
            body.append(f"        {kind} {rust_name}: {rust} = {literal(wire)}{rule}{secret};")
        opened: bool = config["extra"] == "allow"
        if opened:
            body.append("        ..extra")
            others.append("extra")
        summary: str = inspect.cleandoc(model.__doc__ or "").split("\nAttributes:")[0]
        lines: list[str] = doc(paragraphs_of(summary), "    ")
        if not required:
            lines.append("    #[derive(Default)]")
        lines += [f"    struct {name} {{", *body, "    }"]
        if builder and required:
            arguments: str = ", ".join(f"{field}: {rust}" for field, rust in required)
            lines.append(f"    new({arguments}) default({', '.join(others)});")
        if builder and len(others) > opened:
            lines.append("    setters yes;")
        item.lines = lines
        self.items[name] = item
