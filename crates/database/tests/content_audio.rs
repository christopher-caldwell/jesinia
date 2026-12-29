use parakeet_application::{
    CapabilityError, LibraryWrites,
    audio_locations::AudioFileIdentityReader,
    capture::CaptureSessionId,
    storage::content::{audio::*, evidence::*, *},
};
use parakeet_database::{SqliteStore, create_empty, migrate, open_existing, open_read_only};
use parakeet_domain::{AudioTrack, ImportBundle, Recording, TrackKind};
use parakeet_infrastructure::{audio::LocalAudioIdentity, storage::LocalStorageInspection};
use serde_json::json;
use sqlx::SqlitePool;
use std::{
    fs::{self, File, FileTimes},
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    sync::Arc,
};

const NOW: i64 = 1_798_416_000_000;
const SESSION: &str = "8f174101-6819-4a71-848f-b763460461ce";

struct Library {
    _directory: tempfile::TempDir,
    database: PathBuf,
    root: PathBuf,
    pool: SqlitePool,
    store: Arc<SqliteStore>,
}

impl Library {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("data");
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let database = root.join("fixture.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let pool = open_existing(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(pool.clone()));
        Self {
            _directory: directory,
            database,
            root,
            pool,
            store,
        }
    }

    fn filesystem(&self) -> LocalStorageInspection {
        LocalStorageInspection {
            root: self.root.clone(),
            database: self.database.clone(),
        }
    }

    async fn facts(&self, limit: u32) -> ContentFactsPage {
        ContentFactsService::new(self.store.clone())
            .page(ContentFactsPageInput {
                selection: ContentPolicySelection::Saved,
                now_ms: NOW,
                limit,
                after: None,
                expected_revision: None,
            })
            .await
            .unwrap()
    }

    async fn inspect_read_only(&self, facts: &ContentFactsPage) -> ContentAudioPage {
        let store = Arc::new(SqliteStore::new(
            open_read_only(&self.database).await.unwrap(),
        ));
        ContentAudioService::new(store, Arc::new(self.filesystem()))
            .page(facts)
            .await
            .unwrap()
    }

