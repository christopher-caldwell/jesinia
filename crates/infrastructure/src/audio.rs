use crate::executables::{media_tool, media_tool_error};
use jesinia_application::CapabilityError;
use jesinia_domain::AudioTrack;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tokio::{process::Command, sync::oneshot};

mod conversation;
mod screening;
pub use screening::LocalClipScreener;

pub async fn probe(path: &Path) -> Result<Value, CapabilityError> {
    probe_input(path, None).await
}

// Recovery hands the subprocess an already checked, seekable file descriptor.
pub(crate) async fn probe_retained(file: std::fs::File) -> Result<Value, CapabilityError> {
    probe_input(Path::new("/dev/fd/0"), Some(file)).await
}

async fn probe_input(
    path: &Path,
    retained: Option<std::fs::File>,
) -> Result<Value, CapabilityError> {
    let mut command = Command::new(media_tool("ffprobe", "JESINIA_FFPROBE"));
    let require_packet = retained.is_some();
    let mut entries = "stream=codec_name,sample_rate,channels,duration:format=duration";
    if let Some(file) = retained {
        command.stdin(Stdio::from(file)).args([
            "-format_whitelist",
            "caf,mov,wav",
            "-read_intervals",
            "%+#1",
            "-show_packets",
        ]);
        entries = "stream=codec_name,sample_rate,channels,duration:format=duration:packet=size";
    }
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        command
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-select_streams",
                "a:0",
                "-show_entries",
                entries,
                "-of",
                "json",
            ])
            .arg(path)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(CapabilityError::new)?
    .map_err(|error| media_tool_error(error, "ffprobe", "JESINIA_FFPROBE"))?;
    if !output.status.success() {
        return Err(CapabilityError::message(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let v: Value = serde_json::from_slice(&output.stdout).map_err(CapabilityError::new)?;
    if require_packet
        && v["packets"][0]["size"]
            .as_str()
            .and_then(|size| size.parse::<u64>().ok())
            .is_none_or(|size| size == 0)
    {
        return Err(CapabilityError::message("no retained audio packet found"));
    }
    let stream = &v["streams"][0];
    if stream.is_null() {
        return Err(CapabilityError::message("no audio stream found"));
    }
    let duration = stream["duration"]
        .as_str()
        .or_else(|| v["format"]["duration"].as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.);
    Ok(
        json!({"codec":stream["codec_name"],"channels":stream["channels"],"sample_rate":stream["sample_rate"].as_str().and_then(|s|s.parse::<u32>().ok()),"duration_ms":duration.map(|s|(s*1000.).round() as i64),"raw":v}),
    )
}
pub fn validate_source(track: &AudioTrack) -> Result<(), CapabilityError> {
    let meta = std::fs::metadata(&track.path).map_err(CapabilityError::new)?;
    if track.size_bytes.is_some_and(|size| size != meta.len()) {
        return Err(CapabilityError::message(
            "source size changed since import; re-inspect original before processing",
        ));
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    if track.modified_unix_ms.is_some() && track.modified_unix_ms != modified {
        return Err(CapabilityError::message(
            "source modification time changed since import",
        ));
    }
    Ok(())
}
fn decoder(
    track: &AudioTrack,
    start_ms: i64,
    duration_ms: i64,
) -> Result<Command, CapabilityError> {
    validate_source(track)?;
    if start_ms < 0 || duration_ms <= 0 || duration_ms > 7_200_000 {
        return Err(CapabilityError::message(
            "invalid decode interval (maximum 2 hours)",
        ));
    }
    let mut command = Command::new(media_tool("ffmpeg", "JESINIA_FFMPEG"));
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-ss",
        ])
        .arg(format!("{:.3}", start_ms as f64 / 1000.))
        .arg("-i")
        .arg(&track.path)
        .arg("-t")
        .arg(format!("{:.3}", duration_ms as f64 / 1000.))
        .args([
            "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(command)
}
/// Decode a bounded interval to mono 16kHz PCM. FFmpeg is always read-only on the original.
pub async fn decode(
    track: &AudioTrack,
    start_ms: i64,
    duration_ms: i64,
) -> Result<Vec<f32>, CapabilityError> {
    let mut child = decoder(track, start_ms, duration_ms)?
        .spawn()
        .map_err(|error| media_tool_error(error, "ffmpeg", "JESINIA_FFMPEG"))?;
    use tokio::io::AsyncReadExt;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CapabilityError::message("decoder stdout unavailable"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| CapabilityError::message("decoder stderr unavailable"))?;
    let error_task = tokio::spawn(async move {
        let mut e = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let keep = n.min(16_384usize.saturating_sub(e.len()));
                    e.extend_from_slice(&buffer[..keep]);
                }
            }
        }
        e
    });
    let maximum = (duration_ms as u64 * 16 * 4) + 64_000;
    let mut bytes = vec![];
    tokio::time::timeout(
        Duration::from_secs(300),
        stdout.take(maximum + 1).read_to_end(&mut bytes),
    )
    .await
    .map_err(CapabilityError::new)?
    .map_err(CapabilityError::new)?;
    if bytes.len() as u64 > maximum {
        let _ = child.kill().await;
        return Err(CapabilityError::message(
            "decoder output exceeded interval bound",
        ));
    }
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)?;
    let errors = error_task.await.map_err(CapabilityError::new)?;
    if !status.success() {
        return Err(CapabilityError::message(format!(
            "FFmpeg decoding failed: {}",
            String::from_utf8_lossy(&errors)
        )));
    }
    if bytes.len() % 4 != 0 || bytes.is_empty() {
        return Err(CapabilityError::message(
            "decoder produced empty or truncated PCM",
        ));
    }
    let samples: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    if samples.iter().any(|s| !s.is_finite()) {
        return Err(CapabilityError::message("decoder produced nonfinite PCM"));
    }
    Ok(samples)
}

