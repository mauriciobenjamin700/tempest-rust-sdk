# Armazenamento local e criptografia em repouso

A feature `storage` guarda arquivos no disco do serviço com a mesma interface
de um bucket S3: `put_object`, `stat_object`, `stream_object`,
`list_objects`, links assinados de download e de upload, e um router que serve
esses links com `ETag`, `Range` e `304`. Com chaves, cada arquivo é cifrado em
repouso com AES-256-GCM. É o porte do `LocalObjectStorageClient`, do
`local_crypto` e do `make_local_storage_router` do `tempest_fastapi_sdk`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["storage"] }
```

`storage-encryption` (o nome do extra Python) é um alias de `storage`: a
criptografia já vem dentro.

!!! tip "Um disco, dois SDKs"
    O arquivo cifrado, o `meta.json` ao lado dele e a URL assinada são os do
    Python, byte a byte. Uma réplica Rust lê o que a Python gravou, com a
    mesma chave, e aceita o link que ela assinou. O teste de contrato cifra os
    mesmos dados com o mesmo nonce nos dois SDKs e compara os arquivos.

## O cliente

`LocalObjectStorageClient::new` recebe o diretório base, a URL pública do
serviço (o começo dos links) e o segredo que assina os links:

```rust
use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};

let base_dir = std::env::temp_dir().join("tempest-docs-storage-client");
let storage: LocalObjectStorageClient = LocalObjectStorageClient::new(
    &base_dir,
    "https://api.example.com",
    "um-segredo-longo",
    LocalStorageOptions::default(),
)
.unwrap();

assert_eq!(storage.default_bucket(), "uploads");
assert_eq!(storage.route_prefix(), "/storage");
assert_eq!(storage.max_upload_bytes(), 25 * 1024 * 1024);
```

`LocalStorageOptions` traz o resto, com os padrões do Python:

| Campo | Padrão | Para quê |
| --- | --- | --- |
| `default_bucket` | `"uploads"` | bucket de quem passa `None` (ou `""`) |
| `route_prefix` | `"/storage"` | onde o router responde, e o caminho dos links |
| `max_upload_bytes` | 25 MiB | teto de todo upload |
| `enabled` | `true` | `false` responde `503` a toda operação, sem criar diretório |
| `encryption_keys` | vazio | anel de chaves; a primeira cifra (veja abaixo) |
| `allow_plaintext_read` | `false` | com chaves, aceita ler arquivo ainda não cifrado |

No disco, cada bucket é um diretório: `objects/<bucket>/<key>` com os bytes e
`meta/<bucket>/<key>.meta.json` com tipo, metadados e `ETag`. A escrita vai
para `tmp/` e só então é renomeada, então quem lê nunca vê arquivo pela metade.

!!! warning "Chave é caminho"
    `key` e `bucket` são validados antes de tocar o disco: nada de `..`, `.`,
    `\`, barra no começo ou no fim, segmento vazio, `NUL` ou sufixo
    `.meta.json`. O erro é `StorageError::Invalid`, com a mensagem do Python
    (`invalid object key '../a.txt'`).

## Gravar, ler e listar

```rust
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, ObjectStat, PutObjectOptions,
    StreamOptions,
};

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let base_dir = std::env::temp_dir().join("tempest-docs-storage-ops");
# let _ = std::fs::remove_dir_all(&base_dir);
let storage = LocalObjectStorageClient::new(
    &base_dir,
    "https://api.example.com",
    "um-segredo-longo",
    LocalStorageOptions::default(),
)
.unwrap();

let etag: String = storage
    .put_object(
        "docs/a.txt",
        b"hello world".to_vec(),
        PutObjectOptions {
            content_type: "text/plain".to_owned(),
            ..PutObjectOptions::default()
        },
    )
    .await
    .unwrap();
assert_eq!(etag, "5eb63bbbe01eeed093cb22bb8f5acdc3");

let stat: ObjectStat = storage.stat_object("docs/a.txt", None).await.unwrap();
assert_eq!(stat.size, 11);
assert_eq!(stat.content_type.as_deref(), Some("text/plain"));

