# Mac mini development handoff

## Build and open a fresh library

Use an Apple Silicon Mac running macOS 14 or later. Install Apple command-line developer tools (`xcode-select --install`), rustup, CMake, Python 3, and FFmpeg with FFprobe. Install yt-dlp if you use YouTube import. The initial toolchain and Cargo dependency downloads require network access. SQLx builds use the checked-in offline query metadata.

```sh
git clone https://github.com/christopher-caldwell/parakeet_local.git
cd parakeet_local
rustup toolchain install 1.99.1 --profile minimal --component rustfmt --component clippy
scripts/build-app
library="$PWD/.local/app"
target/debug/parakeet --data-root "$library" db create
target/debug/parakeet --data-root "$library" db migrate
target/debug/parakeet --data-root "$library" db verify
scripts/run-desktop "$library"
```

For repeated development builds, run `scripts/setup-dev-signing` once before `scripts/build-app`. It creates a local self-signed code signing identity with a non-exportable key in the login Keychain. It pins the public certificate fingerprint outside the repository and leaves system trust unchanged. Keep this Keychain entry across rebuilds. If macOS asks to let codesign use the key, check the prompt names the development identity. A missing pinned identity fails signing.

With this setup, debug builds and `scripts/run-desktop` use `target/Parakeet Local Dev.app` with its own bundle ID. Grant microphone, Accessibility and Input Monitoring to the development app as needed. To test persistence, grant access, quit, rebuild after a code change, reopen with the same library and try a physical hold. Stable signature requirements alone do not prove macOS retained access. Release packaging remains separate. To run a release build explicitly, set `PARAKEET_APP_BUNDLE='target/Parakeet Local.app'` for the launcher.

Without development signing, the build creates an ad-hoc signed `target/Parakeet Local.app` alongside the CLI. Use the launcher to select the library explicitly. Opening the bundle directly uses `~/Library/Application Support/ParakeetLocal` and offers setup if the library is missing. For an optimized build, use `scripts/build-app --release` and the CLI under `target/release`.

For offline transcription and diarization after setup, explicitly install the default local models. The install commands download and verify the weights for the selected library.

```sh
target/debug/parakeet --data-root "$library" models install whisper-base.en
target/debug/parakeet --data-root "$library" models install nemotron3-fast128
target/debug/parakeet --data-root "$library" models selected
```

Meeting analysis that prepares voice candidates also needs an [embedding model](audio-models.md). Run `target/debug/parakeet --data-root "$library" models install speakrs-community-1-coreml` to install the default embedding model. Use `models select` or `models select-embedding` to choose other installed models.

## Continue work from another Mac

Git carries the source. Libraries, model weights, recordings and development receipts stay outside Git. To continue with an existing Parakeet Local library, quit its desktop and CLI processes on the original Mac before making a private backup of its data root and restoring it to a separate directory. Run `db verify` against that directory and explicitly run `db migrate` if its schema is older. The current schema is 7. Keep referenced original audio accessible, or [relink moved originals](../README.md#useful-commands) using saved fingerprints. To bring in a MacParakeet database, use the [read-only source importer](source-import.md).

Run the development checks from the repository root. The Cargo commands below assume the dependency cache is populated.

```sh
scripts/cargo fmt --all --check
scripts/cargo test --locked --offline --workspace
scripts/cargo clippy --locked --offline --workspace --all-targets -- -D warnings
scripts/cargo clippy --locked --offline --workspace --all-targets --features parakeet-desktop/performance -- -D warnings
```

After `scripts/build-app`, the native helper offers synthetic checks that use an empty scratch directory, unposted keyboard events and a private pasteboard.

```sh
target/native/parakeet-bridge capture-self-test "$(mktemp -d)"
target/native/parakeet-bridge delivery-self-test
target/native/parakeet-bridge clipboard-self-test
# Use the bundle path printed by scripts/build-app.
codesign --verify --deep --strict 'target/Parakeet Local Dev.app'
```

Regenerate the checked-in SQLx metadata with `scripts/prepare-sql` when queries or migrations change. That script requires `sqlx-cli` 0.8.6 with SQLite support.

## Checks on the Mac mini

Use a test library and a disposable editor document for device checks. Capture and delivery changes have automated coverage for trimming at key release, incomplete capture retention, shared model ownership and target changes. The [verification notes](verification.md#dictation-priority-over-meeting-work) describe the simulation limits.

- Grant the applicable macOS microphone, screen and system audio, Input Monitoring and Accessibility permissions on the Mac mini. Select the intended microphone, check actual playback and alignment of microphone plus system audio, and exercise the Bluetooth device if used.
- Try the configured dictation holds, release and cancellation on the intended keyboard. Check interruption, sleep/wake, the dictation overlay, direct insertion and clipboard fallback in the intended editor. Confirm dictation retains text when delivery expires or the target changes.
- Run a local meeting job and dictate from the same data root to observe [real model contention](architecture.md#dictation-priority). Review chronology, overlap and speaker attribution on a short recording before relying on it for meetings. See the [human checkpoints](human-checkpoints.md).
