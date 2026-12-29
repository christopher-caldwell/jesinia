# Reviewed staging and restore

Storage now offers a reversible cleanup step for completed processing scratch. A reviewed list is persisted before any move. **Staging reclaims zero bytes:** files remain on the same volume in `.cleanup/<review-id>/files`. There is no permanent-delete endpoint or automatic cleanup. Keep all remains the default preview policy. Original audio, model weights, transcripts, corrections and voice examples are not cleanup payloads.

The desktop Storage screen and CLI invoke the same application service. First preview an age threshold, then choose **Review up to 40 eligible files**. Inspect the concrete list and choose **Move reviewed files to recovery…**; a separate confirmation names that review. Recent reviews can be reopened and their retained files restored. Refresh reads current saved reviews. These actions do not enable recurring cleanup or change the saved preview policy.

```sh
parakeet --data-root <existing-root> storage cleanup review --completed-scratch-days 30
parakeet --data-root <existing-root> storage cleanup list
parakeet --data-root <existing-root> storage cleanup show <review-id>
parakeet --data-root <existing-root> storage cleanup apply <review-id> --review-digest <digest-from-review> --confirm
parakeet --data-root <existing-root> storage cleanup restore <review-id>
```

`list`/`show` are read-only and do not create lease files, initialize storage, migrate it, or install models. Review persists a concrete list and can create ownership files. `--completed-scratch-days` is a one-time policy override, including when the saved policy is Keep all; it authorizes no move by itself. Without it, review uses the saved policy. A null `review` means no files qualified within the bounds. Reviews contain at most 128 files (`--limit`, desktop 40) and 512 MiB total; larger files and files beyond the batch bounds are skipped. This is deliberately bounded, not a large-file cleanup facility.

Applying requires both explicit confirmation and the immutable review digest. Missing confirmation exits 4; wrong digest, changed policy or newly protected files exit 5; invalid inputs exit 2. Transfer failures exit 1 with a `retained_result` containing the review, locations derivable from its index, and errors. No failed transfer is reported as completed. Repeated completed apply/restore requests return the prior receipt. `staged` is a durable operation receipt, not continuous monitoring against later manual filesystem changes. Restore checks the actual files again.

## Evidence and protection

Reviews bind the canonical data root, root directory identity, canonical database, policy revision, exact paths, run UUIDs, device/inode, byte lengths, nanosecond modification/change times and SHA-256 content hashes. The review digest covers only this immutable evidence, so a new candidate cannot enter an existing approval. Fresh checks reject policy changes and newly active, unfinished, corrected, enrolled or referenced work. A missing source protects its own recording's scratch, even when that scratch might aid recovery. Unknown/partial layouts, multiple links, linked source aliases and invalid completion times remain excluded.

Only canonical `models/work/<run-uuid>/audio.f32`, `request.json`, and bounded complete Whisper chunk names are recognized. Hashing streams a fixed 128 KiB buffer. Descriptor-relative parent traversal and final opens reject symlinks and special files. Moves use macOS `renameatx_np(RENAME_EXCL)`, never overwrite a destination, and sync files/affected directories. Rooted recovery files are themselves classified as protected recovery evidence.

A review becomes `applying` in a committed transaction **before** the first move. A second transaction re-checks database facts before transferring and settling `staged` or `needs_attention`. An owned application task retains its transaction and leases until its blocking worker exits and settlement finishes, even if its caller is dropped. Process death or a commit failure can leave `applying` or `restoring`; restore inspects both locations against reviewed identities. An already restored item is accepted only when the recovery source is absent and the original matches. Conflicts retain both existing destination and recovery bytes for inspection. No path is unlinked and no fallback cross-volume copy/delete is attempted.

Keep the application database and recovery directory together. Moving them to a different root/database path or replacing the root directory changes the review binding; automatic restore refuses that case and requires inspection. Deleting either manually can prevent automatic restore. Restoring a backup alone is not a substitute for preserving its payloads. An occupied original location must be deliberately resolved before retrying restore; the application never removes the conflicting file for you.

## Ownership and transaction resources

Cleanup obtains the canonical-database exclusive storage gate, the data-root model lease, and sorted per-run leases **before** beginning SQLite work. Busy ownership fails rather than waiting indefinitely. Normal imports/capture/media imports/relinks in both entry points use a shared-gate decorator that revalidates available source files at final publication. A stale prepared import cannot publish an available locator after the reviewed file moves. Missing imported evidence remains importable as missing evidence.