/// Owns only a newly generated file for `play_from`'s fallback. Cancellation must
/// not leave decoded private audio behind.
struct PlaybackScratch(std::path::PathBuf);
impl Drop for PlaybackScratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
#[derive(Clone)]
pub struct LocalPlayback {
    root: std::path::PathBuf,
    native_player: std::path::PathBuf,
    output: std::sync::Arc<tokio::sync::Mutex<()>>,
}
impl LocalPlayback {
    pub fn new(root: std::path::PathBuf, native_player: std::path::PathBuf) -> Self {
        Self {
            root,
            native_player,
            output: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    async fn play_file(&self, path: &Path, start_ms: i64) -> Result<bool, CapabilityError> {
        let status = Command::new(&self.native_player)
            .arg("play-source")
            .arg(path)
            .arg(start_ms.to_string())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(CapabilityError::new)?;
        Ok(status.success())
    }
}
/// Exit status of the native helper when AVFoundation cannot open a source.
/// Nothing has been heard, so the interval can be decoded and streamed instead.
const NATIVE_UNREADABLE: i32 = 3;

impl LocalPlayback {
    /// Play `[start_ms, start_ms + duration_ms)` of one original source, stopping
    /// at the source's own end if that comes first. No audio file is written.
    async fn play_interval(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
        recording_lease: Option<
            std::sync::Arc<dyn jesinia_application::recording_work::RecordingWorkLease>,
        >,
    ) -> Result<(), CapabilityError> {
        if start_ms < 0 || duration_ms <= 0 || duration_ms > 7_200_000 {
            return Err(CapabilityError::message(
                "invalid playback interval (maximum 2 hours)",
            ));
        }
        let player = self.clone();
        let track = track.clone();
        let (mut waiter, cancel) = oneshot::channel::<()>();
        // Dropping the requester signals the worker. It keeps the output lock
        // and both leases until its processes have been stopped and reaped.
        let result = tokio::spawn(async move {
            let _recording_lease = recording_lease;
            let _output = tokio::select! {
                _ = waiter.closed() => return Ok(()),
                output = player.output.lock() => output,
            };
            let _lease = crate::storage::playback_access(player.root.clone()).await?;
            validate_source(&track)?;
            if waiter.is_closed() {
                return Ok(());
            }
            let limit = Duration::from_secs(35)
                .max(Duration::from_millis(duration_ms as u64) + Duration::from_secs(10));
            let mut native = Command::new(&player.native_player)
                .arg("play-interval")
                .arg(&track.path)
                .arg(start_ms.to_string())
                .arg(duration_ms.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(CapabilityError::new)?;
            let status = tokio::select! {
                _ = waiter.closed() => None,
                status = tokio::time::timeout(limit, native.wait()) => Some(status),
            };
            // Stops and reaps an interrupted or stalled helper.
            let _ = native.kill().await;
            let Some(status) = status else {
                return Ok(());
            };
            let status = status
                .map_err(CapabilityError::new)?
                .map_err(CapabilityError::new)?;
            match status.code() {
                Some(0) => Ok(()),
                Some(NATIVE_UNREADABLE) => {
                    player
                        .pipe_interval(&track.path, start_ms, duration_ms, limit, &mut waiter)
                        .await
                }
                _ => Err(CapabilityError::message("audio playback failed")),
            }
        })
        .await
        .map_err(CapabilityError::new)?;
        drop(cancel);
        result
    }
}

#[async_trait::async_trait]
impl jesinia_application::AudioPlayback for LocalPlayback {
    async fn playback_file(
        &self,
        track: &AudioTrack,
    ) -> Option<jesinia_application::playback::PlaybackFile> {
        self.inspect_file(track).await
    }

    async fn play_conversation(
        &self,
        plan: &jesinia_application::playback::ConversationPlan,
        start_ms: i64,
        duration_ms: i64,
        progress: Option<
            tokio::sync::watch::Sender<jesinia_application::playback::PlaybackProgress>,
        >,
    ) -> Result<(), CapabilityError> {
        self.stream_conversation(plan, start_ms, duration_ms, progress)
            .await
    }

    async fn play(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
    ) -> Result<(), CapabilityError> {
        self.play_interval(track, start_ms, duration_ms, None).await
    }

    async fn play_voice_clip(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
        lease: std::sync::Arc<dyn jesinia_application::recording_work::RecordingWorkLease>,
    ) -> Result<(), CapabilityError> {
        self.play_interval(track, start_ms, duration_ms, Some(lease))
            .await
    }

    async fn play_from(&self, track: &AudioTrack, start_ms: i64) -> Result<(), CapabilityError> {
        let _output = self.output.lock().await;
        let _lease = crate::storage::playback_access(self.root.clone()).await?;
        validate_source(track)?;
        if self.play_file(Path::new(&track.path), start_ms).await? {
            return Ok(());
        }

        // Fall back to a local audio file for formats AVAudioPlayer cannot open.
        let scratch = PlaybackScratch(
            self.root
                .join(format!("{}.m4a", jesinia_application::new_id())),
        );
        let status = Command::new(media_tool("ffmpeg", "JESINIA_FFMPEG"))
            .args([
                "-nostdin",
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-ss",
            ])
            .arg(format!("{:.3}", start_ms as f64 / 1000.))
            .arg("-i")
            .arg(&track.path)
            .args(["-map", "0:a:0", "-vn", "-c:a", "aac", "-b:a", "96k", "-n"])
            .arg(&scratch.0)
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|error| media_tool_error(error, "ffmpeg", "JESINIA_FFMPEG"))?;
        if status.success() && self.play_file(&scratch.0, 0).await? {
            Ok(())
        } else {
            Err(CapabilityError::message(
                "Couldn’t play this source from the selected position",
            ))
        }
    }
}

pub(crate) fn stream_audio_sha256(
    mut reader: impl std::io::Read,
) -> std::io::Result<(String, u64)> {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    let mut total = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok((format!("{:x}", hash.finalize()), total));
        }
        total += count as u64;
        hash.update(&buffer[..count]);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileWitnessStamp {
    device: u64,
    inode: u64,
    size: u64,
    mode: u32,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl FileWitnessStamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mode: metadata.mode(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }
    }
}

struct HeldFileWitnessState {
    path: PathBuf,
    file: std::fs::File,
    stamp: FileWitnessStamp,
}

struct HeldFileWitness {
    state: Arc<HeldFileWitnessState>,
}

impl HeldFileWitness {
    async fn observe(
        path: &Path,
    ) -> Result<Box<dyn jesinia_application::audio_locations::AudioFileWitness>, CapabilityError>
    {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(&path).map_err(CapabilityError::new)?;
            let metadata = file.metadata().map_err(CapabilityError::new)?;
            if !metadata.is_file() || metadata.len() == 0 {
                return Err(CapabilityError::message(
                    "source must be a nonempty regular file",
                ));
            }
            let stamp = FileWitnessStamp::of(&metadata);
            let current = std::fs::metadata(&path).map_err(CapabilityError::new)?;
            if FileWitnessStamp::of(&current) != stamp {
                return Err(CapabilityError::message(
                    "source changed while observing its identity",
                ));
            }
            let witness = HeldFileWitness {
                state: Arc::new(HeldFileWitnessState { path, file, stamp }),
            };
            Ok(Box::new(witness)
                as Box<
                    dyn jesinia_application::audio_locations::AudioFileWitness,
                >)
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn unchanged_inner(&self) -> Result<bool, CapabilityError> {
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let held = state.file.metadata().map_err(CapabilityError::new)?;
            if FileWitnessStamp::of(&held) != state.stamp {
                return Ok(false);
            }
            let current = match std::fs::metadata(&state.path) {
                Ok(metadata) => metadata,
                Err(_) => return Ok(false),
            };
            Ok(FileWitnessStamp::of(&current) == state.stamp)
        })
        .await
        .map_err(CapabilityError::new)?
    }
}

