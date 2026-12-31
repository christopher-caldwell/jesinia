# Transcript export for local agents

**Export → Save plain text** writes corrected text with a blank line between segments. **Actions → Show in Finder** and **Copy Path** prepare a [point-in-time JSONL snapshot](recording-folder.md#library-actions) in the owned recording folder. The **Export** menu can copy or save JSONL and XML for AI. JSONL has one object per segment. XML has one `turn` element per segment, with timing, source and speaker as attributes. All formats include the full Current transcript even when the reader is filtered or on another page.

Both structured formats carry `start`, `end`, `source`, `speaker` and transcript text. Times are relative to the recording, with millisecond precision. A row with unresolved timing uses `Untimed`. Source labels describe the capture track. A speaker name comes from a saved manual assignment to an existing profile. An unambiguous model cluster gets an anonymous number scoped to this export. An unresolved or manually unknown voice exports as `Unknown`. Both encoders escape markup and quotes where needed. If a transcript contains a character that XML 1.0 cannot represent, use JSONL to preserve it. Export runs locally and writes the transcript to the chosen file or clipboard.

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

## Live hosted comparison

Haiku 5.5 and Luna 6 at medium reasoning effort each received the original synthetic transcripts and questions in 16 fresh requests. Haiku used Claude Code with tools disabled. Luna used ephemeral Codex sessions. Both used the same answer keys as the Ollama comparison. The client wrappers differ, and the long MacParakeet recordings were used only in the local evaluation.

| Input | Haiku 5.5 | Luna 6 | Hosted total |
| --- | ---: | ---: | ---: |
| Plain text | 9/20 | 10/20 | 19/40 |
| Compact labeled lines | 17/20 | 18/20 | 35/40 |
| XML | 18/20 | 19/20 | 37/40 |
| JSONL | 17/20 | 19/20 | 36/40 |

XML led the hosted comparison by one answer. JSONL led the local synthetic comparison by one answer. Plain text omits the metadata needed for some questions. These small comparisons use exact normalized short answers and one pass per condition.

The hosted run and local MacParakeet follow-up are recorded separately in `.local/transcript-export-hosted.85x4M2/results.md` and `.local/transcript-export-long.LCQMkb/results.md`.

## Three-round hosted follow-up

Haiku 5.5 and Luna 6 evaluated both formats on 24 new synthetic meetings across three lengths, with ten questions per meeting and 96 live calls. XML scored 479/480 and JSONL scored 476/480. The paired 98% interval for XML minus JSONL was −0.42 to +1.67 percentage points, within the five-point practical threshold. Haiku led with XML by four answers. Luna led with JSONL by one. The test reached its three-round limit, and both formats are available in the app. These near-ceiling results apply to the structured questions in the test. Open-ended summaries and real meetings remain outside this hosted comparison.

The desktop-saved XML, CLI XML and CLI JSONL were checked against the same 25-turn rehearsal. Parsing both structured formats produced identical turns. The protocol and scored receipts are in `.local/transcript-export-rounds.XAwxkB/`.