let body: Vec<u8> = storage
    .stream_object(
        "docs/a.txt",
        StreamOptions {
            offset: 6,
            ..StreamOptions::default()
        },
    )
    .await
    .unwrap()
    .read_all()
    .await
    .unwrap();
assert_eq!(body, b"world");

let keys: Vec<String> = storage.list_objects("docs/", None, true).await.unwrap();
assert_eq!(keys, ["docs/a.txt"]);

storage.remove_object("docs/a.txt", None).await.unwrap();
# });
```

- O `ETag` é o MD5 dos bytes **em disco** (do arquivo cifrado, quando há
  chave), como no Python.
- `stream_object` devolve um `ObjectStream`: os pedaços chegam de uma thread
  de leitura conforme você os consome (`next_chunk`), ou todos de uma vez
  (`read_all`). Ele também é um `http_body::Body`, pronto para virar resposta.
- `list_objects(prefix, bucket, recursive)` com `recursive: false` devolve os
  "diretórios" com barra no fim (`"docs/"`), como o MinIO.
- `remove_objects` remove vários e devolve só os que falharam
  (`ObjectDeleteError`); chave que não existe não é falha.
- Corpo que chega em *stream* (o de uma requisição, por exemplo) vai por
  `write_stream`, que para no teto (`StorageError::TooLarge`, `413`) antes de
  gravar qualquer coisa.

## Links assinados

O cliente assina a URL; o router (próxima seção) confere a assinatura e serve
o arquivo. Ninguém precisa de token para seguir o link, e o link vale só para
aquele objeto, aquele método e aquele prazo.

```rust
use chrono::TimeDelta;
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, PresignedGetOptions, PresignedPost,
    PresignedPostOptions, PresignedPutOptions,
};

let storage = LocalObjectStorageClient::new(
    std::env::temp_dir().join("tempest-docs-storage-links"),
    "https://api.example.com",
    "um-segredo-longo",
    LocalStorageOptions::default(),
)
.unwrap();

let download: String = storage
    .presigned_get_url(
        "docs/relatorio.pdf",
        PresignedGetOptions {
            filename: Some("Relatório.pdf".to_owned()),
            expires: TimeDelta::minutes(10),
            ..PresignedGetOptions::default()
        },
    )
    .unwrap();
assert!(download.starts_with("https://api.example.com/storage/uploads/docs/relatorio.pdf?expires="));

let upload: String = storage
    .presigned_put_url("avatars/42.png", &PresignedPutOptions::default())
    .unwrap();
assert!(upload.contains("/storage/uploads/avatars/42.png?expires="));

let form: PresignedPost = storage
    .presigned_post_policy(
        "avatars/42.png",
        1024 * 1024,
        PresignedPostOptions {
            content_type: Some("image/png".to_owned()),
            ..PresignedPostOptions::default()
        },
    )
    .unwrap();
assert_eq!(form.fields["key"], "avatars/42.png");
assert_eq!(form.fields["Content-Type"], "image/png");
```

- `GET` vale 1 hora por padrão; `PUT` e `POST`, 15 minutos; o máximo é 7 dias
  (`LOCAL_PRESIGN_MAX_EXPIRES`).
- `filename`, `media_type` e `as_attachment` do `GET` entram na assinatura:
  quem recebe o link não troca `attachment` por `inline` nem o tipo por
  `text/html`.
- A política de `POST` fixa o tamanho (`max_bytes`, `min_bytes`) e, se você
  der, o `Content-Type`. O navegador manda um formulário com os `fields` e o
  arquivo no campo `file`.

## O router

`make_local_storage_router` responde `GET`, `PUT` e `POST` em
`{route_prefix}/{bucket}/{*key}`. Junte-o ao app e embrulhe com
`register_exception_handlers`, para os erros saírem no envelope do SDK:

```rust
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, LocalStorageRouterOptions,
    PresignedGetOptions, PutObjectOptions, make_local_storage_router,
};
use tower::ServiceExt;

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let storage = LocalObjectStorageClient::new(
    std::env::temp_dir().join("tempest-docs-storage-router"),
    "https://api.example.com",
    "um-segredo-longo",
    LocalStorageOptions::default(),
)
.unwrap();
storage
    .put_object("a.txt", b"hello world".to_vec(), PutObjectOptions::default())
    .await
    .unwrap();

