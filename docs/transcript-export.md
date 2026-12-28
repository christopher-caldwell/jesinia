# Transcript export for local agents

`meetings export ID --format text` returns the corrected transcript as `data.text`, with a blank line between segments. `meetings export ID --format jsonl` returns one JSON object per segment in `data.jsonl`, in the order used by Current transcript. Both formats include the full Current transcript.

Each JSONL line carries `start`, `end`, `source`, `speaker` and `text`. Times are relative to the recording, with millisecond precision. A row with unresolved timing uses `Untimed`. Source labels describe the capture track. A speaker name comes from a saved manual assignment to an existing profile. An unambiguous model cluster gets an anonymous number scoped to this export. An unresolved or manually unknown voice exports as `Unknown`. The JSON encoder keeps line breaks, quotes and other punctuation inside the text field. Export runs locally.

## Blind local comparison

Ollama 0.40.22 ran on the M2 Pro Mac with cloud features disabled. Qwen 2.5 0.5B (Q4_K_M), Llama 3.2 1B (Q8_0) and Qwen 2.5 1.5B (Q4_K_M) each received four synthetic meeting transcripts in four encodings. Every submission was a fresh request with the same questions and answer schema. Request order was randomized within each model. The prompt contained no format rating, competing answer or expected result. Plain text contained only dialogue, as in the current copy action. The other three encodings each included the same timing, source, speaker and text fields.

Five questions per fixture covered task ownership, a changed decision, attribution, source, timing or exact quoted content. Scoring used short answers with case and whitespace normalization. Mean input tokens include the prompt and questions. The score is descriptive for this corpus. The few metadata questions help measure the benefit of exporting metadata, so the plain-text score also reflects fields missing from that export.

| Input | Correct answers | Mean input tokens |
| --- | ---: | ---: |
| Plain text | 27/60 | 186 |
| Compact labeled lines | 32/60 | 400 |
| XML | 33/60 | 515 |
| JSONL | 34/60 | 505 |

Llama scored highest with XML (13/20). The 1.5B Qwen tied on JSONL and compact labeled lines (13/20 each). JSONL led overall by one answer and offers unambiguous escaping and simple line-by-line parsing. Compact lines used about 21% fewer prompt tokens than JSONL. The small evaluation used one deterministic pass per condition and leaves long meetings and other models untested.

The local evidence directory `.local/transcript-export.FspW1z/` contains the fixtures and harness in `benchmark.py`, the pinned model digests in `model-manifest.json`, each submission and score in `trials.jsonl`, and the aggregate `summary.json`. The trial payloads used synthetic text.
