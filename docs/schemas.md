# Schemas

Os schemas descrevem o que entra e o que sai da API. Os do SDK serializam
**exatamente** como os do `tempest-fastapi-sdk`: mesmas chaves, mesmo formato
de data e mesmos erros de validação. Um teste de contrato compara com
fixtures gravadas do Python.

## Paginação por página

Um endpoint de listagem recebe `page`, `page_size`, `order_by`, `ascending` e
`is_active`. É o `BasePaginationFilterSchema`:

```rust
use tempest_rust_sdk::{BasePaginationFilterSchema, PaginationFilter, Validate};

let filter: BasePaginationFilterSchema =
    serde_json::from_str(r#"{"page": 2, "order_by": "  name  "}"#).unwrap();

assert!(filter.validate().is_ok());
let conditions = filter.get_pagination_conditions();
assert_eq!(conditions.page, 2);
assert_eq!(conditions.page_size, 20);
assert_eq!(conditions.order_by.as_deref(), Some("name"));
```

O `order_by` chega sem espaços, e um `order_by` vazio vira `None`, que quer
dizer "a ordenação padrão do repository".

### Limites por endpoint

No Python, cada endpoint ajusta o filtro com variáveis de classe
(`orderable_columns`, `max_page_size`). Aqui elas são constantes de um tipo
de configuração, que você passa ao `validate_with`:

```rust
use tempest_rust_sdk::{BasePaginationFilterSchema, PaginationFilterConfig, ValidateError};

struct ProductPagination;

impl PaginationFilterConfig for ProductPagination {
    const ORDERABLE_COLUMNS: Option<&'static [&'static str]> = Some(&["name", "created_at"]);
    const MAX_PAGE_SIZE: Option<i64> = Some(50);
}

let filter: BasePaginationFilterSchema =
    serde_json::from_str(r#"{"order_by": "hashed_password"}"#).unwrap();

let Err(ValidateError::App(error)) = filter.validate_with::<ProductPagination>() else {
    panic!("order_by should be rejected");
};
assert_eq!(error.code, "ORDER_BY_NOT_ALLOWED");
```

!!! tip "Por que limitar `order_by`"
    Ordenar por uma coluna sensível (`hashed_password`) deixa o cliente
    descobrir o valor dela pela ordem das linhas. Com a lista, o servidor
    responde `422 ORDER_BY_NOT_ALLOWED` e informa as colunas aceitas em
    `details.allowed`.

### Os erros são os do Pydantic

Um `page` fora do limite gera o mesmo item de erro que o Pydantic gera, com
`type`, `loc`, `msg`, `input` e `ctx`:

```rust
use tempest_rust_sdk::{BasePaginationFilterSchema, Validate, ValidateError};

let filter: BasePaginationFilterSchema =
    serde_json::from_str(r#"{"page": 0, "page_size": 101}"#).unwrap();

let Err(ValidateError::Fields(errors)) = filter.validate() else {
    panic!("expected field errors");
};
assert_eq!(
    serde_json::to_string(&errors[0]).unwrap(),
    r#"{"type":"greater_than_equal","loc":["page"],"msg":"Input should be greater than or equal to 1","input":0,"ctx":{"ge":1}}"#,
);
assert_eq!(errors[1].error_type, "less_than_equal");
```

!!! note "Exceção de validador vence"
    Se o `order_by` é proibido **e** o `page` é inválido, a resposta é só o
    `ORDER_BY_NOT_ALLOWED`. O Pydantic faz o mesmo: um validador que levanta
    exceção interrompe a validação.

### O seu filtro

Incorpore o filtro base com `#[serde(flatten)]` e implemente
`PaginationFilter`. O `get_conditions` devolve todo campo não nulo que não
é de paginação, ou seja, os filtros para o repository:

```rust
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempest_rust_sdk::{BasePaginationFilterSchema, PaginationConditions, PaginationFilter};

#[derive(Serialize, Deserialize)]
struct ProductFilterSchema {
    #[serde(flatten)]
    pagination: BasePaginationFilterSchema,
    category: Option<String>,
}

impl PaginationFilter for ProductFilterSchema {
    fn get_pagination_conditions(&self) -> PaginationConditions {
        self.pagination.get_pagination_conditions()
    }
}

let filter: ProductFilterSchema =
    serde_json::from_str(r#"{"page": 3, "category": "books"}"#).unwrap();
assert_eq!(serde_json::Value::Object(filter.get_conditions()), json!({"category": "books"}));
```

!!! warning "Campo de filtro é `Option`"
    O Python sabe quais campos o cliente mandou (`exclude_unset`) e ignora
    os outros. O Rust não sabe. Então um campo com valor padrão vira filtro
    mesmo quando o cliente não mandou nada. Para "filtrar só se vier",
    use `Option`.