let app: Router = register_exception_handlers(
    Router::new().merge(make_local_storage_router(&storage, LocalStorageRouterOptions::default())),
    ExceptionHandlerOptions::default(),
);

let link: String = storage.presigned_get_url("a.txt", PresignedGetOptions::default()).unwrap();
let path: &str = link.strip_prefix("https://api.example.com").unwrap();
let request = Request::get(path).header("Range", "bytes=0-4").body(Body::empty()).unwrap();
let response = app.clone().oneshot(request).await.unwrap();
assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
assert_eq!(response.headers()["content-range"], "bytes 0-4/11");

let forged = Request::get("/storage/uploads/a.txt?expires=1&signature=x").body(Body::empty()).unwrap();
assert_eq!(app.oneshot(forged).await.unwrap().status(), StatusCode::FORBIDDEN);
# });
```

O download segue as regras do Python, que seguem a RFC 9110:

- `ETag` e `Last-Modified` em toda resposta; `If-None-Match` (comparação
  fraca, lista e `*`) e `If-Modified-Since` (nos três formatos de data)
  respondem `304`.
- `Range` com uma faixa de bytes responde `206`; faixa fora do arquivo,
  `416` com `Content-Range: bytes */<tamanho>`; várias faixas ou unidade
  desconhecida servem o arquivo inteiro. `If-Range` só aceita `ETag` forte ou
  a data exata.
- `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src
  'none'; sandbox` e `Cross-Origin-Resource-Policy: same-site` sempre. Só
  tipos seguros (imagem, áudio, vídeo, PDF, texto puro) abrem `inline`; HTML
  e SVG sempre baixam como anexo.
- `LocalStorageRouterOptions` troca o padrão de `as_attachment` (`false`) e o
  `Cache-Control` (`private, no-store`).

O upload por `PUT` responde `200` com o `ETag`; o `POST` com política
responde `204` com o `ETag`. Arquivo acima de `max_bytes` é `413
FILE_TOO_LARGE`, abaixo de `min_bytes` é `400 FILE_TOO_SMALL`, e campo que
não bate com a política é `403 SIGNED_URL_INVALID`.

### Download na sua própria rota

Quando o acesso depende do usuário, e não de um link, sirva o arquivo da sua
rota com `download_response`, que faz o mesmo `Range`/`304`:

```rust
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::storage::{DownloadOptions, LocalObjectStorageClient};

async fn baixar_fatura(
    State(storage): State<LocalObjectStorageClient>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let response: Response = storage
        .download_response(
            &format!("faturas/{id}.pdf"),
            DownloadOptions {
                request: Some(headers),
                filename: Some(format!("fatura-{id}.pdf")),
                ..DownloadOptions::default()
            },
        )
        .await?;
    Ok(response)
}
```

`StorageError` vira `AppError` pelo `?`: integridade é `500
STORAGE_INTEGRITY_ERROR`, store desligado é `503`, teto é `413`. Objeto que
não existe também vira `500`: trate `StorageError::NotFound` antes, com o
`404` que a sua rota quiser.

## Criptografia em repouso

Passe o anel de chaves em `encryption_keys`: o id de cada chave (1 a 255 bytes
UTF-8) e 32 bytes aleatórios. **A primeira cifra**; as outras só decifram,
para a rotação.

```rust
use indexmap::IndexMap;
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, PutObjectOptions, StreamOptions,
};

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let base_dir = std::env::temp_dir().join("tempest-docs-storage-vault");
# let _ = std::fs::remove_dir_all(&base_dir);
let keys: IndexMap<String, Vec<u8>> = IndexMap::from([("2026-12".to_owned(), vec![7; 32])]);
let vault = LocalObjectStorageClient::new(
    &base_dir,
    "https://api.example.com",
    "um-segredo-longo",
    LocalStorageOptions {
        encryption_keys: keys,
        ..LocalStorageOptions::default()
    },
)
.unwrap();

