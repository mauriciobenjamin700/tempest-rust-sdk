# Planilhas: `.xlsx` que o destinatário trabalha

`tempest_rust_sdk::spreadsheet` é o porte da escrita, da leitura e do
Google Sheets de `tempest_fastapi_sdk.spreadsheet` da 1.0.0. Um PDF é o que se manda
quando os números estão fechados; a planilha é o que se manda quando quem
recebe precisa ordenar, filtrar, somar de novo ou auditar.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["spreadsheet"] }
```

Os formatos e o tema (`SheetStyle`) estão em todo build; o writer e os
leitores pedem a feature `spreadsheet`, o mesmo extra do Python.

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

## Ler uma planilha

O caminho inverso: um upload, um arquivo, uma exportação baixada. A linha 1
é o cabeçalho e cada linha depois dela vira um mapa (`XlsxRow`) chaveado
por ele. Linha em branco é pulada sem mexer na numeração.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::spreadsheet::{
    Column, RowOptions, SheetWriter, XlsxCellValue, XlsxLimits, XlsxSource, new_workbook,
    read_xlsx, read_xlsx_as, workbook_to_bytes,
};

#[derive(Debug, Schema)]
struct Venda {
    produto: String,
    total: f64,
}

let mut workbook = new_workbook(&["Vendas"]).unwrap();
let mut writer = SheetWriter::new(
    workbook.worksheet_from_index(0).unwrap(),
    vec![Column::new("produto"), Column::new("total")],
);
writer.header_row(None).unwrap();
writer.write_row(&["Café".into(), 12.5.into()], &RowOptions::default()).unwrap();
writer.write_row(&["Pão".into(), 3.into()], &RowOptions::default()).unwrap();
let source = XlsxSource::from(workbook_to_bytes(&mut workbook).unwrap());

let rows = read_xlsx(&source, "Vendas", &XlsxLimits::default()).unwrap();
assert_eq!(rows[1]["total"], XlsxCellValue::Int(3));

let vendas: Vec<Venda> = read_xlsx_as(&source, 0, true, &XlsxLimits::default()).unwrap();
assert_eq!((vendas[0].produto.as_str(), vendas[0].total), ("Café", 12.5));
```

- `read_xlsx(source, aba, limites)`: uma aba, por título ou posição
  (`SheetRef`; negativa conta do fim, como índice Python).
- `read_xlsx_sheets(source, limites)`: todas as abas, por título, na ordem
  do workbook.
- `read_xlsx_as::<T>(source, aba, omit_blank, limites)`: cada linha vira um
  `T` (`#[derive(Schema)]`). Com `omit_blank`, célula vazia fica de fora e o
  default do campo vale. A primeira linha que falha responde
  `SpreadsheetRowError` (422) com o número da linha na planilha.
- `read_xlsx_async`, `read_xlsx_sheets_async`, `read_xlsx_as_async`: o mesmo
  no pool de bloqueio, no máximo 4 leituras por vez
  (`DEFAULT_MAX_CONCURRENT_XLSX_READS`) ou o `Semaphore` que você passar.

### O que vem em cada célula

`XlsxCellValue` segue as regras do openpyxl:

| Célula | Valor |
| --- | --- |
| número escrito sem `.` nem expoente | `Int` (`50`) |
| qualquer outro número | `Float` (`30.0`) |
| número com formato de data | `DateTime` (data pura à meia-noite) |
| número entre 0 e 1 com formato de data | `Time` |
| formato de duração (`[h]:mm`) | `Duration` |
| data fora do intervalo do calendário | `Text("#VALUE!")` |
| fórmula | o resultado guardado no arquivo |
| erro (`#DIV/0!`) | o texto do erro |

!!! tip "Declare número como `f64`"
    A exportação do Google grava `30.0` e `50` na mesma coluna. Um campo
    `i64` recusa o `30.0`; um `f64` aceita os dois.

### Limites contra arquivo malicioso

Um `.xlsx` é um ZIP, e o tamanho do upload não diz nada do que vai ser lido:
1,7 MB podem virar 505 MB de XML. Antes de abrir qualquer aba, o leitor
confere o diretório central do ZIP; depois, conta as linhas enquanto lê.

| `XlsxLimits` | Padrão | Passou? |
| --- | --- | --- |
| `max_uncompressed_bytes` | 100 MiB | `SpreadsheetTooLargeError` (413) |
| `max_compression_ratio` | 100 (membros de 1 MiB ou mais) | `SpreadsheetTooLargeError` (413) |
| `max_rows` | 100 000 linhas de dados por aba | `SpreadsheetTooLargeError` (413) |

