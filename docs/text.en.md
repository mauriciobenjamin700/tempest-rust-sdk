# Text: normalization and typo-tolerant lookup

`tempest_rust_sdk::text` answers "what did the user mean?" over a known list
of names (cities, products, categories) without a model: no weights, no GPU,
and a typo costs one edit. It ports `tempest_fastapi_sdk.text` from 0.385.0
and needs no feature: as in Python, the module is in every build.

- `normalize_text`, `strip_accents` and `tokenize`: one canonical form (no
  accents, case folded, punctuation as spaces) and the tokens with their
  position in the original text;
- `levenshtein`, `similarity` and `trigrams`: edit distance with adjacent
  swaps, the `0` to `1` ratio and the trigram set;
- `FuzzyIndex`: names to values, with exact and typo-tolerant search through
  a trigram index.

## Normalize

`normalize_text` is the form used for comparison: accents stripped, Python's
case folding (`"ß"` becomes `"ss"`), every run that is not a letter or digit
turned into one space, and the ends trimmed.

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

!!! note "Positions in characters"
    `start`, `end`, the lengths and the edit distance count characters
    (code points), as Python does, not bytes. To cut the original text use
    `Token::original`, which comes ready.

The Unicode table is the pinned Python's (Unicode 15.1, `unidata_version()`):
which code points exist, which are letters or digits (`str.isalnum`) and
where `casefold` differs from `lower`. Rust ships a newer Unicode; a
character Python does not know yet passes unchanged, as in Python. The
contract checks `strip_accents` and `normalize_text` over **every** one of
the 1,112,064 code points.

## Distance and similarity

`levenshtein` counts insertion, deletion, substitution and the swap of two
neighbours (the optimal string alignment distance). With `limit`, it stops
early and returns `limit + 1` once past it, computing only the band around
the diagonal.

```rust
use tempest_rust_sdk::text::{levenshtein, similarity, trigrams};

assert_eq!(levenshtein("soa", "sao", None), 1);
assert_eq!(levenshtein("kitten", "sitting", None), 3);
assert_eq!(levenshtein("kitten", "sitting", Some(1)), 2);
assert_eq!(similarity("paulo", "paolo"), 0.8);
assert!(trigrams("rio").contains(" ri"));
```

## Search with typos

`FuzzyIndex` keeps normalized names and answers which ones look like the
query. The query's trigrams pick the candidates and the exact distance runs
on them alone; the filter never drops a name the distance would accept.

```rust
use tempest_rust_sdk::text::{FuzzyIndex, SearchOptions};

let index = FuzzyIndex::new([("São Paulo", 1), ("Santos", 2), ("sao paulo", 3)]);
assert_eq!(index.len(), 2);
assert_eq!(index.exact("SAO PAULO"), vec![1, 3]);

let matches = index.search("sao paolo", SearchOptions::default()).unwrap();
assert_eq!(matches[0].key, "sao paulo");
assert_eq!(matches[0].score, 1.0 - 1.0 / 9.0);
assert_eq!(matches.len(), 2);

let all = SearchOptions { limit: None, cutoff: 0.5 };
assert!(index.search("santo", all).unwrap().iter().any(|found| found.value == 2));

let error = index.search("x", SearchOptions { cutoff: 1.5, ..SearchOptions::default() });
assert_eq!(error.unwrap_err().to_string(), "cutoff must be in (0, 1], got 1.5");
```

`SearchOptions` carries Python's keyword arguments: `limit` (default
`Some(5)`, `None` returns everything) and `cutoff` (default `0.8`, one edit
in five letters). Results come best first, ties by key, and a key holding
two values returns both.

## Recap

- `normalize_text` is the canonical form; `tokenize` keeps the original
  position.
- `levenshtein` / `similarity` measure the typo; `trigrams` is the index
  fingerprint.
- `FuzzyIndex::search` finds the misspelled name without scanning the list.
- Everything counts characters, with Python's Unicode table.
