use super::{
    locked_audio_review::{approval, review, service as locked_service},
    owned_audio_settlement::{locking, settlement, stage, staging_path},
    *,
};
use parakeet_application::{
    cleanup::{CleanupFile, CleanupReview, CleanupScope, CleanupState},
    storage::{
        RetentionPolicySnapshot,
        content::{artifact_inventory::*, inventory::ContentInventoryScope, removal::*},
    },
};
use parakeet_domain::storage::RetentionPolicy;
use parakeet_infrastructure::{
    cleanup::StorageGate,
    native::LocalCaptureSourceInspection,
    storage::{LocalProcessingArtifactInspection, LocalRecoveryArtifactInspection},
};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;

async fn service(
    library: &Library,
    inspection: impl RecoveryArtifactInspection + 'static,
) -> RecordingArtifactInventoryService<SqliteStore> {
    RecordingArtifactInventoryService::new(
        Arc::new(SqliteStore::new(
            open_read_only(&library.database).await.unwrap(),
        )),
        Arc::new(LocalCaptureSourceInspection::new(library.root.clone())),
        Arc::new(LocalProcessingArtifactInspection {
            root: library.root.clone(),
            database: library.database.clone(),
        }),
        Arc::new(inspection),
    )
}

fn native(library: &Library) -> LocalRecoveryArtifactInspection {
    LocalRecoveryArtifactInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
}

pub(super) fn review_id(n: u64) -> String {
    format!("ffff0000-0000-4000-8000-{n:012x}")
}

