# Recording folder

**Show in Finder** and **Copy Path** will point an agent or a person at one recording's folder. So far there is a read-only resolver (issue 10a), removal coverage for a transcript snapshot (10c) and the file adapter that publishes one (10d1). No use case renders a transcript into it yet, and nothing in the app or CLI uses the resolver or the adapter.

## Resolver

`application::recording_folder::RecordingFolderService` reads the saved recording, its capture anchor and the removal fence, then asks `infrastructure::native::LocalRecordingFolders` to check the files. `resolve` reads the database again afterwards. `revalidate` also requires the same directory, by path, device and inode. Call it just before acting. Finder and other programs open by path, so a replacement after that check can't be ruled out.

An answer is always `<selected library>/captures/<session id>`. The library root is never returned. The folder must:

- belong to a native capture whose source key, recording ID and saved session and folder agree
- be a real directory, under a real `captures` directory, owned by the current user on the library's volume
- have a `session.json` or `manifest.json` naming that session
- hold at least one of the recording's saved sources, with every saved locator naming a recognized file directly inside it

Sidecars and sources must be regular files with one link. The answer lists readable, missing and intentionally removed sources, and whether unrecognized names are present.

## Finder metadata

Capture inventory, exact removal review and the resolver share one inventory of unknown names. It ignores an entry named exactly `.DS_Store` only while it is a regular file, on the folder's volume, owned by the current user, with one link. It is examined by name without following links and is never opened, claimed, moved or deleted, so it outlives transcript and recording deletion.

Anything else still blocks removal: other names, including case variants and `._.DS_Store`, a symbolic or hard link, a directory or special file under that name, and a listing cut off at its limit. A link gained or swapped after review stops confirmation. So does a `.DS_Store` that first appears after review, because the folder changed; review again. Finder rewriting its existing file does not.

| Refusal | Cases |
|---|---|
| Not found | The recording was deleted or the selection is stale |
| Removal in progress | A prepared removal holds the recording |
| Imported | MacParakeet records and folders, imported audio files |
| Not a capture | YouTube media and anything else without a native capture identity |
| Outside the library | A capture folder imported from elsewhere, a relinked or mixed source, another capture's file, an unexpected name, or a library that was moved since capture |
| Identity conflict, unidentified | Saved or sidecar identities disagree, or neither sidecar is readable |
| Folder missing, unsafe folder, unsafe file | Absent, linked, hard-linked, special or foreign-owned entries |
| Audio removed, audio missing | No saved source is left to read |
| Changed | The saved locators or the directory changed during the check |

The resolver takes no capture or recording lock, because acquiring one can create a marker file.

## Transcript snapshot ownership

`application::transcript_snapshot` is the one contract for removal and for the future writer. Two names directly inside a capture folder are reserved: `current-transcript.jsonl` and `current-transcript.jsonl.tmp`. A name alone owns nothing. Line 1 must be, byte for byte:

```json
{"type":"jesinia.transcript_snapshot","version":1,"session_id":"<session>","recording_id":"<recording>"}
```

The folder must already be the recording's capture folder by its saved identity, and the file must be a regular file with one link, owned by the current user, on the library's volume, opened without following links. File permissions are not part of the check. The session sidecars are not needed, because transcript deletion erases them.

| What holds a reserved name | Capture inventory, review and resolver | Deleting the transcript or recording |
|---|---|---|
| Either name with the exact header, whatever follows | Recognized; review lists it as a transcript copy | Erases it and keeps audio when deleting only the transcript |
| Temporary name, empty or ending partway through the header | Recognized, not listed | Leaves it |
| Anything else: other text, another recording, a newer version, zeros, a link, a directory, an empty or partial published file | Unknown name | Refused |

Review binds the file it listed by identity, size, times and digest. A snapshot that appears, changes, is replaced or disappears after review stops confirmation; review again. A retry of an interrupted deletion accepts a listed file already gone and refuses a different file at that name. A review saved before this coverage stays current while neither name exists. Automatic transcript expiry uses the same review and erasure. Audio expiry leaves the snapshot.

