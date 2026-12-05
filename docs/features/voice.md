# Voice input

Speak, and the transcript is appended to the message draft. Nothing is sent, existing draft text is
kept, and the audio never leaves your machines: transcription is whisper.cpp running locally.

Tracking issue: #850. The status below separates what is exercised by automated tests from what
only a person with the hardware can confirm.

## How it works

1. **Capture.** The TUI records from the default microphone to 16 kHz mono f32
   (`crates/forge-voice/src/record.rs`). Phones and browsers record on the device and upload the
   clip instead.
2. **Model.** `voice.model` (`tiny`, `base` default, `small`, `medium`) is a GGML file under
   `<data dir>/models/whisper/` (on Linux `~/.local/share/forge/models/whisper/`). A missing model
   is downloaded from Hugging Face on first use, to a `.part` file renamed when complete.
   `forge voice setup` fetches it ahead of time. This is the only network access voice needs.
3. **Transcribe.** `forge_voice::Transcriber` runs greedy whisper inference; `voice.language`
   (`auto` default) picks the language.
4. **Insert.** The TUI inserts at the cursor with joining spaces only where needed, and prints
   `voice: inserted N chars`. An empty result prints `voice: heard nothing`.

## Surfaces and requirements

| Surface | Capture | Requirements |
|---|---|---|
| TUI (`/voice`, `/record`, Ctrl+V; Enter stops and transcribes, Esc cancels, `r` restarts) | Forge process | Linux: `pw-record` (PipeWire) or `arecord` (ALSA) on `PATH`; no build feature needed. macOS and Windows: built in (CPAL). Other targets: the overlay reports that microphone capture is unavailable |
| Web control page, desktop | Browser or WebView audio | Microphone permission; uploads to the host's `POST /api/voice/transcribe` |
| Mobile | `expo-audio` (WAV on iOS, M4A on Android) | Microphone permission; same endpoint, through the LAN or Anywhere transport |
| `forge voice transcribe <file>` | None (WAV, M4A, AAC, MP4) | Headless check of decode, model and transcription |

The host that runs `forge serve` or the session needs nothing beyond the release binary; the model
is the one runtime download (about 75 MB for `base`).

## Failures you will see

Every failure is shown on the voice card for six seconds and is also written to the transcript as
`voice: ...`, so it can be read after the card closes:

- `no Linux microphone recorder found; install PipeWire tools (pw-record) or ALSA tools (arecord)`
- `microphone capture is unavailable in this build`
- `no input (microphone) device available`
- model download or load failures, with the URL or path
- `transcription stopped unexpectedly` when the worker ends without a result

Over the phone, a first dictation on a host without the model starts the download in the background
and answers "downloading ... try again in a minute"; the recording is kept for a retry.

## Verification status

Exercised by tests in this repository:

- WAV fixture to `decode_audio` to whisper to text (`crates/forge-voice/tests/pipeline.rs`). The
  recogniser step runs when `FORGE_VOICE_TEST_MODEL` names a GGML model, for example
  `FORGE_VOICE_TEST_MODEL=~/.local/share/forge/models/whisper/ggml-base.bin cargo test -p forge-agent-voice --test pipeline`.
  A synthetic espeak voice with the `base` model transcribed the fixture as "please add a unit test
  for the parcel".
- Linux recorder selection, WAV level metering, cancel and stop (`record.rs` tests).
- Transcript insertion spacing and cursor handling, and the error card (`forge-tui`, `support/voice.rs`).

Confirmed by hand on the maintainer's machines (issue #850): web, TUI `/voice`, and native Linux
desktop capture, transcribe and append without sending.

Not verifiable without hardware, and still open in #850: microphone capture on a physical iPhone
and Android phone.
