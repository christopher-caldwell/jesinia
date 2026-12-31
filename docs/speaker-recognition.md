# Speaker learning and corrections

A detected cluster is anonymous and run-local. Microphone and system are acoustic sources, not identities. The reader uses same-track interval coverage and leaves turn-spanning/overlapping segments ambiguous; it does not invent word-level attribution. Possible cross-source lexical duplicates are flagged, not deleted.

Profiles have stable UUIDs and user-controlled names. Enrollment requires explicit confirmation of a clean 3–30 second source interval. Only confirmed examples are eligible for matching; no suggestion, acceptance, rejection, or clustering edit enrolls a new example. Removing a profile removes its stored voice examples and clears foreign-key identity references while preserving evidence/history.

In the transcript editor, assign the turn to a person and choose **Teach this voice…**. Play the original source clip and save it if that person is speaking alone. The action is available for a 3–30 second source interval with reliable timing and no detected multiple voices. Before embedding the clip, the application checks that the turn is still in the current transcript and its saved assignment and source range still match the preview. Removing a voice example is a separate action in Speakers.

Embeddings record exact weights revision, runtime/backend, preprocessing version and capture domain. Matching compares examples in the same vector space and capture domain. WeSpeaker averages compatible similarities per profile. Repeated enrollment of an identical interval and model is idempotent. Matching counts overlapping references on the same source once. The explicit policy requires a minimum score, separation from the next identity, and verified evidence. Otherwise the result is Unknown. CLI and desktop summaries expose dimensions and provenance without embedding vectors.

## Suggestion strictness

Meeting suggestions stay off until **Turn on suggestions** is pressed. The setup form starts on **Cautious**. Each named choice is minimum similarity / separation / lone-candidate floor, with two verified recordings per person.

| Voice model | Cautious | Balanced | More suggestions |
| --- | --- | --- | --- |
| WeSpeaker (both speakrs builds) | 0.65 / 0.10 / 0.70 | 0.575 / 0.075 / 0.625 | not offered |
| ReDimNet2 B2 | 0.60 / 0.10 / 0.65 | 0.55 / 0.05 / 0.60 | 0.525 / 0.05 / 0.55 |

These are cautious engineering choices, not calibrated values or probabilities. Their basis is the [public evaluation](speaker-recognition-evaluation-results.md):

- WeSpeaker values are above the floors frozen on its development session (0.4 to 0.475). ReDimNet2 values start from its frozen floors: **More suggestions** uses the 0.525 file floor, Balanced the 0.55 microphone floor with 0.05 separation.
- At those frozen floors WeSpeaker made wrong assignments on held-out audio. In the desktop replay it scored a familiar speaker 0.777 and an unfamiliar one 0.558. Every offered WeSpeaker choice leaves the second Unknown, alone or ahead of weaker competitors. WeSpeaker has no **More suggestions**, because a minimum above 0.558 leaves no useful step below Balanced. This rejects one recorded score; it does not show that other strangers score lower. Custom values can be set lower.
- ReDimNet2 scored the same intervals 0.663 and 0.049.
- Results keep no scores for the wrong assignments, so it is not shown that any choice would have prevented them.
- Separation of 0.10 and the steps between choices are judgment, not measurement. How many genuine voices each choice leaves Unknown on real meetings has not been measured.

**Custom** takes explicit values. Typed and saved values belong to the model and revision they were entered for, and return when that one is selected again.

## Comparison for review

`SpeakerService::compare_for_review` compares one candidate interval, with its embedding, against verified clips. It reads only: it saves no receipt, teaches nothing and changes no transcript. No screen or command calls it yet. It does not change automatic recognition or `speakers suggest`.

It uses the Cautious score, separation and lone-candidate guards. WeSpeaker accepts one recording, so the first meeting can use clips verified elsewhere in that meeting. ReDimNet2 keeps two recordings besides the one being reviewed. Several clips from one recording count once.

