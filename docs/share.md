# Prévia de links (share)

Quem cola `https://api.example.com/s/42` no WhatsApp, Telegram ou X vê um
cartão com título, descrição e imagem; quem clica cai no app. O
`make_share_router` serve as duas coisas: uma página HTML com as tags Open
Graph e Twitter Card, que manda o navegador para o app, e (com um renderer)
a imagem `og.png` do cartão, com `ETag` e `304`. É o porte do
`tempest_fastapi_sdk.share`; cada página e cada cabeçalho são comparados
byte a byte com o Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["share"] }
```

## A prévia

`SharePreviewSchema` é o que o robô do mensageiro lê. Toda URL dela
precisa ser `http`/`https` absoluta com host, lida como o `urlsplit` do
Python: um `javascript:` no `redirect_url` não passa. No `ShareCardSchema`,
o conteúdo da imagem, todo texto vira uma linha só (espaço repetido e quebra
de linha colapsam).

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::share::{ShareCardSchema, SharePreviewSchema, require_absolute_http_url};

let card = ShareCardSchema::model_validate(&json!({
    "title": "Carona  Teresina\n→ Fortaleza",
    "chips": ["R$ 80", "  "],
}))
.unwrap();
assert_eq!(card.title, "Carona Teresina → Fortaleza");
assert_eq!(card.chips, ["R$ 80"]);

assert!(SharePreviewSchema::model_validate(&json!({
    "title": "T",
    "description": "D",
    "redirect_url": "javascript:alert(1)",
}))
.is_err());
assert_eq!(
    require_absolute_http_url("ftp://example.com").unwrap_err(),
    "must be an absolute http(s) URL with a host, got 'ftp://example.com'"
);
```

## O router

O resolvedor recebe o id do caminho e devolve `Ok(Some(prévia))`, ou
`Ok(None)` quando o item não existe ou não pode ser mostrado: aí a página sai
com a prévia `fallback`, sem imagem. Um `Err` é respondido como o erro que é.

```rust
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use tempest_rust_sdk::share::{SharePreviewSchema, ShareRouterOptions, make_share_router};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let app = make_share_router(
    |item_id: String| async move {
        Ok((item_id == "1").then(|| {
            SharePreviewSchema::new(
                "Carona Teresina → Fortaleza",
                "Sexta, 18h",
                "https://app.example.com/caronas/1",
            )
        }))
    },
    "https://api.example.com",
    SharePreviewSchema::new("BusCar", "Caronas entre cidades", "https://app.example.com"),
    ShareRouterOptions {
        site_name: Some("BusCar".to_owned()),
        link_text: "Abrir".to_owned(),
        ..ShareRouterOptions::default()
    },
)
.unwrap();

let response = app
    .oneshot(Request::get("/s/1").body(Body::empty()).unwrap())
    .await
    .unwrap();
assert_eq!(response.status(), StatusCode::OK);
assert_eq!(response.headers()["cache-control"], "public, max-age=600");
let html = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec())
    .unwrap();
assert!(html.contains(r#"<meta property="og:title" content="Carona Teresina → Fortaleza">"#));
assert!(html.contains(r#"<link rel="canonical" href="https://api.example.com/s/1">"#));
assert!(html.contains(r#"<meta http-equiv="refresh" content="0; url=https://app.example.com/caronas/1">"#));
# });
```

`public_url` é a origem pública da API, porque o robô precisa de URL
absoluta e o `Host` da requisição não é confiável atrás de proxy. Todo texto
vai escapado como o `html.escape` do Python. O `HEAD` é servido também (o
robô de alguns mensageiros pergunta antes de baixar).

## A imagem do cartão

Com `ShareRouterOptions::renderer`, a prévia que traz um `card` ganha
`<prefixo>/<id>/og.png`. O desenho é seu: `ShareCardRenderer` pede o PNG e um
`fingerprint` de tudo que muda os pixels (cores, fonte, logo). O router
chama o `render` numa thread de bloqueio, responde com `ETag` fraco
(`card_etag`) e devolve `304` para um `If-None-Match` que bate. A URL da
imagem leva `?v=`, que muda quando o item, o `version` ou o `fingerprint`
mudam, e o cache do mensageiro se renova sozinho.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::share::{OG_IMAGE_HEIGHT, OG_IMAGE_WIDTH, ShareCardRenderer, ShareCardSchema, card_etag};

struct Flat;

impl ShareCardRenderer for Flat {
    fn fingerprint(&self) -> &str {
        "brand-v1"
    }

    fn render(&self, card: &ShareCardSchema) -> Result<Vec<u8>, AppError> {
        Ok(card.title.as_bytes().to_vec())
    }
}

assert_eq!((OG_IMAGE_WIDTH, OG_IMAGE_HEIGHT), (1200, 630));
assert!(card_etag(&Flat, "2026-11-23", "42").starts_with("W/\""));
```

`render_share_page` escreve a mesma página fora do router, para quem serve
o HTML de outro jeito.

## Diferente do Python

- O desenho do Pillow (o `ShareCardRenderer` concreto, `ShareFrameRenderer`,
  `render_qr`, `LAYOUTS`, `MAX_PHOTO_PIXELS`, as constantes de QR e o extra
  `image`) não foi portado: pede crates de imagem, fonte e QR, e pixel não
  se compara byte a byte com o Python (D50). `ShareCardRenderer` é o trait
  que o router lê; `ShareFrameSchema` e `ShareFrameLayoutEnum` estão aqui
  para quem desenhar.
- `tags`, `dependencies` e `include_in_schema` do `make_share_router` não
  existem: use `route_layer` no `Router` devolvido.
- Uma prévia ou um fallback montados como literal com URL inválida são
  recusados: o fallback em `make_share_router` (`ShareRouterError::Fallback`),
  a prévia do resolvedor com `500`. O Python escreve a página com ela.
- Um id com `%2F` é servido como `a/b`; o Python responde `404`. Um id com
  byte que não é UTF-8 (`%FF`) é `400`; o Python o lê como `U+FFFD`.

## Recapitulando

- `SharePreviewSchema` e `ShareCardSchema`: URLs e textos checados como o Python.
- `make_share_router`: página Open Graph em `<prefixo>/<id>`, com fallback.
- `ShareCardRenderer`: `og.png` com `ETag`, `304` e `?v=` que se renova.
