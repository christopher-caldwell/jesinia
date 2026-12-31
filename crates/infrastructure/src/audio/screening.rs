//! Level measurement of chosen clips through the local decoder. The source is
//! decoded forward once and only per-window levels are kept.
use super::*;
use jesinia_application::voice_review::ClipScreener;
use jesinia_domain::voice_samples::{ClipLevels, LEVEL_WINDOW_MS};
use tokio::io::AsyncReadExt;

const SAMPLES_PER_MS: i64 = 16;
const WINDOW: usize = (LEVEL_WINDOW_MS * SAMPLES_PER_MS) as usize;
/// The decoder's longest interval. Clips further apart are read in a later
/// pass that seeks forward, so no audio is decoded twice.
const PASS_MS: i64 = 7_200_000;
const LONGEST_CLIP_MS: i64 = 30_000;

#[derive(Clone, Copy, Default)]
pub struct LocalClipScreener;

struct Clip {
    /// Position in the request.
    index: usize,
    /// In samples from the start of the pass.
    start: u64,
    end: u64,
    decoded: u64,
    finite: bool,
    count: usize,
    sum: f64,
    squares: f64,
    windows: Vec<f32>,
}

impl Clip {
    fn hear(&mut self, sample: f32) {
        self.decoded += 1;
        if !sample.is_finite() {
            self.finite = false;
            return;
        }
        let sample = f64::from(sample);
        self.count += 1;
        self.sum += sample;
        self.squares += sample * sample;
        if self.count == WINDOW {
            // A constant offset carries no sound.
            let mean = self.sum / WINDOW as f64;
            let variance = (self.squares / WINDOW as f64 - mean * mean).max(0.);
            self.windows.push(variance.sqrt() as f32);
            (self.count, self.sum, self.squares) = (0, 0., 0.);
        }
    }
}

/// Indices into the request, grouped into forward passes of bounded length.
fn passes(intervals: &[(i64, i64)]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..intervals.len()).collect();
    order.sort_by_key(|&index| intervals[index]);
    let mut passes: Vec<Vec<usize>> = Vec::new();
    for index in order {
        match passes.last_mut() {
            Some(pass) if intervals[index].1 - intervals[pass[0]].0 <= PASS_MS => pass.push(index),
            _ => passes.push(vec![index]),
        }
    }
    passes
}

#[async_trait::async_trait]
impl ClipScreener for LocalClipScreener {
    async fn measure(
        &self,
        track: &AudioTrack,
        intervals: &[(i64, i64)],
    ) -> Result<Vec<Option<ClipLevels>>, CapabilityError> {
        if intervals
            .iter()
            .any(|&(start, end)| start < 0 || end <= start || end - start > LONGEST_CLIP_MS)
        {
            return Err(CapabilityError::message("invalid clip interval"));
        }
        let mut measured = vec![None; intervals.len()];
        for pass in passes(intervals) {
            let start_ms = intervals[pass[0]].0;
            let end_ms = pass.iter().map(|&index| intervals[index].1).max();
            let mut clips: Vec<Clip> = pass
                .iter()
                .map(|&index| {
                    let (start, end) = intervals[index];
                    Clip {
                        index,
                        start: ((start - start_ms) * SAMPLES_PER_MS) as u64,
                        end: ((end - start_ms) * SAMPLES_PER_MS) as u64,
                        decoded: 0,
                        finite: true,
                        count: 0,
                        sum: 0.,
                        squares: 0.,
                        windows: Vec::new(),
                    }
                })
                .collect();
            let duration = end_ms.unwrap_or(start_ms) - start_ms;
            if decode_into(track, start_ms, duration, &mut clips).await? {
                for clip in clips {
                    measured[clip.index] = Some(ClipLevels {
                        decoded_ms: clip.decoded as i64 / SAMPLES_PER_MS,
                        finite: clip.finite,
                        windows: clip.windows,
                    });
                }
            }
        }
        Ok(measured)
    }
}

