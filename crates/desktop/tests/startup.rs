/// With no database under the root, the binary exits before any window either way;
/// the messages show that settings are checked before the database is opened.
fn refused_start(root: &std::path::Path, performance: Option<&std::path::Path>) -> String {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_parakeet-desktop"));
    command
        .env("PARAKEET_DATA_ROOT", root)
        .env("PARAKEET_RESERVATION", "secret-adapter")
        .env("PARAKEET_RESERVATION_FAULTS", "secret-faults")
        .env_remove("PARAKEET_PERFORMANCE_DIR");
    if let Some(directory) = performance {
        command.env("PARAKEET_PERFORMANCE_DIR", directory);
    }
    let output = command.output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(error.contains("PARAKEET_RESERVATION: "), "{error}");
    assert!(error.contains("PARAKEET_RESERVATION_FAULTS: "), "{error}");
    assert!(!error.contains("secret"), "{error}");
    assert!(!root.exists());
    error
}

#[test]
fn refused_reservation_settings_are_named_before_the_database_is_opened() {
    let tmp = tempfile::tempdir().unwrap();
    refused_start(&tmp.path().join("missing"), None);
}

#[test]
fn invalid_performance_and_reservation_settings_are_named_together() {
    let tmp = tempfile::tempdir().unwrap();
    let performance = tmp.path().join("secret-dir");
    let error = refused_start(&tmp.path().join("missing"), Some(&performance));
    assert!(error.contains("PARAKEET_PERFORMANCE_DIR: "), "{error}");
}

#[cfg(feature = "performance")]
#[test]
fn refused_settings_leave_no_performance_evidence_file() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("benchmark.json"), r#"{"protocol":1}"#).unwrap();
    let error = refused_start(&tmp.path().join("missing"), Some(tmp.path()));
    assert!(!error.contains("PARAKEET_PERFORMANCE_DIR"), "{error}");
    assert!(!tmp.path().join("app-events.jsonl").exists());
}
