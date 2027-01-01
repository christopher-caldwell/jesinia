use super::*;
use jesinia_application::playback::{ConversationPlan, PlaybackFile, PlaybackProgress};
use std::os::unix::fs::MetadataExt;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::watch,
};

const RATE: i64 = 48_000;
const FRAMES_PER_BLOCK: usize = 2048;
const PIPE_TIMEOUT: Duration = Duration::from_secs(20);
const END_TOLERANCE_FRAMES: i64 = RATE / 50;

impl LocalPlayback {
    pub(super) async fn inspect_file(&self, track: &AudioTrack) -> Option<PlaybackFile> {
        let track = track.clone();
        let identity = tokio::task::spawn_blocking({
            let track = track.clone();
            move || {
                validate_source(&track).ok()?;
                let info = std::fs::metadata(&track.path).ok()?;
                (info.is_file() && info.len() != 0).then_some((info.dev(), info.ino()))
            }
        })
        .await
        .ok()??;
        let duration_ms = match track.duration_ms {
            Some(duration) => Some(duration),
            None => probe(Path::new(&track.path)).await.ok()?["duration_ms"].as_i64(),
        };
        Some(PlaybackFile {
            identity: Some(identity),
            duration_ms,
        })
    }

    /// Stream one source interval the native helper could not open: FFmpeg reads
    /// the original and the PCM goes straight to the device, never to a file.
    pub(super) async fn pipe_interval(
        &self,
        path: &str,
        start_ms: i64,
        duration_ms: i64,
        limit: Duration,
        waiter: &mut oneshot::Sender<()>,
    ) -> Result<(), CapabilityError> {
        if waiter.is_closed() {
            return Ok(());
        }
        let mut decoder = Input {
            path: path.to_owned(),
            origin: 0,
            from: start_ms * (RATE / 1000),
            to: (start_ms + duration_ms) * (RATE / 1000),
            decoder: None,
        }
        .open()?;
        let mut sink = Command::new(&self.native_player)
            .arg("play-pcm")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(CapabilityError::new)?;
        let mut stdin = sink
            .stdin
            .take()
            .ok_or_else(|| CapabilityError::message("Audio output pipe is unavailable"))?;
        let outcome = tokio::select! {
            _ = waiter.closed() => Ok(()),
            result = tokio::time::timeout(limit, async {
                let bytes = tokio::io::copy(&mut decoder.output, &mut stdin)
                    .await
                    .map_err(CapabilityError::new)?;
                stdin.shutdown().await.map_err(CapabilityError::new)?;
                drop(stdin);
                if !io_timeout(decoder.child.wait()).await?.success() {
                    return Err(CapabilityError::message("The audio source could not be decoded"));
                }
                if bytes == 0 {
                    return Err(CapabilityError::message(
                        "Choose a position before the end of the audio",
                    ));
                }
                if !io_timeout(sink.wait()).await?.success() {
                    return Err(CapabilityError::message("The audio output could not finish playback"));
                }
                Ok::<(), CapabilityError>(())
            }) => result.map_err(CapabilityError::new).and_then(|result| result),
        };
        let _ = decoder.child.kill().await;
        let _ = sink.kill().await;
        outcome
    }

    pub(super) async fn stream_conversation(
        &self,
        plan: &ConversationPlan,
        start_ms: i64,
        duration_ms: i64,
        progress: Option<watch::Sender<PlaybackProgress>>,
    ) -> Result<(), CapabilityError> {
        let player = self.clone();
        let plan = plan.clone();
        let (mut waiter, cancel) = oneshot::channel::<()>();
        // Dropping the requester signals the worker. The native processes and
        // filesystem lease are still owned until cancellation/reaping finishes.
        let result = tokio::spawn(async move {
            let _output = tokio::select! {
                _ = waiter.closed() => return Ok(()),
                output = player.output.lock() => output,
            };
            let _lease = crate::storage::playback_access(player.root.clone()).await?;
            if waiter.is_closed() {
                return Ok(());
            }
            let mut inputs = Vec::new();
            let start_frame = start_ms * (RATE / 1000);
            let end_frame = start_frame + duration_ms * (RATE / 1000);
            for (track, source, expected) in plan.sources() {
                if player.inspect_file(source).await.as_ref() != Some(expected) {
                    return Err(CapabilityError::message("A playback source changed. Refresh the recording and try again."));
                }
                let origin = track.offset_ms * (RATE / 1000);
                let from = start_frame.max(origin);
                let to = end_frame.min(origin + track.duration_ms * (RATE / 1000));
                if from < to {
                    inputs.push(Input { path: source.path.clone(), origin, from, to, decoder: None });
                }
            }
            if waiter.is_closed() {
                return Ok(());
            }
            let mut sink = Command::new(&player.native_player).arg("play-pcm")
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
                .kill_on_drop(true).spawn().map_err(CapabilityError::new)?;
            let stdin = sink.stdin.take().ok_or_else(|| CapabilityError::message("Audio output pipe is unavailable"))?;
            let stdout = sink.stdout.take().ok_or_else(|| CapabilityError::message("Audio progress pipe is unavailable"))?;
            if let Some(progress) = &progress {
                progress.send_replace(plan.progress_at(start_ms));
            }
            let outcome = tokio::select! {
                _ = waiter.closed() => Ok(()),
                result = async {
                    tokio::try_join!(
                        write_mix(&mut inputs, stdin, start_frame, end_frame),
                        read_progress(stdout, &plan, start_ms, duration_ms, progress)
                    )?;
                    let status = io_timeout(sink.wait()).await?;
                    if !status.success() {
                        return Err(CapabilityError::message("The audio output could not finish playback"));
                    }
                    Ok(())
                } => result,
            };
            for input in &mut inputs {
                if let Some(decoder) = &mut input.decoder {
                    let _ = decoder.child.start_kill();
                }
            }
            let _ = sink.start_kill();
            for input in &mut inputs {
                if let Some(mut decoder) = input.decoder.take() {
                    let _ = decoder.child.wait().await;
                }
            }
            let _ = sink.wait().await;
            outcome
        }).await.map_err(CapabilityError::new)?;
        drop(cancel);
        result
    }
}

