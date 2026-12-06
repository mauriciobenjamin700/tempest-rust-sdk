# Upload resumível (tus)

O técnico de campo tira dez fotos sem sinal; quando a rede volta, elas sobem, e
se a conexão cair no meio da terceira o envio continua do byte onde parou. No
navegador quem faz isso é o `createResumableUpload` do `tempest-react-sdk`, que
fala o protocolo [tus 1.0.0](https://tus.io/protocols/resumable-upload). Esta
página monta o lado servidor com `make_tus_router`, o porte do
`tempest_fastapi_sdk.storage.tus`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["storage"] }
```

O router e o `LocalTusStore` vêm com a feature `storage`. O `S3TusStore` sobre
o `AsyncMinioClient` pede a feature `minio`.

!!! tip "Mesmo fio, mesmo disco"
    Cada requisição (status, headers e corpo) e cada arquivo gravado são os do
    Python, com o mesmo relógio. Um upload começado num serviço FastAPI
    continua num serviço Rust apontado para o mesmo diretório ou bucket.

## O exemplo mínimo

```rust
use std::sync::Arc;

use axum::Router;
use axum::http::request::Parts;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::storage::{
    LocalTusStore, TusCompleteCallback, TusCurrentUserId, TusRouterOptions, TusStore, TusUpload,
    make_tus_router,
};

let current_user_id: TusCurrentUserId = Arc::new(|_parts: &Parts| {
    Box::pin(async { Ok(Some("00000000-0000-0000-0000-000000000001".to_owned())) })
        as BoxFuture<'static, Result<Option<String>, AppError>>
});

let foto_recebida: TusCompleteCallback = Arc::new(|upload: TusUpload, _store: Arc<dyn TusStore>| {
    Box::pin(async move {
        println!("upload completo: {} {:?} {}", upload.id, upload.filename(), upload.length);
        Ok(())
    }) as BoxFuture<'static, Result<(), BoxError>>
});

let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new("var/tus"));
let app: Router = register_exception_handlers(
    make_tus_router(
        store,
        TusRouterOptions {
            current_user_id: Some(current_user_id),
            on_complete: Some(foto_recebida),
            ..TusRouterOptions::default()
        },
    ),
    ExceptionHandlerOptions::default(),
);
# let _ = app;
```

Troque o `current_user_id` acima pela autenticação que o serviço já usa: ele
recebe as `Parts` da requisição (headers, extensões) e devolve o id do usuário.
O `prefix` padrão é `/api/uploads`, o mesmo `endpoint` dos exemplos do
`tempest-react-sdk`:

```ts
const done = await createResumableUpload({
  endpoint: "/api/uploads",
  file,
  metadata: { filename: file.name },
  getToken: auth.getToken,
}).start();
```

## O que o cliente manda e o que o router responde

O subconjunto implementado é o que o `createResumableUpload` envia:

| Passo | Requisição | Resposta |
| --- | --- | --- |
| Criar | `POST /api/uploads` + `Tus-Resumable`, `Upload-Length`, `Idempotency-Key`, `Upload-Metadata` | `201` + `Location` relativo (`/api/uploads/<id>`) + `Upload-Expires` |
| Sondar | `HEAD /api/uploads/<id>` | `200` + `Upload-Offset`, `Upload-Length`, `Cache-Control: no-store` |
| Escrever | `PATCH /api/uploads/<id>` + `Upload-Offset`, `Content-Type: application/offset+octet-stream` | `204` + o novo `Upload-Offset` |
| Descartar | `DELETE /api/uploads/<id>` | `204` |

Ficaram de fora, como no Python, porque o cliente nunca manda: `OPTIONS` de
descoberta, `Upload-Defer-Length`, corpo no `POST`, *checksum*,
*concatenation* e `X-HTTP-Method-Override`.

## O arquivo pronto: `on_complete`

Quando o último byte chega, o router chama `on_complete(upload, store)` **uma
vez por upload, dentro da requisição do último `PATCH`**, sob o lock do
upload, antes do `204`. O callback recebe o store como `Arc<dyn TusStore>`;
para usar o que só o `LocalTusStore` tem (`data_path`), guarde o seu próprio
`Arc` dele:

```rust
use std::path::PathBuf;
use std::sync::Arc;

use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::storage::{LocalTusStore, TusCompleteCallback, TusStore, TusUpload};

