# Armazenamento S3 e MinIO

A feature `s3` fala com qualquer store compatível com S3 (MinIO, AWS S3,
Aliyun OSS…) com a mesma interface do [armazenamento local](storage.md):
`put_object`, `stat_object`, `stream_object`, `list_objects`,
`download_response`, mais o que só um bucket remoto tem: links pré-assinados
SigV4, política de `POST`, *hand-off* para o nginx (`X-Accel-Redirect`) e
credencial por bucket. É o porte do `AsyncMinIOClient` e do
`BucketRoutedMinIOClient` do `tempest_fastapi_sdk`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["s3"] }
```

O nome é o do extra Python (`pip install "tempest-fastapi-sdk[minio]"`). A
feature liga `storage` junto: os tipos de opção e o download são os mesmos.

!!! tip "Um link, dois SDKs"
    Com o mesmo relógio, a URL pré-assinada do Rust é a do Python **byte a
    byte**: mesma ordem de parâmetros, mesma assinatura. O teste de contrato
    assina 10 configurações de cliente (MinIO, endpoint público, AWS
    *virtual-host* e *dual-stack*, Aliyun, token STS, anônimo, nginx, buckets
    roteados) nos dois SDKs e compara as strings.

## O cliente

`AsyncS3Client::new` recebe o endpoint (`host:porta`, sem esquema), a
chave de acesso e o segredo:

```rust
use tempest_rust_sdk::storage::{AsyncS3Client, S3Options};

let storage: AsyncS3Client = AsyncS3Client::new(
    "minio:9000",
    "minha-chave",
    "meu-segredo",
    S3Options::default(),
)
.unwrap();

