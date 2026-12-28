# Local models and runtime decisions

Weights are deliberately installed from pinned HTTPS model revisions, hashed against the checked-in `crates/infrastructure/src/model-checksums.json`, and used without network inference. The downloaded-file manifests and verification receipts stay under the selected data root. No SDK auto-download feature is enabled.

| Registry ID | Runtime | Pinned weights revision | Installed bytes in this run |
|---|---|---|---:|
| whisper-base.en | whisper-rs 0.16.0 / whisper.cpp Metal | 5359861c739e955e79d9a303bcbc70fb988958b1 | 147,964,211 |
| whisper-small.en | same runtime | same revision | 487,614,201 |
| parakeet-tdt-0.6b-v3 | parakeet-rs 0.5.0 / ONNX Runtime CPU INT8 | 14bad591109f9512ad41f964d38c55b3c5d4a67e | 660,024,212 |
| speakrs-community-1-coreml | speakrs 0.7.0 Core ML | 67f963b6a1d94fcd4678948237b3cc8bd69bf1d8 | 272,600,614 |
| speakrs-community-1-cpu | speakrs 0.7.0 native CPU | same revision | 32,692,756 |
| nemotron3-fast128 | selected FluidAudio source subset / Core ML CPU+GPU | 1b0b133f6f8820292010afd776d8f9fbc9fca17e | 199,096,435 |
| nemotron3-offline | same runtime, offline preset | same revision | approximately 199 MB |

Whisper converts mono 16 kHz PCM in independent 60-second chunks with no context carryover. Segment timings are model estimates, not word alignments. Explicit `--word-timestamps` additionally preserves experimental Whisper token estimates and derived anonymous word evidence; it remains off by default. Invalid timing stays untimed. See [speaker-word evaluation](speaker-word-evaluation.md). There is no overlapping chunk concatenation to deduplicate. Text, source, no-speech evidence, chunk energy, configuration and raw output are retained separately from speaker reconciliation. Unknown source origins or inconsistent capture timelines keep track-local timing in evidence rather than inventing meeting times. English-only model variants are currently offered.

Speakrs provides Community-1-style segmentation, WeSpeaker embeddings and clustering. Both backends produced identical diarization scores on the three development clips; Core ML was substantially faster. Its false speech on the short music-heavy `tucrg` clip made a Rust-only runtime an unsuitable default by itself.

The full FluidAudio package requires a newer Swift toolchain than this machine has. A small Apache-2.0 source subset at commit `1b0ed50d686873128a4129b3510ce3914c849bab` implements Nemotron inference independently of the installed MacParakeet app. It removes downloader APIs and unrelated code, and adapts Float16 conversion to the older SDK. The model algorithm and its 0.5 activity threshold are unchanged. Model installation, preprocessing, leases, persistence and timeline normalization remain in Rust. The helper has a parent-death watchdog. Core ML model requirements make macOS 14 the application baseline.

Nemotron preserves overlapping activity and has a maximum of eight anonymous speaker slots. It does not provide identity embeddings. `speakrs-community-1-coreml` supplies the separate embedding path. The selected Nemotron preset was fixed using development clips before the held-out recordings were run. Precise measured results and their limits are in [verification](verification.md).

Inference is bounded to two hours per operation. Whisper decoding is chunked; Nemotron's Rust adapter streams a bounded interval to its own disk-backed PCM scratch file with a fixed buffer; the Swift helper maps it and streams one-second inputs. The helper/model and speakrs paths still have independent long-file memory costs. Failures preserve source audio and useful scratch/recovery evidence. Model leases reject concurrent installation/removal/inference rather than overcommitting the machine. Whisper and WeSpeaker contexts are now reused within one `LocalSpeech` adapter: at most one ASR context and one embedding context, keyed to verified revision and current nanosecond file fingerprints. Each ASR chunk uses fresh inference state with no context carryover. Idle contexts are released after 60 seconds, except the dictation model, which follows the chosen residency. A meeting that uses a different model holds it outside this cache for one source. Expiry is checked every ten seconds by a blocking cleanup worker. Verification failure, a changed weight fingerprint or switching model forces a reload. Loaded contexts may remain resident briefly after weights are deliberately removed; readiness is rechecked before reuse. Nemotron and whole speakrs diarization pipelines still load per operation; separate CLI/desktop processes do not share in-memory models. GPU/ANE utilization, sustained thermal behavior and the M3 laptop remain unmeasured.

