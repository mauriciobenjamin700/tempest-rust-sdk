# Changelog

Formato [Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/). Versão
segue [SemVer](https://semver.org/lang/pt-BR/).

## [Unreleased]

### Adicionado

- `exceptions`: o trait `AppException`, o tipo apagado `AppError` (com
  `IntoResponse`), as exceções genéricas (`UnauthorizedException`,
  `ForbiddenException`, `MfaRequiredException`, `NotFoundException`,
  `ConflictException`, `ValidationException`, `TooManyRequestsException`) e as
  de paginação (`OrderByNotAllowedException`, `PageSizeTooLargeException`,
  `UnknownFilterKeyException`). O envelope de erro é igual ao do
  `tempest-fastapi-sdk` 0.385.0 byte a byte, provado por teste de contrato
  contra fixtures gravadas de um app FastAPI real.
- `#[derive(AppException)]` (crate `tempest-rust-sdk-macros`): `code`
  obrigatório e `parent` para herdar status, mensagem e `field`.
- `MessageCatalog`, `default_message_catalog()` com as 362 mensagens PT-BR/EN-US
  do Python, `parse_accept_language` e `NegotiateOptions`.
- `schemas`: paginação por página (`BasePaginationFilterSchema`,
  `CompactPaginationFilterSchema` e as respostas), por cursor
  (`CursorPaginationFilterSchema`, `encode_cursor`/`decode_cursor`) e de
  sincronização (`SyncFilterSchema`); `BaseSearchSchema`; `BaseResponseSchema`
  e os mixins; `BaseSchema` (`to_dict`, `to_json`); `strip_whitespace`;
  `build_pagination_link_header`. Os limites por endpoint vêm de
  `PaginationFilterConfig`, `CursorPaginationFilterConfig` e `SearchConfig`.
- Validação própria (`Validate`, `ValidateError`, `ValidationErrorItem`) com os
  itens de erro do Pydantic (`type`, `loc`, `msg`, `input`, `ctx`), mais as
  restrições em `schemas::constraints`. Substitui o `garde` (D10).
- Datas UTC no formato do Pydantic (`utc_datetime`, `format_utc`, `parse_utc`):
  seis casas de fração ou nenhuma.

### Diferente do Python

- `build_pagination_link_header` não codifica duas vezes o query da URL base
  (`q=a%20b` virava `q=a%2520b` no Python).
- `to_dict` não tem `exclude_unset`: campo com default entra. Campo de filtro
  opcional é `Option`.
- `input` de erro de string mostra o valor já sem espaço nas bordas.

### Adicionado (continuação)

- Site MkDocs bilíngue (PT-BR + EN-US) com a página de exceções. Todo bloco
  Rust da doc compila e roda como doctest.
