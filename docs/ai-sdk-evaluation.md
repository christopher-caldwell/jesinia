# Evaluation: local `rust_ai_sdk` / `another-ai-sdk`

Inspected read-only checkout `/Users/christophercaldwell/Code/projects/rust/rust_ai_sdk` at commit `72a3f44` (`main`, clean), package `another-ai-sdk` version `0.0.7`. No dependency or provider route was added. This is source inspection only; no build, network call, API key or real provider was exercised.

## What Jesinia uses today

- **Titles and notes:** `MeetingAssistanceService` calls the application-owned `MeetingTextGeneration` port (`crates/application/src/meeting_assistance.rs`). `InstalledMeetingCli` (`crates/infrastructure/src/meeting_cli.rs`) runs signed-in Claude Code (`claude`) or Codex (`codex`) as isolated subprocesses. Existing authentication stays in those CLIs (including the macOS Keychain for Claude Code). The adapter clears the environment, applies safe-mode/tool-disabling and strict-config flags, refuses managed configuration, enforces process-group shutdown, output limits and a 90-second timeout, and turns CLI frames into JSON matching an explicit schema. Titles, notes, batched evidence extraction and the synthetic connection test all require schema-shaped JSON and validate it again before saving.
- **Dictation rewriting:** `SettingsService::transform` matches an explicitly enabled and authorized per-bundle-ID `PromptProfile`. `AuthorizedCli` (`crates/infrastructure/src/transformation.rs`) runs that profile's absolute executable with its arguments, sends the prompt and raw text over stdin, enforces its declared `local`/`remote` route and timeout, and returns stdout. There is no HTTP client or API-key store in Jesinia today.
- **Consent and routing:** Remote meeting work is disabled until explicitly authorized with a chosen CLI route/model. Dictation rewriting is disabled unless the app profile is authorized. Any new provider type would need new user-facing consent and routing, not silent reuse of the existing CLI settings.

## What the SDK provides

From `README.md`, `Cargo.toml`, `src/lib.rs`, `src/core/`, `src/providers/` and `src/runtime/`:

- A provider-neutral `LanguageModel` / `StreamingLanguageModel` interface, `TextRequest`, `TextResult`, `ChatResult`, tool calling and runtime helpers for **OpenAI, Anthropic and Gemini HTTP APIs**.
- Provider models are constructed with an explicit API-key string (`OpenAiChatModel::new(api_key, model)`, `AnthropicChatModel::new(...)`, `GeminiChatModel::new(...)`) and send HTTP requests directly (`/chat/completions`, `/messages`, `:generateContent` with `x-goog-api-key` / `x-api-key` / Bearer headers).
- `ProviderHttpConfig` supports a caller-supplied `reqwest::Client` and compatible HTTP(S) base URL. Default transport is 10 s connect and 120 s overall timeout. Model enums list common IDs, while strings are also accepted; there is no model-discovery or compatibility check.
- `TextRequest` fields are messages, `max_output_tokens`, `temperature`, tools and tool choice. There is **no** `response_format`, JSON schema, JSON mode or structured-text output parameter. Tool definitions carry JSON-schema input, and Gemini strips `additionalProperties` from tool schemas, but tools are not the same contract as constrained final text.
- Default features are `providers-all` and `streaming` (pulling `reqwest`, TLS and streaming dependencies). `default-features = false` gives core types only, without any provider implementation. MSRV is 1.85 (workspace is 1.99) and the license is MIT.
- `SdkError` includes provider messages and bounded response-body snippets (512 bytes at the provider clients) plus transport error strings. There is no application consent, redaction, secret-storage or per-app policy layer in the SDK.

## Compatibility by use

| Concern | SDK fit | Gap / risk |
| --- | --- | --- |
| Meeting titles and notes | The request/result types could sit behind a new infrastructure adapter. | Existing auth is signed-in Claude Code/Codex CLI accounts; SDK requires raw API keys and has no CLI/OAuth/keychain reuse. Titles and notes rely on strict JSON schema and validated structured output; the SDK has no constrained text/JSON-schema request option, so it would need a weaker prompt-only parse or tool-call workaround. Existing `check(provider)` expects discovered models and CLI compatibility; the SDK has no discovery call. Error redaction and receipt rules would have to be reimplemented. |
| Dictation rewriting | Text generation and timeouts are present. | `PromptProfile` is an executable + arguments + authorized route, not provider/model/API-key settings. The SDK neither spawns CLIs nor reads existing CLI auth; adding it means new secret storage, new profile/settings shape, new consent copy and new route semantics. It must not reinterpret an existing `local` CLI profile as a remote HTTP route. |
| Transcript cleanup | The provider-neutral `LanguageModel` shape could later support an engine adapter for an explicitly authorized provider. | Cleanup itself belongs in Application with its own versioning, stale-result guards, speaker/timing preservation and multilingual prompt policy; the SDK supplies none of that. It also requires the same new auth/route/consent surface before any text could leave the Mac. |
| Privacy and failure handling | Bounded response bodies and typed HTTP categories exist. | Existing adapters deliberately keep prompts, output and stderr out of diagnostics. Mapping SDK errors to static messages and private receipts is required; raw `SdkError` display/body snippets must not reach UI, logs or receipts. New direct provider HTTP egress also needs explicit consent wording and cannot masquerade as a local CLI. |
| Build and packaging | Source is clean, MIT-licensed, Rust 1.99-compatible, with local mock-server support via custom base URLs in its own tests. | Jesinia currently has no HTTP provider dependency. Adopting default features adds `reqwest`/TLS/streaming and a network stack to the app; a provider-specific feature set should be deliberate. |

## Decision

Do not adopt the SDK in this round. It is a sound HTTP-LLM abstraction, but it is not compatible with Jesinia's existing signed-in Claude Code/Codex CLI auth, per-app CLI prompt profiles, strict structured title/notes contract or current consent routes. Wiring it in would add a new remote provider route and require new secret storage, consent copy, error redaction and structured-output handling, while risking regressions to working providers.

## If an API-key provider is authorized later

1. Add it explicitly as a new user-configured provider/route with clear consent naming the HTTP provider and destination. Store credentials in the macOS Keychain or another explicitly secure store, never in Git, logs, receipts or `PromptProfile.executable`.
2. Implement an infrastructure adapter behind existing application ports (`MeetingTextGeneration`, and a cleanup-specific port) that maps requests, enforces timeouts/cancellation, validates outputs locally, and converts all `SdkError` values to static user-safe messages without persisting bodies or prompts.
3. Resolve the structured-output gap first: either extend the SDK to send provider JSON schema/response-format options or use a validated tool-call contract with a recorded decision; prompt-only JSON parsing is a fallback, not equivalent to Codex `--output-schema`.
4. Add a real connection check and model validation that does not promise CLI discovery. Keep disabled-by-default behavior and tests against a local mock server, never a live route in ordinary tests.