assert_eq!(storage.default_bucket(), "uploads");
assert_eq!(storage.region(), "us-east-1");
assert!(!storage.secure());
```

`S3Options` traz o resto, com os padrões do Python:

| Campo | Padrão | Para quê |
| --- | --- | --- |
| `default_bucket` | `"uploads"` | bucket de quem passa `None` |
| `secure` | `false` | `https` até o store |
| `region` | `"us-east-1"` | região da assinatura |
| `session_token` | `None` | credencial temporária (STS) |
| `public_endpoint` | `None` | host dos links que o navegador abre |
| `public_secure` | `None` (= `secure`) | esquema desses links |
| `accel_redirect` | `false` | `serve_object` entrega ao nginx |
| `accel_prefix` | `"/_bucket/"` | `location internal` do nginx |
| `enabled` | `true` | `false` responde `503` a toda operação |
| `bucket_credentials` | vazio | credencial própria por bucket (veja abaixo) |

Com a feature `settings`, `AsyncS3Client::from_kwargs(settings.storage_kwargs())`
monta o cliente a partir das variáveis `STORAGE_*`, como o
`AsyncMinIOClient(**settings.storage_kwargs())` do Python.

## Gravar, ler e listar

```rust
use tempest_rust_sdk::storage::{
    AsyncS3Client, S3Options, ObjectStat, PutObjectOptions, StreamOptions,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let storage: AsyncS3Client =
    AsyncS3Client::new("minio:9000", "chave", "segredo", S3Options::default())?;
storage.ensure_bucket(None).await?;

let etag: String = storage
    .put_object(
        "faturas/1.pdf",
        b"%PDF-1.7".to_vec(),
        PutObjectOptions {
            content_type: "application/pdf".to_owned(),
            ..PutObjectOptions::default()
        },
    )
    .await?;

let stat: ObjectStat = storage.stat_object("faturas/1.pdf", None).await?;
assert_eq!(stat.etag.as_deref(), Some(etag.as_str()));

let bytes: Vec<u8> = storage.get_object_bytes("faturas/1.pdf", None).await?;
let keys = storage.list_objects("faturas/", None, true).await?;

let mut stream = storage
    .stream_object("faturas/1.pdf", StreamOptions { offset: 4, ..StreamOptions::default() })
    .await?;
while let Some(chunk) = stream.next_chunk().await {
    let _parte = chunk?;
}
# let _ = (bytes, keys);
# Ok(())
# }
```

Acima de `part_size` (10 MiB por padrão, mínimo 5 MiB) o upload vira
*multipart*, com a mesma divisão do `minio-py`: o `ETag` final (`<md5>-N`)
é o que o Python gravaria. `put_object_stream` aceita um `AsyncRead` com
tamanho desconhecido; `fput_object`/`fget_object` vão e voltam do disco.

Também há `copy_object` (entre buckets, inclusive com credenciais
diferentes), `remove_object`, `remove_objects` (lotes de 1000, devolve os
erros por chave), `remove_bucket` e `list_buckets`. Os lotes
`put_objects`, `get_objects_bytes` e `presigned_get_urls` limitam a
concorrência por `max_concurrency` (16).

## Links pré-assinados

O navegador baixa e envia direto ao bucket, sem passar pelo serviço:

```rust
use chrono::TimeDelta;
use tempest_rust_sdk::storage::{
    AsyncS3Client, S3Options, PresignedGetOptions, PresignedPost, PresignedPostOptions,
    PresignedPutOptions,
};

let storage: AsyncS3Client = AsyncS3Client::new(
    "minio:9000",
    "chave",
    "segredo",
    S3Options {
        public_endpoint: Some("arquivos.example.com".to_owned()),
        public_secure: Some(true),
        ..S3Options::default()
    },
)
.unwrap();

let download: String = storage
    .presigned_get_url(
        "faturas/1.pdf",
        PresignedGetOptions {
            filename: Some("fatura.pdf".to_owned()),
            expires: TimeDelta::minutes(10),
            ..PresignedGetOptions::default()
        },
    )
    .unwrap();
assert!(download.starts_with("https://arquivos.example.com/uploads/faturas/1.pdf?"));
assert!(download.contains("response-content-disposition="));

let upload: String = storage
    .presigned_put_url("avatar.png", &PresignedPutOptions::default())
    .unwrap();
assert!(upload.contains("X-Amz-Signature="));

let form: PresignedPost = storage
    .presigned_post_policy(
        "avatar.png",
        2 * 1024 * 1024,
        PresignedPostOptions {
            content_type: Some("image/png".to_owned()),
            ..PresignedPostOptions::default()
        },
    )
    .unwrap();
assert_eq!(form.url, "https://arquivos.example.com/uploads");
assert!(form.fields.contains_key("policy"));
```

- `filename`, `media_type` e `as_attachment` viram os `response-*` que o
  store devolve como `Content-Disposition` e `Content-Type`
  (`download_overrides` mostra quais).
- `expires` vai de 1 segundo a 7 dias; fora disso é
  `StorageError::Invalid`.
- A política de `POST` limita o tamanho no próprio store
  (`content-length-range`): é o jeito de aceitar upload do navegador com
  teto. O `PUT` pré-assinado não assina nada do corpo.
- `public_endpoint` só muda o host dos links: as chamadas do serviço vão
  para `endpoint`.

## Download pelo serviço ou pelo nginx

`download_response` serve um objeto pela sua rota, com `ETag`, `Range`,
`304` e `416`, como o do storage local:

```rust
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::storage::{AsyncS3Client, DownloadOptions};

async fn baixar_fatura(
    State(storage): State<AsyncS3Client>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let response: Response = storage
        .serve_object(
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

`serve_object` decide pelo `accel_redirect` do cliente: desligado, é o
`download_response`; ligado, responde `200` vazio com
`X-Accel-Redirect: /_bucket/uploads/faturas/1.pdf?X-Amz-...`, uma URL
assinada para o endpoint **interno**, e o nginx busca os bytes:

```nginx
location /_bucket/ {
    internal;
    proxy_pass http://minio:9000/;
}
```

O serviço não lê o arquivo: só checou o acesso.

## Credencial por bucket

Bucket com dono diferente (outra conta, outra chave) entra em
`bucket_credentials`. O resto continua na credencial principal:

```rust
use indexmap::IndexMap;
use tempest_rust_sdk::storage::{AsyncS3Client, S3Options, S3Credential};

let storage: AsyncS3Client = AsyncS3Client::new(
    "minio:9000",
    "chave-principal",
    "segredo-principal",
    S3Options {
        bucket_credentials: IndexMap::from([(
            "relatorios".to_owned(),
            S3Credential::new("chave-relatorios", "segredo-relatorios"),
        )]),
        ..S3Options::default()
    },
)
.unwrap();

assert_eq!(storage.routed_buckets(), vec!["relatorios".to_owned()]);
```

É o `BucketRoutedMinIOClient` do Python (`BucketRoutedS3Client` é um
alias do mesmo tipo). `copy_object` entre buckets de credenciais diferentes
baixa para um arquivo temporário e envia de novo, porque nenhuma das duas
chaves lê e grava nos dois lados.

## Erros

O erro do store chega traduzido, como no Python 1.0: `StorageError::ObjectNotFound`
(`404 STORAGE_OBJECT_NOT_FOUND`) para `NoSuchKey`, `NoSuchObject` e
`NoSuchVersion`; `StorageError::Unavailable` (`503 STORAGE_UNAVAILABLE`)
para falha de rede, os códigos de "tente depois" (`SlowDown`,
`ServiceUnavailable`...) e `500`/`502`/`503`/`504` que não é XML do S3;
`StorageError::Refused` (`502 STORAGE_ERROR`) para o resto, inclusive
`NoSuchBucket` e credencial recusada. A variante guarda o `s3_code` e a
causa (`S3Cause`, com o `S3Error` completo); o envelope HTTP não leva
bucket, chave nem mensagem do S3. Chamada
recusada antes da rede (nome de bucket inválido, `expires` fora da faixa)
é `StorageError::Invalid`; cliente desligado, `StorageError::Disabled`.

O transporte repete como o `urllib3` do `minio-py`: até 5 vezes, em erro de
conexão e em `500`/`502`/`503`/`504` de método que não é `POST`, com espera
de 0, 0,4, 0,8, 1,6 e 3,2 s.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| Região sem `region` | `GET ?location` por bucket. | `us-east-1` direto (o que o MinIO responde). |
| Fim das tentativas | Respeita `Retry-After`; esgotado, `StorageUnavailableException`. | Só o *backoff*; esgotado, a última resposta traduzida. |
| Cópia acima de 5 GiB na mesma credencial | `compose_object` (cópia *multipart*). | `StorageError::Invalid`. |
| Remover uma versão | `remove_object(..., version_id=)`. | `remove_object_version`. |
| Upload de arquivo aberto | `put_object(data=<arquivo>, length=-1)`. | `put_object_stream` com `AsyncRead`. |
| Partes do *multipart* | 3 *threads*. | Em sequência; o `ETag` é o mesmo. |
| `BucketRoutedS3Client` | Subclasse. | Alias; as rotas ficam em `S3Options::bucket_credentials`. |
| `presigned_get_urls` | `async`. | Síncrono: assinar não faz I/O. |
| `304`/`416` do download | Sem `Content-Length`. | `content-length: 0` (o axum põe). |
| Upload resumível (tus) | `S3TusStore`, `make_tus_router`. | Os mesmos: [upload resumível](storage-tus.md). |

## Recapitulando

- `AsyncS3Client::new(endpoint, chave, segredo, S3Options)`; feature
  `s3`.
- `put_object` (com *multipart*), `stat_object`, `stream_object`,
  `list_objects`, `copy_object`, `remove_object(s)` falam com o store.
- `presigned_get_url`, `presigned_put_url` e `presigned_post_policy`
  assinam com SigV4, iguais aos do Python byte a byte.
- `serve_object` serve pelo app ou entrega ao nginx com `X-Accel-Redirect`.
- `bucket_credentials` dá credencial própria a um bucket.