let local: Arc<LocalTusStore> = Arc::new(LocalTusStore::new("var/tus"));
let arquivo: Arc<LocalTusStore> = Arc::clone(&local);
let arquivar: TusCompleteCallback = Arc::new(move |upload: TusUpload, _store: Arc<dyn TusStore>| {
    let local: Arc<LocalTusStore> = Arc::clone(&arquivo);
    Box::pin(async move {
        let nome: String = upload.filename().unwrap_or_else(|| "foto.bin".to_owned());
        let destino: PathBuf = PathBuf::from("var/photos").join(format!("{}-{nome}", upload.id));
        tokio::fs::rename(local.data_path(&upload.id)?, destino).await?;
        local.delete(&upload.id).await?;
        Ok(())
    }) as BoxFuture<'static, Result<(), BoxError>>
});
let store: Arc<dyn TusStore> = local;
# let _ = (arquivar, store);
```

- `upload.metadata` traz o `Upload-Metadata` decodificado (base64 → UTF-8):
  `nota-ação.webm` chega com o acento.
- `upload.filename()` é o nome **saneado**: só o último componente do caminho,
  letras, dígitos e `-_. ()`. `../../etc/passwd` vira `passwd`. Use este,
  nunca `metadata["filename"]`, para montar caminho.
- `store.stream(&id, TUS_STREAM_CHUNK_SIZE)` lê os bytes em qualquer store;
  `LocalTusStore::data_path` e `S3TusStore::object_key` dão o caminho e a
  chave.
- Apagar o upload dentro do callback é permitido: o router não recria o
  registro, e o `HEAD` seguinte responde `404`.
- `PATCH` num upload completo responde `409 TUS_UPLOAD_COMPLETED` sem gravar
  nada nem chamar o callback de novo.

!!! warning "Callback que falha"
    Um `AppError` devolvido pelo callback sai como está (com
    `Tus-Resumable`); qualquer outro erro vira `500`. Nos dois casos o upload
    fica completo com `notified = false`, e o cliente não repete. Ache esses
    uploads com `store.list_uploads()` filtrando
    `upload.completed() && !upload.notified`.

## Dono do upload

O que `current_user_id` devolve em `Ok(Some(id))` vira o dono. Só o mesmo id
sonda, continua ou apaga aquele upload; qualquer outro recebe
`404 TUS_UPLOAD_NOT_FOUND`, o mesmo de um id inexistente. `Ok(None)` é um
chamador anônimo, e um `Err(AppError)` (o `401` de um token vencido) é a
resposta, com `Tus-Resumable`.

Sem `current_user_id`, o upload é anônimo e a URL é a única credencial: o id
tem 192 bits aleatórios (32 caracteres de base64 URL-safe), e o store recusa
como ausente qualquer id fora de `[A-Za-z0-9_-]{16,128}`, então o caminho do
`LocalTusStore` nunca sai do diretório.

## `Idempotency-Key` na criação

O cliente gera uma chave por upload e a repete se o `201` se perder. O router
guarda `sha256(dono + "\0" + chave) → id` no próprio store:

- mesma chave, mesmo dono, mesmo `Upload-Length` → o **mesmo** `Location`;
- mesma chave de outro dono → outro upload;
- mesma chave, mesmo dono, outro `Upload-Length` →
  `422 TUS_IDEMPOTENCY_KEY_REUSED`.

Sem dono a chave é **ignorada**: todos os anônimos dividiriam um espaço de
chaves. O mapeamento mora no store, então vale depois de um restart.

## MinIO / S3: `S3TusStore`

```rust
use std::sync::Arc;

use axum::Router;
use tempest_rust_sdk::storage::{
    AsyncMinioClient, MinioOptions, S3TusStore, S3TusStoreOptions, TusObjectClient,
    TusRouterOptions, TusStore, make_tus_router,
};

