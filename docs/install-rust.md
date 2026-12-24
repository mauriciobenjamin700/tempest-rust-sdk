# Instale o Rust

Esta é a primeira página para quem nunca usou Rust. No fim dela você tem o
compilador e o `cargo` funcionando. Depois,
[Sua primeira API](first-project.md) cria o projeto.

Os comandos de Linux foram executados num Debian 12 limpo, e as saídas são as
que apareceram. A instalação no macOS e no Windows segue a página oficial do
Rust, sem teste nosso.

## O que é o cargo

O **cargo** é a ferramenta de projetos do Rust. Ele vem junto com a linguagem
e resolve quase tudo do dia a dia:

| O que você precisa fazer | Comando |
| --- | --- |
| criar um projeto | `cargo new minha-api` |
| adicionar uma biblioteca | `cargo add axum` |
| compilar e rodar | `cargo run` |
| só conferir se compila, mais rápido | `cargo check` |
| rodar os testes | `cargo test` |

No Rust, uma biblioteca se chama **crate**, e o catálogo público é o
[crates.io](https://crates.io). Se você vem do Python, o cargo faz o papel do
`uv`, e o `Cargo.toml` o do `pyproject.toml`. Não existe ambiente virtual:
cada projeto guarda o que compilou na própria pasta `target/`.

## Instale

=== "Linux"

    O Rust usa o compilador C do sistema para montar o executável. No Debian
    e no Ubuntu:

    ```bash
    sudo apt install -y build-essential curl
    ```

    Depois, o instalador oficial, o `rustup`:

    ```bash
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    ```

    Ele mostra onde vai instalar e pergunta como seguir. Aperte Enter para
    a instalação padrão:

    ```text
    1) Proceed with standard installation (default - just press enter)
    2) Customize installation
    3) Cancel installation
    >
    ```

    No fim, aparece a versão instalada:

    ```text
      stable-x86_64-unknown-linux-gnu installed - rustc 1.101.0 (4fe83d837 2026-12-22)


    Rust is installed now. Great!
    ```

=== "macOS"

    As ferramentas de linha de comando da Apple trazem o compilador C:

    ```bash
    xcode-select --install
    ```

    O instalador é o mesmo do Linux:

    ```bash
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    ```

=== "Windows"

    Baixe e execute o `rustup-init.exe` em <https://rustup.rs>. Ele avisa se
    faltar o Visual Studio C++ Build Tools, que tem o compilador, e oferece a
    instalação.

Feche e abra o terminal, ou carregue o cargo no terminal atual:

```bash
. "$HOME/.cargo/env"
```

Confira:

```bash
cargo --version
```

```text
cargo 1.101.0 (6b5fa4792 2026-12-16)
```

!!! warning "Precisa do Rust 1.94 ou mais novo"
    Já tinha o Rust instalado? Atualize com `rustup update stable`. Num Rust
    mais antigo, o `cargo add` não para com erro: ele avisa e escolhe uma
    versão velha do SDK, e os exemplos daqui não batem com ela.

    ```text
    warning: ignoring tempest-rust-sdk@0.3.0 (which requires rustc 1.94) as it is incompatible with rustc 1.93.1
          Adding tempest-rust-sdk v0.1.0 to dependencies
    ```

## Se algo deu errado

??? failure "`cargo: command not found`"
    O terminal foi aberto antes da instalação. Abra outro, ou rode
    `. "$HOME/.cargo/env"`.

??? failure "``error: linker `cc` not found``"
    Falta o compilador C. No Debian e no Ubuntu,
    `sudo apt install -y build-essential`; no macOS, `xcode-select --install`.

## Recapitulando

- O `rustup` instala o Rust e o `cargo`; `rustup update stable` atualiza.
- O Linux e o macOS precisam também do compilador C do sistema.
- `cargo --version` confirma a instalação.

Próximo passo: **[Sua primeira API](first-project.md)**.

## Documentação oficial

| Assunto | Link |
| --- | --- |
| Instalação e `rustup` | <https://rust-lang.org/tools/install/> |
| O livro do cargo | <https://doc.rust-lang.org/cargo/> |
| Aprender Rust, em português | <https://rust-br.github.io/rust-book-pt-br/> |
| Rust no VS Code | <https://code.visualstudio.com/docs/languages/rust> |
