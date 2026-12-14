# Schemas

Schemas describe what goes in and out of the API. The SDK schemas serialize
**exactly** like the `tempest-fastapi-sdk` ones: same keys, same date format
and the same validation errors. A contract test compares them with fixtures
recorded from Python.

## Page pagination

A listing endpoint takes `page`, `page_size`, `order_by`, `ascending` and
`is_active`. That is `BasePaginationFilterSchema`:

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

`order_by` arrives stripped, and an empty `order_by` becomes `None`, which
means "the repository's default ordering".

### Per-endpoint limits

In Python, each endpoint tunes the filter with class variables
(`orderable_columns`, `max_page_size`). Here they are constants of a config
type you pass to `validate_with`:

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

!!! tip "Why restrict `order_by`"
    Ordering by a sensitive column (`hashed_password`) lets the client infer
    its value from the row order. With the list, the server answers
    `422 ORDER_BY_NOT_ALLOWED` and lists the accepted columns in
    `details.allowed`.

### The errors are Pydantic's

An out-of-range `page` produces the same error item Pydantic does, with
`type`, `loc`, `msg`, `input` and `ctx`:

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

!!! note "A validator exception wins"
    If `order_by` is forbidden **and** `page` is invalid, the answer is only
    `ORDER_BY_NOT_ALLOWED`. Pydantic does the same: a validator that raises
    stops validation.

### Your own filter

Embed the base filter with `#[serde(flatten)]` and implement
`PaginationFilter`. `get_conditions` returns every non-null field that is
not pagination, that is, the filters for the repository:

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

!!! warning "A filter field is an `Option`"
    Python knows which fields the client sent (`exclude_unset`) and ignores
    the others. Rust does not. So a field with a default value becomes a
    filter even when the client sent nothing. To "filter only when sent",
    use `Option`.

### The response

`BasePaginationSchema<T>` is the page returned:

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

`CompactPaginationFilterSchema` and `CompactPaginationSchema` are the same
with `size` instead of `page_size`. The filter accepts both names.

## Cursor pagination

For lists that grow while the client scrolls, numbered pages skip or repeat
items. The cursor marks where the last page stopped:

```rust
use tempest_rust_sdk::{CursorPaginationFilterSchema, CursorPaginationFilter, Validate};

let filter: CursorPaginationFilterSchema = serde_json::from_str("{}").unwrap();
assert!(filter.validate().is_ok());

let conditions = filter.get_pagination_conditions();
assert_eq!(conditions.limit, 20);
assert_eq!(conditions.order_by, "created_at");
assert!(!conditions.ascending);
```

Newest first by default. Per-endpoint limits come from
`CursorPaginationFilterConfig` (`ORDERABLE_COLUMNS`, `MAX_LIMIT`). The cursor
is opaque to the client:

```rust
use serde_json::json;
use tempest_rust_sdk::{decode_cursor, encode_cursor};

let payload = json!({"id": "123", "value": 1737});
let cursor = encode_cursor(payload.as_object().unwrap());

assert_eq!(cursor, "eyJpZCI6IjEyMyIsInZhbHVlIjoxNzM3fQ");
assert_eq!(&decode_cursor(&cursor).unwrap(), payload.as_object().unwrap());
assert!(decode_cursor("!!!").is_err());
```

A cursor made by Rust is the one Python makes, byte for byte. A client can
switch backends mid-scroll.

## Incremental sync

`SyncFilterSchema` asks for "what changed since `since`", and
`SyncPaginationSchema<T>` answers with `server_time`, which the client keeps
as the next `since`. Deleted rows come back as tombstones when
`include_deleted` is `true` (the default).

## Search

`BaseSearchSchema` takes the term `q` and the columns `fields`. `q` is
stripped before its length is measured, so `"   "` is too short:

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

## Response fields

Every record response has `id`, `is_active`, `created_at` and `updated_at`.
`BaseResponseSchema` holds all four. Dates always come out in UTC, in the
Pydantic format:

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

!!! tip "Six digits or none"
    Pydantic writes `12:00:00Z` without a fraction and `12:00:00.500000Z`
    with one. Your own date fields use the same format with
    `#[serde(with = "tempest_rust_sdk::schemas::utc_datetime")]`.

The standalone mixins (`PrimaryKeySchemaMixin`, `ActiveFlagSchemaMixin`,
`TimestampSchemaMixin`) cover responses that have only some of these fields.

## Surrounding whitespace

The SDK's Pydantic config strips the edges of every string. Here it is
explicit, per field:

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

## Input schemas with `#[derive(Schema)]`

`serde` stops at the first error and refuses `"12"` for an integer.
Pydantic coerces (`"12"` becomes `12`, `true` becomes `1`, `" 1 "` becomes
`1`), collects **every** error and reports the raw value of each.
`#[derive(Schema)]` follows Pydantic's rules, so the 422 a client receives is
the Python one:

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
    "name": " Pen ",
    "price": "12",
})).unwrap();
assert_eq!((product.name.as_str(), product.price), ("Pen", 12));

let Err(ValidateError::Fields(errors)) =
    ProductCreateSchema::model_validate(&serde_json::json!({"name": " ", "price": -1}))
else {
    panic!("two errors");
};
assert_eq!(errors[0].error_type, "string_too_short");
assert_eq!(errors[0].input, " ");
assert_eq!(errors[1].error_type, "greater_than_equal");
```

The constraints are those of Pydantic's `Field`:

| `#[schema(...)]` | On | Error |
| --- | --- | --- |
| `gt`, `ge`, `lt`, `le` | number | `greater_than`, `greater_than_equal`, `less_than`, `less_than_equal` |
| `min_length`, `max_length` | `String` | `string_too_short`, `string_too_long` |
| `min_length`, `max_length` | `Vec` | `too_short`, `too_long` |
| `default`, `default = expr` | any | the field is no longer required |
| `title = "..."` | any | none: the label of the generated form (`SchemaFields`) |

An `Option` field is optional and is `None` when absent. The supported types
are `String`, integers, `f32`/`f64`, `bool`, `Uuid`, `DateTime<Utc>`, `Vec`,
`Option`, `serde_json::Value`, `Map<String, Value>` and another schema with
the derive. Dates go through `speedate`, the pydantic-core parser: ISO 8601,
a date alone, or a Unix timestamp.

A whole-model validator, like `model_validator(mode="after")`, is your
`Validate` with `#[schema(validate)]` on the struct. It runs only when every
field passed.

!!! warning "Different from Python"
    - An integer has the size of its Rust type: `300` for an `i8` is
      `int_parsing_size`. In Python integers are unbounded.
    - `Option<T>` without `default` is optional. In Python, `T | None`
      without a default is required.

In an endpoint, the derive is used by the `ValidJson` and `ValidQuery`
extractors ([API](api.md#input-validation)).

## Link header

`build_pagination_link_header` builds the `Link` header (RFC 5988) of a
page:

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

!!! warning "Difference from Python"
    Python encodes the query already in the URL a second time (`q=a%20b`
    becomes `q=a%2520b`), and the "next" link sends the literal text
    `a%20b`. Rust decodes it first, so the link keeps the term.

## Recap

- Filters validate with Pydantic's errors, and per-endpoint limits come from
  a config type.
- Your filter embeds the base one with `flatten` and implements one method.
- Cursor, dates and Link header come out as in Python, except for the Link
  header bug.
- An optional filter field is an `Option`.
- An input schema uses `#[derive(Schema)]`: Pydantic's coercion and errors.