let client: Arc<dyn TusObjectClient> = Arc::new(
    AsyncMinioClient::new("localhost:9000", "minioadmin", "minioadmin", MinioOptions::default())
        .unwrap(),
);
let store: Arc<dyn TusStore> = Arc::new(S3TusStore::new(
    client,
    S3TusStoreOptions {
        prefix: "tus/".to_owned(),
        ..S3TusStoreOptions::default()
    },
));
let router: Router = make_tus_router(store, TusRouterOptions::default());
# let _ = router;
```

S3 não tem *append*, e uma parte de *multipart* precisa de 5 MiB, mas quem
escolhe o tamanho do chunk é o cliente. Por isso cada `PATCH` aceito vira um
objeto, chaveado pelo offset em que começa, e o arquivo é montado uma vez,
quando o último byte chega:

| Chave | Conteúdo |
| --- | --- |
| `tus/<id>/info.json` | o registro (offset, tamanho, dono, expiração) |
| `tus/<id>/chunks/<offset com 20 dígitos>` | um objeto por `PATCH` |
| `tus/<id>/data` | o arquivo pronto; os chunks são apagados |
| `tus/_idempotency/<digest>` | o id que uma `Idempotency-Key` criou |

`TusObjectClient` é o que o store precisa do cliente (`put_object` de um
`AsyncRead`, `stream_object`, `list_objects`, `remove_object`). O
`AsyncMinioClient` e o `LocalObjectStorageClient` o implementam; o segundo
serve para testar sem bucket.

`min_chunk_size` (padrão 64 KiB) recusa com `400 TUS_CHUNK_TOO_SMALL` um
chunk menor que isso, exceto o que fecha o upload: sem piso, um cliente
mandando 1 byte por `PATCH` criaria um objeto por byte.

!!! warning "O custo"
    Cada byte é escrito no bucket **duas vezes** (chunk, depois arquivo) e
    lido uma. O último `PATCH` espera a montagem, que passa o arquivo por um
    temporário (8 MiB em memória, o resto no disco do servidor). Para
    arquivos de gigabytes, ajuste o timeout do proxy ou prefira o
    `LocalTusStore` com disco compartilhado.

## Expiração e limpeza

Upload incompleto expira `expiration` depois da criação ou do último `PATCH`
que gravou bytes (padrão 24 h); o prazo sai no `Upload-Expires`. Passado o
prazo, `HEAD` e `PATCH` respondem `410 TUS_UPLOAD_EXPIRED`. Upload
**completo** nunca expira. `expiration: None` desliga o prazo.

Quem apaga o que expirou é você, num agendamento:

```rust
use tempest_rust_sdk::storage::{LocalTusStore, StorageError, TusStore};

# async fn run() -> Result<(), StorageError> {
let store: LocalTusStore = LocalTusStore::new("var/tus");
let apagados: Vec<String> = store.purge_expired(None).await?;
# let _ = apagados;
# Ok(())
# }
```

`purge_expired` devolve os ids apagados (vazio quando nada expirou); `None` é
o relógio do sistema. Um upload com requisição em andamento é pulado.

## Limites por dono

```rust
use tempest_rust_sdk::storage::TusRouterOptions;

let options: TusRouterOptions = TusRouterOptions {
    max_uploads_per_owner: Some(20),
    max_bytes_per_owner: Some(2 * 1024 * 1024 * 1024),
    ..TusRouterOptions::default()
};
# let _ = options;
```

Passado um deles, a criação responde `403 TUS_QUOTA_EXCEEDED` com
`details.limit` (`"uploads"` ou `"bytes"`) e `details.max`. Contam os uploads
**inacabados e não expirados** do dono, e só valem com `current_user_id`.
Cada criação com limite lê todos os registros: mantenha o store varrido com
`purge_expired`.

## Concorrência e rede móvel

O `PATCH` pega o lock do upload **antes** de ler o corpo. Um segundo `PATCH`
(ou `DELETE`) no mesmo upload em andamento responde `409 TUS_UPLOAD_LOCKED`
na hora. O corpo vai para um *spool* com 1 MiB em memória; o resto, até
`max_chunk_size`, para um arquivo temporário.

Celular que perde sinal no meio de um chunk deixa a conexão meio-aberta. Cada
pedaço do corpo tem prazo, `body_read_timeout` (padrão 30 s): passou sem
chegar nada, o `PATCH` responde `408 TUS_BODY_READ_TIMEOUT`, o chunk inteiro
é descartado e o lock solto. Uma desconexão no meio do corpo também não grava
nada: `400` sem corpo.

!!! warning "O lock é do processo"
    Duas réplicas podem disputar o mesmo upload. Com mais de uma, roteie as
    requisições de um upload para a mesma réplica (sessão fixa no caminho
    `/api/uploads/<id>`). Um restart não perde nada: o registro é gravado só
    depois dos bytes e é a autoridade do offset.

## CORS

Frontend em outra origem só lê `Location` e `Upload-Offset` se o backend os
expuser. `TUS_CORS_EXPOSE_HEADERS` e `TUS_CORS_ALLOW_HEADERS` trazem as listas;
passe-as ao `CorsLayer` do `tower-http` (`expose_headers`, `allow_headers`),
com os métodos `POST`, `HEAD`, `PATCH` e `DELETE`.

```rust
use tempest_rust_sdk::storage::{TUS_CORS_ALLOW_HEADERS, TUS_CORS_EXPOSE_HEADERS};

