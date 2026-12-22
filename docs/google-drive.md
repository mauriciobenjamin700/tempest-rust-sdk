# Google Drive: uploads numa pasta da empresa

Seu serviço recebe contratos, comprovantes e fotos, e a empresa quer vê-los numa
pasta do Google Drive em vez de num bucket S3. O `GoogleDriveUploadStorage` grava
nessa pasta (ou num Shared Drive) por meio de uma **service account**: sem login
de usuário e sem tela de consentimento. É o porte de
`tempest_fastapi_sdk.integrations.storage.google_drive`, comparado byte a byte
com o Python v1.0.0 em `tests/google_drive_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["google-drive", "settings"] }
```

A feature `google-drive` tem o nome do extra do Python. A troca de token é um JWT
assinado e um `POST`, feitos pelo SDK.

## Prepare a conta e a pasta

1. No [Google Cloud](https://console.cloud.google.com/), habilite a **Google
   Drive API** e crie uma service account, sem nenhum papel IAM.
2. Na aba **Chaves**, gere uma chave **JSON**. Quem tem esse arquivo age como a
   conta: guarde-o no gerenciador de segredos, nunca no repositório.
3. Compartilhe a pasta com o `client_email` da chave. Prefira um **Shared Drive**
   (papel *Gerente de conteúdo*): numa pasta de Meu Drive, o arquivo pertence à
   service account, que segundo o Google não tem cota própria.

O id da pasta é o último segmento da URL dela no navegador.

| Variável | O que é |
| --- | --- |
| `GOOGLE_DRIVE_FOLDER_ID` | a pasta onde os arquivos são gravados |
| `GOOGLE_DRIVE_CREDENTIALS_PATH` | caminho do JSON da service account |
| `GOOGLE_DRIVE_CREDENTIALS_JSON` | o JSON inteiro, inline (vence o caminho) |
| `GOOGLE_DRIVE_DRIVE_ID` | opcional: o Shared Drive, para restringir as buscas |

## Monte o backend

```rust
use tempest_rust_sdk::integrations::storage::google_drive::GoogleDriveUploadStorage;
use tempest_rust_sdk::settings::{BaseAppSettings, GoogleDriveSettings, SettingsSources};

let key: &str = r#"{
    "type": "service_account",
    "client_email": "uploader@minha-empresa.iam.gserviceaccount.com",
    "private_key": "-----BEGIN PRIVATE KEY-----\n...\n-----END PRIVATE KEY-----\n"
}"#;
let settings: GoogleDriveSettings = GoogleDriveSettings::load_from(
    SettingsSources::new()
        .with_env("GOOGLE_DRIVE_FOLDER_ID", "1AbCdEfGhIjKlMnOp")
        .with_env("GOOGLE_DRIVE_CREDENTIALS_JSON", key),
)
.unwrap();
let storage: GoogleDriveUploadStorage =
    GoogleDriveUploadStorage::from_service_account(settings.google_drive_kwargs().into())
        .unwrap();
assert_eq!(storage.folder_id(), "1AbCdEfGhIjKlMnOp");
assert!(!format!("{storage:?}").contains("PRIVATE KEY"));
```

O backend é barato de clonar, e o cliente HTTP fecha com o último clone. A chave
privada só é usada no primeiro token: uma chave estragada aparece ali, com
`reason` `invalid_private_key`, antes de qualquer requisição.

## Grave, consulte e apague

O corpo é qualquer `http_body::Body`, então o `Body` de uma rota axum vai direto
para o Drive, sem passar inteiro pela memória.

```rust
use std::sync::Arc;

use axum::body::Body;
use tempest_rust_sdk::integrations::storage::UploadResult;
use tempest_rust_sdk::integrations::storage::google_drive::{
    GoogleDriveError, GoogleDriveUploadStorage, GoogleDriveWriteOptions,
};

async fn save_contract(
    storage: &GoogleDriveUploadStorage,
    body: Body,
) -> Result<UploadResult, GoogleDriveError> {
    storage
        .write_stream(
            "contracts/42.pdf",
            body,
            GoogleDriveWriteOptions {
                content_type: "application/pdf".to_owned(),
                max_size_bytes: Some(20 * 1024 * 1024),
                validator: Some(Arc::new(|head| head.starts_with(b"%PDF-"))),
                ..GoogleDriveWriteOptions::default()
            },
        )
        .await
}

async fn remove_contract(storage: &GoogleDriveUploadStorage) -> Result<bool, GoogleDriveError> {
    storage.delete("contracts/42.pdf").await
}
```

- **A key vira uma propriedade.** O Drive identifica arquivo por id, então a key
  vai em `appProperties`, sob `tempest_key`; o nome visível é o último segmento.
- **Mesma key, mesmo arquivo.** Gravar de novo troca o conteúdo e mantém id e
  link.
- **`delete` é definitivo**: não passa pela lixeira.
- **`UploadResult::url` é o `webViewLink`**: permanente, e só abre para quem tem
  acesso ao arquivo no Drive.

!!! note "Limite da key"
    O Drive limita cada propriedade a 124 bytes (nome + valor), o que deixa 113
    para a key. Acima disso a resposta é `422 VALIDATION_ERROR`, antes de qualquer
    requisição.

!!! warning "Duas escritas simultâneas de uma key nova"
    O Drive não tem criação condicional: as duas podem criar arquivo. `exists`
    responde `true`, a próxima escrita troca o primeiro e `delete` apaga todos.

## Upload resumível

O stream sobe em pedaços de `chunk_size` bytes (8 MiB por padrão, sempre múltiplo
de 256 KiB). Se um pedaço falha com `429`, `5xx`, `403` de cota ou queda de
conexão, o cliente espera (`Retry-After` ou backoff exponencial), **pergunta à
sessão quanto ela já tem** e reenvia só o que falta.

!!! tip "Rede lenta"
    Cada pedaço precisa subir dentro do timeout do cliente HTTP (60 s). Numa rede
    lenta, diminua o `chunk_size` ou passe um `http_client` com timeout maior.

## URL pré-assinada e painel admin

O Drive não tem URL temporária, e `storage.presigned_url(...)` devolve sempre
`PresignedUrlUnsupportedException` (`501`). Sirva o arquivo por uma rota
autenticada sua, ou use `web_view_link(key)`.

O backend implementa o trait `UploadStorage`, o mesmo do disco local e do S3.
Num painel (`feature = "admin"`), passe `Arc::new(storage)` em `upload_storage`:
o download do campo redireciona para o link do Drive.

## Quando dá errado

`GoogleDriveError` converte em `AppError`, com o envelope do Python:

| Código | Quando |
| --- | --- |
| `GOOGLE_DRIVE_FOLDER_NOT_FOUND` (`502`) | id errado, ou pasta não compartilhada com o `client_email` |
| `GOOGLE_DRIVE_ERROR` (`502`) | o Google recusou; `details` traz `status` e `reason` |
| `FILE_TOO_LARGE` (`413`) | o stream passou de `max_size_bytes` |
| `INVALID_FILE_TYPE` (`415`) | o `validator` recusou o primeiro chunk |

Nem a chave, nem o JWT, nem o token, nem a URL da sessão de upload aparecem em
log, em erro ou em `Debug`.

## Diferente do Python

- Não existe `aclose()`: o `Drop` fecha o cliente.
- Um `HttpClient` passado em `http_client` não aplica a própria política de
  tentativas nem o circuit breaker: quem decide o que reenviar é o protocolo.
- Um `308` que diz ter mais bytes do que foram enviados é erro
  (`upload_range_overrun`). O Python pula esses bytes e responde sucesso.
- Pelo trait `UploadStorage`, `presigned_url` responde `Ok(None)`, e
  `write_stream` recebe os bytes inteiros. Para stream, use o método do tipo.

## Recapitulando

- Service account, chave JSON e pasta compartilhada com o `client_email`.
- `from_service_account(settings.google_drive_kwargs().into())` monta o backend.
- `write_stream` sobe em pedaços e retoma de onde parou.
- Guarde a key no banco; o link do Drive é só para quem tem acesso.
