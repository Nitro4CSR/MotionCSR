#!/bin/sh
# The description of a GitHub release (2026-12-24), printed as Markdown.
#
#   sh tools/release/notes.sh release X.Y.Z            the commits since the last release, downloads
#   sh tools/release/notes.sh nightly X.Y.Z-nightly.N  the downloads
#
# Run before the version's tag exists, in a full clone (the workflows check out with fetch-depth 0).
set -eu
kind=${1:-} version=${2:-}
repo=https://github.com/${GITHUB_REPOSITORY:-Nitro4CSR/MotionCSR}
[ -n "$version" ] || { echo "usage: notes.sh release|nightly VERSION" >&2; exit 1; }

case "$kind" in
release)
    last=$(sh "$(dirname "$0")/version.sh" last)
    if [ "$last" = 0.0.0 ]; then
        printf 'The first release of Motion CSR.\n\n'
    else
        printf '## Changes since %s\n\n' "$last"
        git log --no-merges --format='- %s (%h)' "v$last..HEAD" | sed 's/ *\[skip ci\]//'
        printf '\n[All changes in detail](%s/compare/v%s...v%s)\n\n' "$repo" "$last" "$version"
    fi
    ;;
nightly) ;;
*) echo "usage: notes.sh release|nightly VERSION" >&2; exit 1 ;;
esac

row() { printf '| **%s** | [%s](%s/releases/download/v%s/%s) | %s |\n' "$1" "$2" "$repo" "$version" "$2" "$3"; }
printf '## Download\n\n| Platform | Download | Who it is for |\n|---|---|---|\n'
row 'Windows' MotionCSR-windows-x64.zip 'Almost every Windows 10 or 11 PC and laptop (Intel or AMD). Unpack both programs into one folder and open `MotionCSR.exe`'
row 'Windows on ARM' MotionCSR-windows-arm64.zip 'Only for PCs with an ARM processor, such as Snapdragon laptops. Start it the same way'
row 'Android' MotionCSR-android-arm64.apk 'Phones and tablets with Android 10 or newer. Open the file and allow your browser to install apps'
row 'macOS' MotionCSR-macos.zip 'All Macs, Intel and Apple Silicon. Unpack and open **Motion CSR**; the first time, allow it in System Settings → Privacy & Security'
row 'Linux' MotionCSR-linux-x64.tar.gz 'PCs with an Intel or AMD processor. Unpack and run `./MotionCSR`'
row 'Linux on ARM' MotionCSR-linux-arm64.tar.gz 'ARM devices with a 64-bit system, such as a Raspberry Pi 4 or 5. Start it the same way'
row 'Android emulators' MotionCSR-android-x86_64.apk 'Only for emulators on a PC and Chromebooks with an Intel or AMD processor, not for phones'