assert!(TUS_CORS_EXPOSE_HEADERS.contains(&"Location"));
assert!(TUS_CORS_ALLOW_HEADERS.contains(&"Idempotency-Key"));
```

## Erros

Toda resposta das rotas leva `Tus-Resumable: 1.0.0`, inclusive as recusas. A
exceção é um `500` (erro do store, ou do callback que não é `AppError`).

| Status | `code` | Quando |
| --- | --- | --- |
| `400` | `TUS_HEADER_INVALID` | `Upload-Length`/`Upload-Offset` ausente, não numérico ou com mais de 20 dígitos; `Upload-Metadata` fora de base64/UTF-8. `details.header` nomeia o header |
| `400` | `TUS_CHUNK_TOO_SMALL` | chunk que não fecha o upload abaixo do `min_chunk_size`; `details.min_bytes` |
| `403` | `TUS_QUOTA_EXCEEDED` | criação passaria de um limite por dono |
| `404` | `TUS_UPLOAD_NOT_FOUND` | id inexistente, malformado ou de outro dono |
| `408` | `TUS_BODY_READ_TIMEOUT` | o corpo ficou mais de `body_read_timeout` parado |
| `409` | `TUS_OFFSET_MISMATCH` | `Upload-Offset` diferente do gravado; `details.offset` é o do servidor |
| `409` | `TUS_UPLOAD_COMPLETED` | `PATCH` num upload que já tem todos os bytes |
| `409` | `TUS_UPLOAD_LOCKED` | outro `PATCH`/`DELETE` do mesmo upload em andamento |
| `410` | `TUS_UPLOAD_EXPIRED` | upload incompleto depois do `Upload-Expires` |
| `412` | `TUS_VERSION_UNSUPPORTED` | `Tus-Resumable` ausente ou diferente de `1.0.0`; a resposta traz `Tus-Version` |
| `413` | `TUS_UPLOAD_TOO_LARGE` | `Upload-Length` acima de `max_size` (com `Tus-Max-Size`), ou corpo além do `Upload-Length` ou de `max_chunk_size` |
| `415` | `TUS_CONTENT_TYPE_INVALID` | `PATCH` sem `Content-Type: application/offset+octet-stream` |
| `422` | `TUS_IDEMPOTENCY_KEY_REUSED` | a chave já criou um upload de outro tamanho |

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `current_user_id` | Dependência do FastAPI; `str()` do resultado, `TypeError` fora de `str`/`int`/`UUID`. | `Fn(&Parts)` que devolve `Option<String>`: outro tipo não compila. |
| Relógio | `datetime.now(UTC)`. | `TusRouterOptions::clock` (padrão o do sistema). |
| `tags`, `include_in_schema` | Parâmetros do router. | Não há: as rotas não entram no OpenAPI. |
| `S3TusStore(client, ...)` | Qualquer cliente com os métodos. | `Arc<dyn TusObjectClient>`. |
| Id com `\n` final | O `$` da regex aceita `"<16 letras>\n"`. | Recusado. |
| Nome com sinal vocálico índico | `str.isalnum` apaga: `किताब.pdf` vira `कतब.pdf`. | `char::is_alphanumeric` mantém `किताब.pdf`. |
| `204` | Sem `Content-Length`. | `content-length: 0` (o axum põe). |

## Recapitulando

- `make_tus_router(store, TusRouterOptions)` atende o `createResumableUpload`:
  `POST`, `HEAD`, `PATCH`, `DELETE`.
- `LocalTusStore` guarda no disco; `S3TusStore` no bucket, um objeto por chunk
  e a montagem no fim.
- `on_complete` roda uma vez por upload; `PATCH` em upload completo é `409`.
- `Idempotency-Key` por dono, limites por dono, expiração com
  `purge_expired`, nome saneado em `upload.filename()`.
