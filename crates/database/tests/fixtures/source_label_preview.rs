use super::*;
use jesinia_application::source_labels::*;
use jesinia_domain::source_labels::SourceLabelTarget;

#[path = "source_label_apply.rs"]
mod source_label_apply;

#[tokio::test]
async fn a_source_label_preview_writes_nothing_and_notices_restored_records() {
    let library = Library::new().await;
    let (a, b, voice) = setup(&library).await;
    let speaker = speakers(
        &library,
        library.store.clone(),
        Arc::new(Probe::default()),
        None,
    );
    let service = SourceLabelService::new(
        library.store.clone(),
        library.store.clone(),
        library.store.clone(),
    );
    let request = |seed: &Seed| PreviewSourceLabelInput {
        recording_id: seed.id.clone(),
        track_id: seed.track.clone(),
        target: SourceLabelTarget::Person {
            profile_id: voice.id.clone(),
            confirmed_voices: Default::default(),
        },
        scope: SourceLabelScope::WholeSource,
        exceptions: vec![],
    };
    let saved = async || {
        let detail = library.store.detail(&b.id).await.unwrap().unwrap();
        (
            detail.transcript_revision,
            detail.corrections.len(),
            library.store.examples(None).await.unwrap().len(),
        )
    };
    // The first recording's assigned turn is left alone.
    let assigned = service.preview(request(&a)).await.unwrap();
    assert!(
        assigned
            .selection
            .proposed
            .iter()
            .all(|turn| turn.segment_id != format!("{}-0", a.run))
    );

    let before = saved().await;
    let first = service.preview(request(&b)).await.unwrap();
    assert!(!first.selection.proposed.is_empty());
    assert_eq!(saved().await, before);
    for change in [
        TeachingChange::TranscriptRestored,
        TeachingChange::SpeakerRestored,
    ] {
        let reviewed = service.preview(request(&b)).await.unwrap().review_revision;
        change_teaching_evidence(&library, &b, &voice, &speaker, change).await;
        let again = service.preview(request(&b)).await.unwrap();
        assert_ne!(again.review_revision, reviewed, "{change:?}");
    }
}