The header is not a signature. Someone who knows both IDs can write it, and Jesinia would then remove that file from its own capture folder along with the transcript or recording. Lines added to an owned snapshot by a person or agent are removed with it.

An interrupted writer can leave the short temporary file behind, including after the recording is deleted. It holds no transcript content. A header damaged by a crash, such as zeros, blocks deletion until someone removes the file by hand.

## Publishing

`application::transcript_snapshot::TranscriptSnapshotFiles` is implemented by `infrastructure::native::LocalTranscriptSnapshots`. It takes the session and the folder identity an earlier resolve returned, never a path, and writes in two steps so the caller can check in between that its rendering is still current.

`stage` opens the capture folder without following links, requires the same directory, and takes a non-blocking lock on it. The lock creates no file; a second writer is told the folder is busy. It refuses a published name that isn't absent or owned. It creates the temporary file with mode 0600, writes and syncs the header and the folder, then writes and syncs the body. A temporary file left by an interrupted write is replaced only if its complete header proves ownership. An empty file or a partial header is left in place and blocks another write. The inventory also refuses aliases, unknown entries and truncated listings.

`publish` checks the folder, the temporary file and the published name again. With no earlier snapshot it renames without replacing. With one, it swaps the two names, confirms that the file swapped out is the one it saw, swaps back if not, and then removes the old copy. Dropping a staged write removes its temporary file while that file is still the writer's own.

A change between a check and the unlink that follows it can't be ruled out. The caller must exclude content removal and retain that guard even if the UI stops waiting, since filesystem calls may continue on a blocking thread.

## Lifecycle constraints

- **Unrecognized names block deletion.** Any unknown entry in a capture folder, apart from the Finder file and owned snapshot above, makes exact review incomplete, so **Delete recording** and transcript deletion are refused.
- **Transcript deletion removes the sidecars.** It erases `session.json` and the other capture sidecars while keeping the audio. The resolver then answers **unidentified** for that recording. It stays refused; 10e must show a reason that says the transcript was deleted, not a generic identity failure.
- **No current transcript is on disk.** Corrections, speaker names, titles and notes live in SQLite. Capture sidecars describe the capture and are not updated.
- **`transcript.json` is taken.** Folder import reads it as source transcript, and capture inventory and removal treat it as capture evidence. A snapshot needs another name, and existing sidecars must never be overwritten.
- **Removal leaves folders behind.** Removing audio moves sources into `.owned-audio-recovery` and keeps the sidecars; restoring moves them back. Deleting a recording can leave an empty capture directory. External copies, exports and backups are outside removal.
- **Sidecars are private.** `session.json` holds the requested title and microphone identifier. A copied path contains the account name. A transcript file adds readable speech and speaker names, which backup or sync tools can copy.
- **Paths are absolute.** Saved locators name the library where capture happened.

## Recommended next slices

1. **Writer use case (10d2).** Only on an explicit **Show in Finder** or **Copy Path**. Hold shared recording work from before `stage` until after `publish` and check the removal fence, including an interrupted deletion: a snapshot first written after a review is not in that review and would survive its retry. Resolve the folder and revalidate it. After line 1 write a generated-file notice, the title and recording time, the generation time, selection and correction provenance and the existing JSONL export of Current; no Preview, vectors, secrets or source paths. Without Current text, report it explicitly and ensure an older snapshot cannot be presented as current. Reread the revisions between `stage` and `publish`.
2. **Actions and wording (10e).** Say the file is a snapshot from when the button was pressed. Later edits don't update it until it is pressed again. Replace standalone **Copy transcript** only when both actions work, and keep **Export**. For recordings without a folder, show the reason and leave **Export** as the way out.

A snapshot needs no import or recovery change because it uses new names: folder import reads only the manifest, report and `transcript.json`. That expectation should be tested with the writer.
