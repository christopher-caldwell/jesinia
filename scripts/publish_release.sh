#!/bin/bash
# Upload the signed asset pair to a draft before making the release visible.
set -euo pipefail
tag=${1:?expected a vMAJOR.MINOR.PATCH tag}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Invalid release tag: $tag" >&2; exit 1; }
version=${tag#v}
repo=christopher-caldwell/parakeet_local
public_key=$(python3 scripts/package_macos.py verify "$version" --publish)
image="target/Parakeet-Local-$version-macos-arm64.dmg"
minisign -V -P "$public_key" -m "$image" -x "$image.minisig"
test "$(sed -n '3p' "$image.minisig")" = "trusted comment: version:$version"
commit=$(gh api "repos/$repo/commits/tags/$tag" --jq .sha)
[[ $commit == "$(git rev-parse HEAD)" ]] || { echo "Remote tag $tag must match HEAD" >&2; exit 1; }

gh release create "$tag" --repo "$repo" --draft --verify-tag \
  --title "Parakeet Local $version" --generate-notes \
  --notes "Download the Apple Silicon DMG. This build is ad-hoc signed and has not been notarized. [Installation and updates](https://github.com/$repo/blob/$tag/docs/releases.md)." \
  "$image" "$image.minisig"
assets=$(gh release view "$tag" --repo "$repo" --json assets --jq '.assets[].name' | LC_ALL=C sort)
expected=$(printf '%s\n' "${image##*/}" "${image##*/}.minisig")
[[ $assets == "$expected" ]] || { echo "The draft does not contain exactly the signed asset pair" >&2; exit 1; }
gh release edit "$tag" --repo "$repo" --draft=false --latest