    async fn capture(&self) -> (String, PathBuf, ImportBundle) {
        let session = CaptureSessionId::parse(SESSION).unwrap();
        let id = session.recording_id();
        let path = self
            .root
            .join(format!("captures/{SESSION}/microphone-raw.caf"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"synthetic owned audio").unwrap();
        let track = owned_track(&path, &id, "capture-track", TrackKind::Microphone).await;
        let mut bundle = bundle(&id, &session.source_key(), "meeting", vec![track]);
        bundle.recording.metadata["capture_mode"] = json!("meeting");
        (id, path, bundle)
    }
}

fn bundle(id: &str, source_key: &str, source_kind: &str, tracks: Vec<AudioTrack>) -> ImportBundle {
    ImportBundle {
        recording: Recording {
            id: id.into(),
            source_key: source_key.into(),
            source_kind: source_kind.into(),
            source_title: "Synthetic audio fixture".into(),
            title_override: None,
            generated_title: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            duration_ms: Some(1000),
            metadata: json!({}),
        },
        tracks,
        segments: Vec::new(),
        original: json!({"transcript":null}),
        warnings: Vec::new(),
    }
}

fn reference_track(path: &Path, recording: &str, track: &str, kind: TrackKind) -> AudioTrack {
    AudioTrack {
        id: track.into(),
        recording_id: recording.into(),
        kind,
        path: path.to_str().unwrap().into(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(1000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: json!({"ownership":"external_read_only"}),
    }
}

async fn owned_track(path: &Path, recording: &str, id: &str, kind: TrackKind) -> AudioTrack {
    let fingerprint = LocalAudioIdentity.identify(path).await.unwrap();
    let mut track = reference_track(path, recording, id, kind);
    track.provenance = json!({"ownership":"application_owned","content_sha256":fingerprint.sha256});
    track.size_bytes = Some(fingerprint.size_bytes);
    track.modified_unix_ms = Some(fingerprint.modified_unix_ms);
    track
}

fn observation<'a>(page: &'a ContentAudioPage, track: &str) -> &'a AudioTrackObservation {
    &page
        .inspection
        .tracks
        .iter()
        .find(|row| row.reference.track_id == track)
        .unwrap()
        .observation
}

#[tokio::test]
async fn owned_capture_and_media_have_verified_identity_and_distinct_byte_measurements() {
    let library = Library::new().await;
    let (_, capture_path, capture) = library.capture().await;
    library.store.import(&capture).await.unwrap();
    let media_path = library.root.join("media/abc-123/source.m4a");
    fs::create_dir_all(media_path.parent().unwrap()).unwrap();
    fs::write(&media_path, b"synthetic downloaded media").unwrap();
    let key = "youtube:abc-123";
    let media_id = parakeet_domain::stable_id("recording", key);
    let media = owned_track(&media_path, &media_id, "video-track", TrackKind::File).await;
    library
        .store
        .import(&bundle(&media_id, key, "youtube", vec![media]))
        .await
        .unwrap();

    let outside = library.root.parent().unwrap().join("external.m4a");
    fs::write(&outside, b"external source").unwrap();
    library
        .store
        .import(&bundle(
            "z-external",
            "file:external",
            "file",
            vec![reference_track(
                &outside,
                "z-external",
                "external-track",
                TrackKind::File,
            )],
        ))
        .await
        .unwrap();

    let facts = library.facts(40).await;
    let page = library.inspect_read_only(&facts).await;
    assert_eq!(page.revision, facts.revision);
    assert_eq!(page.evaluated_at_ms, facts.evaluated_at_ms);
    assert!(page.references_complete());
    for (id, path) in [("capture-track", capture_path), ("video-track", media_path)] {
        let AudioTrackObservation::Present {
            file,
            locator: AudioLocatorKind::Direct,
            ownership: AudioOwnership::VerifiedAppOwned,
        } = observation(&page, id)
        else {
            panic!("{:?}", observation(&page, id));
        };
        let observed = page
            .inspection
            .files
            .iter()
            .find(|row| row.identity == *file)
            .unwrap();
        let meta = fs::metadata(&path).unwrap();
        assert_eq!((file.device, file.inode), (meta.dev(), meta.ino()));
        assert_eq!(observed.logical_bytes, meta.len());
        assert_eq!(observed.allocated_bytes, meta.blocks() * 512);
        assert_eq!(
            observed.sha256.as_deref(),
            Some(
                LocalAudioIdentity
                    .identify(&path)
                    .await
                    .unwrap()
                    .sha256
                    .as_str()
            )
        );
        assert_eq!(
            page.reference_proof(*file),
            Some(AudioReferenceProof::Exclusive)
        );
        assert_eq!(page.exclusive_owned_file(id).unwrap().identity, *file);
    }
    let AudioTrackObservation::Present {
        file,
        ownership: AudioOwnership::ExternalOriginal,
        ..
    } = observation(&page, "external-track")
    else {
        panic!("missing external evidence");
    };
    assert!(
        page.inspection
            .files
            .iter()
            .find(|row| row.identity == *file)
            .unwrap()
            .sha256
            .is_none()
    );
    assert_eq!(library.facts(40).await.revision, facts.revision);
}

#[tokio::test]
async fn aliases_and_references_across_pages_share_one_file_observation() {
    let library = Library::new().await;
    let (id, path, mut capture) = library.capture().await;
    let lexical_alias = path
        .parent()
        .unwrap()
        .join(format!("./{}", path.file_name().unwrap().to_str().unwrap()));
    capture.tracks.push(reference_track(
        &lexical_alias,
        &id,
        "same-page-alias",
        TrackKind::Playback,
    ));
    library.store.import(&capture).await.unwrap();

    let linked_dir = library.root.parent().unwrap().join("linked-session");
    symlink(path.parent().unwrap(), &linked_dir).unwrap();
    let symbolic = linked_dir.join(path.file_name().unwrap());
    library
        .store
        .import(&bundle(
            "z-offpage",
            "file:offpage",
            "file",
            vec![reference_track(
                &symbolic,
                "z-offpage",
                "outside-page-track",
                TrackKind::File,
            )],
        ))
        .await
        .unwrap();

    let facts = library.facts(1).await;
    assert_eq!(facts.recordings[0].recording_id, id);
    let page = library.inspect_read_only(&facts).await;
    assert!(page.references_complete());
    assert_eq!(page.inspection.tracks.len(), 2);
    assert_eq!(page.inspection.files.len(), 1);
    let file = &page.inspection.files[0];
    assert_eq!(
        page.reference_proof(file.identity),
        Some(AudioReferenceProof::Shared)
    );
    assert_eq!(file.hard_links, 1);
    assert_eq!(file.references.len(), 3);
    assert!(
        file.references
            .iter()
            .any(|r| r.reference.track_id == "outside-page-track"
                && r.locator == AudioLocatorKind::SymbolicAlias)
    );
    assert!(matches!(
        observation(&page, "same-page-alias"),
        AudioTrackObservation::Present {
            locator: AudioLocatorKind::PathAlias,
            ..
        }
    ));

    let hard = library.root.parent().unwrap().join("hard-link.m4a");
    fs::hard_link(&path, &hard).unwrap();
    library
        .store
        .import(&bundle(
            "z-hard",
            "file:hard",
            "file",
            vec![reference_track(
                &hard,
                "z-hard",
                "hard-reference",
                TrackKind::File,
            )],
        ))
        .await
        .unwrap();
    let page = library.inspect_read_only(&library.facts(1).await).await;
    assert_eq!(page.inspection.files.len(), 1);
    assert_eq!(page.inspection.files[0].hard_links, 2);
    assert_eq!(page.inspection.files[0].references.len(), 4);
    assert!(matches!(
        observation(&page, "capture-track"),
        AudioTrackObservation::Present {
            ownership: AudioOwnership::Uncertain {
                reason: AudioInspectionIssue::HardLinked
            },
            ..
        }
    ));
}

#[tokio::test]
async fn missing_unresolved_and_replaced_content_are_kept_distinct() {
    let library = Library::new().await;
    let (id, path, mut capture) = library.capture().await;
    let missing = library.root.join("missing.caf");
    let dangling = library.root.join("dangling.caf");
    symlink(&missing, &dangling).unwrap();
    let unrooted = Path::new("relative.wav");
    for (file, track) in [
        (missing.as_path(), "missing"),
        (dangling.as_path(), "dangling"),
        (unrooted, "unrooted"),
    ] {
        capture
            .tracks
            .push(reference_track(file, &id, track, TrackKind::System));
    }
    library.store.import(&capture).await.unwrap();

    let old = fs::metadata(&path).unwrap();
    let replacement = path.with_extension("replacement");
    fs::write(&replacement, vec![b'X'; old.len() as usize]).unwrap();
    File::open(&replacement)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old.modified().unwrap()))
        .unwrap();
    fs::rename(replacement, &path).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().modified().unwrap(),
        old.modified().unwrap()
    );

    let page = library.inspect_read_only(&library.facts(1).await).await;
    assert_eq!(
        observation(&page, "missing"),
        &AudioTrackObservation::Missing
    );
    assert_eq!(
        observation(&page, "dangling"),
        &AudioTrackObservation::Uncertain {
            reason: AudioInspectionIssue::UnresolvedSymlink
        }
    );
    assert_eq!(
        observation(&page, "unrooted"),
        &AudioTrackObservation::Uncertain {
            reason: AudioInspectionIssue::InvalidLocator
        }
    );
    assert!(matches!(
        observation(&page, "capture-track"),
        AudioTrackObservation::Present {
            ownership: AudioOwnership::Uncertain {
                reason: AudioInspectionIssue::ChangedSinceSaved
            },
            ..
        }
    ));
    assert_eq!(page.inspection.unresolved_references, 2);
    assert!(!page.references_complete());
    assert!(page.inspection.files[0].sha256.is_none());
    assert_eq!(
        page.reference_proof(page.inspection.files[0].identity),
        Some(AudioReferenceProof::Incomplete)
    );
}