pub(super) fn scratch(library: &Library, run: &str, name: &str) -> CleanupFile {
    let relative_path = format!("models/work/{run}/{name}");
    let path = library.root.join(&relative_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = format!("synthetic-private-scratch-{run}-{name}");
    fs::write(&path, &body).unwrap();
    let metadata = fs::metadata(&path).unwrap();
    CleanupFile {
        relative_path,
        run_id: run.into(),
        bytes: metadata.len(),
        device: metadata.dev(),
        inode: metadata.ino(),
        modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
            + i128::from(metadata.mtime_nsec()),
        changed_ns: i128::from(metadata.ctime()) * 1_000_000_000
            + i128::from(metadata.ctime_nsec()),
        sha256: format!("{:x}", Sha256::digest(body)),
    }
}

pub(super) async fn save_cleanup(
    library: &Library,
    id: String,
    files: Vec<CleanupFile>,
    state: CleanupState,
) -> CleanupReview {
    let metadata = fs::metadata(&library.root).unwrap();
    let policy = RetentionPolicy {
        completed_scratch_after_days: Some(30),
    };
    let mut review = CleanupReview {
        id,
        scope: CleanupScope {
            root: library.root.to_str().unwrap().into(),
            database: library.database.to_str().unwrap().into(),
            device: metadata.dev(),
            inode: metadata.ino(),
        },
        saved_policy: RetentionPolicySnapshot {
            policy: policy.clone(),
            revision: 0,
            updated_at: None,
        },
        effective_policy: policy,
        files,
        reviewed_at: THEN.into(),
        digest: String::new(),
        state,
        updated_at: THEN.into(),
        errors: vec![],
        reclaimed_bytes: 0,
    };
    review.digest = review.computed_digest().unwrap();
    sqlx::query("INSERT INTO cleanup_reviews VALUES (?1,?2,?3)")
        .bind(&review.id)
        .bind(serde_json::to_string(&review).unwrap())
        .bind(THEN)
        .execute(&library.pool)
        .await
        .unwrap();
    review
}

fn private_parents(library: &Library, path: &Path) {
    fs::create_dir_all(path).unwrap();
    for dir in path.ancestors().take_while(|dir| *dir != library.root) {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

pub(super) fn scratch_stage(library: &Library, review: &CleanupReview, ordinal: usize) -> PathBuf {
    let path = library
        .root
        .join(format!(".cleanup/{}/files/{ordinal:04}.bin", review.id));
    private_parents(library, path.parent().unwrap());
    fs::rename(
        library.root.join(&review.files[ordinal].relative_path),
        &path,
    )
    .unwrap();
    path
}

#[tokio::test]
async fn cleanup_keyset_keeps_mixed_late_scoped_ordinals_and_skips_unrelated_files() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    let foreign = scratch(&library, &other.run, "request.json");
    for n in 0..20 {
        save_cleanup(
            &library,
            review_id(n),
            vec![foreign.clone()],
            CleanupState::Reviewed,
        )
        .await;
    }
    let pcm = scratch(&library, &seed.run, "audio.f32");
    let request = scratch(&library, &seed.run, "request.json");
    let mixed = save_cleanup(
        &library,
        review_id(30),
        vec![foreign, pcm, request],
        CleanupState::Applying,
    )
    .await;
    let parked = scratch_stage(&library, &mixed, 1);
    let inspect = service(&library, native(&library)).await;
    let result = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let scratch = &result.artifacts.journals[&ArtifactLedgerKind::ScratchCleanup];
    assert_eq!(scratch.phases[&LedgerPhase::Live], 1);
    assert_eq!(scratch.mixed_recording_ledgers, 1);
    assert_eq!(scratch.paired_names[&LedgerNamePair::OriginalOnly], 1);
    assert_eq!(scratch.paired_names[&LedgerNamePair::StagedOnly], 1);
    assert_eq!(scratch.unresolved_pairs, 2);
    assert!(!result.artifacts.changed_during_inspection);
    let serialized = serde_json::to_string(&result).unwrap();
    for excluded in [
        &seed.run,
        &mixed.id,
        "synthetic-private-scratch",
        ".cleanup",
        parked.to_str().unwrap(),
    ] {
        assert!(!serialized.contains(excluded));
    }
    assert!(!library.root.join("fixture.db.processing-leases").exists());
    assert!(!library.root.join("models/model-access.lock").exists());
    assert!(!library.root.join("fixture.db.storage-access.lock").exists());
    assert!(parked.is_file());
    eprintln!("recovery inventory report: {} bytes", serialized.len());

    save_cleanup(
        &library,
        review_id(31),
        vec![mixed.files[2].clone()],
        CleanupState::Restored,
    )
    .await;
    sqlx::query("INSERT INTO tracks(id,recording_id,data) VALUES ('scratch-fixture',?1,json_object('path',?2))")
        .bind(&seed.id).bind(parked.to_str().unwrap()).execute(&library.pool).await.unwrap();
    let observed = inspect
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let scratch = &observed.artifacts.journals[&ArtifactLedgerKind::ScratchCleanup];
    assert_eq!(scratch.phases[&LedgerPhase::Restored], 1);
    assert_eq!(scratch.saved_source_conflicts, 1);
}

#[tokio::test]
async fn owned_audio_partial_live_restore_and_retired_release_are_separate_observations() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let first = review(&library, &seed).await;
    let store = library.store.clone();
    let held = locked_service(&library)
        .with_revalidated(approval(&first), |checked| async move {
            checked.record_intent(&*store, NOW).await
        })
        .await
        .unwrap()
        .unwrap();
    drop(held);
    let path = staging_path(&library, &first, 0);
    private_parents(&library, path.parent().unwrap());
    // Simulate the existing journal's interruption after one rename.
    sqlx::query(
        "UPDATE owned_audio_recovery_entries SET state='moving' WHERE plan_id=?1 AND ordinal=0",
    )
    .bind(&first.evidence.id)
    .execute(&library.pool)
    .await
    .unwrap();
    fs::rename(&first.evidence.tracks[0].saved_path, &path).unwrap();

    let inspect = service(&library, native(&library)).await;
    let inspect_state = |report: RecordingArtifactInventory| report.artifacts.journals;
    let live = inspect_state(
        inspect
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap(),
    );
    let live = &live[&ArtifactLedgerKind::OwnedAudio];
    assert_eq!(live.phases[&LedgerPhase::Live], 1);
    assert_eq!(live.entries[&ArtifactRecoveryEntryState::Moving], 1);
    assert_eq!(live.paired_names[&LedgerNamePair::OriginalOnly], 1);
    assert_eq!(live.paired_names[&LedgerNamePair::StagedOnly], 1);

    AudioRestorationService::new(library.store.clone(), locking(&library))
        .restore(approval(&first), NOW + 1)
        .await
        .unwrap();
    let second = review(&library, &seed).await;
    stage(&library, &second).await;
    settlement(&library)
        .settle(approval(&second), NOW + 2)
        .await
        .unwrap();

    // Use the release protocol with a controlled action which parks synthetic files.
    let release = AudioPayloadReleaseService::new(library.store.clone(), locking(&library));
    for ordinal in [0, 1] {
        release
            .release_track(
                approval(&second),
                ordinal,
                NOW + 3,
                Arc::new(Park {
                    root: library.root.clone(),
                    uncertain: false,
                }),
            )
            .await
            .unwrap();
    }
    let report = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let audio = &report.artifacts.journals[&ArtifactLedgerKind::OwnedAudio];
    assert_eq!(audio.phases[&LedgerPhase::Restored], 1);
    assert_eq!(audio.phases[&LedgerPhase::Released], 1);
    assert_eq!(
        audio.entries[&ArtifactRecoveryEntryState::VerifiedUnlinkReceipt],
        2
    );
    assert_eq!(audio.paired_names[&LedgerNamePair::BothAbsent], 4);
    assert_eq!(
        audio.unresolved_pairs, 2,
        "historical restore has since lost the originals"
    );
    assert!(library.root.join("parked-0").exists());

    let stage_parent = staging_path(&library, &second, 0)
        .parent()
        .unwrap()
        .to_owned();
    fs::rename(&stage_parent, stage_parent.with_file_name("old-files")).unwrap();
    private_parents(&library, &stage_parent);
    let report = inspect
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let audio = &report.artifacts.journals[&ArtifactLedgerKind::OwnedAudio];
    assert_eq!(audio.staging_names[&ArtifactNameState::Changed], 2);
    assert_eq!(
        audio.entries[&ArtifactRecoveryEntryState::VerifiedUnlinkReceipt],
        2
    );
}

struct Park {
    root: PathBuf,
    uncertain: bool,
}

#[async_trait::async_trait]
impl AudioPayloadReleaseAction for Park {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        fs::rename(
            self.root.join(&access.staged_entry().staging_relative_path),
            self.root
                .join(format!("parked-{}", access.staged_entry().ordinal)),
        )
        .unwrap();
        if self.uncertain {
            return Err(CapabilityError::message("fixture ended after parking"));
        }
        Ok(())
    }
}

