//! Fixture WAV -> `decode_audio` -> whisper, the same path `POST /api/voice/transcribe` and the
//! TUI take after capture. The recogniser needs a real GGML model, so the whisper step runs only
//! when `FORGE_VOICE_TEST_MODEL` points at one; the decode step always runs.

use forge_voice::{decode_audio, Transcriber};

const SPEECH: &[u8] = include_bytes!("fixtures/speech-16k.wav");

#[test]
fn fixture_decodes_to_nonsilent_16k_mono_samples() {
    let samples = decode_audio(SPEECH, Some("wav")).unwrap();
    assert!(
        samples.len() > 16_000,
        "a spoken sentence is longer than 1s"
    );
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.05, "decoded audio is silent (peak {peak})");
}

#[test]
fn fixture_transcribes_with_a_real_model() {
    let Some(model) = std::env::var_os("FORGE_VOICE_TEST_MODEL") else {
        eprintln!("skipped: set FORGE_VOICE_TEST_MODEL to a ggml model path");
        return;
    };
    let samples = decode_audio(SPEECH, Some("wav")).unwrap();
    let text = Transcriber::load(model)
        .unwrap()
        .transcribe(&samples, Some("en"))
        .unwrap()
        .to_lowercase();
    assert!(
        text.contains("unit test"),
        "unexpected transcript: {text:?}"
    );
}