/// Feed one forward decode to clips ordered by start. False when the source
/// could not be decoded.
async fn decode_into(
    track: &AudioTrack,
    start_ms: i64,
    duration_ms: i64,
    clips: &mut [Clip],
) -> Result<bool, CapabilityError> {
    let mut command = decoder(track, start_ms, duration_ms)?;
    // Nothing reads diagnostics, so they must not fill a pipe.
    command.stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| media_tool_error(error, "ffmpeg", "JESINIA_FFMPEG"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| CapabilityError::message("decoder stdout unavailable"))?;
    let maximum = duration_ms as u64 * SAMPLES_PER_MS as u64 + SAMPLES_PER_MS as u64 * 1000;
    let read = tokio::time::timeout(Duration::from_secs(300), async {
        let mut buffer = vec![0u8; 65536];
        let mut carry = 0;
        let mut position = 0u64;
        let mut first = 0;
        loop {
            let n = stdout
                .read(&mut buffer[carry..])
                .await
                .map_err(CapabilityError::new)?;
            if n == 0 {
                return Ok::<_, CapabilityError>(());
            }
            let total = carry + n;
            let complete = total / 4 * 4;
            let (samples, _) = buffer[..complete].as_chunks::<4>();
            let end = position + samples.len() as u64;
            if end > maximum {
                return Err(CapabilityError::message(
                    "decoder output exceeded interval bound",
                ));
            }
            while first < clips.len() && clips[first].end <= position {
                first += 1;
            }
            for clip in clips[first..]
                .iter_mut()
                .take_while(|clip| clip.start < end)
            {
                let from = clip.start.max(position);
                let to = clip.end.min(end);
                if from < to {
                    for bytes in &samples[(from - position) as usize..(to - position) as usize] {
                        clip.hear(f32::from_le_bytes(*bytes));
                    }
                }
            }
            position = end;
            buffer.copy_within(complete..total, 0);
            carry = total - complete;
        }
    })
    .await
    .map_err(CapabilityError::new)?;
    read?;
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)?;
    Ok(status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn source(path: &Path) -> AudioTrack {
        AudioTrack {
            id: "screened".into(),
            recording_id: "fixture".into(),
            kind: jesinia_domain::TrackKind::Microphone,
            path: path.to_string_lossy().into(),
            start_offset_ms: Some(7_000),
            sample_rate: None,
            duration_ms: None,
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({}),
        }
    }

    /// A 16-bit tone whose amplitude is given for each second.
    fn write(path: &Path, rate: u32, channels: u16, amplitudes: &[f32]) {
        let mut wav = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for amplitude in amplitudes {
            for n in 0..rate {
                let value = (n as f32 / rate as f32 * 440. * std::f32::consts::TAU).sin()
                    * amplitude
                    * f32::from(i16::MAX);
                for _ in 0..channels {
                    wav.write_sample(value as i16).unwrap();
                }
            }
        }
        wav.finalize().unwrap();
    }

    fn loudest(levels: &ClipLevels) -> f32 {
        levels.windows.iter().copied().fold(0., f32::max)
    }

    #[tokio::test]
    async fn clips_are_read_at_their_own_offsets_at_any_rate() {
        let directory = tempfile::tempdir().unwrap();
        // Loud in seconds 4–8, quiet in 12–16, silent elsewhere.
        let mut amplitudes = [0.; 20];
        amplitudes[4..8].fill(0.3);
        amplitudes[12..16].fill(0.004);
        for (rate, channels) in [(8_000, 1), (44_100, 2), (48_000, 1)] {
            let path = directory.path().join(format!("{rate}.wav"));
            write(&path, rate, channels, &amplitudes);
            let before = std::fs::read(&path).unwrap();
            let levels = LocalClipScreener
                .measure(
                    &source(&path),
                    // Out of order, adjacent to the tones and overlapping.
                    &[
                        (12_100, 15_900),
                        (0, 3_900),
                        (4_100, 7_900),
                        (8_100, 11_900),
                        (6_000, 10_000),
                    ],
                )
                .await
                .unwrap();
            let levels: Vec<_> = levels.into_iter().map(Option::unwrap).collect();
            assert!(levels.iter().all(|l| l.finite && l.decoded_ms >= 3_800));
            // The decoder's mono downmix of equal channels is about 3 dB
            // louder, here as in audition.
            let downmix = if channels == 2 {
                std::f32::consts::SQRT_2
            } else {
                1.
            };
            let loud = loudest(&levels[2]);
            assert!((loud - 0.212 * downmix).abs() < 0.02, "{rate}: {loud}");
            assert!(loudest(&levels[1]) < 0.001, "{rate}");
            assert!(loudest(&levels[3]) < 0.001, "{rate}");
            let quiet = loudest(&levels[0]);
            assert!(quiet > 0.001 && quiet < 0.006, "{rate}: {quiet}");
            let half = levels[4].windows.iter().filter(|l| **l > 0.1).count();
            assert!((95..=105).contains(&half), "{rate}: {half}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn offsets_past_the_end_and_unreadable_sources_are_reported() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("short.wav");
        write(&path, 16_000, 1, &[0.3; 6]);
        let levels = LocalClipScreener
            .measure(
                &source(&path),
                &[(0, 4_000), (4_000, 8_000), (9_000, 13_000)],
            )
            .await
            .unwrap();
        let decoded: Vec<i64> = levels.into_iter().map(|l| l.unwrap().decoded_ms).collect();
        assert_eq!(decoded, [4_000, 2_000, 0]);

        let broken = directory.path().join("broken.wav");
        std::fs::write(&broken, b"not audio").unwrap();
        let levels = LocalClipScreener
            .measure(&source(&broken), &[(0, 4_000)])
            .await
            .unwrap();
        assert_eq!(levels, [None]);
        let mut changed = source(&path);
        changed.size_bytes = Some(1);
        assert!(
            LocalClipScreener
                .measure(&changed, &[(0, 4_000)])
                .await
                .is_err()
        );
        assert!(
            LocalClipScreener
                .measure(&source(&path), &[(0, 30_001)])
                .await
                .is_err()
        );
    }

    #[test]
    fn distant_clips_are_read_in_separate_forward_passes() {
        assert_eq!(
            passes(&[(8_000_000, 8_004_000), (0, 4_000), (100_000, 104_000)]),
            [vec![1, 2], vec![0]]
        );
        assert!(passes(&[]).is_empty());
    }
}
