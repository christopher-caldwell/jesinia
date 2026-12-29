use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use clap::Subcommand;
use hmac::{Hmac, Mac};
use parakeet_application::storage::content::{audio::*, evidence::*, preview::*, *};
use parakeet_database::SqliteStore;
use parakeet_domain::storage::content::ContentRetentionPolicy;
use parakeet_infrastructure::storage::{LocalContentActivity, LocalStorageInspection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::AsyncReadExt;

const MAX_POLICY_BYTES: usize = 16 * 1024;
const MAX_CURSOR_BYTES: usize = 8192;
const CURSOR_VERSION: u8 = 1;
type CursorMac = Hmac<Sha256>;

#[derive(Subcommand)]
pub(super) enum ContentCommand {
    /// Preview-only or active enforcement and bounded maintenance.
    Automatic {
        #[command(subcommand)]
        command: super::automatic_retention::Command,
    },
    /// Read the saved audio and transcript policy and its revision.
    Policy,
    /// Preview one page using the saved policy or a complete hypothetical policy.
    Preview {
        /// JSON policy file with defaults, meeting and dictation rules.
        #[arg(long, conflicts_with = "cursor")]
        policy_file: Option<PathBuf>,
        /// Evaluate age rules at this Unix-millisecond clock; defaults to now.
        #[arg(long, conflicts_with = "cursor", value_parser = clap::value_parser!(i64).range(0..))]
        at_ms: Option<i64>,
        /// Recordings per page, from 1 to 40. Defaults to 40.
        #[arg(long, conflicts_with = "cursor", value_parser = clap::value_parser!(u32).range(1..=MAX_CONTENT_FACTS_PAGE as i64))]
        limit: Option<u32>,
        /// Exact next_cursor from the previous result; preserves policy, clock and page size.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Replace the saved policy at the revision returned by policy.
    SetPolicy {
        /// Complete JSON policy. Category null rules inherit; explicit keep_indefinitely overrides.
        #[arg(long)]
        policy_file: PathBuf,
        #[arg(long)]
        expected_revision: u64,
    },
}

impl ContentCommand {
    pub(super) async fn execute(self, root: &Path, database: &Path) -> anyhow::Result<Value> {
        match self {
            Self::Automatic { command } => command.execute(root, database).await,
            Self::Policy => {
                let store = open(database, false).await?;
                let service = ContentRetentionService::new(store.clone(), store);
                let snapshot = service
                    .policy()
                    .await
                    .map_err(|_| ContentFailure::persistence())?;
                super::value(snapshot)
            }
            Self::SetPolicy {
                policy_file,
                expected_revision,
            } => {
                let policy = read_policy(&policy_file).await?;
                if expected_revision >= i64::MAX as u64 {
                    return Err(ContentFailure::invalid(
                        "Content retention revision is out of range.",
                    )
                    .into());
                }
                let store = open(database, true).await?;
                let service = ContentRetentionService::new(store.clone(), store);
                let snapshot = service.save_policy(SaveContentRetentionPolicyInput { policy, expected_revision })
                    .await.map_err(|error| match error {
                        SaveContentRetentionPolicyError::Conflict(_) => ContentFailure {
                            kind: "conflict",
                            message: "Content retention settings changed. Read the saved policy before saving again.",
                            details: Some(json!({"expected_revision": expected_revision})),
                        },
                        SaveContentRetentionPolicyError::Invalid(_) => ContentFailure::invalid("Content retention revision is out of range."),
                        SaveContentRetentionPolicyError::Persistence(_) => ContentFailure::persistence(),
                    })?;
                super::value(snapshot)
            }
            Self::Preview {
                policy_file,
                at_ms,
                limit,
                cursor,
            } => {
                let selection = match policy_file {
                    Some(path) => ContentPolicySelection::Hypothetical {
                        policy: read_policy(&path).await?,
                    },
                    None => ContentPolicySelection::Saved,
                };
                let store = open(database, false).await?;
                let signer = CursorSigner::open(&store, root, database).await?;
                let input = match cursor {
                    Some(token) => signer.decode(&token)?,
                    None => ContentFactsPageInput {
                        selection,
                        now_ms: at_ms.unwrap_or_else(|| chrono::Utc::now().timestamp_millis()),
                        limit: limit.unwrap_or(MAX_CONTENT_FACTS_PAGE),
                        after: None,
                        expected_revision: None,
                    },
                };
                let page_size = input.limit;
                let service = ContentPreviewService::new(
                    ContentFactsService::new(store.clone()),
                    ContentAudioService::new(
                        store.clone(),
                        Arc::new(LocalStorageInspection {
                            root: root.into(),
                            database: database.into(),
                        }),
                    ),
                    store,
                    Arc::new(LocalContentActivity {
                        root: root.into(),
                        database: database.into(),
                    }),
                );
                let preview = service
                    .page(input)
                    .await
                    .map_err(ContentFailure::from_preview)?;
                let next_cursor = preview
                    .next
                    .as_ref()
                    .map(|cursor| signer.encode(cursor, page_size))
                    .transpose()?;
                Ok(json!({
                    "revision": preview.revision,
                    "evaluated_at_ms": preview.evaluated_at_ms,
                    "selection": preview.selection,
                    "effective_policy": preview.effective_policy,
                    "recordings": preview.recordings,
                    "totals": preview.totals,
                    "coverage": preview.coverage,
                    "next_cursor": next_cursor
                }))
            }
        }
    }
}

pub(super) async fn open(
    database: &Path,
    writable: bool,
) -> Result<Arc<SqliteStore>, ContentFailure> {
    let result = if writable {
        parakeet_database::open_existing(database).await
    } else {
        parakeet_database::open_read_only(database).await
    };
    let pool = result.map_err(|_| ContentFailure {
        kind: "persistence",
        message: "Could not open the selected library. Use db create and db migrate explicitly for library setup.",
        details: None,
    })?;
    Ok(Arc::new(SqliteStore::new(pool)))
}

async fn read_policy(path: &Path) -> Result<ContentRetentionPolicy, ContentFailure> {
    let unreadable = || {
        ContentFailure::invalid("Provide a readable content policy JSON file of at most 16 KiB.")
    };
    let metadata = tokio::fs::metadata(path).await.map_err(|_| unreadable())?;
    if !metadata.is_file() || metadata.len() > MAX_POLICY_BYTES as u64 {
        return Err(unreadable());
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| unreadable())?;
    let mut bytes = Vec::new();
    file.take((MAX_POLICY_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| unreadable())?;
    if bytes.len() > MAX_POLICY_BYTES {
        return Err(unreadable());
    }
    let invalid = || {
        ContentFailure::invalid(
            "Invalid content policy JSON. Supply defaults, meeting and dictation from the policy shape. Use valid audio and transcript rules, with elapsed ages of 1–3650 days.",
        )
    };
    let policy: ContentRetentionPolicy = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let supplied: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let normalized = serde_json::to_value(&policy).map_err(|_| invalid())?;
    if !matches_policy_shape(&supplied, &normalized) {
        return Err(invalid());
    }
    Ok(policy)
}

// Typed decoding validates required fields, values and duplicate known keys.
// Compare the shape to reject extra fields while permitting omitted overrides.
fn matches_policy_shape(supplied: &Value, normalized: &Value) -> bool {
    match (supplied, normalized) {
        (Value::Object(supplied), Value::Object(normalized)) => {
            supplied.iter().all(|(key, value)| {
                normalized
                    .get(key)
                    .is_some_and(|expected| matches_policy_shape(value, expected))
            })
        }
        _ => supplied == normalized,
    }
}

struct CursorSigner {
    key: [u8; 32],
    root: PathBuf,
    database: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor<T> {
    version: u8,
    limit: u32,
    facts: T,
}

impl CursorSigner {
    async fn open(
        store: &SqliteStore,
        root: &Path,
        database: &Path,
    ) -> Result<Self, ContentFailure> {
        let key = store.content_preview_cursor_key().await.map_err(|_| ContentFailure {
            kind: "persistence",
            message: "The selected library has no usable preview cursor key. Run db migrate explicitly.",
            details: None,
        })?;
        // A database override may be used with a different selected storage
        // root. Its observations must have their own continuation scope.
        let root = tokio::fs::canonicalize(root)
            .await
            .or_else(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    std::path::absolute(root)
                } else {
                    Err(error)
                }
            })
            .map_err(|_| ContentFailure::storage())?;
        let database = tokio::fs::canonicalize(database)
            .await
            .map_err(|_| ContentFailure::persistence())?;
        Ok(Self {
            key,
            root,
            database,
        })
    }

    fn mac(&self, payload: &[u8]) -> CursorMac {
        let mut mac = CursorMac::new_from_slice(&self.key).expect("a 32-byte HMAC key");
        mac.update(b"parakeet content preview cursor v1\0");
        for path in [&self.root, &self.database] {
            let bytes = path.as_os_str().as_encoded_bytes();
            mac.update(&(bytes.len() as u64).to_be_bytes());
            mac.update(bytes);
        }
        mac.update(payload);
        mac
    }

    fn encode(&self, facts: &ContentFactsCursor, limit: u32) -> Result<String, ContentFailure> {
        let payload = serde_json::to_vec(&Cursor {
            version: CURSOR_VERSION,
            limit,
            facts,
        })
        .map_err(|_| ContentFailure::persistence())?;
        let mac = self.mac(&payload).finalize().into_bytes();
        let token = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&payload),
            URL_SAFE_NO_PAD.encode(mac)
        );
        if token.len() > MAX_CURSOR_BYTES {
            return Err(ContentFailure::storage());
        }
        Ok(token)
    }

    fn decode(&self, token: &str) -> Result<ContentFactsPageInput, ContentFailure> {
        let invalid = || {
            ContentFailure::invalid(
                "Invalid preview cursor for this library and storage root. Start a new preview.",
            )
        };
        if token.len() > MAX_CURSOR_BYTES {
            return Err(invalid());
        }
        let (payload, tag) = token.split_once('.').ok_or_else(invalid)?;
        let payload = URL_SAFE_NO_PAD.decode(payload).map_err(|_| invalid())?;
        let tag = URL_SAFE_NO_PAD.decode(tag).map_err(|_| invalid())?;
        self.mac(&payload)
            .verify_slice(&tag)
            .map_err(|_| invalid())?;
        let decoded: Cursor<ContentFactsCursor> =
            serde_json::from_slice(&payload).map_err(|_| invalid())?;
        if decoded.version != CURSOR_VERSION
            || !(1..=MAX_CONTENT_FACTS_PAGE).contains(&decoded.limit)
            || decoded.facts.now_ms < 0
        {
            return Err(invalid());
        }
        Ok(ContentFactsPageInput {
            selection: decoded.facts.selection.clone(),
            now_ms: decoded.facts.now_ms,
            limit: decoded.limit,
            expected_revision: Some(decoded.facts.revision),
            after: Some(decoded.facts),
        })
    }
}

