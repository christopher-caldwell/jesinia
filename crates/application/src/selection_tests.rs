use super::*;

fn read(json: &str) -> ModelSelection {
    serde_json::from_str(json).unwrap()
}

#[test]
fn legacy_and_new_files_resolve_one_residency_and_meeting_model() {
    let legacy = |preload: &str| read(&format!(r#"{{"asr":"a","diarization":"d"{preload}}}"#));
    assert_eq!(legacy("").dictation_residency, DictationResidency::Always);
    assert_eq!(
        legacy(r#","dictation_preload":false"#).dictation_residency,
        DictationResidency::SaveMemory
    );
    // The new field wins over the legacy projection.
    let both = legacy(r#","dictation_preload":false,"dictation_residency":"ten-minutes""#);
    assert_eq!(both.dictation_residency, DictationResidency::TenMinutes);
    assert_eq!(legacy("").meeting_asr_id(), "a");
    assert_eq!(legacy(r#","meeting_asr":null"#).meeting_asr, None);

    // An explicit choice equal to dictation stays when dictation changes.
    let mut explicit = legacy(r#","meeting_asr":"a""#);
    explicit.asr = "b".into();
    assert_eq!(explicit.meeting_asr_id(), "a");
    let saved = serde_json::to_value(&explicit).unwrap();
    assert_eq!(saved["dictation_preload"], true);
    assert_eq!(read(&saved.to_string()), explicit);
    let mut timed = explicit;
    timed.dictation_residency = DictationResidency::TenMinutes;
    assert_eq!(
        serde_json::to_value(timed).unwrap()["dictation_preload"],
        false
    );
}
