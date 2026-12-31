# Voice review from labeled turns (issue 21)

The goal is to review a few clean clips of a person from turns already labeled,
listen to each, verify it explicitly, and be able to remove it. Nothing is ever
enrolled automatically.

## Sample selection (21a)

`VoiceSampleService::select` takes an explicit person, recording, original
source and saved source-label batch, and only reads. It is separate from the
automatic enrollment candidates and recognition policy, which are unchanged.
There is no screen yet.

A turn is offered only when all of these hold:

- It is in the Current transcript, the batch's label still survives on it and it
  still names that person. Group labels, Unknown and predictions never qualify.
- Its times agree with the source timeline and it lasts 3–30 seconds. Samples are
  whole turns, so each can go through the existing guarded teaching; longer turns
  are skipped, not cut.
- Completed, readable speaker detection covers the whole source, and exactly one
  voice covers at least 80% of the turn with no other voice anywhere in it.
- No other transcribed turn, and no voice detected on another original source,
  overlaps it.
- No saved voice example, of anyone, already uses any of that audio.

From those, at most five are chosen: the earliest, then repeatedly the one
furthest from those already chosen (longer, then earlier, on a tie). Chosen
clips are at least 30 seconds apart. Every other turn of the batch is returned
with its reason.

Each sample carries the `ReviewedVoiceClip` that guarded teaching rechecks, and
the label correction ID. The result also has a revision over the records read.

Limits reported with every result: one recording is one session, room and
microphone position; a single voice is a detection model's prediction; loudness,
silence and noise are not examined (21b). Several detected voices and turns
without times are reported when present. Speech that was neither transcribed nor
detected cannot be excluded.

Later: 21b screens for quiet or silent audio and auditions the exact clip; 21c
adds explicit verification and removal.

## Verification

Synthetic records only. Domain tests cover spread over uneven clusters,
overlapping and duplicate clips and each skip reason. Application tests cover
source offsets, a short interruption, competing speech, changed labels, missing
or partial detection, existing examples, revision changes and refused requests.
A SQLite test checks that selection writes nothing and leaves automatic
candidates the same. No audio, recording or running app was checked, and the
thresholds have not been measured on real speech.