`None` desliga um limite; zero ou negativo é recusado com
`SpreadsheetReadError::Invalid`, o `ValueError` do Python. O leitor nunca
devolve parte de uma aba.

!!! warning "Arquivo que não é planilha"
    Um arquivo que não é ZIP, ou um ZIP sem as partes do workbook, responde
    `InvalidSpreadsheetError` (422); uma aba que não existe,
    `SheetNotFoundError` (422), com as abas que existem em `details`.

## Ler uma planilha do Google

Uma planilha compartilhada como "qualquer pessoa com o link" se lê sem
chave de API, pela exportação pública. Qualquer forma do link serve: o de
compartilhar, o de edição, um com `#gid=` (a aba), um sem `https://` ou o
ID puro.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::spreadsheet::{
    GoogleCsvLimits, GoogleExportFormat, SheetExportClient, SpreadsheetReadError,
    google_sheet_export_url, read_google_sheet_as,
};

#[derive(Debug, Schema)]
struct Venda {
    produto: String,
    total: f64,
}

async fn importar(client: &dyn SheetExportClient, link: &str) -> Result<Vec<Venda>, SpreadsheetReadError> {
    read_google_sheet_as::<Venda>(client, link, true, GoogleCsvLimits::default()).await
}

let url = google_sheet_export_url(
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit#gid=42",
    GoogleExportFormat::Csv,
)
.unwrap();
assert_eq!(url, "https://docs.google.com/spreadsheets/d/1AbC-_9z/export?format=csv&gid=42");
```

- `read_google_sheet(client, link, limites)`: uma aba como CSV. Toda célula
  é **texto formatado** no locale da planilha (`"R$ 1.234,56"`).
- `read_google_sheet_as::<T>(...)`: cada linha num schema; a primeira que
  falha responde `GoogleSheetRowError` (422) com o número da linha.
- `download_google_sheet_xlsx(client, link, max_bytes)`: o workbook
  inteiro em `.xlsx`, para `read_xlsx` e família.
- `read_google_sheet_xlsx(client, link, max_bytes, limites)`: todas as
  abas, com célula tipada.

O `client` é um `SheetExportClient`. Com a feature `http`, o
`reqwest::Client` implementa o trait: passe
`reqwest::Client::builder().timeout(...)` com o timeout que quiser. Em
teste, implemente o trait com respostas prontas.

!!! warning "Planilha não compartilhada"
    Sem o compartilhamento por link, o Google responde a página de login
    em HTML. O leitor confere o `Content-Type` e responde
    `GoogleSheetAccessError` (502) com a URL, o status e o tipo recebido.

O corpo é contado enquanto chega: passou de 10 MiB (CSV) ou 32 MiB
(`.xlsx`), a transferência para com `SpreadsheetTooLargeError` (413).

## O que ficou diferente

- `Column::width` é a largura gravada no arquivo, como no openpyxl.
- Toda célula escrita leva o nome da fonte (`Calibri` sem `font_name` no
  tema), onde o openpyxl não grava nome nenhum; o Excel mostra o mesmo.
- Um `title_block` de uma coluna só não mescla: o `rust_xlsxwriter` recusa
  intervalo mesclado de uma célula.
- `Decimal` não existe: dinheiro vai como `f64` com o formato de moeda.
- `CellValue::Bool` é a célula booleana que o openpyxl grava para um `bool`
  (D81).
- A fonte é `XlsxSource`: bytes ou caminho. Objeto de arquivo não entra;
  leia o upload para `Vec<u8>`.
- A leitura não usa engine pronta: lê o XML com `zip` e `quick-xml` para
  separar `30` de `30.0` como o openpyxl.
- Data e hora chegam ao schema como texto ISO 8601, e duração como
  segundos.
- O semáforo das leituras async é um só no processo; no Python é um por
  event loop.
- O `client` é obrigatório: não há cliente próprio com `timeout` como no
  Python. O redirect segue a política do cliente (o `reqwest` segue por
  padrão).
- O formato da exportação é o enum `GoogleExportFormat`: o `ValueError`
  de formato inválido não existe.
- O `gid` aceita só dígitos ASCII; o `\d` do Python aceita outros
  dígitos Unicode.

## Recapitulando

- Formatos com `[$-416]` para o arquivo não mudar com o locale.
- Número na célula, formato na coluna.
- Só `Formula` é fórmula.
- `read_xlsx` lê uma aba como linhas chaveadas pelo cabeçalho;
  `read_xlsx_as` valida cada linha num schema.
- O ZIP é conferido antes da leitura; passou do limite, 413 sem dado
  parcial.
- Planilha do Google por link, sem chave de API: CSV com texto formatado
  ou `.xlsx` tipado, pelo `SheetExportClient`.
