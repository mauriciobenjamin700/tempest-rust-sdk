# Fala: transcrever e sintetizar por HTTP

Transforma gravação em texto e texto em áudio num servidor que fala a API da OpenAI,
ou num daemon Ollama. É o porte de `genai.openai_compat_speech` e
`genai.ollama_speech`, comparado byte a byte com o Python v1.0.0 em
`tests/genai_speech_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "genai-ollama"] }
```

| Feature | Backend | Para quê |
| --- | --- | --- |
| `genai-hosted` | `OpenAiCompatSpeech` | OpenAI, ou qualquer servidor com `/audio/transcriptions` e `/audio/speech` |
| `genai-ollama` | `genai::ollama::OllamaSpeech` | o daemon na sua máquina (`phonon`, `lfm3-audio`) |

Nenhum modelo roda dentro do seu processo.

## Transcrever

```rust
use tempest_rust_sdk::genai::{
    LanguageEnum, OpenAiCompatSpeech, OpenAiCompatSpeechOptions, OpenAiTranscribeOptions,
    Transcription,
};

# async fn run(api_key: String) -> Result<(), Box<dyn std::error::Error>> {
let fala = OpenAiCompatSpeech::new(OpenAiCompatSpeechOptions::new("whisper-1", api_key))?;

let gravacao = tokio::fs::read("ligacao.mp3").await?;
let ouvido: Transcription = fala
    .transcribe(
        gravacao.into(),
        OpenAiTranscribeOptions {
            filename: Some("ligacao.mp3".to_owned()),
            language: Some(LanguageEnum::PtBr.whisper_language().to_owned()),
            prompt: Some("Conceição do Mato Dentro, Buscar".to_owned()),
            ..OpenAiTranscribeOptions::default()
        },
    )
    .await?;
println!("{} s: {}", ouvido.duration, ouvido.text);
# Ok(())
# }
```

- `filename` importa: a OpenAI descobre o formato pela extensão. De um caminho, só a
  última parte é enviada.
- `prompt` é um texto lido como se viesse antes da gravação. Serve para ensinar nome
  próprio.
- `language: None` deixa o servidor detectar.
- `with_words: true` pede o tempo de cada palavra, em `words`. Os trechos já vêm em
  `segments`.

!!! warning "A gravação é dado pessoal"
    Ela sai da sua rede para o provedor. Nada aqui registra o áudio nem a transcrição,
    e nenhum erro mostra os dois. O `Debug` da `Transcription` mostra o texto: não a
    coloque no log.

## Falar

```rust
use axum::body::Bytes;
use tempest_rust_sdk::genai::{GenAiError, OpenAiCompatSpeech, OpenAiSynthesizeOptions};

# async fn run(fala: OpenAiCompatSpeech) -> Result<(), GenAiError> {
let wav: Bytes = fala
    .synthesize(
        "Seu pedido saiu para entrega.",
        OpenAiSynthesizeOptions {
            voice: Some("alloy".to_owned()),
            ..OpenAiSynthesizeOptions::default()
        },
    )
    .await?;
# let _ = wav;
# Ok(())
# }
```

A OpenAI precisa de um modelo de voz: preencha `speech_model` (`"tts-1"`) ao construir.
`language` e `speaker_wav` (um clipe para clonar a voz) são campos a mais, que a OpenAI
não tem; o `tempest-ai` lê os dois.

### Em pedaços

`synthesize_stream` entrega o áudio enquanto ele é feito, e o tocador começa no
primeiro pedaço. São amostras de 16 bits, mono, a 24 kHz, sem cabeçalho. Cada pedaço
tem amostras inteiras.

```rust
use tempest_rust_sdk::genai::{
    GenAiError, OpenAiCompatSpeech, StreamingSpeechSynthesizer, SynthesizeStreamOptions,
};

# async fn run(fala: OpenAiCompatSpeech) -> Result<(), GenAiError> {
let mut audio = fala.synthesize_stream("Bom dia!", SynthesizeStreamOptions::default());
while let Some(pedaco) = audio.next().await {
    let pedaco = pedaco?;
    println!("{} bytes", pedaco.len());
}
# Ok(())
# }
```

A requisição sai no primeiro `next()`. Largar o stream fecha a conexão. Se o servidor
cair no meio, o último item é um erro: áudio pela metade nunca passa por completo.

## No Ollama

```bash
ollama pull lfm3-audio
```

```rust
use axum::body::Bytes;
use axum::response::Response;
use tempest_rust_sdk::genai::ollama::{
    OllamaSpeech, OllamaSpeechOptions, OllamaSynthesizeOptions,
};
use tempest_rust_sdk::genai::{GenAiError, SpeechTranscriber, TranscribeOptions, Transcription};

# async fn run() -> Result<(), GenAiError> {
let fala = OllamaSpeech::new(OllamaSpeechOptions::new("lfm3-audio"))?;

let vozes: Vec<String> = fala.voices().await?;
let com_voz = OllamaSynthesizeOptions {
    voice: Some("female-portuguese".to_owned()),
    ..OllamaSynthesizeOptions::default()
};
let wav: Bytes = fala.synthesize("Olá!", com_voz.clone()).await?;
let ouvido: Transcription = fala.transcribe(wav, TranscribeOptions::default()).await?;
# let _ = (vozes, ouvido);
# Ok(())
# }

async fn falar(fala: OllamaSpeech, texto: String) -> Result<Response, GenAiError> {
    fala.speech_response(&texto, OllamaSynthesizeOptions::default()).await
}
```

