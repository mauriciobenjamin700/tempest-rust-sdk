# Planilhas: `.xlsx` que o destinatário trabalha

`tempest_rust_sdk::spreadsheet` é o porte da escrita de
`tempest_fastapi_sdk.spreadsheet` da 0.385.0. Um PDF é o que se manda
quando os números estão fechados; a planilha é o que se manda quando quem
recebe precisa ordenar, filtrar, somar de novo ou auditar.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["spreadsheet"] }
```

Os formatos e o tema (`SheetStyle`) estão em todo build; o writer pede a
feature `spreadsheet` (`rust_xlsxwriter`), o mesmo extra do Python.

## Formatos que não mudam com o computador de quem abre

Um formato numérico mora no arquivo, mas o Excel desenha `#,##0.00` com o
locale **de quem lê**: o orçamento feito em São Paulo mostra `1,234.56`
num notebook en-US. Os formatos daqui fixam o pt-BR no próprio formato com
o código de idioma `[$-416]`:

| Constante | Mostra |
| --- | --- |
| `BR_CURRENCY_FORMAT` | `R$ 1.234,56` |
| `BR_CURRENCY_FORMAT_NO_SYMBOL`, `BR_QUANTITY_FORMAT` | `1.234,56` |
| `BR_INTEGER_FORMAT` | `1.234` |
| `BR_PERCENT_FORMAT` | `30,00%` (a célula guarda `0.30`) |
| `BR_DATE_FORMAT`, `BR_DATETIME_FORMAT` | `14/08/2026`, `14/08/2026 19:30` |
| `TEXT_FORMAT` | o texto como está (CPF com zero à esquerda) |

!!! tip "Escreva número, não texto"
    Uma célula com `"R$ 1.234,56"` não ordena nem soma. Uma célula com
    `1234.56` e `BR_CURRENCY_FORMAT` parece igual e continua número.

## O writer

`SheetWriter` guarda o cursor de linha: você descreve as colunas uma vez
e vai acrescentando linhas.

```rust
use tempest_rust_sdk::spreadsheet::{
    BR_CURRENCY_FORMAT, CellValue, Column, Formula, HorizontalAlignment, RowOptions, SheetWriter,
    new_workbook, workbook_to_bytes,
};

let mut workbook = new_workbook(&["Orçamento"]).unwrap();
let mut writer = SheetWriter::new(
    workbook.worksheet_from_index(0).unwrap(),
    vec![
        Column { width: Some(48), wrap: true, ..Column::new("Item") },
        Column { width: Some(12), horizontal: Some(HorizontalAlignment::Center), ..Column::new("Qtd.") },
        Column {
            width: Some(18),
            number_format: Some(BR_CURRENCY_FORMAT.to_owned()),
            ..Column::new("Valor")
        },
    ],
);
writer.title_block(&["PREFEITURA MUNICIPAL", "Pregão 1/2026"], None).unwrap();
writer.header_row(None).unwrap();
let row = RowOptions::default();
writer.write_row(&["Serviço de instalação".into(), 2.into(), 2930.0.into()], &row).unwrap();
writer.write_row(&["Cabo blindado".into(), 10.into(), 12.35.into()], &row).unwrap();
writer
    .total_row(&["Total".into(), CellValue::Empty, Formula::new("=SUM(C4:C5)").unwrap().into()])
    .unwrap();
writer.freeze_below(Some(4)).unwrap();
writer.apply_widths().unwrap();
let bytes: Vec<u8> = workbook_to_bytes(&mut workbook).unwrap();
assert!(bytes.starts_with(b"PK"));
```

- `title_block`: linhas de título mescladas, centralizadas, em negrito.
- `header_row`: o cabeçalho com o fundo e a cor do tema.
- `write_row`: uma linha do corpo; `RowOptions` troca formatos, negrito,
  fundo e grade.
- `group_row` / `total_row`: subtítulo e total, em negrito com o fundo do
  tema.
- `blank_rows`, `freeze_below`, `apply_widths`.

!!! warning "Texto é sempre texto"
    Uma `String` que começa com `=` vira texto, nunca fórmula: só `Formula`
    vira fórmula. Antes dessa separação, todo texto vindo do usuário numa
    exportação era um vetor de injeção de fórmula.

## O que ficou diferente

- `Column::width` é a largura gravada no arquivo, como no openpyxl.
- Toda célula escrita leva o nome da fonte (`Calibri` sem `font_name` no
  tema), onde o openpyxl não grava nome nenhum; o Excel mostra o mesmo.
- Um `title_block` de uma coluna só não mescla: o `rust_xlsxwriter` recusa
  intervalo mesclado de uma célula.
- `Decimal` não existe: dinheiro vai como `f64` com o formato de moeda.
- A leitura (`read_xlsx` e família) e o Google Sheets chegam nas próximas
  fatias.

## Recapitulando

- Formatos com `[$-416]` para o arquivo não mudar com o locale.
- Número na célula, formato na coluna.
- Só `Formula` é fórmula.