The application owns `CleanupTransactions`, consuming `CleanupUnit::commit`, feature-specific `CleanupStore<Unit>` and filesystem capability ports. SQLite units use `BEGIN IMMEDIATE`; dropped units roll back. After acquiring a unit, all policy/audio/run/review operations use that unit's supplied connection. Filesystem operations acquire no database connection. Production pools have at most four connections with a five-second SQLite busy timeout. Hashing and moving a bounded batch can delay other writes; the UI stays on background tasks and receives busy/conflict errors for retry. Tests run the full path with a one-connection pool to expose accidental nested acquisitions.

Coordinated access covers cooperating current application processes using the selected database and its selected data root. Do not share one mutable scratch root between independently managed databases. Older binaries, direct database modifications, arbitrary filesystem writers and malicious same-user replacement of whole directory trees are outside the advisory-lock guarantee. Defensive opens/hashes and retained payload errors reduce damage from unexpected changes; this is not a hostile filesystem sandbox. Restore and safe failure are tested; universal power-loss/filesystem guarantees are not claimed.

## Verification

Actual SQLite/filesystem integration tests cover exact stage/restore, title/result/source preservation, fresh policy/reference/missing-source/finalization/correction/enrollment protection, symlinks, hard links, changed bytes, busy model/run owners, cross-root refusal, no-overwrite restore, partial durable intent, caller cancellation after a real move while retaining the database unit and ownership, prepared-import refusal, canonical database aliases and single-connection rollback/resource behavior. CLI tests verify read-only behavior, confirmation/digest exit codes and retained failure JSON. The opt-in synthetic native fixture supports UI testing without changing personal job ages or processing private audio.

This pass does not change model quality, establish hardware acceptance, or free disk space. Permanent reclamation, recovery expiry and larger-file handling remain future explicit operations.

## Manual owned-audio review

