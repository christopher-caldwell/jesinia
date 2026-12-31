# Recording folder

**Show in Finder** and **Copy Path** will point an agent or a person at one recording's folder. Only the read-only resolver exists so far (issue 10a). Nothing writes a transcript there, and nothing in the app or CLI uses the resolver yet.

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

## Lifecycle constraints

- **Unrecognized names block deletion.** Any unknown entry in a capture folder, apart from the Finder file above, makes exact review incomplete, so **Delete recording** and transcript deletion are refused. A transcript snapshot must be recognized before it is written.
- **Transcript deletion removes the sidecars.** It erases `session.json` and the other capture sidecars while keeping the audio. The resolver then answers **unidentified** for that recording. Before the actions ship, decide whether such a folder should resolve from its saved identity, or be refused with a clearer reason.
- **No current transcript is on disk.** Corrections, speaker names, titles and notes live in SQLite. Capture sidecars describe the capture and are not updated.
- **`transcript.json` is taken.** Folder import reads it as source transcript, and capture inventory and removal treat it as capture evidence. A snapshot needs another name, and existing sidecars must never be overwritten.
- **Removal leaves folders behind.** Removing audio moves sources into `.owned-audio-recovery` and keeps the sidecars; restoring moves them back. Deleting a recording can leave an empty capture directory. External copies, exports and backups are outside removal.
- **Sidecars are private.** `session.json` holds the requested title and microphone identifier. A copied path contains the account name. A transcript file adds readable speech and speaker names, which backup or sync tools can copy.
- **Paths are absolute.** Saved locators name the library where capture happened.

## Recommended next slices

1. **Removal coverage first, with no writer (10c).** Reserve one snapshot name, such as `current-transcript.jsonl`, and its temporary name, as transcript copies that review lists and that transcript deletion, recording deletion and automatic expiry erase. Test interruption with each present.
2. **Writer (10d).** Only on an explicit **Show in Finder** or **Copy Path**. Hold shared recording work, check the removal fence, render with the existing JSONL export, write a mode 0600 temporary file in the folder, `fsync` and rename over only the reserved name. Refuse a link or any file there that Jesinia didn't write. Put the recording ID, selection and correction revisions and generation time inside, and reread revisions before renaming.
3. **Actions and wording (10e).** Say the file is a snapshot from when the button was pressed. Later edits don't update it until it is pressed again. Replace standalone **Copy transcript** only when both actions work, and keep **Export**. For recordings without a folder, show the reason and leave **Export** as the way out.

A snapshot needs no import or recovery change if it uses a new name: folder import reads only the manifest, report and `transcript.json`. That expectation should be tested with the writer.