#[async_trait::async_trait]
impl jesinia_application::audio_locations::AudioFileWitness for HeldFileWitness {
    async fn unchanged(&self) -> Result<bool, CapabilityError> {
        self.unchanged_inner().await
    }
}

#[derive(Clone, Default)]
pub struct LocalAudioIdentity;
#[async_trait::async_trait]
impl jesinia_application::audio_locations::AudioFileIdentityReader for LocalAudioIdentity {
    async fn identify(
        &self,
        path: &Path,
    ) -> Result<jesinia_application::audio_locations::AudioFileIdentity, CapabilityError> {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let path = path.canonicalize().map_err(CapabilityError::new)?;
            let mut file = std::fs::File::open(&path).map_err(CapabilityError::new)?;
            let before = file.metadata().map_err(CapabilityError::new)?;
            if !before.is_file() || before.len() == 0 {
                return Err(CapabilityError::message(
                    "source must be a nonempty regular file",
                ));
            }
            let (sha256, _) = stream_audio_sha256(&mut file).map_err(CapabilityError::new)?;
            let after = file.metadata().map_err(CapabilityError::new)?;
            let current = std::fs::metadata(&path).map_err(CapabilityError::new)?;
            use std::os::unix::fs::MetadataExt;
            if before.len() != after.len()
                || before.modified().ok() != after.modified().ok()
                || before.ino() != current.ino()
                || before.dev() != current.dev()
                || before.len() != current.len()
                || before.modified().ok() != current.modified().ok()
            {
                return Err(CapabilityError::message(
                    "source changed while computing its identity",
                ));
            }
            let modified_unix_ms = after
                .modified()
                .map_err(CapabilityError::new)?
                .duration_since(UNIX_EPOCH)
                .map_err(CapabilityError::new)?
                .as_millis() as u64;
            Ok(jesinia_application::audio_locations::AudioFileIdentity {
                path: path.to_string_lossy().into(),
                size_bytes: after.len(),
                modified_unix_ms,
                sha256,
            })
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn witness(
        &self,
        path: &Path,
    ) -> Result<Box<dyn jesinia_application::audio_locations::AudioFileWitness>, CapabilityError>
    {
        HeldFileWitness::observe(path).await
    }
}

/// Normalize directly to this job's new private PCM file with a fixed buffer.
/// A partial file is retained on failure; the final path is published without
/// replacing an existing file only after complete finite PCM has been checked.
pub(crate) async fn decode_to_file(
    track: &AudioTrack,
    start_ms: i64,
    duration_ms: i64,
    destination: &Path,
) -> Result<u64, CapabilityError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut command = decoder(track, start_ms, duration_ms)?;
    if tokio::fs::try_exists(destination)
        .await
        .map_err(CapabilityError::new)?
    {
        return Err(CapabilityError::message(
            "refusing to replace existing decoded audio",
        ));
    }
    let name = destination
        .file_name()
        .ok_or_else(|| CapabilityError::message("PCM destination has no filename"))?;
    let mut partial_name = name.to_os_string();
    partial_name.push(".partial");
    let partial = destination.with_file_name(partial_name);
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .await
        .map_err(CapabilityError::new)?;
    let mut child = command
        .spawn()
        .map_err(|error| media_tool_error(error, "ffmpeg", "JESINIA_FFMPEG"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| CapabilityError::message("decoder stdout unavailable"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| CapabilityError::message("decoder stderr unavailable"))?;
    let error_task = tokio::spawn(async move {
        let mut errors = vec![];
        let mut buffer = [0u8; 4096];
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let keep = n.min(16384usize.saturating_sub(errors.len()));
                    errors.extend_from_slice(&buffer[..keep]);
                }
            }
        }
        errors
    });
    let maximum = duration_ms as u64 * 16 * 4 + 64000;
    let count = tokio::time::timeout(Duration::from_secs(300), async {
        let mut buffer = [0u8; 65536];
        let mut carry = 0;
        let mut count = 0u64;
        loop {
            let n = stdout
                .read(&mut buffer[carry..])
                .await
                .map_err(CapabilityError::new)?;
            if n == 0 {
                if carry != 0 {
                    return Err(CapabilityError::message("decoder produced truncated PCM"));
                }
                break;
            }
            let total = carry + n;
            let complete = total / 4 * 4;
            count += complete as u64;
            if count > maximum {
                return Err(CapabilityError::message(
                    "decoder output exceeded interval bound",
                ));
            }
            if buffer[..complete]
                .as_chunks::<4>()
                .0
                .iter()
                .any(|b| !f32::from_le_bytes(*b).is_finite())
            {
                return Err(CapabilityError::message("decoder produced nonfinite PCM"));
            }
            file.write_all(&buffer[..complete])
                .await
                .map_err(CapabilityError::new)?;
            buffer.copy_within(complete..total, 0);
            carry = total - complete;
        }
        if count == 0 {
            return Err(CapabilityError::message("decoder produced empty PCM"));
        }
        Ok(count)
    })
    .await
    .map_err(CapabilityError::new)??;
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)?;
    let errors = error_task.await.map_err(CapabilityError::new)?;
    if !status.success() {
        return Err(CapabilityError::message(format!(
            "FFmpeg decoding failed: {}",
            String::from_utf8_lossy(&errors)
        )));
    }
    file.flush().await.map_err(CapabilityError::new)?;
    file.sync_all().await.map_err(CapabilityError::new)?;
    drop(file);
    tokio::fs::hard_link(&partial, destination)
        .await
        .map_err(CapabilityError::new)?;
    tokio::fs::remove_file(&partial)
        .await
        .map_err(CapabilityError::new)?;
    Ok(count / 4)
}

