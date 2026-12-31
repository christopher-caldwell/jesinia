use super::{
    bulk_content_removal_review::{bulk, native, request, scope, token},
    durable_content_removal_review::service,
    *,
};
use jesinia_application::storage::content::{
    inventory::{ContentInventoryScope, InventoryDependency},
    removal_review::*,
};
use uuid::Uuid;

type Bulk = BulkDeletionReviewService<SqliteStore>;

async fn approve(library: &Library, service: &Bulk, seeds: &[&Seed]) -> BulkDeletionReview {
    let mut requests = Vec::new();
    for seed in seeds {
        requests.push(request(library, &seed.id).await);
    }
    let review = service
        .review(
            requests,
            scope(library).await,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(review.fully_reviewed());
    review
}

/// Confirms through the unchanged single-recording path.
async fn delete(library: &Library, selection: ContentRemovalIntentSelection) {
    let removal = service(library, library.store.clone()).await;
    assert!(matches!(
        removal.delete_content(selection, NOW + 2).await,
        Ok(DeleteTranscriptOutcome::Deleted(_))
    ));
}

async fn carry(
    service: &Bulk,
    approval: &BulkDeletionReview,
    seed: &Seed,
) -> Result<ContentRemovalIntentSelection, CarryRefusal> {
    service
        .carry_approval(approval, &seed.id, Uuid::new_v4(), NOW + 1)
        .await
}

async fn reviews(library: &Library) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM content_removal_reviews")
        .fetch_one(&library.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn unchanged_recordings_keep_their_approval_across_earlier_deletions() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let third = native(&library, 3).await;
    let other = native(&library, 4).await;
    let bulk = bulk(&library, |_, _| true).await;
    let approval = approve(&library, &bulk, &[&first, &second, &third]).await;

    for seed in [&first, &second, &third] {
        let selection = carry(&bulk, &approval, seed).await.unwrap();
        delete(&library, selection).await;
        assert!(!seed.path.exists());
    }
    assert!(other.path.is_file());
}

#[tokio::test]
async fn any_change_to_the_approved_recording_is_refused() {
    let library = Library::new().await;
    let mut seeds = Vec::new();
    for index in 1..=10 {
        seeds.push(native(&library, index).await);
    }
    let [
        first,
        audio,
        text,
        correction,
        notes,
        protected,
        aliased,
        pending,
        control,
        replaced,
    ] = &seeds[..]
    else {
        unreachable!()
    };
    let segment: String =
        sqlx::query_scalar("SELECT id FROM segments WHERE recording_id = ? ORDER BY id LIMIT 1")
            .bind(&correction.id)
            .fetch_one(&library.pool)
            .await
            .unwrap();
    let fix = |text: &str| {
        serde_json::json!({"id":"fix","segment_id":segment,"profile_id":null,
            "replacement_text":text,"action":"replace_text","created_at":THEN})
        .to_string()
    };
    let note = |text: &str| {
        serde_json::json!({"id":"note","recording_id":notes.id,"text":text}).to_string()
    };
    sqlx::query("INSERT INTO corrections(id, segment_id, data) VALUES('fix', ?, ?)")
        .bind(&segment)
        .bind(fix("before"))
        .execute(&library.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO meeting_notes_revisions(id, recording_id, data) VALUES('note', ?, ?)")
        .bind(&notes.id)
        .bind(note("before"))
        .execute(&library.pool)
        .await
        .unwrap();

    let bulk = bulk(&library, |_, _| true).await;
    let approved: Vec<&Seed> = seeds.iter().collect();
    let approval = approve(&library, &bulk, &approved).await;
    let selection = carry(&bulk, &approval, first).await.unwrap();
    delete(&library, selection).await;
    let saved = reviews(&library).await;

    // The same bytes under the same name, as a different file.
    let twin = library.root.join("replacement.tmp");
    fs::copy(&replaced.path, &twin).unwrap();
    fs::rename(&twin, &replaced.path).unwrap();
    // Same size and name, different bytes.
    let mut bytes = fs::read(&audio.path).unwrap();
    bytes[0] ^= 1;
    fs::write(&audio.path, bytes).unwrap();
    let text_rows = sqlx::query(
        "UPDATE segments SET data = replace(data, 'Synthetic', 'Syntheti_') WHERE recording_id = ?",
    )
    .bind(&text.id)
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(text_rows.rows_affected() > 0);
    for (statement, data) in [
        (
            "UPDATE corrections SET data = ? WHERE id = 'fix'",
            fix("after!"),
        ),
        (
            "UPDATE meeting_notes_revisions SET data = ? WHERE id = 'note'",
            note("after!"),
        ),
    ] {
        sqlx::query(statement)
            .bind(data)
            .execute(&library.pool)
            .await
            .unwrap();
    }
    library
        .store
        .set_content_protection(&SetContentProtectionInput {
            recording_id: protected.id.clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    fs::hard_link(
        &aliased.path,
        library.root.join("linked-after-approval.caf"),
    )
    .unwrap();
    let removal = service(&library, library.store.clone()).await;
    let earlier = content_deletion_selection(
        pending.id.clone(),
        approval.library().clone(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        0,
        ContentInventoryScope::WholeRecording,
    );
    removal
        .save(SaveContentRemovalReviewInput {
            selection: earlier.review.clone(),
            markers: ReviewMarkerProvision::ExistingOnly,
            at_ms: NOW + 3,
        })
        .await
        .unwrap();
    removal
        .confirm(ConfirmContentRemovalInput {
            selection: earlier,
            at_ms: NOW + 3,
        })
        .await
        .unwrap();

    use CarryRefusal::*;
    assert!(matches!(
        carry(&bulk, &approval, audio).await,
        Err(Blocked(_))
    ));
    assert_eq!(
        carry(&bulk, &approval, replaced).await.err(),
        Some(FilesChanged)
    );
    for seed in [text, correction, notes] {
        assert_eq!(
            carry(&bulk, &approval, seed).await.err(),
            Some(ContentChanged)
        );
    }
    let Err(Blocked(blockers)) = carry(&bulk, &approval, protected).await else {
        panic!("protection must block");
    };
    assert!(blockers.contains(&ContentRemovalReviewBlocker::Dependency(
        InventoryDependency::RecordingProtection
    )));
    assert!(matches!(
        carry(&bulk, &approval, aliased).await,
        Err(Blocked(_))
    ));
    assert!(matches!(
        carry(&bulk, &approval, pending).await,
        Err(Recording(BulkDeletionBlocker::UnfinishedDeletion { .. }))
    ));
    // Nothing above saved a review; only the pending deletion's own.
    assert_eq!(reviews(&library).await, saved + 1);
    for seed in [
        audio, text, correction, notes, protected, aliased, pending, replaced,
    ] {
        assert!(seed.path.is_file());
    }
    // Even an untouched recording is refused while those files differ from what
    // the approval saw elsewhere in the library.
    let selection = carry(&bulk, &approval, control).await;
    assert_eq!(selection.err(), Some(LibraryChanged));
}

#[tokio::test]
async fn library_changes_must_be_explained_by_this_sets_deletions() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let outside = native(&library, 3).await;
    let bulk = bulk(&library, |_, _| true).await;
    let approval = approve(&library, &bulk, &[&first, &second]).await;
    let selection = carry(&bulk, &approval, &first).await.unwrap();
    delete(&library, selection).await;

    // A recording added since approval is an unexplained library change.
    let added = native(&library, 4).await;
    assert_eq!(
        carry(&bulk, &approval, &second).await.err(),
        Some(CarryRefusal::LibraryChanged)
    );
    let again = approve(&library, &bulk, &[&second, &added]).await;
    // So is one deleted outside the approved set.
    let other = approve(&library, &bulk, &[&outside]).await;
    let selection = carry(&bulk, &other, &outside).await.unwrap();
    delete(&library, selection).await;
    assert_eq!(
        carry(&bulk, &again, &second).await.err(),
        Some(CarryRefusal::LibraryChanged)
    );
    assert!(second.path.is_file() && added.path.is_file());
}

#[tokio::test]
async fn only_the_live_approved_receipt_can_be_carried() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let stranger = native(&library, 3).await;
    let bulk = bulk(&library, |_, _| true).await;
    let approval = approve(&library, &bulk, &[&first, &second]).await;
    use CarryRefusal::*;
    assert_eq!(
        carry(&bulk, &approval, &stranger).await.err(),
        Some(NotApproved)
    );
    // A review ID that already names a receipt isn't reused.
    let taken = approval.items()[0].request().review_id;
    assert!(matches!(
        bulk.carry_approval(&approval, &second.id, taken, NOW + 1)
            .await,
        Err(Failed(_))
    ));
    library
        .store
        .rename(&second.id, "renamed after approval")
        .await
        .unwrap();
    assert_eq!(
        carry(&bulk, &approval, &second).await.err(),
        Some(Recording(BulkDeletionBlocker::Changed))
    );

    bulk.cancel(&approval, NOW + 1).await;
    for _ in 0..2 {
        assert_eq!(
            carry(&bulk, &approval, &first).await.err(),
            Some(ReceiptChanged)
        );
    }
    assert!(first.path.is_file() && second.path.is_file());

    // A carried receipt is itself an ordinary receipt that can be cancelled.
    let fresh = approve(&library, &bulk, &[&first]).await;
    let selection = carry(&bulk, &fresh, &first).await.unwrap();
    let removal = service(&library, library.store.clone()).await;
    removal
        .cancel(CancelContentRemovalReviewInput {
            selection: selection.review.clone(),
            expected_revision: 0,
            at_ms: NOW + 2,
        })
        .await
        .unwrap();
    assert!(removal.delete_content(selection, NOW + 3).await.is_err());
    assert!(first.path.is_file());
}

/// Only the folder changes here: every reviewed name is exactly as it was.
#[tokio::test]
async fn a_folder_changed_after_approval_is_refused() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let bulk = bulk(&library, |_, _| true).await;
    let approval = approve(&library, &bulk, &[&first, &second]).await;
    let selection = carry(&bulk, &approval, &first).await.unwrap();
    delete(&library, selection).await;
    fs::write(
        second.path.parent().unwrap().join(".DS_Store"),
        b"synthetic",
    )
    .unwrap();
    assert_eq!(
        carry(&bulk, &approval, &second).await.err(),
        Some(CarryRefusal::FilesChanged)
    );
    assert!(second.path.is_file());
}

#[tokio::test]
async fn cancelling_a_second_set_on_the_same_ids_keeps_the_approval_usable() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let bulk = bulk(&library, |_, _| true).await;
    let approval = approve(&library, &bulk, &[&first, &second]).await;
    let same: Vec<_> = approval
        .items()
        .iter()
        .map(|item| item.request().clone())
        .collect();

    for cancelled_first in [false, true] {
        let other = bulk
            .review(
                same.clone(),
                scope(&library).await,
                NOW,
                &token(cancelled_first),
            )
            .await
            .unwrap();
        assert!(!other.fully_reviewed());
        for item in other.items() {
            assert_eq!(
                item.state(),
                &BulkDeletionState::Blocked(if cancelled_first {
                    BulkDeletionBlocker::NotReviewed
                } else {
                    BulkDeletionBlocker::ReviewReused
                })
            );
        }
        assert_eq!(
            bulk.cancel(&other, NOW + 1).await,
            [
                BulkDeletionRetirement::NothingSaved,
                BulkDeletionRetirement::NothingSaved
            ]
        );
    }

    for seed in [&first, &second] {
        let selection = carry(&bulk, &approval, seed).await.unwrap();
        delete(&library, selection).await;
        assert!(!seed.path.exists());
    }
}
