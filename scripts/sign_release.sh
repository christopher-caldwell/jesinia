#!/bin/bash
# Sign the same disk image that was verified by the local packager.
set -euo pipefail
version=${1:?expected a release version}
key=${2:-}
public_key=$(python3 scripts/package_macos.py verify "$version")
image="target/Parakeet-Local-$version-macos-arm64.dmg"
work=$(mktemp -d "target/.release-sign.XXXXXX")
signature="$work/release.minisig"
key_dir=
cleanup() {
  if [[ -n "$key_dir" ]]; then
    rm -f "$key_dir/release.key"
    rmdir "$key_dir"
  fi
  rm -f "$signature"
  rmdir "$work"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

if [[ -z "$key" ]]; then
  config="${XDG_CONFIG_HOME:-$HOME/.config}/parakeet-local/1password-signing-key"
  if [[ ! -f "$config" ]] || ! {
    IFS= read -r account && IFS= read -r vault && IFS= read -r item
  } < "$config" || [[ -z "$account" || -z "$vault" || -z "$item" ]]; then
    echo 'Configure the 1Password signing key or pass a key file as the second argument. See docs/releases.md.' >&2
    exit 1
  fi
  key_dir=$(mktemp -d "${TMPDIR:-/tmp}/parakeet-release-key.XXXXXX")
  key="$key_dir/release.key"
  op --account "$account" document get "$item" --vault "$vault" --out-file "$key" >/dev/null
fi
minisign -S -s "$key" -m "$image" -x "$signature" -t "version:$version"
minisign -V -P "$public_key" -m "$image" -x "$signature"
test "$(sed -n '3p' "$signature")" = "trusted comment: version:$version"
mv -f "$signature" "$image.minisig"
