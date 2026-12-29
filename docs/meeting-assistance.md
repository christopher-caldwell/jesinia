# Meeting assistance

Settings → Privacy & AI → Meeting assistance controls whether this library can share meeting text with Claude Code or Codex. Sharing, automatic titles and automatic notes start off. Install and sign in to the CLI in Terminal, then choose the provider in Settings. Select **CLI default**, use **Choose model** for suggestions, or type a model name or alias. Switching providers keeps each draft separate. Test connection sends a synthetic text sample. Allow sharing & save enables generation for meetings in this library. To change the CLI or model, save the new route explicitly. Dictation has its own settings.

Suggestions come from the installed CLIs. Claude Code responds to an initialization request without a user message. Codex uses its last cached catalog, falling back to its bundled list. These lists can lag account changes. If discovery fails, the default and manual entry still work. Only a successful test shows **✓ Ready** for that provider and model.

Open a transcribed meeting to generate a title when it still has an app-assigned title. Renaming creates a manual title that takes precedence over generated results, including a title generation already in progress. Imported source titles and explicitly named captures are kept. Library search includes the effective title. Generation needs enough transcript text for a specific title.

Open the meeting’s Notes tab to generate a summary, decisions, action items and grouped notes. Select Default or create a reusable template to guide what the notes cover. The app retains saved versions with their model choice and template instructions. Transcript or speaker changes can mark a saved version stale. Review notes before sharing them, and use Copy notes or Export Markdown for the selected version.

Automatic titles and notes are independent switches. They run after a new, successful finalization of all planned source transcripts and any requested speaker analysis. Automatic notes use the default template. The desktop releases Record when audio is saved and refreshes the matching recording when the assistance CLI settles. Imported transcripts, individual-source runs, direct analysis and transcribe-all can be used for manual generation. Browsing and refreshing only read saved records. Partial captures are left for inspection. If an automatic attempt fails or the app quits during it, open the meeting and generate manually. The attempt is not automatically replayed.

Manual generation is unavailable for a recording while content removal is preparing or prepared. The app checks this before loading transcript text for the provider. An already active title or notes request must finish or stop before the recording can be prepared.

## CLI

The commands use the selected library and the same service as the desktop. Fetch the preference revision before updating settings. Set either automatic switch with its corresponding flag when configuring the route.

```sh
parakeet --data-root "$library" meetings assistance show
parakeet --data-root "$library" meetings assistance providers
parakeet --data-root "$library" meetings assistance test --provider claude
parakeet --data-root "$library" meetings assistance configure --provider codex \
  --allow-transcript-sharing --expected-revision 0
parakeet --data-root "$library" meetings generate-title "$meeting_id"
parakeet --data-root "$library" meetings notes generate "$meeting_id"
parakeet --data-root "$library" meetings notes history "$meeting_id"
parakeet --data-root "$library" meetings notes export "$meeting_id" --revision "$revision_id"
parakeet --data-root "$library" meetings notes save-template \
  --name "Release review" --instructions "Include unresolved rollout risks."
```

The `providers` command returns a `models` list per provider. To test a specific suggestion, append `--model "$model_id"` to the test command using an ID from that provider’s list. Omitting the flag tests the CLI default.

The CLI returns Markdown in the export result’s `text` field. Run `meetings notes templates` for template IDs, and pass `--template ID` when generating notes or `--id ID` when editing a template. Use `meetings assistance disable --expected-revision REVISION` to turn sharing and both automatic switches off. Existing notes remain readable.

## Data and provider behavior

Each requested generation creates fresh CLI processes in private temporary working directories. Provider discovery checks standard install paths including `~/.local/bin`. The app checks required CLI flags without signing in or sending text. Generation uses the CLI’s existing default-home sign-in, sends the ordered corrected transcript over stdin and applies bounded time and output limits. The text includes timestamps when available and current confirmed speaker labels. Anonymous attribution is labeled unidentified, and unresolved speakers are unknown. The app sends no audio, local file locations, profile IDs or biometric data. The request’s full transcript is delivered to one request or split across evidence-extraction calls. Long inputs use ordered batches and reduction, which can lose detail during summarization. Inputs beyond 128 batches of roughly 24 KiB each and jobs exceeding ten minutes return an error. A provider call is limited to 90 seconds.

The adapters disable tools, hooks, plug-ins, MCP, project configuration and session persistence through each CLI’s isolation controls. Codex uses ephemeral execution with a read-only tool sandbox and no approvals. Claude Code requires safe mode and an empty tool and MCP catalog, and disables artifact publishing. The app rejects unexpected tool events and malformed output. Managed policy files at the checked operating-system locations prevent use. The CLI owns its authentication and any provider-side retention or billing. Claude receives the macOS account name for Keychain lookup. Parent process environment credentials, injected custom endpoints and custom CLI homes are not forwarded. Default model availability and sign-in are checked by the explicit connection test.

When a generation process fails or its event stream is rejected, the CLI and desktop replace `meeting-cli-last-error.json` in the selected library. Check its timestamp against the failed attempt. A successful test leaves the last failure in place. The file records the provider and process failure or the rejected event number, recognized type and reason. Unknown labels are redacted. It excludes prompts, transcripts, model names and raw CLI output.

The title, notes, template and attempt records live in the local library. Schema 7 adds these records and a generated title field. Use the desktop’s explicit library update or `parakeet db migrate` after backing up the library. The application does not migrate a source database.

[Claude Code CLI reference](https://code.claude.com/docs/en/cli-reference) · [Claude Code artifact controls](https://code.claude.com/docs/en/artifacts#disable-artifacts) · [Codex CLI reference](https://developers.openai.com/codex/cli/reference)
