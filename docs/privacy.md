# Local data boundary

Local imports, decoding, ASR, diarization, embeddings, and benchmarks never send recording content to a service. Dependency and explicitly requested model downloads are allowed. Media retrieval is an explicit URL operation. AI enhancement requires both an enabled profile and explicit authorization of its declared local/remote subprocess route; neither installation nor normal dictation grants consent. Profiles use bundle IDs and no approved prompt text is fabricated.

Keep `.local/`, `.references/`, models, private exports, recordings and derived clips out of Git. Diagnostics should favor counts/timings over transcript content. Speaker vectors stay local and are excluded from AI transformation input. Originals are opened read-only and never migrated or repaired.

Clipboard fallback snapshots a single item's eagerly readable typed data (at most 64 types/16 MiB) before temporarily replacing it. Multiple items, unreadable promised data and oversized snapshots are refused. A 0700 per-data-root recovery directory holds 0600 journals while insertion is in flight; these may contain unrelated clipboard data and must remain private. A unique paste marker and change generation prevent restoring over a newer copy. Recovery restores only an owned interrupted transaction or discards its obsolete snapshot; an inert private marker remains beside restored types for crash safety. A per-user lock serializes paste/recovery across application data roots. Unknown pending transactions from another root are refused. Journals are removed on successful restoration or when the clipboard has changed elsewhere. No clipboard data is logged or sent to AI.

Use `dictation recover-clipboard` or the Dictation recovery button after an interrupted insertion. Desktop startup also attempts recovery. If paste delivery cannot be verified, the raw transcript remains available and the target must be inspected before retrying; a timeout is not proof that no paste occurred. Actual fallback delivery/editor compatibility still needs verification.

Manual owned-audio review receipts may contain exact local locators, filesystem identities and hashes. SQLite stores them in their selected library. Keep those receipts private. Use counts and typed blockers for default diagnostics.

Recovery receipts also contain exact local source and staging locators. Store them with the selected library and recovery files. The staging namespace is private application data.

Owned audio staged for recovery remains local under descriptor-checked 0700 directories. Keep the recovery tree with its selected library.

The scoped removal inventory projects counts and flags from the selected library. It keeps transcript text, speaker names, note bodies, source paths, and saved JSON payloads inside their stores. External source evidence and filesystem copies remain unresolved at this stage. [Recording content inventory](storage.md#4c1-sqlite-inventory-and-handling-map)

Capture-source inventory reads bounded native sidecars within the selected capture session and returns artifact roles and status. Saved paths, titles, transcript text, file digests and identity values stay internal to inspection. External originals remain outside the scan. [Capture and source evidence](storage.md#4c2a-capture-and-source-evidence)

The processing inventory reports counts and uncertainty for run configuration, raw results, decoded audio and checkpoint copies. Its default report omits the paths, commands, IDs of individual runs and text in that evidence. It does not follow stored request paths or external source locators. [Processing inventory](storage.md#4c2b1-processing-and-run-scratch-evidence)

The recovery inventory treats playback derivatives, delivery requests and clipboard recovery as unattributed unless a saved recording reference establishes a preservation dependency. Their payloads stay unopened and the system clipboard stays outside inspection. Default output omits artifact names, paths and text. [4C2b2 recovery evidence](storage.md#4c2b2-read-only-recovery-artifact-evidence)

Exact database review returns counts, dependency states and an opaque freshness stamp. Original transcript text, notes, source paths, embeddings, recovery filenames and saved JSON stay inside the selected library's read boundary. [4C3a exact review](storage.md#4c3a-exact-database-review-and-freshness)

Exact capture and recovery review streams the selected owned file bytes locally when identity is established. Its default report shows roles and states without file paths, names, digests or saved content. External or ambiguously attributed files stay outside the verified set. [4C3b1 exact file evidence](storage.md#4c3b1-exact-capture-and-recovery-file-evidence)

Exact processing and scratch review returns counts and states by artifact role. Private paths, identities and hashes are available only in provisional, bounded observation groups under the selected library's held review. [4C3b2b alias closure handoff](storage.md#4c3b2b-library-wide-alias-closure-handoff)

The held alias walk resolves saved external names through filesystem metadata to detect references back into the selected library. It reads file bytes only for attributable managed content and keeps external paths and identities out of its report. Unattributed playback, delivery and clipboard files stay outside the reviewed names. [Held alias checks](storage.md#4c3b2b-held-alias-checks)

The combined removal report exposes impact counts, preservation and blockers. Paths, exact identities, checksums and ledger IDs remain in the private manifest available through the successful guarded continuation. The default report omits the manifest and its digest. [Combined guarded review](storage.md#4c3c1-combined-guarded-removal-review)

Durable content removal reviews keep the manifest and digest in private local SQLite storage. Public receipts carry an ID, scope, revision, timestamps and counts. Cancellation retains the private evidence for explicit lifecycle retirement. [Durable review persistence](storage.md#4c3c2-durable-review-persistence-handoff)

Content removal authorization and pending discovery expose operation and review IDs, scope, revision and timestamps. The private digest, physical selectors and manifest remain in SQLite. [Checked authorization](storage.md#4c4a-checked-content-removal-authorization)

Prepared execution discovery exposes the same redacted authorization receipt and the preparation timestamp. The active fence prevents a new automatic meeting assistance claim for that recording before a provider send. Delayed generated titles and notes cannot be written while the fence is active. [Prepared execution](storage.md#4c4b-prepared-execution-and-recording-write-exclusion)

Manual title and notes generation also checks recording admission before loading transcript text or attribution. A prepared recording or an active preparation prevents provider sends for that recording. Scoped lease markers are empty, with private permissions and no transcript or request content. Cancellation releases local ownership, while text already handed to a provider process cannot be recalled. [Manual assistance admission](storage.md#4c4c1-manual-meeting-assistance-admission)

Recording-backed speaker enrollment and enrollment auditions share the removal admission check before reading audio, invoking an embedding engine or creating playback scratch. The saved example remains local and binds the confirmed interval to its source recording and track. [Enrollment admission](storage.md#4c4c2-recording-backed-enrollment-admission)
