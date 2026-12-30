#!/usr/bin/env python3
"""Build the Apple Silicon installer and record the exact bytes for signing."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile


NAME = "Jesinia"
BUNDLE_ID = "io.github.christopher-caldwell.Jesinia"
MINIMUM_OS = "14.0"
TARGET = Path("target")
EXECUTABLES = ("JesiniaDesktop", "jesinia", "jesinia-bridge", "jesinia-model-runtime")
LICENSES = {
    "LICENSE": "Jesinia.txt",
    "native/fluidaudio/LICENSE": "FluidAudio.txt",
    "vendor/gpui/LICENSE-APACHE": "GPUI.txt",
    "vendor/gpui-apple/LICENSE-APACHE": "GPUI-Apple.txt",
    "vendor/gpui-base/LICENSE-APACHE": "GPUI-Base.txt",
    "vendor/taffy/LICENSE.md": "Taffy.md",
}


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def release_version():
    metadata = json.loads(output("scripts/cargo", "metadata", "--locked", "--no-deps",
                                 "--format-version", "1"))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "jesinia-desktop")
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", version):
        raise SystemExit("Release versions must be MAJOR.MINOR.PATCH")
    return version


def image_path(version):
    return TARGET / f"Jesinia-{version}-macos-arm64.dmg"


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def public_key(path):
    if not path.is_file():
        raise SystemExit(f"No public release key at {path}. See docs/releases.md.")
    lines = [line for line in path.read_text().splitlines()
             if line.strip() and not line.startswith("untrusted comment:")]
    if len(lines) == 1:
        try:
            raw = base64.b64decode(lines[0], validate=True)
        except ValueError:
            raw = b""
        if len(raw) == 42 and raw.startswith(b"Ed"):
            return lines[0]
    raise SystemExit(f"Expected a Minisign public key in {path}")


def clean_tree():
    return not output("git", "status", "--porcelain", "--untracked-files=normal")


def package(key_path):
    if os.uname().machine != "arm64":
        raise SystemExit("Build the release on an Apple Silicon Mac")
    key = public_key(key_path)
    version = release_version()
    commit = output("git", "rev-parse", "HEAD")
    clean = clean_tree()
    env = dict(os.environ, MACOSX_DEPLOYMENT_TARGET=MINIMUM_OS)
    run("scripts/build-app", "--release", env=env)
    image = image_path(version)
    with tempfile.TemporaryDirectory(dir=TARGET) as directory:
        work = Path(directory)
        volume = work / "volume"
        app = volume / f"{NAME}.app"
        volume.mkdir()
        run("ditto", TARGET / app.name, app)
        contents = app / "Contents"
        info = plistlib.loads((contents / "Info.plist").read_bytes())
        expected = {"CFBundleName": NAME, "CFBundleDisplayName": NAME, "CFBundleIconFile": "Jesinia.icns",
                    "CFBundleIdentifier": BUNDLE_ID, "CFBundleExecutable": EXECUTABLES[0],
                    "CFBundleShortVersionString": version, "CFBundleVersion": version,
                    "LSMinimumSystemVersion": MINIMUM_OS}
        if any(info.get(field) != value for field, value in expected.items()):
            raise SystemExit("The staged app metadata does not match the release")
        resources = contents / "Resources"
        if not (resources / "Jesinia.icns").is_file():
            raise SystemExit("Missing Jesinia app icon")
        (resources / "release.pub").write_text(key + "\n")
        licenses = resources / "Licenses"
        licenses.mkdir()
        for source, name in LICENSES.items():
            shutil.copyfile(source, licenses / name)
        for name in EXECUTABLES:
            binary = contents / "MacOS" / name
            run("lipo", binary, "-verify_arch", "arm64")
            build = output("xcrun", "vtool", "-show-build", binary)
            minimum = re.search(r"^\s*minos\s+(\d+(?:\.\d+)+)", build, re.M)
            if not minimum or tuple(map(int, minimum[1].split(".")))[:2] > (14, 0):
                raise SystemExit(f"{name} cannot declare macOS {MINIMUM_OS} support: {build}")
            run("codesign", "--force", "--sign", "-", binary)
        run("codesign", "--force", "--sign", "-", app)
        run("codesign", "--verify", "--deep", "--strict", app)
        (volume / "Applications").symlink_to("/Applications")
        staged_image = work / image.name
        run("hdiutil", "create", "-volname", NAME, "-srcfolder", volume, "-format", "UDZO",
            staged_image)
        run("hdiutil", "verify", staged_image)
        if commit != output("git", "rev-parse", "HEAD"):
            raise SystemExit("HEAD changed during packaging")
        receipt = {"version": version, "commit": commit, "clean": clean and clean_tree(),
                   "sha256": sha256(staged_image), "public_key": key}
        staged_receipt = work / "receipt.json"
        staged_receipt.write_text(json.dumps(receipt, indent=2) + "\n")
        staged_image.replace(image)
        staged_receipt.replace(image.with_suffix(".dmg.json"))
    print(image)


def verify_receipt(version, publishing):
    if version != release_version():
        raise SystemExit("Release tag must match the Cargo workspace version")
    image = image_path(version)
    receipt = json.loads(image.with_suffix(".dmg.json").read_text())
    if (receipt["version"] != version or receipt["commit"] != output("git", "rev-parse", "HEAD")
            or receipt["sha256"] != sha256(image)):
        raise SystemExit("The DMG does not match this checkout and build receipt")
    if publishing and (not receipt["clean"] or not clean_tree()):
        raise SystemExit("Publication requires a DMG built from a clean checkout of the tagged commit")
    print(receipt["public_key"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser("build")
    build.add_argument("--public-key", type=Path, default=Path("release.pub"))
    verify = commands.add_parser("verify")
    verify.add_argument("version")
    verify.add_argument("--publish", action="store_true")
    args = parser.parse_args()
    if args.command == "build":
        package(args.public_key)
    else:
        verify_receipt(args.version, args.publish)


if __name__ == "__main__":
    main()
