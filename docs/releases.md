# Install and release Parakeet Local

## Install on a Mac

Download `Parakeet-Local-<version>-macos-arm64.dmg` from [GitHub Releases](https://github.com/christopher-caldwell/parakeet_local/releases), open it, drag **Parakeet Local** to **Applications**, and eject the disk image. The build is ad-hoc signed and unnotarized, like Smaller Talk. If macOS blocks a download you trust, see [Apple’s instructions for opening it](https://support.apple.com/en-us/102445).

Open the app and choose **Set Up** to create its default library under `~/Library/Application Support/ParakeetLocal`. For a separate library, open the app with `open -a '/Applications/Parakeet Local.app' --args --data-root '/absolute/path/to/library'`. Quit any running copy first. The dual-source capture bridge, model runtime and `parakeet` CLI come with the app. Install FFmpeg and FFprobe for reading and processing audio, and yt-dlp if you use YouTube import. The app can find the tools on `PATH` and in standard Homebrew locations. The explicit overrides are `PARAKEET_FFMPEG`, `PARAKEET_FFPROBE` and `PARAKEET_YT_DLP`. Install models separately from the Models screen or with the bundled CLI. [Model setup](mac-mini-handoff.md#build-and-open-a-fresh-library)

## Update

Back up the library with Parakeet Local and its CLI processes closed. Then open the app and choose **Parakeet Local → Check for Updates… → Install and Restart**. Finish active work and turn off hold dictation before installing. The app verifies the downloaded DMG and reopens the same library. If the new version requires a database migration, choose **Update Database** after backing up. The update menu uses the app’s GitHub release page for manual download if it cannot install in place.

If the app cannot relaunch, install a verified copy from GitHub Releases. An interruption during replacement can leave `.Parakeet Local.app.old` or `.Parakeet Local.app.new` next to the app. With the app and CLI closed, move these aside before retrying the installation. Use the old copy only after identifying and verifying it. An older app may need the pre-migration library backup if the library was migrated after the update.

## Prepare a release

Build on an Apple Silicon Mac with the [development prerequisites](mac-mini-handoff.md). Install Minisign and authenticate the GitHub CLI. Create a dedicated release key once. With Homebrew Minisign, run `minisign -G -p release.pub -s "$HOME/.config/parakeet-local/release.key"` after creating the private directory. For unattended signing, add `-W` to create a key without a passphrase. Keep the private key outside the repo with access restricted to your account and back it up securely. Track `release.pub` or provide the same public key file with `--public-key`. Existing app installations trust that key. Plan a trust transition before changing it.

Set `[workspace.package].version` in `Cargo.toml` and refresh `Cargo.lock` with `scripts/cargo metadata --format-version 1`. Include both files in the release PR. Run formatting, workspace tests and Clippy. Build the exact merged commit from a clean checkout. If the merged tree differs from the one you tested, rebuild and retest the merged tree.

```sh
scripts/cargo fmt --all --check
scripts/cargo test --workspace --locked
scripts/cargo clippy --workspace --all-targets --locked -- -D warnings
python3 scripts/package_macos.py build
```

Mount the DMG and copy the app out. Check the bundle version and strict `codesign` verification, and launch using a disposable library. Exercise the bundled CLI and Swift helpers. The build receipt under `target/` binds the DMG bytes to the tested checkout. Keep development copies and test keys away from the tagged release.

## Store the signing key in 1Password

Save the existing private key as a Document item in your personal Private vault. Enable the 1Password desktop app’s CLI integration. In `${XDG_CONFIG_HOME:-$HOME/.config}/parakeet-local/1password-signing-key`, save the 1Password account address, vault ID and Document item ID, in that order on three separate lines. This file contains item references only. [1Password CLI setup](https://developer.1password.com/docs/cli/app-integration/) · [Document commands](https://developer.1password.com/docs/cli/reference/management-commands/document/)

The signing script retrieves the key into a private temporary directory, signs with Minisign, then removes the temporary copy. To use a key file directly, pass its path as the second argument to `scripts/sign_release.sh`.

## Sign and publish

Set `version` to the actual workspace version. Pushing the tag leaves the published release in place until the script promotes the finished draft.

```sh
set -e
version=0.0.1
bash scripts/sign_release.sh "$version"
git tag "v$version"
git push origin "refs/tags/v$version"
bash scripts/publish_release.sh "v$version"
```

The script verifies the signature and version, checks the remote tag against `HEAD`, uploads the DMG and signature to a draft, checks the asset names, then publishes it as latest. If interrupted, inspect the draft and its existing assets before resuming. Keep published tags and assets fixed. After publishing, download the public pair, verify the Minisign signature and its `version:<version>` trusted comment, and try **Check for Updates…** from the prior installed version.

If local publishing is unavailable, push the tested tag and use `gh workflow run release.yml --ref "v$version"`. Configure `PARAKEET_RELEASE_SIGNING_KEY` as a repository Actions secret for the unattended signing key. Use the tracked `release.pub` or set `PARAKEET_RELEASE_PUBLIC_KEY` as an Actions variable. Dispatch the workflow in place of running the local publish script for that tag. [Release workflow](../.github/workflows/release.yml)
