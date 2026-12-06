# Texto: normalização e busca tolerante a erro

`tempest_rust_sdk::text` responde "o que a pessoa quis dizer?" sobre uma lista
conhecida de nomes (cidades, produtos, categorias) sem modelo: sem pesos, sem
GPU, e um erro de digitação custa uma edição. É o porte de
`tempest_fastapi_sdk.text` da 0.385.0, e não pede feature: como no Python, o
módulo está em todo build.

- `normalize_text`, `strip_accents` e `tokenize`: uma forma canônica (sem
  acento, com *casefold*, pontuação virando espaço) e os tokens com a posição
  no texto original;
- `levenshtein`, `similarity` e `trigrams`: distância de edição com troca de
  vizinhos, a razão de `0` a `1` e o conjunto de trigramas;
- `FuzzyIndex`: nomes para valores, com busca exata e tolerante a erro por
  um índice de trigramas.

## Normalizar

`normalize_text` é a forma usada para comparar: acentos removidos,
*casefold* do Python (`"ß"` vira `"ss"`), toda sequência que não é letra nem
dígito vira um espaço, e as pontas são aparadas.

```rust
use tempest_rust_sdk::text::{normalize_text, strip_accents, tokenize};

assert_eq!(normalize_text("  São José-dos Campos/SP "), "sao jose dos campos sp");
assert_eq!(normalize_text("STRASSE straße"), "strasse strasse");
assert_eq!(strip_accents("São Tomé"), "Sao Tome");

let tokens = tokenize("São-Paulo!");
assert_eq!(tokens[1].text, "paulo");
assert_eq!((tokens[1].start, tokens[1].end), (4, 9));
assert_eq!(tokens[1].original, "Paulo");
```

!!! note "Posições em caracteres"
    `start`, `end`, os comprimentos e a distância de edição contam
    caracteres (*code points*), como o Python, e não bytes. Para recortar o
    texto original use `Token::original`, que já vem pronto.

A tabela Unicode é a do Python fixado (Unicode 15.1, `unidata_version()`):
quais pontos existem, quais são letra ou dígito (`str.isalnum`) e onde o
`casefold` difere do `lower`. O Rust traz um Unicode mais novo; um caractere
que o Python ainda não conhece passa sem mudança, como no Python. O
contrato confere `strip_accents` e `normalize_text` em **todos** os
1.112.064 pontos de código.

## Distância e semelhança

`levenshtein` conta inserção, remoção, substituição e troca de dois vizinhos
(a distância *optimal string alignment*). Com `limit`, para cedo e devolve
`limit + 1` quando passou dele, calculando só a faixa em torno da diagonal.

```rust
use tempest_rust_sdk::text::{levenshtein, similarity, trigrams};

assert_eq!(levenshtein("soa", "sao", None), 1);
assert_eq!(levenshtein("kitten", "sitting", None), 3);
assert_eq!(levenshtein("kitten", "sitting", Some(1)), 2);
assert_eq!(similarity("paulo", "paolo"), 0.8);
assert!(trigrams("rio").contains(" ri"));
```

## Buscar com erro de digitação

`FuzzyIndex` guarda nomes normalizados e responde quais parecem com a
consulta. Os trigramas da consulta escolhem os candidatos, e a distância
exata roda só neles; o filtro nunca descarta um nome que a distância
aceitaria.

```rust
use tempest_rust_sdk::text::{FuzzyIndex, SearchOptions};

let index = FuzzyIndex::new([("São Paulo", 1), ("Santos", 2), ("sao paulo", 3)]);
assert_eq!(index.len(), 2);
assert_eq!(index.exact("SAO PAULO"), vec![1, 3]);

let matches = index.search("sao paolo", SearchOptions::default()).unwrap();
assert_eq!(matches[0].key, "sao paulo");
assert_eq!(matches[0].score, 1.0 - 1.0 / 9.0);
assert_eq!(matches.len(), 2);

let todos = SearchOptions { limit: None, cutoff: 0.5 };
assert!(index.search("santo", todos).unwrap().iter().any(|found| found.value == 2));

let erro = index.search("x", SearchOptions { cutoff: 1.5, ..SearchOptions::default() });
assert_eq!(erro.unwrap_err().to_string(), "cutoff must be in (0, 1], got 1.5");
```

`SearchOptions` traz os *kwargs* do Python: `limit` (padrão `Some(5)`,
`None` devolve tudo) e `cutoff` (padrão `0.8`, uma edição a cada cinco
letras). O resultado vem do melhor para o pior, com empate pela chave, e uma
chave com dois valores devolve os dois.

## Recapitulando

- `normalize_text` é a forma canônica; `tokenize` guarda a posição original.
- `levenshtein` / `similarity` medem o erro; `trigrams` é a impressão
  digital do índice.
- `FuzzyIndex::search` acha o nome com erro de digitação sem varrer a lista.
- Tudo conta caracteres, com a tabela Unicode do Python.