### A resposta

`BasePaginationSchema<T>` é a página devolvida:

```rust
use tempest_rust_sdk::BasePaginationSchema;

let page = BasePaginationSchema {
    items: vec!["Ada", "Grace"],
    total: 42,
    page: 1,
    page_size: 2,
    pages: 21,
};
assert_eq!(
    serde_json::to_string(&page).unwrap(),
    r#"{"items":["Ada","Grace"],"total":42,"page":1,"page_size":2,"pages":21}"#,
);
```

`CompactPaginationFilterSchema` e `CompactPaginationSchema` são a mesma coisa
com `size` no lugar de `page_size`. O filtro aceita os dois nomes.

## Paginação por cursor

Para listas que crescem enquanto o cliente rola a tela, página por número
pula ou repete itens. O cursor marca onde a última página parou:

```rust
use tempest_rust_sdk::{CursorPaginationFilterSchema, CursorPaginationFilter, Validate};

let filter: CursorPaginationFilterSchema = serde_json::from_str("{}").unwrap();
assert!(filter.validate().is_ok());

let conditions = filter.get_pagination_conditions();
assert_eq!(conditions.limit, 20);
assert_eq!(conditions.order_by, "created_at");
assert!(!conditions.ascending);
```

O padrão é o mais novo primeiro. Os limites por endpoint vêm de
`CursorPaginationFilterConfig` (`ORDERABLE_COLUMNS`, `MAX_LIMIT`). O cursor é
opaco para o cliente:

```rust
use serde_json::json;
use tempest_rust_sdk::{decode_cursor, encode_cursor};

let payload = json!({"id": "123", "value": 1737});
let cursor = encode_cursor(payload.as_object().unwrap());

assert_eq!(cursor, "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ");
assert_eq!(&decode_cursor(&cursor).unwrap(), payload.as_object().unwrap());
assert!(decode_cursor("!!!").is_err());
```

O cursor gerado pelo Rust é o mesmo do Python, byte a byte. Um cliente pode
trocar de backend no meio da rolagem.

## Sincronização incremental

`SyncFilterSchema` pede "o que mudou desde `since`", e
`SyncPaginationSchema<T>` responde com `server_time`, que o cliente guarda
como o próximo `since`. Linhas apagadas voltam como tombstones quando
`include_deleted` é `true` (o padrão).

## Busca

`BaseSearchSchema` recebe o termo `q` e as colunas `fields`. O `q` tem o
espaço removido antes de medir o tamanho, então `"   "` é curto demais:

```rust
use tempest_rust_sdk::{BaseSearchSchema, SearchConfig, ValidateError};

struct ProductSearch;

impl SearchConfig for ProductSearch {
    const SEARCHABLE_COLUMNS: Option<&'static [&'static str]> = Some(&["sku", "name"]);
}

let search: BaseSearchSchema =
    serde_json::from_str(r#"{"q": "notebook", "fields": ["price"]}"#).unwrap();

let Err(ValidateError::App(error)) = search.validate_with::<ProductSearch>() else {
    panic!("price is not searchable");
};
assert_eq!(error.message, "'price' is not a searchable column");
```

## Campos de resposta

Toda resposta de registro tem `id`, `is_active`, `created_at` e `updated_at`.
O `BaseResponseSchema` junta os quatro. As datas saem sempre em UTC, no
formato do Pydantic:

```rust
use serde::Serialize;
use tempest_rust_sdk::{BaseResponseSchema, parse_utc};

#[derive(Serialize)]
struct UserResponseSchema {
    #[serde(flatten)]
    base: BaseResponseSchema,
    name: String,
}

let user = UserResponseSchema {
    base: BaseResponseSchema {
        id: uuid::Uuid::nil(),
        is_active: true,
        created_at: parse_utc("2024-01-01T09:00:00.5-03:00").unwrap(),
        updated_at: parse_utc("2024-01-01 12:00:00").unwrap(),
    },
    name: "Ada".to_owned(),
};
assert_eq!(
    serde_json::to_string(&user).unwrap(),
    r#"{"id":"00000000-0000-0000-0000-000000000000","is_active":true,"created_at":"2024-01-01T12:00:00.500000Z","updated_at":"2024-01-01T12:00:00Z","name":"Ada"}"#,
);
```

!!! tip "Seis casas ou nenhuma"
    O Pydantic escreve `12:00:00Z` sem fração e `12:00:00.500000Z` com
    fração. Datas de campos próprios usam o mesmo formato com
    `#[serde(with = "tempest_rust_sdk::schemas::utc_datetime")]`.

Os mixins avulsos (`PrimaryKeySchemaMixin`, `ActiveFlagSchemaMixin`,
`TimestampSchemaMixin`) servem para respostas que só têm parte desses campos.

