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
silence and noise are not examined by selection alone (see 21b1). Several detected voices and turns
without times are reported when present. Speech that was neither transcribed nor
detected cannot be excluded.

## Acoustic screening (21b1)

`VoiceScreeningService::screen` takes the same request, measures every turn that
21a allows and chooses again from those whose audio passes, so a rejected turn's
place goes to another across time. Screening only removes turns. It reads; it
plays, enrolls and writes nothing.

`ClipScreener` is the application capability. `LocalClipScreener` decodes each
exact source-local interval with the decoder audition uses (mono 16 kHz),
forward once from the first clip to the last, keeping one level per 20 ms. Clips
more than two hours apart are read in a later pass that seeks forward. At most
600 turns are measured per request, spread over all of them; the rest are
reported as not screened.

Review heuristics, not measures of speech quality or recognizability. Levels are
RMS relative to full scale with any constant offset removed:

| Rejection | Rule |
|---|---|
| Unreadable | The source cannot be decoded. |
| Invalid | A decoded sample is not a number. |
| Truncated | The source ends more than 100 ms before the clip. |
| Silent | Every window is below about -60 dBFS (0.001). |
| Too quiet | No window reaches about -44 dBFS (0.006). |
| Mostly quiet | Audible windows total under 1.5 s or 30% of the clip. |

The downmix of a stereo source with equal channels reads about 3 dB louder.

The request holds shared recording ownership until decoding ends, even if the
caller goes away. The source must match the retained size, time and hash before
decoding, and its identity (size, time, SHA-256) must be unchanged afterwards. If
it or the records changed, the request fails. The result keeps that identity and
the selection revision for 21b2 and 21c to compare again.

## Audition (21b2)

`VoiceAuditionService` plays one sample the user picked from a screened review.
The turn must be one of that review's samples; nothing else is substituted.
Only screening can make a screened review and it can't be changed afterwards, so
selection from records alone, which hasn't listened to anything, can't be passed
off as screened.

Before playing, under a shared recording lease, it selects again and requires
the same review revision, the same exact source-local bounds and reviewed
evidence, and the same measured file identity (path, size, modification time and
SHA-256). The revision covers the transcript, tracks, speaker runs, corrections
and this recording's saved voice examples, so a new overlapping example or
competing voice needs a fresh screening. Only the sample's interval is decoded.
The lease lasts through playback, and dropping the request stops it.

Everything is checked again after playback. Failed, cancelled or stale playback
returns nothing. A finished audition records what played, but it confirms
nothing and saves nothing.

Each audition selects the whole recording again and hashes the whole source
twice.

## Confirmed teaching (21c1)

`SpeakerService::teach_audition` takes one finished audition and an explicit
confirmation, and teaches that sample to the person it was screened for. No
other input names the person, turn or interval. The audition can't be copied, so
it is used up by the attempt, refused or not; listening again makes another.
An audition can't be turned into ordinary teaching input.

It uses the existing enrollment path and writer. Before extraction, after it,
and inside the SQLite writer that saves, the records must still give the same
review revision and still allow the turn: the saved person, the Current
transcript, the label batch and assignment, speaker detection, competing speech
and existing examples. The source must still be the measured file, byte for
byte. Any difference, including an example saved in the meantime by another
request, saves nothing and reports a conflict. It never returns an existing
example as if it were new. The two checks outside the save also briefly take the
writer, so they read one consistent state.

So one saved example ends the other auditions of that recording: screen again
before teaching the next sample. Removing the example with the existing removal
operation restores the earlier records, and a new listen can teach the turn. An
audition that was never used and was made before that example was saved matches
those records again too; it still needs its own explicit confirmation.

Ordinary manual teaching is unchanged. It still accepts a turn the user picks in
the transcript, without screening or the overlap rules above.

## Desktop review (21c2)

In Audio & sources, each saved person label under Saved source labels offers
Review voice samples. The person is the one that label names. The panel lists
the screened clips with their recording times and words, with Play clip, Skip
and a save button that states the person is speaking alone. Save stays disabled
until that clip has played to the end, and saves only that clip.

The panel shows only the name read with the screened samples, and that name is
part of the review revision: after a rename, the earlier screening, audition and
save are refused, including at the writer. Save applies only to the label, turn
and revision its button was drawn with.

At most one audition is held. Another playback, a stopped or failed clip, a
skip, a save, leaving the tab, area, source or recording, closing the panel,
changed records, and added or removed examples all drop it, and a result that
arrives afterwards is ignored. Examples are removed with the existing People
controls; an open panel then screens again and needs a new listen.

Only the spread of samples screening chose is offered; skipping one does not
bring in a replacement. There is no group enrollment and nothing saves on its
own.

Desktop checks use a synthetic label, player, level screener and embedding
model. Nothing was played, and the panel has not been reviewed by a person on
screen.

## Verification

Synthetic records only. Domain tests cover spread over uneven clusters,
overlapping and duplicate clips and each skip reason. Application tests cover
source offsets, a short interruption, competing speech, changed labels, missing
or partial detection, existing examples, revision changes and refused requests.
A SQLite test checks that selection writes nothing and leaves automatic
candidates the same. No audio, recording or running app was checked, and the
thresholds have not been measured on real speech.

Screening was checked with generated tones and silence at 8, 16, 44.1 (stereo)
and 48 kHz: offsets, a brief burst (domain rules), quiet and normal levels, a
short file, undecodable bytes, a source that changes or disappears, and
ownership held after cancellation. The thresholds have not been tried on real
speech, room noise or any capture device, and no memory or time measurement was
taken on a long recording.

Audition was checked with a playback spy over generated audio and a real store,
ownership and file hashing: a source offset from the meeting clock, other turns
and another person, a silent turn that records alone would offer, failed and cancelled playback, a file
changed during and after playback, a new voice example and a changed assignment.
Compile-fail examples cover building or changing a screened
review. Nothing was played aloud.

Confirmed teaching was checked with a synthetic embedding model, a real store
and file hashing: refused confirmation, changes before and during extraction, an
example saved after the last check outside the writer, two auditions racing to
save, two saves released together at the writer, a label, timing, speaker run or
Current change made after the last earlier check, and removal followed by
teaching again. No real model or speech was used.