Within the recording being reviewed, a clip is left out if it overlaps the speech in time, or sits on another source that can't be placed on the meeting clock. A vector identical to the candidate's is treated as the same audio. The same speech verified as two people counts for neither. One person's clips that overlap in time count once, keeping the longest and then the lowest ID. Different sources are compared only within the reviewed recording, where their meeting positions are known. A re-imported recording whose vectors differ is not recognized as a repeat. The caller must ensure the candidate holds one voice; this comparison does not detect overlap inside it.

## Comparing one recording again

`RematchService::rematch` compares the Current transcript of one recording against verified clips with the rules above and the selected voice model. It does not transcribe, change automatic recognition or save anything. In the desktop app, Library > Speaker review > Re-identify speakers runs it, saves the completed pass as a snapshot and shows the latest and previous counts. No command calls it yet. It returns one row for each segment, either a comparison or the reason it was skipped, with counts.

A segment is compared only when its source time matches its meeting time and lasts 3–30 seconds, full-source speaker detection hears one voice over at least 80% of it, and no other transcribed segment or other source's detected voice shares its time. Segments with a chosen person, Unknown or group are skipped, as are speech overlapping such a choice on a replaced segment, rejected suggestions and speech already verified. A removed or changed audio file is skipped. So is speech that can't be shown to be alone because another source's speaker detection is damaged or can't be placed in time. Each segment is embedded on its own; a name never carries over to the rest of a detected cluster.

Every embedding, from the first, must carry the vector space and revision that the selected runtime model reports for its verified catalog revision. Anything else fails the pass, and a model without a known identity is refused.

Each comparison carries an evidence ID that stays the same for the same audio interval and voice model, plus a fingerprint of that model's verified clips. Cancelling returns no rows. If the transcript, corrections, speaker detection, verified clips or model change during the pass, it fails and must be run again. A single clip that can't be embedded is skipped; if none can be, the pass fails.

`RematchHistoryService::save` keeps a completed pass. In one SQLite write transaction it checks that the transcript, decisions, speaker detection, suggestions and verified clips still match what the pass read, and that no other pass was saved since it began. It also checks the voice model and audio files first. A refused save leaves earlier results as they were. Saving the same pass again returns the stored copy; each new run is kept. A save changes no transcript, decision, suggestion or verified clip.

A saved pass holds one outcome for each segment: confirmed, suggested, unresolved or skipped, with evidence and scores but no voice vectors or transcript text. Counts are by segment and person. A suggestion is new when the previous saved pass did not suggest that person for that segment, so reprocessed segments count as new. `load` returns the latest and previous passes. Removing a person clears their name from saved passes. Deleting a transcript or recording removes its history.

`RematchReviewService::candidates` lists the latest saved pass's suggestions that still stand: the turn is current and undecided, the same rules would compare the same audio with the same speaker detection, the file is unchanged, and the person still has a verified clip for that model and source. Each carries the turn's exact source interval for listening; teaching still needs its own reviewed clip. Rejecting one saves the ordinary speaker correction, so the turn reads as Unknown, later passes skip it and nothing is taught. It does not record which name was rejected. `undo_rejection` takes it back only while it is the turn's newest edit; the turn can then be suggested again. `RematchConfirmService::confirm` records an explicit answer for one candidate: the suggested person or a different one. The suggestion is checked and the turn named in one write transaction, then teaching follows the single-turn rules in [teaching integrity](teaching-integrity.md), including its skips and retry. The name stays saved when teaching does not happen. In the desktop app, Library > Speaker review lists the candidates that still stand and offers Reject and Undo rejection. No screen or command calls confirmation yet.

Short turns are not yet joined. Speech leaking from a source that has no timing or speaker detection can't be noticed.

## ReDimNet2 pilot

In **Settings → Models → Voice matching**, download ReDimNet2 B2, expand its card and choose **Use for voice matching**. In **Speakers**, use **Use with ReDimNet2** beside a previously verified example to extract a new embedding from its exact source clip. Both vectors remain available for their respective models. Teaching a new example from the transcript uses the selected model. The same actions are available through `models install redimnet2-b2`, `models select-embedding redimnet2-b2`, and `speakers rebuild-example EXAMPLE_ID`.

