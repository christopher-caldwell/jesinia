#!/bin/bash
# Sign the same disk image that was verified by the local packager.
set -euo pipefail
version=${1:?expected a release version}
key=${2:?expected a Minisign private key path}
public_key=$(python3 scripts/package_macos.py verify "$version")
image="target/Parakeet-Local-$version-macos-arm64.dmg"
work=$(mktemp -d "target/.release-sign.XXXXXX")
signature="$work/release.minisig"
trap 'rm -f "$signature"; rmdir "$work"' EXIT
minisign -S -s "$key" -m "$image" -x "$signature" -t "version:$version"
minisign -V -P "$public_key" -m "$image" -x "$signature"
test "$(sed -n '3p' "$signature")" = "trusted comment: version:$version"
mv -f "$signature" "$image.minisig"