#[cfg(test)]
mod decoder_tests {
    use super::*;
    fn source(path: &Path) -> AudioTrack {
        AudioTrack {
            id: "pcm".into(),
            recording_id: "fixture".into(),
            kind: jesinia_domain::TrackKind::File,
            path: path.to_string_lossy().into(),
            start_offset_ms: Some(1250),
            sample_rate: Some(16000),
            duration_ms: Some(3000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({}),
        }
    }
    #[tokio::test]
    async fn streamed_pcm_matches_memory_decode_and_never_replaces_input() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("source.wav");
        let mut wav = hound::WavWriter::create(
            &input,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for i in 0..48000 {
            wav.write_sample((i as f32 / 30.).sin() * 0.2).unwrap();
        }
        wav.finalize().unwrap();
        let track = source(&input);
        let original = std::fs::read(&input).unwrap();
        let expected = decode(&track, 117, 1234).await.unwrap();
        let output = tmp.path().join("audio.f32");
        let samples = decode_to_file(&track, 117, 1234, &output).await.unwrap();
        let bytes = std::fs::read(&output).unwrap();
        assert_eq!(samples, expected.len() as u64);
        assert_eq!(
            bytes,
            expected
                .iter()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>()
        );
        assert!(!tmp.path().join("audio.f32.partial").exists());
        assert!(decode_to_file(&track, 117, 1234, &output).await.is_err());
        assert_eq!(std::fs::read(output).unwrap(), bytes);
        assert!(decode_to_file(&track, 0, 1000, &input).await.is_err());
        assert_eq!(std::fs::read(input).unwrap(), original);
    }
    #[tokio::test]
    async fn decoder_failure_keeps_final_output_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("broken.wav");
        std::fs::write(&input, b"not audio").unwrap();
        let output = tmp.path().join("audio.f32");
        assert!(
            decode_to_file(&source(&input), 0, 1000, &output)
                .await
                .is_err()
        );
        assert!(!output.exists());
        assert!(tmp.path().join("audio.f32.partial").exists());
        let invalid = tmp.path().join("invalid.f32");
        assert!(
            decode_to_file(&source(&input), -1, 1000, &invalid)
                .await
                .is_err()
        );
        assert!(!tmp.path().join("invalid.f32.partial").exists());
    }
    #[tokio::test]
    async fn nonfinite_pcm_is_not_published_to_the_model() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("nonfinite.wav");
        let mut wav = hound::WavWriter::create(
            &input,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for _ in 0..16000 {
            wav.write_sample(f32::NAN).unwrap();
        }
        wav.finalize().unwrap();
        let output = tmp.path().join("audio.f32");
        assert!(
            decode_to_file(&source(&input), 0, 1000, &output)
                .await
                .is_err()
        );
        assert!(!output.exists());
    }
    /// Explicit local resource probe; no downloads, inference or personal audio.
    #[tokio::test]
    #[ignore = "requires an explicitly selected public/synthetic PCM probe input"]
    async fn decoder_resource_probe() {
        let path = std::env::var_os("JESINIA_PCM_PROBE_INPUT").expect("explicit probe input");
        let mode = std::env::var("JESINIA_PCM_PROBE_MODE").expect("probe mode");
        let mut track = source(Path::new(&path));
        let duration = std::env::var("JESINIA_PCM_PROBE_MS")
            .unwrap()
            .parse()
            .unwrap();
        track.duration_ms = Some(duration);
        let started = std::time::Instant::now();
        let samples = if mode == "memory" {
            decode(&track, 0, duration).await.unwrap().len() as u64
        } else {
            assert_eq!(mode, "disk");
            let output = std::env::var_os("JESINIA_PCM_PROBE_OUTPUT").expect("new output path");
            decode_to_file(&track, 0, duration, Path::new(&output))
                .await
                .unwrap()
        };
        eprintln!(
            "PCM_PROBE {}",
            json!({"mode":mode,"samples":samples,"wall_seconds":started.elapsed().as_secs_f64()})
        );
    }
}