#[derive(Default)]
struct InspectionPause {
    observed: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

struct PauseAfterReading {
    filesystem: LocalStorageInspection,
    pause: Arc<InspectionPause>,
}

struct PausedScan {
    inner: Box<dyn ContentAudioScan>,
    pause: Arc<InspectionPause>,
}

#[async_trait::async_trait]
impl ContentAudioInspection for PauseAfterReading {
    async fn start_content_audio(
        &self,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        Ok(Box::new(PausedScan {
            inner: self.filesystem.start_content_audio(targets, mode).await?,
            pause: self.pause.clone(),
        }))
    }
}

#[async_trait::async_trait]
impl ContentAudioScan for PausedScan {
    fn has_reference_targets(&self) -> bool {
        self.inner.has_reference_targets()
    }

    async fn observe_references(
        self: Box<Self>,
        references: Vec<ContentAudioReference>,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        Ok(Box::new(Self {
            inner: self.inner.observe_references(references).await?,
            pause: self.pause,
        }))
    }

    async fn finish(self: Box<Self>) -> Result<AudioInspection, CapabilityError> {
        let result = self.inner.finish().await?;
        self.pause.observed.notify_one();
        self.pause.resume.notified().await;
        Ok(result)
    }
}

#[tokio::test]
async fn stale_policy_and_locator_generations_are_rejected_before_and_after_io() {
    let library = Library::new().await;
    let (id, path, capture) = library.capture().await;
    library.store.import(&capture).await.unwrap();
    let facts = library.facts(1).await;
    let settings = ContentRetentionService::new(library.store.clone(), library.store.clone());
    let saved = settings
        .set_protection(SetContentProtectionInput {
            recording_id: id.clone(),
            keep_indefinitely: true,
            expected_revision: facts.revision.policy,
        })
        .await
        .unwrap();
    let service = ContentAudioService::new(library.store.clone(), Arc::new(library.filesystem()));
    assert!(matches!(service.page(&facts).await,
        Err(ReadContentAudioError::Stale { expected, actual }) if expected == facts.revision && actual.policy == saved.revision));

    let fresh = library.facts(1).await;
    let paused = Arc::new(PauseAfterReading {
        filesystem: library.filesystem(),
        pause: Arc::new(InspectionPause::default()),
    });
    let service = ContentAudioService::new(library.store.clone(), paused.clone());
    let (result, ()) = tokio::join!(service.page(&fresh), async {
        paused.pause.observed.notified().await;
        // Add a reference from outside the page after the real inspector
        // returned its otherwise exclusive result.
        library
            .store
            .import(&bundle(
                "z-added",
                "file:added",
                "file",
                vec![reference_track(
                    &path,
                    "z-added",
                    "post-observation",
                    TrackKind::File,
                )],
            ))
            .await
            .unwrap();
        paused.pause.resume.notify_one();
    });
    assert!(
        matches!(result, Err(ReadContentAudioError::Stale { expected, actual })
        if expected == fresh.revision && actual.policy == expected.policy && actual.evidence > expected.evidence)
    );
    let fresh_page = library.inspect_read_only(&library.facts(1).await).await;
    assert_eq!(
        fresh_page.reference_proof(fresh_page.inspection.files[0].identity),
        Some(AudioReferenceProof::Shared)
    );
}

#[tokio::test]
async fn scoped_lookahead_and_hash_budget_fail_closed() {
    let library = Library::new().await;
    let (_, _, capture) = library.capture().await;
    library.store.import(&capture).await.unwrap();
    let missing = library.root.join("missing-reference.wav");
    library
        .store
        .import(&bundle("z-many", "file:many", "file", vec![]))
        .await
        .unwrap();
    let mut tx = library.pool.begin().await.unwrap();
    let missing_data = json!({"path":missing}).to_string();
    for index in 0..=MAX_AUDIO_TRACKS_PER_RECORDING {
        sqlx::query("INSERT INTO tracks VALUES (?1, 'z-many', ?2)")
            .bind(format!("0-off-page-{index:05}"))
            .bind(&missing_data)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let page = library.inspect_read_only(&library.facts(1).await).await;
    assert!(page.references_complete());
    assert_eq!(page.inspection.files.len(), 1);
    assert_eq!(page.inspection.files[0].references.len(), 1);
    assert_eq!(
        page.reference_proof(page.inspection.files[0].identity),
        Some(AudioReferenceProof::Exclusive)
    );
    assert!(page.exclusive_owned_file("capture-track").is_some());
    assert!(page.truncated_recordings.is_empty());
    let second = library.inspect_read_only(&library.facts(40).await).await;
    assert_eq!(second.truncated_recordings, ["z-many"]);
    assert_eq!(
        second.inspection.tracks.len(),
        1 + MAX_AUDIO_TRACKS_PER_RECORDING
    );

    let media_path = library.root.join("media/sparse/source.m4a");
    fs::create_dir_all(media_path.parent().unwrap()).unwrap();
    File::create(&media_path)
        .unwrap()
        .set_len(MAX_AUDIO_HASH_BYTES + 1)
        .unwrap();
    let meta = fs::metadata(&media_path).unwrap();
    let media_id = parakeet_domain::stable_id("recording", "youtube:sparse");
    let mut media = reference_track(&media_path, &media_id, "over-budget", TrackKind::File);
    media.provenance = json!({"ownership":"application_owned","content_sha256":"0".repeat(64)});
    media.size_bytes = Some(meta.len());
    media.modified_unix_ms = Some(
        meta.modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
    );
    library
        .store
        .import(&bundle(&media_id, "youtube:sparse", "youtube", vec![media]))
        .await
        .unwrap();
    let page = library.inspect_read_only(&library.facts(40).await).await;
    assert!(matches!(
        observation(&page, "over-budget"),
        AudioTrackObservation::Present {
            ownership: AudioOwnership::Uncertain {
                reason: AudioInspectionIssue::HashBudget
            },
            ..
        }
    ));
}

#[tokio::test]
async fn locator_queries_use_recording_and_global_primary_indexes_with_limits() {
    use sqlx::Row;
    let library = Library::new().await;
    let tracks = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../src/storage/content_audio_locators.sql")
    );
    let plan = sqlx::query(&tracks)
        .bind("fixture")
        .bind(4096)
        .bind(17)
        .fetch_all(&library.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("SEARCH t USING INDEX tracks_recording"),
        "{plan}"
    );
    let refs = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../src/storage/content_audio_references.sql")
    );
    let plan = sqlx::query(&refs)
        .bind(4096)
        .bind("track-256")
        .bind("track-256")
        .bind((AUDIO_REFERENCE_BATCH_SIZE + 1) as i64)
        .fetch_all(&library.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("SEARCH tracks USING INDEX sqlite_autoindex_tracks_1"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    println!("Reference continuation: {plan}");
}

#[tokio::test]
async fn a_matching_digest_does_not_establish_ownership_at_an_aliased_or_unproven_path() {
    let library = Library::new().await;
    let (id, path, mut capture) = library.capture().await;
    let alias = library.root.join("audio-alias.caf");
    symlink(&path, &alias).unwrap();
    capture.tracks[0].path = alias.to_str().unwrap().into();
    capture
        .tracks
        .push(owned_track(&path, &id, "hash-only", TrackKind::System).await);
    let mut unproven = owned_track(&path, &id, "missing-digest", TrackKind::Microphone).await;
    unproven
        .provenance
        .as_object_mut()
        .unwrap()
        .remove("content_sha256");
    capture.tracks.push(unproven);
    let mut unavailable = owned_track(&path, &id, "saved-unavailable", TrackKind::Microphone).await;
    unavailable.available = false;
    capture.tracks.push(unavailable);
    capture.tracks.push(reference_track(
        &path,
        &id,
        "external-within-root",
        TrackKind::Microphone,
    ));
    library.store.import(&capture).await.unwrap();

    let page = library.inspect_read_only(&library.facts(1).await).await;
    assert!(matches!(
        observation(&page, "capture-track"),
        AudioTrackObservation::Present {
            locator: AudioLocatorKind::SymbolicAlias,
            ownership: AudioOwnership::Uncertain {
                reason: AudioInspectionIssue::AliasLocator
            },
            ..
        }
    ));
    for (track, reason) in [
        ("saved-unavailable", AudioInspectionIssue::SavedUnavailable),
        ("hash-only", AudioInspectionIssue::UnrecognizedOwnership),
        (
            "missing-digest",
            AudioInspectionIssue::MissingSavedFingerprint,
        ),
    ] {
        assert!(
            matches!(observation(&page, track), AudioTrackObservation::Present {
            ownership: AudioOwnership::Uncertain { reason: observed }, ..
        } if *observed == reason)
        );
    }
    assert!(matches!(
        observation(&page, "external-within-root"),
        AudioTrackObservation::Present {
            ownership: AudioOwnership::ExternalOriginal,
            ..
        }
    ));
    assert_eq!(page.inspection.files.len(), 1);
    assert!(page.inspection.files[0].sha256.is_none());
    assert!(page.exclusive_owned_file("capture-track").is_none());
}

async fn seed_distinct_references(library: &Library, count: usize) {
    let outside = library.root.parent().unwrap().join("many-audio-files");
    fs::create_dir(&outside).unwrap();
    library
        .store
        .import(&bundle("z-bulk", "file:bulk", "file", vec![]))
        .await
        .unwrap();
    let mut tx = library.pool.begin().await.unwrap();
    for index in 0..count {
        let path = outside.join(format!("audio-{index:05}.wav"));
        fs::write(&path, b"fixture").unwrap();
        sqlx::query("INSERT INTO tracks VALUES (?1, 'z-bulk', ?2)")
            .bind(format!("0-off-page-{index:05}"))
            .bind(json!({"path":path}).to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn large_library_completes_and_finds_aliases_after_the_old_cutoff() {
    const OFF_PAGE: usize = 2100;
    let library = Library::new().await;
    let (_, path, capture) = library.capture().await;
    library.store.import(&capture).await.unwrap();
    seed_distinct_references(&library, OFF_PAGE).await;

    let started = std::time::Instant::now();
    let exclusive = library.inspect_read_only(&library.facts(1).await).await;
    let first_millis = started.elapsed().as_millis();
    assert!(exclusive.references_complete());
    assert_eq!(exclusive.inspection.examined_references, OFF_PAGE + 1);
    assert_eq!(
        exclusive.inspection.reference_batches,
        (OFF_PAGE + 1).div_ceil(AUDIO_REFERENCE_BATCH_SIZE)
    );
    assert!(exclusive.exclusive_owned_file("capture-track").is_some());

    // These saved track keys sort after the original statically capped query.
    let alias = library.root.parent().unwrap().join("later-symlink.wav");
    symlink(&path, &alias).unwrap();
    let aliases = MAX_AUDIO_REFERENCE_SAMPLES + 4;
    let tracks = (0..aliases)
        .map(|index| {
            reference_track(
                &alias,
                "z-later",
                &format!("z-later-{index:03}"),
                TrackKind::File,
            )
        })
        .collect();
    library
        .store
        .import(&bundle("z-later", "file:later", "file", tracks))
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let shared = library.inspect_read_only(&library.facts(1).await).await;
    let second_millis = started.elapsed().as_millis();
    assert!(shared.references_complete());
    assert_eq!(
        shared.inspection.examined_references,
        OFF_PAGE + aliases + 1
    );
    let file = &shared.inspection.files[0];
    assert_eq!(file.reference_count, aliases + 1);
    assert_eq!(file.references.len(), MAX_AUDIO_REFERENCE_SAMPLES);
    assert!(
        file.references
            .iter()
            .any(|sample| sample.reference.recording_id == "z-later"
                && sample.locator == AudioLocatorKind::SymbolicAlias)
    );
    assert_eq!(
        shared.reference_proof(file.identity),
        Some(AudioReferenceProof::Shared)
    );
    assert!(shared.exclusive_owned_file("capture-track").is_none());
    println!(
        "Synthetic audio reference scan: {} rows in {} batches took {} ms; {} rows with late aliases took {} ms",
        exclusive.inspection.examined_references,
        exclusive.inspection.reference_batches,
        first_millis,
        shared.inspection.examined_references,
        second_millis
    );
}

enum BetweenBatches {
    AddReference(PathBuf),
    ReplaceTarget(PathBuf),
    Interrupt,
    NoChange,
}

struct BatchQueries {
    store: Arc<SqliteStore>,
    effect: BetweenBatches,
    reads: std::sync::atomic::AtomicUsize,
}

impl BatchQueries {
    fn new(store: Arc<SqliteStore>, effect: BetweenBatches) -> Self {
        Self {
            store,
            effect,
            reads: Default::default(),
        }
    }

    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[async_trait::async_trait]
impl ContentAudioQueries for BatchQueries {
    async fn content_audio_inventory(
        &self,
        recording_ids: &[String],
        expected: ContentFactsRevision,
    ) -> Result<ReadContentAudioInventory, parakeet_application::PersistenceError> {
        self.store
            .content_audio_inventory(recording_ids, expected)
            .await
    }

    async fn content_audio_references(
        &self,
        after: Option<&str>,
        expected: ContentFactsRevision,
    ) -> Result<ReadContentAudioReferences, parakeet_application::PersistenceError> {
        let reads = self
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if reads == 1 {
            assert!(after.is_some());
            match &self.effect {
                BetweenBatches::AddReference(path) => {
                    self.store
                        .import(&bundle(
                            "z-between",
                            "file:between",
                            "file",
                            vec![reference_track(
                                path,
                                "z-between",
                                "added-between",
                                TrackKind::File,
                            )],
                        ))
                        .await?;
                }
                BetweenBatches::ReplaceTarget(path) => {
                    let replacement = path.with_extension("replacement");
                    fs::write(&replacement, b"changed between batches").unwrap();
                    fs::rename(replacement, path).unwrap();
                }
                BetweenBatches::Interrupt => {
                    return Err(parakeet_application::PersistenceError::new(
                        std::io::Error::other("fixture batch interruption"),
                    ));
                }
                BetweenBatches::NoChange => {}
            }
        }
        self.store.content_audio_references(after, expected).await
    }

    async fn current_content_audio_revision(
        &self,
    ) -> Result<ContentFactsRevision, parakeet_application::PersistenceError> {
        self.store.current_content_audio_revision().await
    }
}

#[tokio::test]
async fn complete_proof_requires_current_batches_and_final_target_identity() {
    let library = Library::new().await;
    let (_, path, capture) = library.capture().await;
    library.store.import(&capture).await.unwrap();
    seed_distinct_references(&library, AUDIO_REFERENCE_BATCH_SIZE).await;

    let facts = library.facts(1).await;
    let queries = Arc::new(BatchQueries::new(
        library.store.clone(),
        BetweenBatches::Interrupt,
    ));
    let service = ContentAudioService::new(queries.clone(), Arc::new(library.filesystem()));
    assert!(matches!(
        service.page(&facts).await,
        Err(ReadContentAudioError::Persistence(_))
    ));
    assert_eq!(queries.reads(), 2);

    let queries = Arc::new(BatchQueries::new(
        library.store.clone(),
        BetweenBatches::AddReference(path.clone()),
    ));
    let service = ContentAudioService::new(queries.clone(), Arc::new(library.filesystem()));
    assert!(matches!(service.page(&facts).await,
        Err(ReadContentAudioError::Stale { expected, actual }) if expected == facts.revision && actual.evidence > expected.evidence));
    assert_eq!(queries.reads(), 2);

    let facts = library.facts(1).await;
    let queries = Arc::new(BatchQueries::new(
        library.store.clone(),
        BetweenBatches::ReplaceTarget(path),
    ));
    let service = ContentAudioService::new(queries.clone(), Arc::new(library.filesystem()));
    let page = service.page(&facts).await.unwrap();
    assert_eq!(
        page.inspection.examined_references,
        AUDIO_REFERENCE_BATCH_SIZE + 2
    );
    assert!(page.inspection.target_identity_changed);
    assert!(!page.inspection.files[0].stable);
    assert!(page.inspection.files[0].sha256.is_none());
    assert!(!page.references_complete());
    assert!(page.exclusive_owned_file("capture-track").is_none());
}

#[tokio::test]
async fn empty_or_missing_target_pages_skip_the_reference_search() {
    let library = Library::new().await;
    let queries = Arc::new(BatchQueries::new(
        library.store.clone(),
        BetweenBatches::NoChange,
    ));
    let service = ContentAudioService::new(queries.clone(), Arc::new(library.filesystem()));
    let empty = service.page(&library.facts(1).await).await.unwrap();
    assert!(empty.inspection.files.is_empty());
    assert_eq!(queries.reads(), 0);

    seed_distinct_references(&library, 1).await;
    let missing = library.root.join("absent.wav");
    library
        .store
        .import(&bundle(
            "missing",
            "file:missing",
            "file",
            vec![reference_track(
                &missing,
                "missing",
                "missing-only",
                TrackKind::File,
            )],
        ))
        .await
        .unwrap();
    let page = service.page(&library.facts(1).await).await.unwrap();
    assert_eq!(
        observation(&page, "missing-only"),
        &AudioTrackObservation::Missing
    );
    assert_eq!(page.inspection.examined_references, 0);
    assert_eq!(queries.reads(), 0);
}