struct Input {
    path: String,
    origin: i64,
    from: i64,
    to: i64,
    decoder: Option<Decoder>,
}

struct Decoder {
    child: Child,
    output: ChildStdout,
}

impl Input {
    fn open(&self) -> Result<Decoder, CapabilityError> {
        let format = |frames| format!("{:.6}", frames as f64 / RATE as f64);
        let mut child = Command::new(media_tool("ffmpeg", "JESINIA_FFMPEG"))
            .args([
                "-nostdin",
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-ss",
            ])
            .arg(format(self.from - self.origin))
            .arg("-i")
            .arg(&self.path)
            .arg("-t")
            .arg(format(self.to - self.from))
            .args([
                "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| media_tool_error(error, "ffmpeg", "JESINIA_FFMPEG"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| CapabilityError::message("Decoder pipe is unavailable"))?;
        Ok(Decoder { child, output })
    }
}

async fn io_timeout<T>(
    io: impl std::future::Future<Output = std::io::Result<T>>,
) -> Result<T, CapabilityError> {
    tokio::time::timeout(PIPE_TIMEOUT, io)
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)
}

async fn write_mix(
    inputs: &mut [Input],
    mut output: ChildStdin,
    mut position: i64,
    end: i64,
) -> Result<(), CapabilityError> {
    let mut decoded = vec![0u8; FRAMES_PER_BLOCK * 4];
    let mut mix = vec![0.0f32; FRAMES_PER_BLOCK];
    let mut encoded = vec![0u8; FRAMES_PER_BLOCK * 4];
    while position < end {
        let block_end = (position + FRAMES_PER_BLOCK as i64).min(end);
        let len = (block_end - position) as usize;
        mix[..len].fill(0.);
        for input in inputs.iter_mut() {
            let begin = input.from.max(position);
            let limit = input.to.min(block_end);
            if begin >= limit {
                continue;
            }
            if input.decoder.is_none() {
                input.decoder = Some(input.open()?);
            }
            let decoder = input.decoder.as_mut().expect("opened decoder");
            let wanted = (limit - begin) as usize * 4;
            let mut used = 0;
            while used < wanted {
                let count = io_timeout(decoder.output.read(&mut decoded[used..wanted])).await?;
                if count == 0 {
                    let missing = input.to - begin - (used / 4) as i64;
                    let status = io_timeout(decoder.child.wait()).await?;
                    if !status.success() || used % 4 != 0 || missing > END_TOLERANCE_FRAMES {
                        return Err(CapabilityError::message(
                            "An audio source ended before its verified coverage",
                        ));
                    }
                    break;
                }
                used += count;
            }
            let offset = (begin - position) as usize;
            for (sample, bytes) in mix[offset..]
                .iter_mut()
                .zip(decoded[..used].as_chunks::<4>().0)
            {
                let value = f32::from_le_bytes(*bytes);
                if value.is_finite() {
                    *sample += value;
                }
            }
        }
        for (sample, bytes) in mix[..len]
            .iter()
            .zip(encoded[..len * 4].as_chunks_mut::<4>().0)
        {
            *bytes = sample.clamp(-1., 1.).to_le_bytes();
        }
        io_timeout(output.write_all(&encoded[..len * 4])).await?;
        position = block_end;
    }
    io_timeout(output.shutdown()).await?;
    Ok(())
}

async fn read_progress(
    stdout: ChildStdout,
    plan: &ConversationPlan,
    start_ms: i64,
    duration_ms: i64,
    progress: Option<watch::Sender<PlaybackProgress>>,
) -> Result<(), CapabilityError> {
    let mut lines = BufReader::new(stdout).lines();
    let mut last = 0;
    let expected = duration_ms * (RATE / 1000);
    while let Some(line) = io_timeout(lines.next_line()).await? {
        let frames = line
            .parse::<i64>()
            .ok()
            .filter(|frames| (last..=expected).contains(frames))
            .ok_or_else(|| CapabilityError::message("Audio output reported an invalid position"))?;
        last = frames;
        if let Some(progress) = &progress {
            progress.send_replace(plan.progress_at(start_ms + frames / (RATE / 1000)));
        }
    }
    if last != expected {
        return Err(CapabilityError::message(
            "Audio output ended before playing the requested interval",
        ));
    }
    Ok(())
}