/// Synthetic checks of the native playback boundary. A script stands in for the
/// helper, so these cover what it is asked to play and process lifetime, not sound.
#[cfg(test)]
mod interval_tests {
    use super::*;
    use jesinia_application::{AudioPlayback, recording_work::*};
    use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc};

    struct Lease;
    #[async_trait::async_trait]
    impl RecordingWorkLease for Lease {
        async fn verify(&self) -> Result<(), RecordingWorkError> {
            Ok(())
        }
    }

    struct Fixture {
        tmp: tempfile::TempDir,
        player: LocalPlayback,
        track: AudioTrack,
    }

    /// One second of synthetic 16kHz audio and a helper with the given body.
    fn fixture(body: &str) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.wav");
        let mut wav = hound::WavWriter::create(
            &source,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..16000 {
            wav.write_sample((i % 100 * 100) as i16).unwrap();
        }
        wav.finalize().unwrap();
        let helper = tmp.path().join("helper");
        std::fs::write(
            &helper,
            format!("#!/bin/sh\nhere=$(dirname \"$0\")\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let track = AudioTrack {
            id: "source".into(),
            recording_id: "fixture".into(),
            kind: jesinia_domain::TrackKind::Microphone,
            path: source.to_string_lossy().into(),
            start_offset_ms: Some(1250),
            sample_rate: Some(16000),
            duration_ms: Some(1000),
            available: true,
            size_bytes: Some(std::fs::metadata(&source).unwrap().len()),
            modified_unix_ms: None,
            provenance: json!({}),
        };
        let player = LocalPlayback::new(tmp.path().join("library"), helper);
        Fixture { tmp, player, track }
    }

    fn audio_files(root: &Path) -> Vec<PathBuf> {
        let mut found = vec![];
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(audio_files(&path));
            } else if path
                .extension()
                .is_some_and(|e| ["wav", "m4a", "caf"].iter().any(|kind| e == *kind))
            {
                found.push(path);
            }
        }
        found
    }

    async fn wait_until(ready: impl Fn() -> bool) {
        for _ in 0..500 {
            if ready() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out");
    }

    fn running(pid_file: &Path) -> bool {
        let pid = std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse::<libc::pid_t>()
            .unwrap();
        // Signal zero only asks whether this fixture's own helper still exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn helper_receives_the_original_source_and_exact_interval() {
        let f = fixture(r#"printf '%s\n' "$@" >> "$here/calls""#);
        let original = std::fs::read(&f.track.path).unwrap();
        // The offset places the source in the meeting; it never shifts the file position.
        f.player.play(&f.track, 250, 500).await.unwrap();
        f.player.play(&f.track, 250, 500).await.unwrap();
        let call = format!("play-interval\n{}\n250\n500\n", f.track.path);
        assert_eq!(
            std::fs::read_to_string(f.tmp.path().join("calls")).unwrap(),
            call.repeat(2)
        );
        assert_eq!(audio_files(f.tmp.path()), [PathBuf::from(&f.track.path)]);
        assert_eq!(std::fs::read(&f.track.path).unwrap(), original);
    }

    #[tokio::test]
    async fn changed_source_bad_bounds_and_helper_failure_do_not_fall_back() {
        let mut f = fixture(r#"echo "$1" >> "$here/calls"; exit 1"#);
        assert!(f.player.play(&f.track, -1, 500).await.is_err());
        assert!(f.player.play(&f.track, 0, 0).await.is_err());
        assert!(!f.tmp.path().join("calls").exists());
        assert!(f.player.play(&f.track, 0, 500).await.is_err());
        assert_eq!(
            std::fs::read_to_string(f.tmp.path().join("calls")).unwrap(),
            "play-interval\n"
        );
        f.track.size_bytes = Some(1);
        assert!(f.player.play(&f.track, 0, 500).await.is_err());
        assert_eq!(
            std::fs::read_to_string(f.tmp.path().join("calls")).unwrap(),
            "play-interval\n"
        );
    }

    #[tokio::test]
    async fn unreadable_source_streams_only_the_interval_without_a_file() {
        let f = fixture(
            r#"test "$1" = play-interval && exit 3
test "$1" = play-pcm || exit 1
cat > "$here/heard.pcm""#,
        );
        let heard = || {
            std::fs::metadata(f.tmp.path().join("heard.pcm"))
                .unwrap()
                .len()
                / 4
        };
        f.player.play(&f.track, 500, 250).await.unwrap();
        // 250ms at the device's 48kHz.
        assert!(heard().abs_diff(12_000) <= 48, "{}", heard());
        // The source's end stops a longer request.
        f.player.play(&f.track, 900, 5_000).await.unwrap();
        assert!(heard().abs_diff(4_800) <= 48, "{}", heard());
        assert!(f.player.play(&f.track, 2_000, 250).await.is_err());
        assert_eq!(audio_files(f.tmp.path()), [PathBuf::from(&f.track.path)]);
    }

    #[tokio::test]
    async fn interruption_reaps_the_helper_before_releasing_the_lease() {
        let f = fixture(
            r#"if [ -e "$here/pid" ]; then exit 0; fi
echo $$ > "$here/pid.partial"; mv "$here/pid.partial" "$here/pid"
exec /bin/sleep 30"#,
        );
        let lease = Arc::new(Lease);
        let playing = tokio::spawn({
            let (player, track, lease) = (f.player.clone(), f.track.clone(), lease.clone());
            async move { player.play_voice_clip(&track, 0, 500, lease).await }
        });
        let pid = f.tmp.path().join("pid");
        wait_until(|| pid.exists()).await;
        assert_eq!(Arc::strong_count(&lease), 2);
        playing.abort();
        wait_until(|| Arc::strong_count(&lease) == 1).await;
        assert!(!running(&pid));
        // The output is free for the next request.
        tokio::time::timeout(Duration::from_secs(5), f.player.play(&f.track, 0, 500))
            .await
            .unwrap()
            .unwrap();
    }

    /// Runs the real helper's offline renderer. No audio device or personal audio.
    #[tokio::test]
    #[ignore = "requires scripts/build-native and JESINIA_NATIVE_BRIDGE"]
    async fn native_interval_renders_only_the_requested_frames() {
        let bridge = std::env::var_os("JESINIA_NATIVE_BRIDGE").expect("built helper");
        let tmp = tempfile::tempdir().unwrap();
        let output = Command::new(bridge)
            .arg("playback-self-test")
            .arg(tmp.path())
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            report,
            json!({"first_frame":4000,"frame_count":4000,"tail_frame_count":1600,
                "rendered_inside":4000,"rendered_outside":0})
        );
    }
}