## Espaços nas bordas

O Pydantic do SDK remove espaço das bordas de toda string. Aqui isso é
explícito, por campo:

```rust
use serde::Deserialize;
use tempest_rust_sdk::schemas::strip_whitespace;

#[derive(Deserialize)]
struct UserCreateSchema {
    #[serde(deserialize_with = "strip_whitespace::string")]
    name: String,
}

let user: UserCreateSchema = serde_json::from_str(r#"{"name": "  Ada  "}"#).unwrap();
assert_eq!(user.name, "Ada");
```

## Schemas de entrada com `#[derive(Schema)]`

O `serde` para no primeiro erro e recusa `"12"` num inteiro. O Pydantic
converte (`"12"` vira `12`, `true` vira `1`, `" 1 "` vira `1`), junta
**todos** os erros e informa o valor cru de cada um. O `#[derive(Schema)]`
segue as regras do Pydantic, então o 422 que o cliente recebe é o mesmo do
Python:

```rust
use tempest_rust_sdk::{Schema, ValidateError};

#[derive(Debug, Schema)]
struct ProductCreateSchema {
    #[schema(min_length = 1, max_length = 80)]
    name: String,
    #[schema(ge = 0)]
    price: i64,
    sku: Option<String>,
    #[schema(default)]
    tags: Vec<String>,
}

let product = ProductCreateSchema::model_validate(&serde_json::json!({
    "name": " Caneta ",
    "price": "12",
})).unwrap();
assert_eq!((product.name.as_str(), product.price), ("Caneta", 12));

let Err(ValidateError::Fields(errors)) =
    ProductCreateSchema::model_validate(&serde_json::json!({"name": " ", "price": -1}))
else {
    panic!("dois erros");
};
assert_eq!(errors[0].error_type, "string_too_short");
assert_eq!(errors[0].input, " ");
assert_eq!(errors[1].error_type, "greater_than_equal");
```

As restrições são as do `Field` do Pydantic:

| `#[schema(...)]` | Em | Erro |
| --- | --- | --- |
| `gt`, `ge`, `lt`, `le` | número | `greater_than`, `greater_than_equal`, `less_than`, `less_than_equal` |
| `min_length`, `max_length` | `String` | `string_too_short`, `string_too_long` |
| `min_length`, `max_length` | `Vec` | `too_short`, `too_long` |
| `default`, `default = expr` | qualquer | o campo deixa de ser obrigatório |
| `title = "..."` | qualquer | nenhum: é o rótulo do formulário gerado (`SchemaFields`) |

Um campo `Option` é opcional e vale `None` quando falta. Os tipos aceitos são
`String`, inteiros, `f32`/`f64`, `bool`, `Uuid`, `DateTime<Utc>`, `Vec`,
`Option`, `serde_json::Value`, `Map<String, Value>` e outro schema com o
derive. Datas passam pelo `speedate`, o mesmo parser do pydantic-core: ISO
8601, só a data, ou timestamp Unix.

Um validador do modelo inteiro, como o `model_validator(mode="after")`, é o
seu `Validate` com `#[schema(validate)]` no struct. Ele roda só quando todos
os campos passaram.

!!! warning "Diferente do Python"
    - O inteiro tem o tamanho do tipo Rust: `300` num `i8` é
      `int_parsing_size`. No Python o inteiro não tem limite.
    - `Option<T>` sem `default` é opcional. No Python, `T | None` sem
      default é obrigatório.

Num endpoint, o derive é usado pelos extractors `ValidJson` e `ValidQuery`
([API](api.md#validacao-de-entrada)).

## Link header

`build_pagination_link_header` monta o header `Link` (RFC 5988) de uma
página:

```rust
use tempest_rust_sdk::{LinkHeaderOptions, build_pagination_link_header};

let header = build_pagination_link_header(
    "https://api.example.com/items?q=a%20b",
    2,
    20,
    3,
    &LinkHeaderOptions::default(),
);
assert!(header.starts_with(r#"<https://api.example.com/items?q=a+b&page=1&page_size=20>; rel="first""#));
```

!!! warning "Diferença em relação ao Python"
    O Python codifica de novo o query que já vinha na URL (`q=a%20b` vira
    `q=a%2520b`), e o link "next" manda o texto literal `a%20b`. O Rust
    decodifica antes, então o link preserva o termo.

## Recapitulando

- Filtros validam com os erros do Pydantic, e os limites por endpoint vêm de
  um tipo de configuração.
- O seu filtro incorpora o base com `flatten` e implementa um método.
- Cursor, datas e Link header saem como no Python, salvo o bug do Link
  header.
- Campo de filtro opcional é `Option`.
- Schema de entrada usa `#[derive(Schema)]`: conversão e erros do Pydantic.