Content audio has a separate reviewed plan. Creating, cancelling or reserving this plan writes review and journal records. The Application staging service can stage owned audio in its private recovery namespace. The saved scratch policy, scratch review and recovery interfaces remain independent. [Owned-audio review and staging handoff](storage.md#4b-reviewed-owned-audio-handoff)

The owned-audio revalidation driver participates in the scratch gate's existing lock order and also acquires the playback source-use lock before the model and sorted run locks. It completes the streamed verification before starting its own short writer phase. [Locked handoff and staging contract](storage.md#4b2-locked-revalidation-and-journaled-staging)


Schema 0019 records one owned-audio intent per recording. Per-track journal entries preserve the reviewed originals and their private deterministic staging paths. A committed Moving entry remains inspectable after a database or process failure. The staged transfer implementation consumes its in-memory ticket under a checked writer transaction. [Descriptor-relative transfer handoff](storage.md#4b2b2-descriptor-relative-transfer-handoff)


Owned-audio staging uses the same atomic no-overwrite rename primitive as scratch staging. It keeps the reviewed audio's database locators until recovery and settlement. A staged owned-audio payload stays on the same volume. [Owned-audio recovery handoff](storage.md#4b3-owned-audio-recovery-and-settlement)

Owned-audio recovery discovery lists outstanding intents without opening files. Guarded inspection compares both names and reports the current dependencies independently of the historical revision. It may acquire coordination markers, and it leaves the recorded paths and journal intact. [Recovery classification and handoff](storage.md#4b3-owned-audio-recovery-and-settlement)

Explicit owned-audio restoration uses the committed plan ID and reviewed digest. A recovery start fences ordinary staging and holds the live reservation across interruptions. Recovery rechecks both names, syncs verified original-only files, and returns verified staging-only files by a descriptor-relative rename that preserves any occupied original. Conflicts, missing payloads and uncertain identities keep the journal outstanding. The terminal restoration receipt releases the reservation after all originals are verified and the private names are absent. The journal and private directories remain available for review. [Storage handoff](storage.md#4b3c-intentional-locator-settlement-handoff)

Intentional locator settlement requires every track to be durably Staged and freshly verified at its private name. The original names must be absent. Settlement records the exact receipt and clears active locators in one transaction. Staged files remain on disk under the existing journal reservation for a separate restartable release. Shared storage reference reads omit settled locators. [Payload release handoff](storage.md#4b3d-restartable-payload-release-handoff)

Payload release uses an ordered per-track journal after locator settlement. The release intent binds both parent directories before a fresh writer can authorize the exact private name. A later missing name with committed intent is recorded separately from an acknowledged action. Both names must be absent with the same parent identities before completion, and the private parent is synced. The final track outcome and reservation retirement commit together. [Native release handoff](storage.md#4b3d2-native-payload-release-handoff)

The native owned-audio action removes the checked private staging leaf by descriptor-relative unlink. The worker pins the reviewed inode, confirms zero links and absence of both names, and syncs the private directory before acknowledging. The release journal distinguishes an acknowledged unlink from observed absence after an interruption and can retain partial progress. Even verified unlink can leave an open descriptor or another storage allocation outstanding. [Shared lifecycle and limits](storage.md#shared-audio-removal-integration-after-4b3d2)

Recording-level payload release keeps one guarded inspection for the exact settled approval. Each track still commits its own intent and outcome. A stale generation or conflicting name stops the invocation at that track and leaves the committed prefix available for review. A new invocation rechecks the current journal, storage scope and dependencies before resuming. [Storage integration](storage.md#shared-audio-removal-integration-after-4b3d2)

The recording-content inventory is separate from scratch review and staging. It reports database copies and dependencies from a read-only snapshot. Scratch review JSON, native sidecars and payloads remain unresolved until a scoped file inspection can bind them to the recording. [4C handling map](storage.md#4c1-sqlite-inventory-and-handling-map)

Capture-source inventory uses the existing shared capture marker and checks exact native session names through anchored descriptors. It reports recovery inputs, transcript sidecars, saved source fingerprints and alias uncertainty without changing locators, reviewing files for execution, or moving payloads. Run scratch, playback and both cleanup and audio recovery namespaces remain separate inventory work. [4C2a capture evidence](storage.md#4c2a-capture-and-source-evidence)

Processing inventory reads only durable run roots, existing activity markers and recognized processing files. It gives bounded diagnostic counts for request files, decoded audio and checkpoint copies even after transcript replacement or discard. A saved source locator into scratch is a conflict for future review. Scratch staging and journal recovery retain their existing boundaries. [4C2b1 processing evidence](storage.md#4c2b1-processing-and-run-scratch-evidence)

Scoped recovery inventory uses saved run membership to inspect the exact scratch review ordinals and saved audio intents to inspect the original and staged names. Mixed reviews leave other recordings' files alone. Live and terminal journal states are reported separately from current payload presence, and changed or ambiguous evidence remains unresolved. No inspect call stages, restores or releases a file. [4C2b2 recovery evidence](storage.md#4c2b2-read-only-recovery-artifact-evidence)

Exact database review stamps scoped scratch review records, owned-audio journal history and both scopes' protection dependencies. Live journals remain protected, while whole-record planning accounts separately for terminal receipt retirement. Mixed or ambiguous cleanup evidence remains unresolved for exact planning. [4C3a exact review](storage.md#4c3a-exact-database-review-and-freshness)

Exact owned-file review inspects both journal names against the saved physical identity and complete digest while it holds existing ownership guards. It separates live movement and release dependencies from terminal evidence. Historical receipts remain visible when a current name or parent has changed. [4C3b1 exact file evidence](storage.md#4c3b1-exact-capture-and-recovery-file-evidence)

Exact scratch review resolves known original and staged names from the same guarded recording snapshot. A saved claim prevents the work-directory scan from offering that name independently. Mixed, overlapping and unbound claims remain unresolved, and both names stay available as recovery evidence where appropriate. [4C3b2a exact processing and scratch names](storage.md#4c3b2a-exact-processing-and-scratch-names)

Exact alias checks cover direct and physical references into original and private staged names across the selected library. Live and terminal ledger history remains readable as evidence, and a conflicting or incomplete alias result cannot advance into a reviewed plan. [Held alias checks](storage.md#4c3b2b-held-alias-checks)

The combined content planner keeps live journals and mixed scratch evidence protected. Its whole-record manifest can record terminal audio retirement as a separate obligation after exact name checks. Restored scratch claims and their affected names carry scoped ledger bindings into the same review. [Combined guarded review](storage.md#4c3c1-combined-guarded-removal-review)

Durable content removal reviews coexist with owned-audio plans and scratch ledgers. Creating or cancelling a review leaves their evidence unchanged. A later whole-record operation must explicitly retire its saved review payload and resolve any terminal owned-audio and scratch receipts. [Execution and replay fence handoff](storage.md#4c-execution-and-replay-fence-handoff)

A pending content removal authorization reserves the recording against both other content approvals and active owned-audio removal intents. Withdrawal releases that reservation before staging. File and workflow changes still require a separate checked execution boundary. [Checked authorization](storage.md#4c4a-checked-content-removal-authorization)

Prepared recording content execution in schema 0025 protects the reviewed recording against new processing and scoped cleanup ledger writes. It also checks ambiguous legacy scratch claims. The preparation receipt supports reopen and explicit pre-staging abort. Staging requires a separate guarded transition and fresh file and dependency evidence. [Prepared execution](storage.md#4c4b-prepared-execution-and-recording-write-exclusion)