#[tokio::test]
async fn transient_names_are_unattributed_and_unsafe_evidence_is_redacted() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let playback = library.root.join("playback");
    let clipboard = library.root.join("clipboard-recovery");
    fs::create_dir_all(&playback).unwrap();
    fs::create_dir_all(&clipboard).unwrap();
    let wav = playback.join(format!("{}.wav", review_id(1)));
    fs::hard_link(&seed.path, &wav).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("private-source");
    fs::write(&external, "external marker stays private").unwrap();
    symlink(&external, playback.join(format!("{}.m4a", review_id(2)))).unwrap();
    let recovery = clipboard.join(format!("{}.json", review_id(3)));
    fs::write(&recovery, "synthetic-private-clipboard-body").unwrap();
    let delivery = library.root.join(format!("insert-{}.json", review_id(4)));
    fs::write(&delivery, "synthetic-private-delivery-body").unwrap();
    sqlx::query("INSERT INTO tracks(id,recording_id,data) VALUES ('playback-fixture',?1,json_object('path',?2))")
        .bind(&seed.id).bind(wav.to_str().unwrap()).execute(&library.pool).await.unwrap();
    let mut unsafe_file = scratch(&library, &seed.run, "request.json");
    unsafe_file.relative_path = external.to_str().unwrap().into();
    save_cleanup(
        &library,
        review_id(5),
        vec![unsafe_file],
        CleanupState::NeedsAttention,
    )
    .await;

    let inspect = service(&library, native(&library)).await;
    let report = inspect
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let evidence = &report.artifacts;
    assert_eq!(
        evidence.transient[&ArtifactNamespace::Playback].saved_source_references,
        1
    );
    assert_eq!(
        evidence.transient[&ArtifactNamespace::Playback].unattributed_names
            [&ArtifactNameState::Shared],
        1
    );
    assert_eq!(
        evidence.transient[&ArtifactNamespace::Playback].unattributed_names
            [&ArtifactNameState::SymbolicLink],
        1
    );
    for kind in [
        ArtifactNamespace::ClipboardRecovery,
        ArtifactNamespace::Delivery,
    ] {
        assert_eq!(
            evidence.transient[&kind].unattributed_names[&ArtifactNameState::PresentUnverified],
            1
        );
        assert!(evidence.transient[&kind].coverage_partial);
    }
    assert_eq!(
        evidence.journals[&ArtifactLedgerKind::ScratchCleanup].unresolved_ledgers,
        1
    );
    let report = serde_json::to_string(&report).unwrap();
    assert!(!report.contains("synthetic-private"));
    assert!(!report.contains("private-source"));
    assert!(fs::read(&recovery).unwrap() == b"synthetic-private-clipboard-body");
    assert!(fs::read(&delivery).unwrap() == b"synthetic-private-delivery-body");
    assert!(!playback.join(".source-use.lock").exists());
}

