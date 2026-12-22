"""Deterministic values of every type of a provider, for the contract tests.

A sample is the JSON a caller sends or the provider answers. The value of a
field comes from its type, its name and its constraints, so recording again
gives the same bytes. A credential reads ``s3cret-...`` and the tests look for
that text in what ``Debug`` prints.
"""

import datetime
import decimal
import inspect
import re
import types
import typing
import uuid
from typing import Any

import annotated_types
from pydantic import BaseModel, EmailStr

from payment_codegen.schemas import Schemas
from payment_codegen.text import UnknownConstructError

MARKER: str = "LEAK-VALUE"
"""What every refused value holds: no error message may repeat it."""

UNKNOWN_FIELD: str = "x-unknown"
"""A field no document declares."""

INSTANT: str = "2026-01-02T03:04:05.678000Z"
"""The instant of every ``datetime``."""

SCALARS: dict[Any, Any] = {
    float: 10.5,
    bool: True,
    Any: {" raw ": [1, None, "é"]},
    datetime.datetime: INSTANT,
    datetime.date: "2026-01-02",
    uuid.UUID: "0190f5a2-7c1e-7b3a-9f00-000000000001",
    decimal.Decimal: "29.90",
    EmailStr: "maria@example.com.br",
}
"""Python annotation to its sample, for the types that need no name."""

PATTERNED: tuple[str, ...] = ("4111111111111111", "123", "+5583999990000", "BRL")
"""Text tried, in order, against the pattern of a field."""


class Samples:
    """Samples of the types of one provider."""

    def __init__(self, schemas: Schemas) -> None:
        """Keep the types.

        Args:
            schemas (Schemas): The types, already built.
        """
        self.schemas: Schemas = schemas

    def _secret(self, owner: str, field: str) -> bool:
        """Whether ``Debug`` hides a field.

        Args:
            owner (str): The model.
            field (str): The field.

        Returns:
            bool: Whether the provider's table calls it a secret.
        """
        names: set[str] = {f"{owner}.{field}", f"*.{field}"}
        return bool(names & self.schemas.provider.secrets) and not (
            names & self.schemas.provider.public
        )

    @staticmethod
    def _text(name: str, secret: bool, metadata: list[Any]) -> str:
        """A string that fits its constraints.

        Args:
            name (str): The field.
            secret (bool): Whether it is a credential.
            metadata (list[Any]): ``FieldInfo.metadata``.

        Returns:
            str: The text.

        Raises:
            UnknownConstructError: When no known text matches a pattern.
        """
        low: int = 0
        high: int = 1000
        for entry in metadata:
            pattern: str | None = getattr(entry, "pattern", None)
            if pattern is not None:
                fitting: list[str] = [text for text in PATTERNED if re.search(pattern, text)]
                if not fitting:
                    raise UnknownConstructError(f"{name}: no sample matches {pattern}")
                return fitting[0]
            if isinstance(entry, annotated_types.MinLen):
                low = entry.min_length
            elif isinstance(entry, annotated_types.MaxLen):
                high = entry.max_length
        text: str = f"s3cret-{name}" if secret else f"{name} é"
        return text[:high].rstrip().ljust(low, "x")

    def value(
        self,
        annotation: Any,
        name: str,
        *,
        full: bool,
        metadata: list[Any] | None = None,
        secret: bool = False,
        inside: tuple[str, ...] = (),
    ) -> Any:
        """A sample of an annotation, ``None`` left out of it.

        Args:
            annotation (Any): The resolved annotation.
            name (str): The field or argument it is for.
            full (bool): Whether a model carries its optional fields.
            metadata (list[Any] | None): The constraints.
            secret (bool): Whether it is a credential.
            inside (tuple[str, ...]): The models around it.

        Returns:
            Any: The JSON value.

        Raises:
            UnknownConstructError: For a type without a sample.
        """
        rules: list[Any] = metadata or []
        origin: Any = typing.get_origin(annotation)
        arguments: tuple[Any, ...] = typing.get_args(annotation)
        if origin in (types.UnionType, typing.Union):
            member: Any = next(x for x in arguments if x is not type(None))
            return self.value(
                member, name, full=full, metadata=rules, secret=secret, inside=inside
            )
        if annotation in (str, bytes):
            return self._text(name, secret, rules)
        if annotation is int:
            low: int = max([x.ge for x in rules if isinstance(x, annotated_types.Ge)], default=0)
            return low + 1 + len(name) % 9
        if origin is None and annotation in SCALARS:
            return SCALARS[annotation]
        if origin is list:
            return [self.value(arguments[0], name, full=full, inside=inside)]
        if origin is dict:
            return {f" {name} ": self.value(arguments[1], name, full=full, inside=inside)}
        if inspect.isclass(annotation) and annotation.__name__ in self.schemas.enums:
            return next(iter(annotation)).value
        if inspect.isclass(annotation) and issubclass(annotation, BaseModel):
            return self.model(annotation, full=full, inside=inside)
        raise UnknownConstructError(f"no sample of {annotation!r}")

    def model(
        self,
        model: type[BaseModel],
        *,
        full: bool,
        deep: bool = True,
        inside: tuple[str, ...] = (),
    ) -> dict[str, Any]:
        """A sample of a model, under the names the JSON uses.

        Args:
            model (type[BaseModel]): The model.
            full (bool): Whether it carries the optional fields, and a field
                nobody declared.
            deep (bool): Whether the models in it are full too.
            inside (tuple[str, ...]): The models around it. One that is
                already there is not repeated.

        Returns:
            dict[str, Any]: The object.
        """
        name: str = model.__name__
        sample: dict[str, Any] = {}
        complete: bool = full and name not in inside
        for field, info in model.model_fields.items():
            if complete or info.is_required():
                sample[info.serialization_alias or field] = self.value(
                    info.annotation,
                    field,
                    full=full and deep,
                    metadata=info.metadata,
                    secret=self._secret(name, field),
                    inside=(*inside, name),
                )
        if complete and not inside:
            sample[UNKNOWN_FIELD] = {" kept ": [1, None, "é"]}
        return sample

    def nulls(self, model: type[BaseModel]) -> dict[str, Any]:
        """A sample with ``null`` in every field that takes one.

        Args:
            model (type[BaseModel]): The model.

        Returns:
            dict[str, Any]: The object.
        """
        return {
            info.serialization_alias or field: None
            for field, info in model.model_fields.items()
            if type(None) in typing.get_args(info.annotation)
        } | {
            key: value
            for key, value in self.model(model, full=False).items()
            if value is not None
        }

    def refused(self, model: type[BaseModel]) -> list[dict[str, Any]]:
        """Objects with every field wrong: absent, a list, a text.

        Args:
            model (type[BaseModel]): The model.

        Returns:
            list[dict[str, Any]]: The objects, to be judged by Pydantic.
        """
        names: list[str] = [
            info.serialization_alias or field for field, info in model.model_fields.items()
        ]
        return [
            {},
            {name: [{MARKER: MARKER}] for name in names},
            {name: MARKER for name in names},
            {name: None for name in names},
        ]