- A voz decide o idioma. `language`, `prompt` e `temperature` dão `422`: o daemon os
  ignoraria calado.
- O daemon escreve o cabeçalho do WAV antes de saber o tamanho. O `synthesize` corrige;
  o `stream_speech` em WAV repassa como veio.
- `speech_response` é a resposta pronta de uma rota. Ela espera o primeiro pedaço, então
  uma voz que não existe é `422`, e não um `200` mudo.

## Nos agentes e no chat

Os dois backends são `SpeechTranscriber` e `SpeechSynthesizer`. Servem direto em
`transcribe_audio_tool` e `speak_tool` ([Agentes](agents.md)) e no `speak` do
[`AiChatPipeline`](genai-chat.md).

## Rotas `/transcribe` e `/tts`

O `make_genai_router` ([Rotas do modelo](genai-chat.md#rotas-do-modelo)) publica os dois.
Ele pede as features `api` e `sse`, e o `/transcribe` pede também `storage`, que traz o
leitor de formulário:

```rust
use std::sync::Arc;

use axum::Router;
use tempest_rust_sdk::genai::{
    GenAiError, GenAiRouterOptions, OpenAiCompatSpeech, make_genai_router,
};

fn routes(fala: OpenAiCompatSpeech) -> Result<Router, GenAiError> {
    let fala: Arc<OpenAiCompatSpeech> = Arc::new(fala);
    make_genai_router(GenAiRouterOptions {
        speech_to_text: Some(fala.clone()),
        text_to_speech: Some(fala),
        ..GenAiRouterOptions::default()
    })
}
```

```bash
curl "localhost:8000/api/genai/transcribe?language=pt" \
  -F "file=@reuniao.mp3" -F "prompt=Tempest, axum"

curl localhost:8000/api/genai/tts -H "Content-Type: application/json" \
  -d '{"text": "Olá!", "speaker": "nova"}' -o ola.wav
```

- `/transcribe` recebe o áudio no campo `file` e devolve a `Transcription` em JSON. O nome
  do arquivo segue para o servidor, então mande a extensão certa.
- `/tts` devolve o WAV inteiro, como `audio/wav`.
- O áudio é contado **enquanto chega**. Passou de `max_upload_bytes` do
  `GenAiRequestLimits` (25 MiB), a rota para de ler e responde `413`, sem chamar o
  servidor. O texto do `/tts` vai até `max_tts_chars` (5000), com `422`.

!!! danger "Este router não conhece usuários"
    Cada chamada custa dinheiro. Monte-o atrás de uma camada que autentica.

## Limites e erros

| O que houve | Erro | Resposta da sua API |
| --- | --- | --- |
| Áudio acima de `max_upload_bytes` (25 MiB), recusado antes do envio | `GenAiError::Refused` | `413` |
| O servidor recusou o áudio, a voz ou o texto | `GenAiError::Refused` | `422` (ou `413`) |
| Chave recusada, limite de uso, provedor fora | `GenAiError::Hosted` | `500`, registrado |
| Modelo não baixado no Ollama | `GenAiError::Ollama` | `500`, registrado |
| Conexão caiu ou estourou o tempo | `GenAiError::Failed` | `500`, registrado |

O cliente refaz erro de conexão e status `429` e `5xx`. Ele **não** refaz leitura que
estourou o tempo: o servidor já pode ter feito, e cobrado, o trabalho.

## Diferente do Python

- O áudio entra como bytes, e não como caminho: leia o arquivo e diga o `filename`.
  Também não há `out_path`: grave os bytes você.
- Há só `voice`, sem o `speaker` repetido, então os dois não podem discordar.
- `max_upload_bytes` não existe no Python, que envia qualquer tamanho.
- Se a recusa do servidor não é o JSON documentado, a mensagem é só o status
  (`HTTP 400`). O Python copia o corpo, que pode repetir o pedido.
- No `/transcribe`, o áudio grande demais para de ser lido no meio, e o nome do arquivo
  segue para o servidor. O Python recebe o corpo inteiro antes de medir, e envia o nome
  `audio`.
- Stream que termina no meio de uma amostra é erro; o Python descarta o byte.
- Em `details`, o `model` de uma síntese recusada é o de voz. O Python põe o de
  transcrição.
- Um redirecionamento do Ollama é erro. O Python devolve o corpo dele como áudio.

Ficam de fora a fala local, a separação de falantes e o reconhecimento de voz (`D9`).

## Recapitulando

- `OpenAiCompatSpeech` para um provedor; `OllamaSpeech` para a sua máquina.
- `transcribe` recebe bytes; diga o `filename`.
- `synthesize` espera o áudio inteiro; `synthesize_stream` e `stream_speech` entregam
  em pedaços.
- `make_genai_router` publica `/transcribe` e `/tts`.
- Recusa é `422` ou `413` para quem chamou; o resto é `500`.