struct ChangeAfterRead {
    native: LocalRecoveryArtifactInspection,
    change: Change,
}

#[derive(Clone)]
struct Change {
    pool: SqlitePool,
    id: String,
    path: Option<PathBuf>,
}

struct ChangingScan {
    scan: Box<dyn RecoveryArtifactScan>,
    change: Option<Change>,
}

#[async_trait::async_trait]
impl RecoveryArtifactInspection for ChangeAfterRead {
    async fn start_artifact_inventory(
        &self,
        locators: Vec<ContentAudioLocator>,
        partial: bool,
    ) -> Result<Box<dyn RecoveryArtifactScan>, CapabilityError> {
        Ok(Box::new(ChangingScan {
            scan: self
                .native
                .start_artifact_inventory(locators, partial)
                .await?,
            change: Some(self.change.clone()),
        }))
    }
}

#[async_trait::async_trait]
impl RecoveryArtifactScan for ChangingScan {
    async fn observe_ledgers(
        &mut self,
        ledgers: Vec<ArtifactLedger>,
        recheck: bool,
    ) -> Result<[u8; 32], CapabilityError> {
        let observed = self.scan.observe_ledgers(ledgers, recheck).await?;
        if let Some(change) = self.change.take() {
            if let Some(path) = change.path {
                fs::write(path, "changed synthetic recovery payload").unwrap();
            } else {
                sqlx::query("UPDATE cleanup_reviews SET data=json_set(data,'$.state','restoring') WHERE id=?1")
                    .bind(change.id).execute(&change.pool).await.unwrap();
            }
        }
        Ok(observed)
    }
    async fn finish(self: Box<Self>) -> Result<RecoveryArtifactEvidence, CapabilityError> {
        self.scan.finish().await
    }
}

#[tokio::test]
async fn live_owners_and_unversioned_ledger_or_payload_changes_remain_unresolved() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let file = scratch(&library, &seed.run, "audio.f32");
    let review = save_cleanup(&library, review_id(1), vec![file], CleanupState::Staged).await;
    let staged = scratch_stage(&library, &review, 0);
    let gate = StorageGate::for_database(&library.database).unwrap();
    let lease = gate.acquire(true).await.unwrap();
    let inspect = service(&library, native(&library)).await;
    let held = inspect
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let scratch = &held.artifacts.journals[&ArtifactLedgerKind::ScratchCleanup];
    assert_eq!(scratch.active_or_uncertain_ownership, 1);
    assert_eq!(
        scratch.staging_names[&ArtifactNameState::ActiveUnverified],
        1
    );
    drop(lease);

    let revision = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    for path in [None, Some(staged)] {
        let inspect = service(
            &library,
            ChangeAfterRead {
                native: native(&library),
                change: Change {
                    pool: library.pool.clone(),
                    id: review.id.clone(),
                    path,
                },
            },
        )
        .await;
        assert!(
            inspect
                .inspect(&seed.id, ContentInventoryScope::WholeRecording)
                .await
                .unwrap()
                .artifacts
                .changed_during_inspection
        );
        assert_eq!(
            library
                .store
                .current_content_audio_revision()
                .await
                .unwrap(),
            revision
        );
    }
}

