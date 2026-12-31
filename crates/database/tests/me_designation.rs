//! Synthetic people only.
use jesinia_application::speakers::{SpeakerQueries, SpeakerWrites};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing};
use jesinia_domain::SpeakerProfile;

fn person(id: &str, name: &str) -> SpeakerProfile {
    SpeakerProfile {
        id: id.into(),
        name: name.into(),
        created_at: "2026-01-01".into(),
    }
}

#[tokio::test]
async fn one_optional_me_follows_its_profile_through_rename_reopen_and_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jesinia.db");
    create_empty(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let store = SqliteStore::new(open_existing(&path).await.unwrap());
    store.create_profile(&person("one", "Me")).await.unwrap();
    store
        .create_profile(&person("two", "Synthetic"))
        .await
        .unwrap();
    // A name never designates anyone.
    assert_eq!(store.me().await.unwrap(), None);
    assert!(!store.mark_me("missing").await.unwrap());
    assert_eq!(store.me().await.unwrap(), None);

    assert!(store.mark_me("one").await.unwrap());
    assert!(store.mark_me("two").await.unwrap());
    assert_eq!(store.me().await.unwrap().as_deref(), Some("two"));
    assert!(!store.mark_me("missing").await.unwrap());
    // A stale clear leaves the newer choice alone.
    store.clear_me("one").await.unwrap();
    assert_eq!(store.me().await.unwrap().as_deref(), Some("two"));

    assert!(store.rename_profile("two", "Renamed").await.unwrap());
    let reopened = SqliteStore::new(open_existing(&path).await.unwrap());
    assert_eq!(reopened.me().await.unwrap().as_deref(), Some("two"));
    assert!(reopened.examples(None).await.unwrap().is_empty());

    assert!(reopened.delete_profile("two").await.unwrap());
    assert_eq!(reopened.me().await.unwrap(), None);
    assert!(reopened.mark_me("one").await.unwrap());
    reopened.clear_me("one").await.unwrap();
    assert_eq!(reopened.me().await.unwrap(), None);
    assert_eq!(reopened.profiles().await.unwrap().len(), 1);
}
