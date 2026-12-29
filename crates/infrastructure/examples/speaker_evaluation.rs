//! Extract public benchmark embeddings through the production local adapter.
use parakeet_application::processing::{EmbeddingRequest, VoiceEmbeddings};
use parakeet_domain::{AudioTrack, TrackKind};
use parakeet_infrastructure::{
    models::ModelFiles, priority::select_reservation, speech::LocalSpeech,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    error::Error,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
    path::PathBuf,
    sync::Arc,
};

#[derive(Deserialize)]
struct Clip {
    id: String,
    recording: String,
    path: String,
    duration_ms: i64,
    domain: TrackKind,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [model_root, model, clips, output] = arguments.as_slice() else {
        return Err("usage: speaker_evaluation MODEL_ROOT MODEL CLIPS_JSONL OUTPUT_JSONL".into());
    };
    let model_root = PathBuf::from(model_root).canonicalize()?;
    let input = BufReader::new(File::open(clips)?);
    let mut output = BufWriter::new(File::options().write(true).create_new(true).open(output)?);
    let model = model.to_str().ok_or("model must be UTF-8")?.to_owned();
    let reservation = select_reservation(None, None, false, &model_root)?;
    let engine = LocalSpeech::new(
        Arc::new(ModelFiles::new(model_root)),
        "unused-diarization-helper".into(),
        reservation,
    );

    for line in input.lines() {
        let clip: Clip = serde_json::from_str(&line?)?;
        let track = AudioTrack {
            id: clip.id.clone(),
            recording_id: clip.recording,
            kind: clip.domain,
            path: clip.path,
            start_offset_ms: Some(0),
            sample_rate: Some(16_000),
            duration_ms: Some(clip.duration_ms),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({"public_evaluation_fixture": true}),
        };
        let request = EmbeddingRequest {
            track,
            start_ms: 0,
            end_ms: clip.duration_ms,
            model: model.clone(),
            yields_to_dictation: false,
        };
        let row = match engine.embed(&request).await {
            Ok(embedding) => json!({"id": clip.id, "embedding": embedding}),
            Err(error) => json!({"id": clip.id, "error": error.to_string()}),
        };
        serde_json::to_writer(&mut output, &row)?;
        writeln!(output)?;
        output.flush()?;
    }
    Ok(())
}
