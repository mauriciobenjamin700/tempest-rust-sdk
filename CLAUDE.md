# CLAUDE.md — tempest-rust-sdk

Port Rust (axum + SeaORM) do `tempest-fastapi-sdk`. As regras globais de
`~/.claude/CLAUDE.md` continuam valendo. Aqui fica o que é específico deste
crate ou o que contradiz o default global.

> **Este repositório é um crate publicado no crates.io, não um serviço.** O
> layout de serviço (`~/.claude/rules/service-layout.md`) não se aplica ao
> repo: ele descreve o que o SDK *ajuda a construir*.

| Antes de | Leia |
| --- | --- |
| traduzir qualquer API do Python | [`docs/internal/decisions.md`](./docs/internal/decisions.md) (D3) |
| escolher a próxima fatia, ou dizer o que falta | [`ROADMAP.md`](./ROADMAP.md) e [`docs/internal/parity-map.md`](./docs/internal/parity-map.md) |

## Regras

1. **A fonte da verdade é o Python.** Antes de portar algo, leia o código em
   `../tempest-fastapi-sdk/tempest_fastapi_sdk/<módulo>`, não a doc dele, e
   anote no PR a versão do SDK Python usada como base.
2. **Mesmo nome, mesmo contrato HTTP; tipo fechado.** Siga a tabela D3. Um
   desvio de nome além do casing do acrônimo precisa de decisão nova em
   `decisions.md`.
3. **Paridade se prova com teste de contrato**: o mesmo request nos dois SDKs
   dá o mesmo status e o mesmo corpo.
4. **Rustdoc em inglês** em todo item público (`missing_docs = "deny"`). Zero
   comentário inline explicativo. PT-BR no resto da documentação.
5. **Feature por extra, com o mesmo nome do Python.** Crate opcional entra
   como `optional = true` atrás da feature, nunca na base.
6. **Sem crate ou módulo placeholder.** O crate de macros nasce junto com o
   primeiro derive.
7. **Crate nova passa na regra de suporte (D9) antes de entrar**: precisa de
   versão estável, release nos últimos 12 meses e repositório ativo. Adicione
   a crate em `PLANNED_CRATES` e rode `make audit-crates`. Reprovou? Não entra,
   e o módulo que dependia dela sai do roadmap.
8. Mudou o plano? Edite o `MAPPING` de `scripts/parity_table.py` e regenere
   a tabela do `parity-map.md`, nunca à mão.

## Gate

Não existe CI. O repositório é fora da org `7rc`, então nada de GitHub
Actions. O gate é você:

```bash
make check   # fmt --check · size-check · clippy -D warnings · features · test · rustdoc -D warnings · mkdocs --strict · fixtures-check
```

`features` (`scripts/check_features.sh`) roda `cargo hack --each-feature`
e as combinações com `cfg(all(...))` da lista `COMBINATIONS`, e reprova
aviso. Escreveu código que só existe com duas features juntas? A combinação
entra na lista. Precisa do `cargo install cargo-hack --locked`.

`size-check` reprova `.rs`/`.py` acima de 1000 linhas. `fixtures-check`
grava as fixtures de novo e reprova se alguma mudar: pega gerador quebrado
ou não determinístico, que nenhum teste Rust nota.

- **Fixtures de contrato** vêm do Python real:
  `make fixtures`, que roda `scripts/python_sdk.sh scripts/python_fixtures.py`.
  O `python_sdk.sh` exporta a tag `v1.14.0` do `../tempest-fastapi-sdk` para
  `target/python-sdk/` e roda nela: commit novo no repo Python não vaza para
  a fixture. Subir a base é trocar o `TAG` do script e regenerar. As
  fixtures commitadas permanecem em `v1.0.0` até que as mudanças de
  comportamento e schema da `v1.1..v1.14` sejam portadas para o Rust.
  O script grava `tests/fixtures/*.json` e `builtin_translations.json`. Nunca
  edite fixture à mão: caso novo entra no script e é regenerado.
- **Página nova do site** entra no `nav` do `mkdocs.yml` (PT + `nav_translations`)
  e no módulo `docs_examples` do `lib.rs`. É ele que compila e roda os blocos
  Rust da página como doctest.
  As linhas `# ` que o rustdoc esconde somem também do site
  (`scripts/mkdocs_hooks.py`). Página sem bloco Rust e com aba (`===`), como a
  `install-rust.md`, fica fora do `docs_examples`: o rustdoc lê o texto
  indentado da aba como código.

Publicar é `make publish` (`DRY_RUN=1` empacota e compila sem enviar): exige
árvore limpa em `origin/main`, entrada `## [X.Y.Z] — data` no `CHANGELOG.md`,
tag nova e `make check` verde; depois `cargo publish --workspace` (macros
primeiro) e o push da tag `vX.Y.Z`. Versão no crates.io não se apaga, só se
dá *yank*: subir a versão é editar `workspace.package.version` e o `=X.Y.Z`
da dependência dos macros, e regenerar os snapshots do scaffold
(`TEMPEST_UPDATE_SNAPSHOTS=1 cargo test --all-features --test cli_scaffold`),
que fixam a versão no `Cargo.toml` gerado.

Site: `make docs-deploy` (`DRY_RUN=1` só builda e checa). Builda uma vez,
confere as duas línguas e empurra o build para `gh-pages` com `ghp-import`.
Recusa árvore suja ou `HEAD` diferente de `origin/main`. O Pages serve a
branch; o Actions do repo fica restrito a actions da GitHub só para isso.
