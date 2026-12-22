# Speech: transcribe and synthesize over HTTP

Turns a recording into text and text into audio on a server that speaks the OpenAI API,
or on an Ollama daemon. It is the port of `genai.openai_compat_speech` and
`genai.ollama_speech`, compared byte for byte with Python v1.0.0 in
`tests/genai_speech_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["genai-hosted", "genai-ollama"] }
```

| Feature | Backend | What for |
| --- | --- | --- |
| `genai-hosted` | `OpenAiCompatSpeech` | OpenAI, or any server with `/audio/transcriptions` and `/audio/speech` |
| `genai-ollama` | `genai::ollama::OllamaSpeech` | the daemon on your machine (`phonon`, `lfm3-audio`) |

No model runs inside your process.

## Transcribe

```rust
use tempest_rust_sdk::genai::{
    LanguageEnum, OpenAiCompatSpeech, OpenAiCompatSpeechOptions, OpenAiTranscribeOptions,
    Transcription,
};

# async fn run(api_key: String) -> Result<(), Box<dyn std::error::Error>> {
let speech = OpenAiCompatSpeech::new(OpenAiCompatSpeechOptions::new("whisper-1", api_key))?;

let recording = tokio::fs::read("call.mp3").await?;
let heard: Transcription = speech
    .transcribe(
        recording.into(),
        OpenAiTranscribeOptions {
            filename: Some("call.mp3".to_owned()),
            language: Some(LanguageEnum::PtBr.whisper_language().to_owned()),
            prompt: Some("Conceição do Mato Dentro, Buscar".to_owned()),
            ..OpenAiTranscribeOptions::default()
        },
    )
    .await?;
println!("{} s: {}", heard.duration, heard.text);
# Ok(())
# }
```

- `filename` matters: OpenAI finds the format from the extension. Of a path, only the
  last part is sent.
- `prompt` is text read as if it came before the recording. Use it to teach proper
  names.
- `language: None` lets the server detect it.
- `with_words: true` asks for the time of each word, in `words`. The spans already come
  in `segments`.

!!! warning "A recording is personal data"
    It leaves your network for the provider. Nothing here logs the audio or the
    transcript, and no error shows either. The `Debug` of `Transcription` shows the text:
    keep it out of your log.

## Speak

```rust
use axum::body::Bytes;
use tempest_rust_sdk::genai::{GenAiError, OpenAiCompatSpeech, OpenAiSynthesizeOptions};

# async fn run(speech: OpenAiCompatSpeech) -> Result<(), GenAiError> {
let wav: Bytes = speech
    .synthesize(
        "Your order is on its way.",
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

OpenAI needs a speech model: set `speech_model` (`"tts-1"`) when you build the client.
`language` and `speaker_wav` (a clip to clone the voice from) are extra fields OpenAI
does not have; `tempest-ai` reads both.

### In pieces

`synthesize_stream` hands over the audio while it is made, and the player starts on the
first piece. It is 16-bit mono samples at 24 kHz, without a header. Every piece holds
whole samples.

```rust
use tempest_rust_sdk::genai::{
    GenAiError, OpenAiCompatSpeech, StreamingSpeechSynthesizer, SynthesizeStreamOptions,
};

# async fn run(speech: OpenAiCompatSpeech) -> Result<(), GenAiError> {
let mut audio = speech.synthesize_stream("Good morning!", SynthesizeStreamOptions::default());
while let Some(piece) = audio.next().await {
    let piece = piece?;
    println!("{} bytes", piece.len());
}
# Ok(())
# }
```

The request goes out on the first `next()`. Dropping the stream closes the connection. If
the server goes down midway, the last item is an error: half an audio never passes for a
whole one.

## On Ollama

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
let speech = OllamaSpeech::new(OllamaSpeechOptions::new("lfm3-audio"))?;

let voices: Vec<String> = speech.voices().await?;
let with_voice = OllamaSynthesizeOptions {
    voice: Some("female-portuguese".to_owned()),
    ..OllamaSynthesizeOptions::default()
};
let wav: Bytes = speech.synthesize("Olá!", with_voice.clone()).await?;
let heard: Transcription = speech.transcribe(wav, TranscribeOptions::default()).await?;
# let _ = (voices, heard);
# Ok(())
# }

async fn speak(speech: OllamaSpeech, text: String) -> Result<Response, GenAiError> {
    speech.speech_response(&text, OllamaSynthesizeOptions::default()).await
}
```

