"""Generate the Rust payment clients from the Python ones.

``scripts/generate_payment_clients.py`` is the entry point. The modules:

- ``providers``: what differs between providers, all of it reviewed by hand.
- ``text``: names and documentation.
- ``schemas``: ``schemas.py`` read through Pydantic, written as ``wire_enum!``,
  ``wire_model!`` and ``wire_union!`` declarations.
- ``client``: ``client.py`` read through its syntax tree, written as methods.

Nothing is skipped in silence: a construct none of them knows raises
:class:`~payment_codegen.text.UnknownConstructError`.
"""