Weight licenses are distinct from runtime source licenses. [Whisper conversions](https://huggingface.co/ggerganov/whisper.cpp) declare MIT. The pinned [Nemotron conversion](https://huggingface.co/FluidInference/nemotron-3-diarization-coreml) card declares OpenMDW-1.1. [Community-1](https://huggingface.co/pyannote/speaker-diarization-community-1) and the [WeSpeaker wrapper/weights](https://huggingface.co/pyannote/wespeaker-voxceleb-resnet34-LM) declare CC BY 4.0; the [speakrs export card](https://huggingface.co/avencera/speakrs-models) carries upstream provenance and access-condition notes. No upstream account agreement was accepted and no weights are redistributed in this repository. See [third-party attribution](../THIRD_PARTY.md).

Expanded fixed-model public measurements and cache-probe limits are in [verification](verification.md) and [the public numeric report](../benchmarks/results/2026-10-27-expanded-public.json). The new read-speech comparison favors small for accuracy at higher measured time/memory; production selections were not silently changed.

Nemotron normalization now streams FFmpeg output through a fixed 64 KiB buffer into a private disk-backed PCM file, validating finite sample values and interval bounds. A `.partial` file is retained on failure; the final path is published without replacing an existing file only after successful decoding/flush. Successful inference cleans only its own derived scratch. The helper still maps/uses its input and has independent memory requirements; speakrs still uses a whole bounded PCM interval.

The [workflow/resource report](../benchmarks/results/2026-10-27-meeting-workflow.json) records a decoder-only 30-minute synthetic-silence probe: both paths produced 28.8 million samples (115.2 MB), with `/usr/bin/time -l` peak RSS approximately 231.5 MiB for the vector path versus 15.6 MiB for disk streaming. Sequential timing/cache/host conditions limit throughput comparisons. These figures do not establish whole-application/Core ML memory bounds. Ordinary adapter tests compare byte-for-byte PCM on a nonconstant offset slice, protect existing/input files, and reject malformed and nonfinite output. A real 11-second public-file Nemotron regression produced the same three intervals through both paths; no accuracy improvement is inferred.


## Parakeet v3

[NVIDIA Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) uses the [INT8 ONNX conversion by istupakov](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/tree/14bad591109f9512ad41f964d38c55b3c5d4a67e) under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The app downloads the quantized encoder, joint decoder and vocabulary unchanged from that conversion. It checks all three against pinned hashes. Inference runs locally with automatic language recognition. Whisper Base English remains the fresh-library default.

The same single ASR cache serves preparation and recognition. Switching models replaces the cached context on the next load. Parakeet runs on mono 16 kHz audio in independent windows of up to 20 seconds. It checks cancellation around each inference call. Segment boundaries use token times and punctuation or pauses. Optional word timing groups token estimates without interpolating absent times. Model times need not match human annotations. Recognition quality around chunk boundaries and for other languages requires separate evaluation.

### Short English clips, December 27, 2026

Development build on a 16 GiB M2 Pro. I used all 55 clips lasting 1–8 seconds from the [LibriSpeech clean validation sample](https://huggingface.co/datasets/hf-internal-testing/librispeech_asr_dummy/tree/5be91486e11a2d616f4ec5db8d3fd248585ac07a) by Panayotov et al. The clips total 262.19 seconds and 623 reference words. The temporary replay used a fresh process per model, prepared it twice, checked reuse on every call to `LocalSpeech::process`, and checked word timing separately on the first clip. Scoring lowercased English words and digits, preserved internal apostrophes and counted word-level edits per clip before pooling.

| Model | Errors | WER | Warm inference median / p95 | Median engine call including decode | Process peak footprint |
|---|---:|---:|---:|---:|---:|
| Whisper Base English | 63 | 10.11% | 153 / 222 ms | 196 ms | 276 MiB |
| Whisper Small English | 41 | 6.58% | 379 / 492 ms | 428 ms | 720 MiB |
| Parakeet v3 INT8 | 28 | 4.49% | 189 / 279 ms | 221 ms | 672 MiB |

This is clean read speech from a small sample. It does not measure microphone quality, spontaneous dictation, editor insertion latency or idle memory. A separate 59.45-second concatenation of the first 12 clips ran through the signed development bundle’s CLI with the selected model and word timing. It saved three checkpoints, 13 segments and 152 words with times.