ReDimNet2 compares each profile using its strongest compatible clip. It requires at least two compatible recordings besides the recording being reviewed, even if the requested count is lower. Several clips from one recording count as one meeting. The comparison receipt records this scoring method. **Load ReDimNet2 pilot settings** fills the per-comparison inputs without saving a policy. It uses a score floor of 0.525 for a selected file or system clip and 0.55 for microphone clips and whole-meeting analysis, with 0.05 separation and two verified recordings. A possible match remains a suggestion for review.

The 16 MB B2 VoxCeleb2-LM ONNX model runs on the local CPU through ONNX Runtime. Its checksum and export revision are pinned in the catalog. Matching continues to use the selected diarization model to locate speech; the embedding download is independently selected. [Upstream ReDimNet2 checkpoint](https://github.com/PalabraAI/redimnet2/tree/v1.0.0) and [pinned ONNX export](https://huggingface.co/ne0xlabs/redimnet2-onnx/tree/c8a3e3ac8e363aaf5e398fbb0fabe0b4973c6509)

A real short-sample test exposed padded-silence contamination in the upstream single-window embedding call. The adapter now masks unused parts of its ten-second window, normalizes each usable window and pools multiple windows rather than silently truncating a long enrollment. The `masked-window-v1` revision prevents mixing earlier vectors with corrected vectors. Samples with less than three decoded seconds, nonfinite vectors, zero norm or insufficient energy are rejected.

The original strict public smoke test remains recorded as a failure: score 0.665 for the same voice versus 0.699 for a different one. Masking changed these to 0.873 versus 0.824, but the unchanged 0.9 policy still rejected both. No threshold was lowered just to pass that regression. A separate LibriSpeech probe selected policy on designated tuning utterances and evaluated disjoint held-out utterances: 5/6 known examples accepted correctly, all 6 unfamiliar examples Unknown, no observed false acceptances. CPU and Core ML matched on that tiny clean read-speech probe. It does not establish meeting-domain calibration or cross-device identity accuracy.

Suggestion receipts persist interval, model/version, policy, scores and resolution history without embedding vectors. Acceptance requires an explicitly selected transcript segment on the same recording/source fully covered by the evidence interval, and atomically appends its correction with the resolution. Broader segments need deliberate listening/manual correction. Rejection never poisons a profile. Undo appends history and detects intervening edits. Independent segment text/identity corrections also compare-and-append revisions to prevent lost CLI/GUI updates.

Cluster split/merge/undo commands produce derived diarization runs linked to earlier evidence; they never rewrite raw model output. Split times are meeting times. Merges are restricted to the same source. Repeated undo restores successive earlier states. Manual segment identities remain separate and reprocessing reports corrections whose original segment IDs no longer map safely.

The desktop supports preparing nonoverlapping candidates, playing source intervals, profile creation/rename/removal, confirmed enrollment, example review/removal, segment corrections and saved identity-comparison review. Comparison requires an explicit similarity, separation and verified-reference count; the fields start blank and do not install an unapproved personal policy. It displays alternative scores as similarities, not probabilities. Predicted and confirmed identities remain visibly distinct.

The shared `review_suggestion` use case supplies current transcript segments fully covered by a comparison's source interval, using the same coverage rule as resolution. The desktop can play that evidence, confirm a proposed identity, replace it with an explicitly selected person, reject the comparison or undo its decision. These actions never enroll a reference. Late results from another recording are ignored. CLI `speakers review-suggestion ID` exposes the same eligible speech and receipt. Anonymous cluster split/merge and undo controls are available in both CLI and GPUI.

A native desktop probe exercised accept → undo → reject → undo → replace → undo against labeled public audio in an isolated library. Corrections/resolutions persisted through the shared service, and the verified example count remained one. The fixture compared an utterance with its own enrollment, so this tests UI/data flow only and makes no recognition accuracy claim. Private receipts remain under `.local/suggestion-ui/`.

The native Speakers screen separates profiles/examples, anonymous clusters and identity comparisons. Cluster controls show the recording/source and selected processing run; they can preview clean nonoverlapping activity, split at an explicit meeting timestamp, merge selected clusters and undo derived edits. These operations never name a person or enroll an example. Native public-audio verification restored the original two-cluster partition after split/merge/two undo steps, retaining ASR and raw diarization evidence.
