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
- Site MkDocs bilíngue (PT-BR + EN-US) com a página de exceções. Todo bloco
  Rust da doc compila e roda como doctest.