- The voice decides the language. `language`, `prompt` and `temperature` are a `422`: the
  daemon would ignore them without a word.
- The daemon writes the WAV header before it knows the length. `synthesize` fixes it;
  `stream_speech` in WAV passes it on as it came.
- `speech_response` is the ready answer of a route. It waits for the first piece, so a
  voice that does not exist is a `422` and not a silent `200`.

## In agents and in the chat

Both backends are a `SpeechTranscriber` and a `SpeechSynthesizer`. They go straight into
`transcribe_audio_tool` and `speak_tool` ([Agents](agents.md)) and into the `speak` of the
[`AiChatPipeline`](genai-chat.md).

## The `/transcribe` and `/tts` routes

`make_genai_router` ([Routes of the model](genai-chat.md#routes-of-the-model)) publishes
both. It needs the features `api` and `sse`, and `/transcribe` also needs `storage`, which
brings the form reader:

```rust
use std::sync::Arc;

use axum::Router;
use tempest_rust_sdk::genai::{
    GenAiError, GenAiRouterOptions, OpenAiCompatSpeech, make_genai_router,
};

fn routes(speech: OpenAiCompatSpeech) -> Result<Router, GenAiError> {
    let speech: Arc<OpenAiCompatSpeech> = Arc::new(speech);
    make_genai_router(GenAiRouterOptions {
        speech_to_text: Some(speech.clone()),
        text_to_speech: Some(speech),
        ..GenAiRouterOptions::default()
    })
}
```

```bash
curl "localhost:8000/api/genai/transcribe?language=en" \
  -F "file=@meeting.mp3" -F "prompt=Tempest, axum"

curl localhost:8000/api/genai/tts -H "Content-Type: application/json" \
  -d '{"text": "Hello!", "speaker": "nova"}' -o hello.wav
```

- `/transcribe` takes the audio in the `file` field and returns the `Transcription` as
  JSON. The file name goes on to the server, so send the right extension.
- `/tts` returns the whole WAV, as `audio/wav`.
- The audio is counted **while it arrives**. Past `max_upload_bytes` of
  `GenAiRequestLimits` (25 MiB) the route stops reading and answers `413`, without calling
  the server. The text of `/tts` goes up to `max_tts_chars` (5000), with a `422`.

!!! danger "This router knows no users"
    Every call costs money. Mount it behind a layer that authenticates.

## Limits and errors

| What happened | Error | Answer of your API |
| --- | --- | --- |
| Audio over `max_upload_bytes` (25 MiB), refused before it is sent | `GenAiError::Refused` | `413` |
| The server refused the audio, the voice or the text | `GenAiError::Refused` | `422` (or `413`) |
| Key refused, rate limit, provider down | `GenAiError::Hosted` | `500`, logged |
| Model not pulled on Ollama | `GenAiError::Ollama` | `500`, logged |
| Connection lost or timed out | `GenAiError::Failed` | `500`, logged |

The client repeats a connection error and the statuses `429` and `5xx`. It does **not**
repeat a read that timed out: the server may have done the work already, and charged for
it.

## What differs from Python

- The audio comes in as bytes, not as a path: read the file and say its `filename`. There
  is no `out_path` either: write the bytes yourself.
- There is only `voice`, without the duplicate `speaker`, so the two cannot disagree.
- `max_upload_bytes` does not exist in Python, which sends any size.
- When the server's refusal is not the documented JSON, the message is just the status
  (`HTTP 400`). Python copies the body, which can repeat the request.
- On `/transcribe`, audio that is too large stops being read halfway, and the file name
  goes on to the server. Python receives the whole body before it measures it, and sends
  the name `audio`.
- A stream that ends in the middle of a sample is an error; Python drops the byte.
- In `details`, the `model` of a refused synthesis is the speech one. Python puts the
  transcription one.
- A redirect from Ollama is an error. Python returns its body as audio.

Local speech, speaker separation and voice recognition stay out (`D9`).

## Recap

- `OpenAiCompatSpeech` for a provider; `OllamaSpeech` for your machine.
- `transcribe` takes bytes; say the `filename`.
- `synthesize` waits for the whole audio; `synthesize_stream` and `stream_speech` hand it
  over in pieces.
- `make_genai_router` publishes `/transcribe` and `/tts`.
- A refusal is a `422` or a `413` for the caller; anything else is a `500`.