#[tokio::test]
async fn audio_ledger_paging_is_indexed_and_absence_after_intent_keeps_its_own_receipt() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    for n in 0..=ARTIFACT_LEDGER_BATCH {
        let plan = review(&library, &seed).await;
        stage(&library, &plan).await;
        if n == ARTIFACT_LEDGER_BATCH {
            settlement(&library)
                .settle(approval(&plan), NOW + 2)
                .await
                .unwrap();
            let release = AudioPayloadReleaseService::new(library.store.clone(), locking(&library));
            assert!(
                release
                    .release_track(
                        approval(&plan),
                        0,
                        NOW + 3,
                        Arc::new(Park {
                            root: library.root.clone(),
                            uncertain: true,
                        })
                    )
                    .await
                    .is_err()
            );
            let pending = service(&library, native(&library))
                .await
                .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
                .await
                .unwrap();
            let audio = &pending.artifacts.journals[&ArtifactLedgerKind::OwnedAudio];
            assert_eq!(audio.entries[&ArtifactRecoveryEntryState::ReleaseIntent], 1);
            assert_eq!(audio.phases[&LedgerPhase::Settled], 1);
            release
                .release_track(
                    approval(&plan),
                    0,
                    NOW + 4,
                    Arc::new(Park {
                        root: library.root.clone(),
                        uncertain: false,
                    }),
                )
                .await
                .unwrap();
        } else {
            AudioRestorationService::new(library.store.clone(), locking(&library))
                .restore(approval(&plan), NOW + 1)
                .await
                .unwrap();
        }
    }
    let observed = service(&library, native(&library))
        .await
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let audio = &observed.artifacts.journals[&ArtifactLedgerKind::OwnedAudio];
    assert_eq!(
        audio.phases[&LedgerPhase::Restored],
        ARTIFACT_LEDGER_BATCH as u64
    );
    assert_eq!(audio.phases[&LedgerPhase::Released], 1);
    assert_eq!(
        audio.entries[&ArtifactRecoveryEntryState::ObservedAbsenceReceipt],
        1
    );
    assert!(!observed.artifacts.changed_during_inspection);
    for (sql, audio) in [
        (
            include_str!("../../src/storage/artifact_inventory_audio.sql"),
            true,
        ),
        (
            include_str!("../../src/storage/artifact_inventory_cleanup.sql"),
            false,
        ),
    ] {
        let query = format!("EXPLAIN QUERY PLAN {sql}");
        let query = sqlx::query(&query).bind(&seed.id);
        let query = if audio {
            query.bind(1_i64)
        } else {
            query.bind(review_id(2))
        };
        let plan: Vec<String> = query
            .bind(8_i64)
            .fetch_all(&library.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| sqlx::Row::get(row, "detail"))
            .collect();
        if audio {
            assert!(
                plan.iter()
                    .any(|row| row.contains("owned_audio_removal_plans_recording")
                        && row.contains("rowid>?")),
                "{plan:?}"
            );
            assert!(
                !plan.iter().any(|row| row.contains("TEMP B-TREE")),
                "{plan:?}"
            );
        } else {
            assert!(
                plan.iter()
                    .any(|row| row.contains("SEARCH cleanup_reviews") && row.contains("id>?")),
                "{plan:?}"
            );
        }
    }
}

#[tokio::test]
async fn inconsistent_journal_is_redacted_without_hiding_other_scoped_evidence() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let store = library.store.clone();
    let held = locked_service(&library)
        .with_revalidated(approval(&plan), |checked| async move {
            checked.record_intent(&*store, NOW).await
        })
        .await
        .unwrap()
        .unwrap();
    drop(held);
    sqlx::query("UPDATE owned_audio_removal_intents SET evidence=json_set(evidence, '$.reviewed_at_ms', 'private-corrupt-marker') WHERE plan_id=?1")
        .bind(&plan.evidence.id).execute(&library.pool).await.unwrap();
    let file = scratch(&library, &seed.run, "request.json");
    save_cleanup(&library, review_id(1), vec![file], CleanupState::Reviewed).await;
    let observed = service(&library, native(&library))
        .await
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(
        observed.artifacts.journals[&ArtifactLedgerKind::OwnedAudio].unresolved_ledgers,
        1
    );
    assert_eq!(
        observed.artifacts.journals[&ArtifactLedgerKind::ScratchCleanup].paired_names
            [&LedgerNamePair::OriginalOnly],
        1
    );
    assert!(observed.artifacts.journal_snapshot_mismatch);
    assert!(
        !serde_json::to_string(&observed)
            .unwrap()
            .contains("private-corrupt-marker")
    );
}