vault
    .put_object("cpf.txt", b"123.456.789-09".to_vec(), PutObjectOptions::default())
    .await
    .unwrap();

let on_disk: Vec<u8> = std::fs::read(vault.object_path("cpf.txt", None).unwrap()).unwrap();
assert!(on_disk.starts_with(b"TFSDKENC"));

let plain: Vec<u8> = vault
    .stream_object("cpf.txt", StreamOptions::default())
    .await
    .unwrap()
    .read_all()
    .await
    .unwrap();
assert_eq!(plain, b"123.456.789-09");
assert_eq!(vault.stat_object("cpf.txt", None).await.unwrap().size, 14);
# });
```

Em produção a chave vem da configuração: `StorageSettings` lê
`STORAGE_LOCAL_ENCRYPTION_KEYS` (um objeto JSON `{"id": "<base64 de 32
bytes>"}`), valida e decodifica, e
`LocalObjectStorageClient::from_kwargs(settings.local_storage_kwargs())`
monta o cliente (features `storage` + `settings`).

O formato:

- cabeçalho `TFSDKENC`, versão `1`, tamanho e id da chave, prefixo de nonce
  aleatório de 7 bytes;
- blocos de 64 KiB, cada um selado com AES-256-GCM (tag de 16 bytes). O
  nonce é o prefixo + o número do bloco + uma marca de último bloco, e o
  dado associado é o cabeçalho + `<bucket>/<key>`.

Por isso um arquivo trocado de lugar, blocos reordenados, um bloco a menos ou
um byte mudado falham a autenticação: `500 STORAGE_INTEGRITY_ERROR` com
`details.reason` (`authentication`, `format`, `unknown_key`, `plaintext`).
Uma faixa (`Range`) decifra só os blocos que cobre. `size`, `Range` e
`Content-Length` contam bytes do texto puro.

### Migrar e rotacionar

- `encrypt_existing(prefix, bucket)` cifra o que ainda está em texto puro
  (ligue `allow_plaintext_read` enquanto migra).
- `reencrypt(prefix, bucket)` regrava com a chave nova o que foi cifrado com
  uma antiga. Ponha a chave nova **primeiro** no anel, rode, e só então
  retire a antiga.

Os dois devolvem quantos objetos regravaram e podem rodar de novo: o que já
está no estado certo é pulado.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| Feature | Storage local no pacote base; `storage-encryption` traz o `cryptography`. | Feature `storage`, com a criptografia; `storage-encryption` é alias (D34). |
| `put_object` | `bytes` ou arquivo com `length`. | Bytes; *stream* vai por `write_stream`. |
| `offset`, `min_bytes` negativos | `ValueError`. | `u64`: não compila. |
| `expires` com mais de 4300 dígitos | `500` (limite do `int()` do CPython). | `403 SIGNED_URL_INVALID`. |
| Tipo pela extensão | `mimetypes`, que também lê o `/etc/mime.types` da máquina. | Só a tabela compilada: igual em todo host. |
| `304`, `204`, `416` | Sem `Content-Length`. | `content-length: 0` (o axum põe). |
| Arquivo do `POST` | *Spool* em disco acima de 1 MiB. | Em memória, até `max_bytes + 1`. |
| Relógio dos links | `mock.patch` de `utcnow` nos testes. | `with_clock(WallClock)`. |
| S3/MinIO, `presign`, `bucket_router` | Disponíveis. | Na feature `minio`: [Armazenamento S3 e MinIO](storage-s3.md). |
| tus (upload resumível) | Disponível. | Disponível: [upload resumível](storage-tus.md). |

## Recapitulando

- `LocalObjectStorageClient::new(dir, public_url, secret, options)`;
  `put_object`, `stat_object`, `stream_object`, `list_objects`,
  `remove_object(s)`, `write_stream`.
- `presigned_get_url`, `presigned_put_url`, `presigned_post_policy` assinam;
  `make_local_storage_router` serve com `ETag`, `Range` e `304`.
- `encryption_keys` liga AES-256-GCM em repouso; `encrypt_existing` e
  `reencrypt` migram e rotacionam.
- Disco, `meta.json` e link são os do Python: as duas linguagens dividem o
  mesmo diretório.
