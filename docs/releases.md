# Install and release Jesinia

[Agent release runbook](#agent-release-runbook)

## Switching from Parakeet Local

Releases through v0.0.2 are named Parakeet Local. Their updater rejects repository redirects and expects the original installer name. When the first Jesinia release is available, download it manually from [GitHub Releases](https://github.com/christopher-caldwell/jesinia/releases). Quit the old app from its menu, back up your library, then install Jesinia. Keep only one copy in Applications because both names use the same bundle identifier. Check login and privacy permissions after the switch.

Jesinia opens the existing library in place. The default data folder, database filename, saved login selection, and signing identity stay unchanged. Scripts should use `Contents/MacOS/jesinia` for the bundled CLI. The `PARAKEET_*` environment overrides are still supported.

## Install on a Mac

Download `Jesinia-<version>-macos-arm64.dmg` from [GitHub Releases](https://github.com/christopher-caldwell/jesinia/releases), open it, drag **Jesinia** to **Applications**, and eject the disk image. The build is ad-hoc signed and unnotarized, like Smaller Talk. If macOS blocks a download you trust, see [Apple’s instructions for opening it](https://support.apple.com/en-us/102445).

Open the app and choose **Set Up** to create its default library under `~/Library/Application Support/ParakeetLocal`. For a separate library, open the app with `open -a '/Applications/Jesinia.app' --args --data-root '/absolute/path/to/library'`. Quit any running copy first. The dual-source capture bridge, model runtime and `jesinia` CLI come with the app. Install FFmpeg and FFprobe for reading and processing audio, and yt-dlp if you use YouTube import. The app can find the tools on `PATH` and in standard Homebrew locations. The explicit overrides are `PARAKEET_FFMPEG`, `PARAKEET_FFPROBE` and `PARAKEET_YT_DLP`. Install models separately from the Models screen or with the bundled CLI. [Model setup](mac-mini-handoff.md#build-and-open-a-fresh-library)

## Update

Back up the library with Jesinia and its CLI processes closed. Then open the app and choose **Jesinia → Check for Updates… → Install and Restart**. Finish active work and turn off hold dictation before installing. The app verifies the downloaded DMG and reopens the same library. If the new version requires a database migration, choose **Update Database** after backing up. The update menu uses the app’s GitHub release page for manual download if it cannot install in place.

If the app cannot relaunch, install a verified copy from GitHub Releases. An interruption during replacement can leave `.Jesinia.app.old` or `.Jesinia.app.new` next to the app. With the app and CLI closed, move these aside before retrying the installation. Use the old copy only after identifying and verifying it. An older app may need the pre-migration library backup if the library was migrated after the update.

## Agent release runbook

When the maintainer asks for a public release, take the requested version through the release PR, signed installer, GitHub draft, publication, and public verification. Run the commands from the `jesinia` repository root on the local Apple Silicon Mac. The flow follows [Smaller Talk](https://github.com/christopher-caldwell/smaller_talk/blob/v0.9.0/docs/releases.md).

### 1. Start from the current release state

Check `git status --short --branch`, confirm `origin` points to `christopher-caldwell/jesinia`, and check GitHub CLI access with `gh auth status` and `gh repo view --json viewerPermission,defaultBranchRef`. Check the latest stable release, and look up the requested tag and release on both sides before creating anything. If the tag or draft already exists, use [Resume an interrupted release](#resume-an-interrupted-release).

With `version` set to the requested version, these commands show the starting state.

```sh
gh api repos/christopher-caldwell/jesinia/releases/latest --jq .tag_name
git tag --list "v$version"
git ls-remote --tags origin "refs/tags/v$version" "refs/tags/v$version^{}"
gh release view "v$version" --repo christopher-caldwell/jesinia --json isDraft,tagName,url,assets
```

Use the [Mac build prerequisites](mac-mini-handoff.md#build-and-open-a-fresh-library), plus `gh`, `minisign`, and `op`. Preserve existing work and use a clean checkout for packaging. Use a temporary library for launch and update checks.

### 2. Locate the signing key

The Jesinia Minisign private key is the Document named **Parakeet Local release signing key** in 1Password. On the release Mac, use the existing lookup file at `~/.config/parakeet-local/1password-signing-key`, or under `$XDG_CONFIG_HOME` if set. It holds three lines in order, the account address, vault ID, and Document item ID. Keep the lookup file owner-only (mode `0600`) and outside Git. Never publish the vault or item IDs. If the lookup fails, ask the maintainer to confirm the Document before changing the local references or using another signing source. If the 1Password CLI prompts for approval through the desktop app, ask the maintainer to approve it on the Mac and then retry. [1Password CLI setup](https://developer.1password.com/docs/cli/app-integration/) · [Document commands](https://developer.1password.com/docs/cli/reference/management-commands/document/)

Keep using the key that matches the tracked `release.pub`. Installed apps trust it, and changing it requires a planned trust transition. Let `scripts/sign_release.sh` handle retrieval, signing, verification, and temporary file cleanup. Keep the key contents out of chat, command arguments, logs, and Git. The local recovery copy is `~/.config/parakeet-local/release.key`. Use an explicit key file argument only for an authorized recovery or the Actions signing job.

### 3. Merge and build the release version

Set `[workspace.package].version` in `Cargo.toml` and refresh `Cargo.lock` with `scripts/cargo metadata --format-version 1`. Include both in the release PR along with the changes being released. Compare local `main` with `origin/main` so the PR includes any approved local release tooling changes. Run the gates below. Merge the tested PR, then confirm the merged tree matches the tested tree. If it differs, repeat the gates there. Build the DMG from the exact merged commit with a clean checkout.

```sh
scripts/cargo fmt --all --check
scripts/cargo test --workspace --locked
scripts/cargo clippy --workspace --all-targets --locked -- -D warnings
```

```sh
python3 scripts/package_macos.py build
python3 scripts/benchmark-release.py
```

Review [the release benchmark](ui-performance.md#release-check) in `target/release-performance.json` against the last comparable Mac run. Check ordinary idle separately from replay memory and frame timing. If CI reports a skipped measurement, use the local release Mac with a display. Keep the summary with the release evidence.

The output is `target/Jesinia-<version>-macos-arm64.dmg` and its build receipt, `target/Jesinia-<version>-macos-arm64.dmg.json`. Mount the image and check the Applications link, bundle version, and strict signature with `codesign --verify --deep --strict`. Copy the app out and open it with `open -na '<copied app path>' --args --data-root '<temporary library path>'`. Exercise the bundled CLI and the two Swift helpers. Use the synthetic checks in the [Mac mini handoff](mac-mini-handoff.md#checks-on-the-mac-mini) for the capture bridge.

### 4. Sign, tag, and publish

Set `version` to the requested version that now appears in `Cargo.toml`, without the `v` prefix. Run these commands from the clean release checkout.

```sh
set -e
version='<release version>'
bash scripts/sign_release.sh "$version"
python3 scripts/package_macos.py verify "$version" --publish >/dev/null
git tag "v$version"
git push origin "refs/tags/v$version"
bash scripts/publish_release.sh "v$version"
```

The tag points to the tested commit. Pushing it leaves the current release in place. The publish script checks the remote tag and signed DMG, uploads the DMG and `.minisig` to a draft, checks both asset names, then publishes the draft as latest.

### 5. Verify the published release

Check that GitHub’s latest stable release is `v<version>` and the remote tag still resolves to the tested commit. Download both assets from their public URLs to a temporary directory. Compare their bytes to the signed local pair, then verify the downloaded DMG with `minisign -V -H -p release.pub -m '<downloaded DMG>'` and confirm `Trusted comment: version:<version>`. Check the mounted copy’s bundle version and strict code signature.

Run **Check for Updates… → Install and Restart** in a disposable copy of the previous version with a temporary library. Confirm the new version opens the same library, and that a second check reports it is current. For the first Jesinia release, verify manual migration from v0.0.2 and use a disposable lower-version Jesinia build for the in-app update test. Include the one-time manual installation instructions in that release’s notes. Keep the signed pair, build receipt, and verification logs. Remove temporary test copies once the app has quit and the disk images are ejected. Report the public release and download links, the tagged commit, the verification results, and any checks left open. See the [v0.0.1 release evidence](verification.md#published-v001) for the completed sequence.

### Resume an interrupted release

Inspect the remote tag, draft state, and assets with `git ls-remote` and `gh release view "v$version" --repo christopher-caldwell/jesinia --json isDraft,isPrerelease,tagName,url,assets`. Reuse a matching tag and any local artifact that still passes `package_macos.py verify "$version" --publish`. That verification requires the original build receipt and the exact clean tagged checkout. If a draft exists, compare its assets with the verified local files, upload only missing files, and confirm the complete matching pair before `gh release edit "v$version" --repo christopher-caldwell/jesinia --draft=false --latest`. If the release is public, continue at public verification. Keep published tags and assets fixed. A conflicting tag or asset needs resolution before promotion.

### GitHub Actions fallback

If local publishing is unavailable and the signing secret is already configured, run `gh workflow run release.yml --repo christopher-caldwell/jesinia --ref "v$version"` against the tested remote tag in place of local publishing. The workflow uses the repository’s `PARAKEET_RELEASE_SIGNING_KEY` secret and the tracked `release.pub`. Wait for the workflow result and complete the same public verification. If the secret is missing, report that blocker before sending signing key material to GitHub. [Release workflow](../.github/workflows/release.yml)
