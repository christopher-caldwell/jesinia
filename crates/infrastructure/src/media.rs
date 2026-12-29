use crate::executables::{media_tool, media_tool_error};
use parakeet_application::{CapabilityError, MediaImport, RecordingSource};
use parakeet_domain::ImportBundle;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

#[derive(Clone)]
pub struct YouTubeMedia {
    pub executable: PathBuf,
    pub root: PathBuf,
}

fn youtube_id(value: &str) -> Result<String, CapabilityError> {
    let url = url::Url::parse(value).map_err(CapabilityError::new)?;
    if url.scheme() != "https"
        || url.username() != ""
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(CapabilityError::message(
            "expected an HTTPS YouTube video URL",
        ));
    }
    let id = match (url.host_str(), url.path()) {
        (Some("youtu.be"), path) => Some(path.trim_matches('/').to_owned()),
        (Some("youtube.com" | "www.youtube.com" | "m.youtube.com"), "/watch") => {
            let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
            let first = ids.next().map(|(_, value)| value.into_owned());
            if ids.next().is_some() {
                return Err(CapabilityError::message("expected one YouTube video ID"));
            }
            first
        }
        (Some("youtube.com" | "www.youtube.com" | "m.youtube.com"), path) => path
            .strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/live/"))
            .map(|id| id.trim_end_matches('/').to_owned()),
        _ => None,
    };
    id.filter(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    })
    .ok_or_else(|| CapabilityError::message("expected one HTTPS YouTube video URL"))
}

fn youtube_recording_id(id: &str) -> String {
    parakeet_domain::stable_id("recording", &format!("youtube:{id}"))
}

impl YouTubeMedia {
    async fn fetch_metadata(&self, url: &str) -> Result<Value, CapabilityError> {
        let out = tokio::time::timeout(
            Duration::from_secs(120),
            Command::new(&self.executable)
                .args([
                    "--ignore-config",
                    "--no-playlist",
                    "--no-warnings",
                    "--dump-single-json",
                    "--skip-download",
                    "--",
                    url,
                ])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(CapabilityError::new)?
        .map_err(|error| media_tool_error(error, "yt-dlp", "PARAKEET_YT_DLP"))?;
        if !out.status.success() {
            return Err(CapabilityError::message(format!(
                "yt-dlp metadata failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let v: Value = serde_json::from_slice(&out.stdout).map_err(CapabilityError::new)?;
        Ok(
            json!({"id":v["id"],"title":v["title"],"channel":v["channel"],"duration":v["duration"],"upload_date":v["upload_date"],"original_url":url,"webpage_url":v["webpage_url"]}),
        )
    }
}

#[async_trait::async_trait]
impl MediaImport for YouTubeMedia {
    async fn inspect(&self, url: &str) -> Result<Value, CapabilityError> {
        youtube_id(url)?;
        self.fetch_metadata(url).await
    }

    fn recording_id(&self, url: &str) -> Result<String, CapabilityError> {
        Ok(youtube_recording_id(&youtube_id(url)?))
    }

    async fn download(
        &self,
        url: &str,
        expected_recording: &str,
    ) -> Result<ImportBundle, CapabilityError> {
        let id = youtube_id(url)?;
        let recording_id = youtube_recording_id(&id);
        if recording_id != expected_recording {
            return Err(CapabilityError::message(
                "media recording admission does not match the URL",
            ));
        }
        let metadata = self.fetch_metadata(url).await?;
        if metadata["id"].as_str() != Some(id.as_str()) {
            return Err(CapabilityError::message(
                "the metadata resolved to a different video",
            ));
        }
        // Feed the bound single-video identity to the file-producing command.
        let download_url = format!("https://www.youtube.com/watch?v={id}");
        let dir = self.root.join(&id);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(CapabilityError::new)?;
        let lease = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("import.lock"))
            .map_err(CapabilityError::new)?;
        fs2::FileExt::try_lock_exclusive(&lease).map_err(|_| {
            CapabilityError::message(
                "another import owns this video's download; retry after it finishes",
            )
        })?;
        let output = dir.join("source.%(ext)s");
        let ffmpeg = media_tool("ffmpeg", "PARAKEET_FFMPEG");
        let mut command = Command::new(&self.executable);
        if ffmpeg.is_absolute() {
            command.arg("--ffmpeg-location").arg(ffmpeg);
        }
        let status = tokio::time::timeout(
            Duration::from_secs(3600),
            command
                .args([
                    "--ignore-config",
                    "--no-playlist",
                    "--no-overwrites",
                    "--no-progress",
                    "-f",
                    "bestaudio/best",
                    "-x",
                    "--audio-format",
                    "m4a",
                ])
                .arg("-o")
                .arg(output)
                .args(["--", &download_url])
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .status(),
        )
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)?;
        if !status.success() {
            return Err(CapabilityError::message(format!(
                "yt-dlp download failed: {status}"
            )));
        }
        let path = dir.join("source.m4a");
        let mut bundle = crate::artifacts::MacParakeetArtifacts
            .import_file(Path::new(&path))
            .await?;
        let source_key = format!("youtube:{id}");
        bundle.recording.id = recording_id.clone();
        bundle.recording.source_key = source_key;
        bundle.recording.source_kind = "youtube".into();
        bundle.recording.source_title = metadata["title"].as_str().unwrap_or(&id).into();
        bundle.recording.metadata = metadata.clone();
        bundle.original = metadata.clone();
        for t in &mut bundle.tracks {
            t.recording_id = recording_id.clone();
            t.id = parakeet_domain::stable_id("track", &format!("{recording_id}:file"));
            t.provenance["ownership"] = json!("application_owned");
        }
        tokio::fs::write(
            dir.join("metadata.json"),
            serde_json::to_vec_pretty(&metadata).map_err(CapabilityError::new)?,
        )
        .await
        .map_err(CapabilityError::new)?;
        Ok(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricts_video_urls() {
        assert!(youtube_id("https://youtu.be/abc").is_ok());
        assert!(youtube_id("https://www.youtube.com/watch?v=abc").is_ok());
        for s in [
            "file:///etc/passwd",
            "https://youtube.com.evil.test/watch?v=x",
            "https://youtube.com/playlist?list=x",
            "https://user:pass@youtube.com/watch?v=x",
        ] {
            assert!(youtube_id(s).is_err());
        }
    }
    #[test]
    fn supported_video_spellings_bind_the_same_admission() {
        for url in [
            "https://youtu.be/fixture-abc?si=other",
            "https://www.youtube.com/watch?v=fixture-abc&list=ignored",
            "https://m.youtube.com/shorts/fixture-abc/",
            "https://youtube.com/live/fixture-abc",
        ] {
            assert_eq!(youtube_id(url).unwrap(), "fixture-abc");
        }
        for url in [
            "https://www.youtube.com/watch?v=fixture-abc&v=other",
            "https://www.youtube.com/shorts/fixture-abc/other",
            "https://youtu.be/fixture-abc/other",
            "https://youtu.be/../fixture-abc%2fother",
        ] {
            assert!(youtube_id(url).is_err());
        }
    }

    #[tokio::test]
    async fn mismatched_admission_stops_before_command_or_output() {
        let directory = tempfile::tempdir().unwrap();
        let adapter = YouTubeMedia {
            executable: directory.path().join("nonexistent-downloader"),
            root: directory.path().join("media"),
        };
        let error = adapter
            .download("https://youtu.be/fixture-abc", "other")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("admission does not match"));
        assert!(!adapter.root.exists());
    }
}
