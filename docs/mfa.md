# MFA e tokens opacos

Duas peças que o fluxo de conta usa antes de existir o fluxo: o **TOTP** (o
código de seis dígitos do app autenticador) e o **token opaco** (o segredo de
uso único que vai por e-mail num reset de senha ou numa ativação).

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["mfa"] }
```

A feature `mfa` é o extra `[mfa]` do Python e liga também a `auth`. Os tokens
opacos vêm só com a `auth`, como no Python vêm sem extra nenhum.

## Segredo e URI de provisionamento

`TotpHelper` guarda só o `issuer`, o nome que o app autenticador mostra ao lado
da conta. O segredo é gerado uma vez e gravado na linha do usuário; a URI
`otpauth://` é o que vira QR code.

```rust
use tempest_rust_sdk::auth::TotpHelper;

let totp = TotpHelper::new("My App");
let secret: String = totp.generate_secret();
assert_eq!(secret.len(), 32);

let uri: String = totp.provisioning_uri(&secret, "ana@example.com");
assert!(uri.starts_with("otpauth://totp/My%20App:ana%40example.com?secret="));
assert!(uri.ends_with("&issuer=My%20App"));
```

A URI é igual byte a byte à do `pyotp`: conta e issuer com o mesmo
percent-encoding, `Secret` no lugar de uma conta vazia, issuer vazio fora da
URI.

!!! danger "A URI é o segredo"
    Quem fotografa o QR code gera todos os códigos futuros. Mostre uma vez,
    não grave a imagem, não logue a URI.

## Verificar o código

`verify` diz se o código vale agora; `matching_step` diz **de qual passo** de
30 segundos ele veio. A janela padrão aceita o passo anterior, o atual e o
próximo (90 segundos). Espaços, hífens e espaço em volta saem antes.

```rust
use tempest_rust_sdk::auth::{TotpHelper, TotpVerifyOptions};

let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
let totp = TotpHelper::new("My App").with_clock(|| 59);

assert_eq!(totp.verify(secret, "287 082", TotpVerifyOptions::default()), Ok(true));
assert_eq!(totp.matching_step(secret, "287-082", TotpVerifyOptions::default()), Ok(Some(1)));
assert_eq!(totp.verify(secret, "287082", TotpVerifyOptions { window: 0 }), Ok(true));
assert_eq!(totp.verify(secret, "12345", TotpVerifyOptions::default()), Ok(false));
```

O relógio é injetável (`with_clock`), por isso o exemplo acima usa o vetor de
teste da RFC 6238 no instante 59.

!!! tip "Código de uso único"
    Um código vale a janela inteira. Para que ele sirva **uma vez**, guarde o
    último passo aceito na linha do usuário e recuse um `matching_step` menor
    ou igual a ele.

Um segredo que não é base32 só é olhado quando o código tem formato válido, e
aí volta `Err(TotpError::InvalidSecret(..))` com a mensagem do Python.

## Tokens opacos

Para o segredo que vai ao usuário e volta depois: o texto aparece **uma vez**
(no e-mail) e só o SHA-256 vai para o banco. Um vazamento do banco não entrega
token usável.

```rust
use tempest_rust_sdk::auth::{
    DEFAULT_OPAQUE_TOKEN_BYTES, generate_opaque_token, hash_opaque_token, verify_opaque_token,
};

let (plaintext, token_hash) = generate_opaque_token(DEFAULT_OPAQUE_TOKEN_BYTES);
assert_eq!(plaintext.len(), 43);
assert_eq!(token_hash, hash_opaque_token(&plaintext));
assert!(verify_opaque_token(&plaintext, &token_hash));
assert!(!verify_opaque_token("outro", &token_hash));
```

A comparação é em tempo constante e o hash é o mesmo do Python: um token
emitido por um serviço Python é resgatado por um Rust.

## Diferente do Python

- Um código com dígitos que não são ASCII (`"١٢٣٤٥٦"`, `"12345²"`) passa no
  `str.isdigit` do Python e quebra o `hmac.compare_digest`, que levanta
  `TypeError` (um `500`). Aqui é `Ok(None)`.
- O QR code (`provisioning_qr_terminal`, `provisioning_qr_data_uri`, sobre o
  `segno`) ainda não foi portado: o crate `qrcode` não gera a mesma matriz que
  o `segno` para a URI de tamanho real. Desenhe a URI com a biblioteca de QR
  do cliente.

## Recapitulando

- `TotpHelper::new(issuer)`, `generate_secret`, `provisioning_uri`.
- `verify` / `matching_step` com `TotpVerifyOptions { window }`.
- `generate_opaque_token`, `hash_opaque_token`, `verify_opaque_token`.
