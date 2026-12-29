# Public speaker recognition results

ReDimNet2-B2 is the strongest voice matching candidate from this experiment. Automatic turn selection is the immediate quality problem. With labeled audio the current WeSpeaker model recovered 20 of 23 owner turns, while ReDimNet2 recovered 22. When the app chose the audio, it surfaced one reviewable turn across three held out meeting windows. The public evidence supports improving candidate coverage and retaining ReDimNet2 as a local challenger. Everyday automatic naming still needs evidence from the intended microphone and fresh recordings.

## Frozen holdout

The AMI ES2002 scenario supplied two enrollment sessions, a development session, and a held out session. The same four actors took part on a single day. We froze the manifest, identity rules and diarization selection before ES2002d inference. The table rotates the owner role and uses the simulated microphone route. Its 92 decisions share 23 solo source intervals. The 69 nonowner trials are related comparisons involving four voices. [AMI headset mapping](https://groups.inf.ed.ac.uk/ami/corpus/signals.shtml)

| Embedding model | Owner recovered | False owner assignments | Median warm extraction per clip |
| --- | ---: | ---: | ---: |
| WeSpeaker Core ML | 20/23 | 1/69 | 59 ms |
| WeSpeaker CPU | 20/23 | 1/69 | 1,743 ms |
| CAM++-LM CPU | 8/23 | 0/69 | 95 ms |
| ReDimNet2-B2 CPU | 22/23 | 0/69 | 180 ms |

The historical `0.90 / 0.05 / 2` policy left all 23 genuine owner clips Unknown on this microphone trial. The separate disposable CLI smoke reloaded a WeSpeaker suggestion with two annotation verified references and a similarity of 0.649. The result was Unknown and the library still contained exactly two references.

The microphone preference changed one WeSpeaker decision in the group with multiple eligible profiles. It recovered a genuine owner clip that would otherwise stay Unknown. It introduced zero additional false owner assignments in the four model comparisons. The original WeSpeaker false owner assignment remained. ReDimNet2 saw 22 eligible preference cases and made the same decisions with or without the adjustment. This experiment gives little reason to prioritize the preference.

## Where the results held up

| Test | WeSpeaker Core ML | CAM++-LM | ReDimNet2-B2 |
| --- | --- | --- | --- |
| ES2002d labeled file turns, several known profiles | 20/23 correct, 1 wrong | 8/23 correct | 23/23 correct |
| ES2002d labeled simulated system turns, several known profiles | 60/69 correct | 24/69 correct | 68/69 correct |
| ES2003d independent actor group, mixed headset file | 12/24 correct, 2 wrong | 8/24 correct | 23/24 correct |
| LibriSpeech with the AMI settings | 6/6 known correct, 6/6 unfamiliar rejected | 4/6 known correct, 4/6 unfamiliar rejected | 6/6 known correct, 6/6 unfamiliar rejected |
| Recurring podcast guest across episodes | 2/2 known correct, 5/5 unfamiliar rejected | 2/2 known correct, 5/5 unfamiliar rejected | 2/2 known correct, 5/5 unfamiliar rejected |
| App selected file turn | 1/1 correct | Left Unknown | 1/1 correct |

ES2003 used an independent scenario group, with separate reference sessions and no change to thresholds. Its transfer check covers mixed headset files. The podcast check used short publisher speech excerpts aligned to the transcript speaker turns with local Whisper. The model training overlap for those public voices is unknown. Gain reduction of 24 dB, a 120 ms echo and a band limited channel simulation gave the same decisions as the corresponding clean clips on a small paired set. That set used four source intervals. The file coverage breakdown in ES2002d included 12 short turns and six overlap windows excluded before embedding.

Diarization used zero forgiveness collar and included overlap. On development, speakrs had the lowest weighted AMI error at 12.74%. Nemotron fast and offline had 26.29% and 26.28% on those windows and led on the three VoxConverse development clips. The frozen speakrs selection gave **24.00% diarization error** on three ES2002d windows and **11.12%** on three historical VoxConverse test clips. The estimated speaker count disagreed with the AMI reference in all three windows. The app candidate selector yielded no clip in two windows and one clean clip in the third. Improve selection on public development windows and check coverage again on fresh windows before spending a personal session on calibration.

## Walkthrough and human checkpoint

These three public clips take **9.779 seconds** to play. From the warm extraction run, their combined embedding times were **169 ms** for WeSpeaker Core ML and **313 ms** for ReDimNet2-B2. Allow about **20 seconds** to listen and check the labels below.

1. Both models recognized the designated owner in a 3.030 second clip. [Correct owner](../.local/speaker-evaluation/ami-es2002-v1/clips/ES2002d-7846400-7894880-microphone-FEE005.wav)
2. Both models left a different voice Unknown in a 3.079 second clip routed to the simulated owner microphone. [Correct Unknown](../.local/speaker-evaluation/ami-es2002-v1/clips/ES2002d-2913456-2962720-microphone_other-FEE005.wav)
3. WeSpeaker named the owner on a 3.670 second clip of a different voice. ReDimNet2 left it Unknown. [False owner example](../.local/speaker-evaluation/ami-es2002-v1/clips/ES2002d-1952320-2011040-microphone_other-FEE005.wav)

Personal input can wait until the app reliably surfaces clean turns for review. At that point the first personal session needs the owner and intended microphone confirmed, two clean enrollment clips from separate captures, and a separate small batch for validation. The public run cannot establish accuracy for the user's voice or equipment.

## Reproduction and retained evidence

The linked Luna chat supplied the initial interval checks. The lead completed acquisition, deterministic fixture generation and all model runs. Two fresh fixture preparation runs produced an identical manifest and verified 787 audio hashes. WeSpeaker Core ML failed to load in the restricted shell and completed under normal macOS access in the disposable library. The results include the historical failures and the successful retry. No production model selection, threshold or library record was changed.

Use the fixture preparer with the verified AMI source directory and the official manual archive. Build the native adapter with `scripts/cargo build -p parakeet-infrastructure --example speaker_evaluation`. The `speaker_evaluation.py` stages extract development embeddings, freeze settings using a completed development diarization report, and extract and score held out embeddings. `ami_speaker_turns.py` prepares the fixed turn windows, and `public_speaker_controls.py` prepares the secondary comparisons. The frozen controls inherit the AMI settings. The run receipts are under `.local/speaker-evaluation/`, including source hashes, raw decisions, model setup, runtime timings, logs and the public walkthrough. [Numeric results and hashes](../benchmarks/results/2026-12-28-speaker-evaluation.json)

About 0.39 GB of free space was recovered during cleanup. The public evaluation directory retained about 3.3 GiB of source evidence, fixtures, verified models, the local Python environment and run receipts. This includes the selected primary and independent AMI sources so a future pass can reuse them.

## Follow up across general meetings

We replayed six new 75 second windows across two AMI scenario groups and three VoxConverse recordings as a separate conversation format regression. The six AMI windows exclude the previously scored source time ranges. The production CLI returned the same candidates as the baseline replay on all nine windows.

| Selector | AMI windows with a clean candidate | Clean AMI candidates | Ambiguous AMI candidates | Audio to review |
| --- | ---: | ---: | ---: | ---: |
| Current | 5/6 | 8 | 0 | 87.5 seconds |
| Trim around overlap | 5/6 | 8 | 2 | 83.9 seconds |
| Combine several excerpts | 5/6 | 9 | 4 | 128.7 seconds |

The multiple excerpt rule found one additional clean candidate in the three VoxConverse clips. On AMI it added four ambiguous candidates, and either model sometimes gave those clips a name. ReDimNet2 gave names to three of the four using two or three references. Requiring a Nemotron turn to corroborate at least 85% of an additional trimmed candidate recovered zero extra candidates in this exploratory check. Keep the current selection rule for suggestions, and surface clearly labeled short excerpts for review only after a separate usability check.

### Familiar people in later meetings

The replay enrolled three profiles per scenario group from earlier meetings and held one participant per group out of the gallery. It used the same later app selected clips at each reference count. Fresh AMI windows with the current selector yielded five clear clips of enrolled people and three clear clips of unfamiliar people. Zero references left all eight Unknown.

| Model and evidence | Known correct | Unfamiliar clips incorrectly named |
| --- | ---: | ---: |
| WeSpeaker, one or two earlier meetings | 1/5 | 1/3 |
| WeSpeaker, three earlier meetings | 1/5 | 0/3 |
| ReDimNet2, one, two, or three earlier meetings | 5/5 | 0/3 |

With three references WeSpeaker also abstained on the known clip it previously named incorrectly. Extra examples helped it avoid mistakes in this sample. ReDimNet2 already had enough evidence at the first reference count, so this sample cannot establish a further gain. The AMI sessions within each scenario group were recorded on one day. The prior podcast check provides a separate cross episode result.

A disposable CLI replay exercised the existing profile and reference commands on three public meetings. A new profile began with zero examples. An enrollment attempt without confirmation left the count at zero. With a diagnostic policy isolating the two reference gate, the later meeting went from Unknown with one reference to a suggestion with two. Removing the second reference returned it to Unknown and preserved readback of the earlier suggestion.

### Microphone background speech

The test reused a fixed owner verification policy on eight owner clips and eight paired background clips routed through simulated microphone audio. ReDimNet2 suggested the owner on **5/8** quiet owner clips, **6/8** with the other voice 12 dB quieter and **4/8** with both voices at equal level. Both models left all eight background only trials Unknown. An owner score alone would therefore discard genuine speech if used to suppress the microphone transcript. This experiment verified voice matching on a constructed source, with transcript suppression and physical capture still to evaluate.

The public walkthrough now includes a 4.012 second [known teammate](../.local/speaker-evaluation/meeting-candidates-v1/recognition/clips/ES2002d-0900-current-0.wav), a 3.692 second [unfamiliar voice left Unknown](../.local/speaker-evaluation/meeting-candidates-v1/recognition/clips/ES2002d-1080-current-0.wav), and a 7.424 second [multi excerpt candidate the model named despite ambiguous annotation coverage](../.local/speaker-evaluation/meeting-candidates-v1/recognition/clips/ES2002d-1080-several_excerpts-0.wav). Total listening time is 15.128 seconds.

[Follow up numeric results](../benchmarks/results/2026-12-28-meeting-candidates.json)

## Desktop teaching replay

In a disposable library, Whisper transcribed excerpts from two public meetings. Assigning a turn made **Teach this voice…** available immediately in the editor. Canceling saved no example. The desktop played the preview and saved two confirmed WeSpeaker Core ML examples, one from each meeting. The saved source intervals were 4.560 and 4.000 seconds, for 8.560 seconds of enrollment audio. The Speakers view showed both examples and the CLI read back both ranges.

On a third meeting from the same AMI scenario, the current model scored the familiar speaker at 0.777 and an unfamiliar speaker at 0.558. Under the 0.90 diagnostic score floor both stayed Unknown. The frozen experimental file floor of 0.425 named both, and both scores also passed the frozen 0.475 floor for one eligible profile. An independent ReDimNet2-B2 replay embedded the same exact intervals and scored the familiar clip at 0.663 and the unfamiliar clip at 0.049. Its frozen single-profile file floor of 0.525 gave the expected decisions on these two clips. The app used WeSpeaker throughout the desktop test. ReDimNet2 ran in the local benchmark and remains a candidate for integration. The two clips are a replay of previously examined public recordings and the scores do not establish a personal policy.

The first personal review can measure teaching effort and recognition suggestions in ordinary meetings. Confirm the intended microphone and choose two meetings with a recurring teammate. Use independent confirmed reference turns with matching capture domains, and reserve a later meeting for validation before any personal result could support automatic attribution. Include quiet owner speech, unfamiliar speech and overlap in the validation. The public walkthrough gives a 15.128-second example of the listening workload. [Desktop replay receipt](../.local/speaker-evaluation/teach-desktop-v1/desktop-teaching-receipt.json)

## Opt-in ReDimNet2 runtime

The pinned ONNX export matched the upstream PyTorch embeddings with cosine agreement above 0.9999 at test durations of 3, 6, 12, 20 and 30 seconds. Through the built CLI, the public pilot installed and verified the bundle, selected it explicitly, rebuilt existing verified clips to 192 dimensions, and retained both original WeSpeaker vectors. One recorded meeting produced Unknown. Two other recordings supported a correct suggestion on familiar speech and Unknown on the unfamiliar clip. A comparison against an enrollment recording excluded evidence from that recording. A 75-second public meeting analysis ran transcription, diarization and the pinned embedding model, then saved one matching candidate and suggested the correct public fixture identity.

The same application commands also replayed confirmed personal excerpts in temporary storage with microphone and system routes preserved. They suggested the owner and the recurring teammate on separate held-out clips and left the quiet microphone bleed and two other system voices Unknown. In a constructed overlap using the captured bleed and confirmed owner speech, the aligned system correlation stayed high when owner speech was 12 or 18 dB quieter in the analysis band. Cross-source matching can therefore detect a duplicate and still miss simultaneous owner speech. This small retrospective replay supports an opt-in recognition pilot. Automatic naming, audio suppression, and the intended physical AirPods capture path still require their own verification.
