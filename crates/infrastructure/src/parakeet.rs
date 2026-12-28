//! Local NVIDIA Parakeet TDT v3. ModelFiles verifies this exact INT8 export.
use crate::word_timing::{TokenTiming, timed_words};
use parakeet_application::CapabilityError;
use parakeet_rs::{ParakeetTDT, TimedToken};
use serde_json::json;
use std::path::Path;

pub const RUNTIME: &str = "parakeet-rs-0.5.0:tdt-v3:cpu-int8:threads4:20000ms:no-overlap:tokens-v1";
pub const CHUNK_MS: i64 = 20_000;

pub fn load(directory: &Path) -> Result<Box<ParakeetTDT>, CapabilityError> {
    // The SDK searches for full-precision exports before the pinned INT8 files.
    // Never let an extra graph shadow a verified model.
    for name in [
        "encoder-model.onnx",
        "encoder.onnx",
        "decoder_joint-model.onnx",
    ] {
        if directory
            .join(name)
            .try_exists()
            .map_err(CapabilityError::new)?
        {
            return Err(CapabilityError::message(
                "Unexpected graph in Parakeet model directory. Reinstall the verified model.",
            ));
        }
    }
    let env = parakeet_rs::ort::init()
        .build()
        .map_err(CapabilityError::new)?;
    let config = parakeet_rs::ExecutionConfig::new().with_environment(env);
    ParakeetTDT::from_pretrained(directory, Some(config))
        .map(Box::new)
        .map_err(CapabilityError::new)
}

use crate::speech::DecodedSegment;

pub fn segments(
    tokens: &[TimedToken],
    origin: i64,
    duration: i64,
    offset: Option<i64>,
    rms: f64,
    timed: bool,
) -> Result<Vec<DecodedSegment>, CapabilityError> {
    let mut out = vec![];
    let mut first = 0;
    for (i, token) in tokens.iter().enumerate() {
        if !token.start.is_finite()
            || !token.end.is_finite()
            || token.start < 0.
            || token.end < token.start
        {
            return Err(CapabilityError::message("Invalid Parakeet token timing"));
        }
        // Break at sentence boundaries or a pause, never inside a word.
        if let Some(next) = tokens.get(i + 1)
            && (!next.text.starts_with(char::is_whitespace)
                || (!token.text.ends_with(['.', '?', '!', '。', '？', '！'])
                    && next.start - token.end < 0.8))
        {
            continue;
        }
        let group = &tokens[first..=i];
        first = i + 1;
        let text = group
            .iter()
            .map(|t| t.text.as_str())
            .collect::<String>()
            .trim()
            .to_owned();
        if text.is_empty() {
            continue;
        }
        // Encoder time steps are 80 ms. Bound the final padded frame by decoded audio.
        let ms = |s: f32| ((s * 1000.).round() as i64).min(duration);
        let start = origin + ms(group[0].start);
        let end = origin + ms(token.end);
        if end < start {
            return Err(CapabilityError::message("Out-of-order Parakeet segment"));
        }
        let mut evidence = json!({"local_start_ms":start,"local_end_ms":end,"chunk_rms":rms,
            "uncertain_speech":rms<0.0003,"attribution":"unknown","timing_quality":"model_segment"});
        if timed {
            let timings = group
                .iter()
                .map(|t| TokenTiming {
                    bytes: t.text.as_bytes().to_vec(),
                    start_ms: ms(t.start),
                    end_ms: ms(t.end),
                })
                .collect::<Vec<_>>();
            evidence["word_timing_version"] = json!(1);
            evidence["words"] = json!(timed_words(
                &text,
                &timings,
                origin,
                duration,
                offset,
                "parakeet_tdt_token_estimate"
            ));
            evidence["raw_token_timing"] = json!(
                timings
                    .iter()
                    .map(|t| json!({"bytes":t.bytes,"start_ms":t.start_ms,"end_ms":t.end_ms}))
                    .collect::<Vec<_>>()
            );
        }
        out.push(DecodedSegment {
            text,
            start,
            end,
            evidence,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_uses_track_and_chunk_offsets_without_guessing_missing_times() {
        let tokens = [
            TimedToken {
                text: " First.".into(),
                start: 0.25,
                end: 0.5,
            },
            TimedToken {
                text: " Again".into(),
                start: 0.75,
                end: 1.04,
            },
        ];
        let parts = segments(&tokens, 20_000, 1000, Some(500), 0.05, true).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].text, "First.");
        assert_eq!(parts[0].evidence["words"][0]["start_ms"], 20_750);
        assert_eq!(parts[1].end, 21_000);
        assert_eq!(
            parts[1].evidence["words"][0]["timing_quality"],
            "parakeet_tdt_token_estimate"
        );
        let local = segments(&tokens, 0, 1000, None, 0.05, true).unwrap();
        assert!(local[0].evidence["words"][0]["start_ms"].is_null());
        assert_eq!(local[0].evidence["words"][0]["local_start_ms"], 250);
        assert!(segments(&[], 0, 1000, None, 0., false).unwrap().is_empty());
    }

    #[test]
    fn unexpected_graph_cannot_shadow_verified_int8_weights() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("encoder.onnx"), b"extra").unwrap();
        assert!(
            load(directory.path())
                .err()
                .unwrap()
                .to_string()
                .contains("Unexpected graph")
        );
    }
}