#[derive(Debug)]
pub(super) struct ContentFailure {
    pub(super) kind: &'static str,
    pub(super) message: &'static str,
    pub(super) details: Option<Value>,
}

impl ContentFailure {
    pub(super) fn kind(&self) -> &'static str {
        self.kind
    }

    pub(super) fn details(&self) -> Option<Value> {
        self.details.clone()
    }

    fn invalid(message: &'static str) -> Self {
        Self {
            kind: "invalid_input",
            message,
            details: None,
        }
    }

    fn persistence() -> Self {
        Self {
            kind: "persistence",
            message: "Could not read or save content retention settings or evidence in the selected library.",
            details: None,
        }
    }

    fn storage() -> Self {
        Self {
            kind: "storage",
            message: "Could not complete content retention inspection for the selected storage root.",
            details: None,
        }
    }

    fn from_preview(error: ReadContentPreviewError) -> Self {
        match error {
            ReadContentPreviewError::Stale { expected, actual } => Self {
                kind: "revision_conflict",
                message: "Content retention policy or evidence changed. Start a new preview.",
                details: Some(json!({"expected_revision": expected, "actual_revision": actual})),
            },
            ReadContentPreviewError::Facts(ReadContentFactsError::Invalid(_))
            | ReadContentPreviewError::Audio(ReadContentAudioError::Invalid(_)) => {
                Self::invalid("Invalid content retention preview parameters.")
            }
            ReadContentPreviewError::Inspection(_)
            | ReadContentPreviewError::Audio(ReadContentAudioError::Inspection(_)) => {
                Self::storage()
            }
            _ => Self::persistence(),
        }
    }
}

impl fmt::Display for ContentFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for ContentFailure {}
