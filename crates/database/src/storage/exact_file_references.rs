use super::*;
use parakeet_application::{cleanup::CleanupReview, storage::content::exact_files::*};
use std::path::Path;

pub(super) async fn read(
    db: &mut sqlx::SqliteConnection,
    kind: ExactReferenceKind,
    after: Option<&str>,
    recording: &str,
) -> Result<ExactFilePage<ExactSavedReference>, PersistenceError> {
    let mut items = Vec::new();
    let next = match kind {
        ExactReferenceKind::Track => {
            let rows = sqlx::query_file!("src/storage/exact_alias_tracks.sql", after)
                .fetch_all(db)
                .await
                .map_err(PersistenceError::new)?;
            let next = rows
                .last()
                .filter(|_| rows.len() == 256)
                .map(|row| row.id.clone());
            items.extend(rows.into_iter().filter(|row| !row.cleared).map(|row| {
                ExactSavedReference {
                    owner: row.id,
                    path: row.path,
                }
            }));
            next
        }
        ExactReferenceKind::RunSource => {
            let rows =
                sqlx::query_file!("src/storage/exact_alias_run_sources.sql", after, recording)
                    .fetch_all(db)
                    .await
                    .map_err(PersistenceError::new)?;
            let next = rows
                .last()
                .filter(|_| rows.len() == 256)
                .map(|row| row.id.clone());
            items.extend(rows.into_iter().filter(|row| !row.unclaimed).map(|row| {
                ExactSavedReference {
                    owner: row.id,
                    path: row.path,
                }
            }));
            next
        }
        ExactReferenceKind::SourceFolder => {
            let rows = sqlx::query_file!("src/storage/exact_alias_folders.sql", after)
                .fetch_all(db)
                .await
                .map_err(PersistenceError::new)?;
            let next = rows
                .last()
                .filter(|_| rows.len() == 256)
                .map(|row| row.id.clone());
            items.extend(rows.into_iter().filter(|row| !row.unclaimed).map(|row| {
                ExactSavedReference {
                    owner: row.id,
                    path: row.path,
                }
            }));
            next
        }
        ExactReferenceKind::AudioJournal => {
            let rows = sqlx::query_file!("src/storage/exact_alias_journals.sql", after)
                .fetch_all(&mut *db)
                .await
                .map_err(PersistenceError::new)?;
            let next = rows
                .last()
                .filter(|_| rows.len() == 8)
                .map(|row| row.plan_id.clone());
            for row in rows {
                let journal = if row.bounded && canonical_uuid(&row.plan_id) {
                    match content_removal_journal::load_journal(db, &row.plan_id).await {
                        Ok(journal) => {
                            journal.filter(|journal| journal.has_consistent_recovery_sequence())
                        }
                        Err(error) if artifact_inventory::unresolved_journal(&error) => None,
                        Err(error) => return Err(error),
                    }
                } else {
                    None
                };
                if let Some(journal) = journal {
                    for (track, entry) in journal.evidence.tracks.into_iter().zip(journal.entries) {
                        items.push(ExactSavedReference {
                            owner: row.plan_id.clone(),
                            path: Some(track.saved_path),
                        });
                        add_relative(
                            &mut items,
                            &row.plan_id,
                            &journal.evidence.scope.canonical_root,
                            &entry.staging_relative_path,
                        );
                    }
                } else {
                    items.push(ExactSavedReference {
                        owner: row.plan_id,
                        path: None,
                    });
                }
            }
            next
        }
        ExactReferenceKind::ScratchReview => {
            let rows = sqlx::query_file!("src/storage/exact_alias_scratch.sql", after)
                .fetch_all(db)
                .await
                .map_err(PersistenceError::new)?;
            let next = rows
                .last()
                .filter(|_| rows.len() == 8)
                .map(|row| row.id.clone());
            for row in rows {
                let review = row
                    .bounded
                    .as_deref()
                    .and_then(|data| decode::<CleanupReview>(data).ok())
                    .filter(|review| exact_review::valid_cleanup(review, &row.id, &row.updated_at));
                if let Some(review) = review {
                    for (ordinal, file) in review.files.iter().enumerate() {
                        add_relative(&mut items, &row.id, &review.scope.root, &file.relative_path);
                        let staged = format!(".cleanup/{}/files/{ordinal:04}.bin", row.id);
                        add_relative(&mut items, &row.id, &review.scope.root, &staged);
                    }
                } else {
                    items.push(ExactSavedReference {
                        owner: row.id,
                        path: None,
                    });
                }
            }
            next
        }
    };
    Ok(ExactFilePage { items, next })
}

fn canonical_uuid(raw: &str) -> bool {
    uuid::Uuid::parse_str(raw).is_ok_and(|id| id.to_string() == raw)
}

fn add_relative(items: &mut Vec<ExactSavedReference>, owner: &str, root: &str, relative: &str) {
    let root = Path::new(root);
    let path = root
        .is_absolute()
        .then(|| root.join(relative))
        .and_then(|path| path.into_os_string().into_string().ok());
    items.push(ExactSavedReference {
        owner: owner.into(),
        path,
    });
}
