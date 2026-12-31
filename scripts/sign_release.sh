#!/bin/bash
# Sign the same disk image that was verified by the local packager.
set -euo pipefail
version=${1:?expected a release version}
key=${2:-}
if [[ -z "$key" ]]; then
  exec op-handoff with-file jesinia -- bash "$0" "$version" '{file}'
fi
public_key=$(python3 scripts/package_macos.py verify "$version")
image="target/Jesinia-$version-macos-arm64.dmg"
work=$(mktemp -d "target/.release-sign.XXXXXX")
signature="$work/release.minisig"
cleanup() {
  rm -f "$signature"
  rmdir "$work"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

minisign -S -s "$key" -m "$image" -x "$signature" -t "version:$version"
minisign -V -P "$public_key" -m "$image" -x "$signature"
test "$(sed -n '3p' "$signature")" = "trusted comment: version:$version"
mv -f "$signature" "$image.minisig"
