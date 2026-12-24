#!/bin/sh
# Builds android/MotionCSR-arm64.apk and android/MotionCSR-x86_64.apk on Linux (2026-12-20; one
# APK per ABI since 2026-12-21): what build_apk.ps1 does on Windows, for the GitHub release builds
# (.github/workflows/package.yml).  Uses an installed Android SDK and NDK; it
# installs nothing.
#
#   sh android/build_apk.sh [VERSION]
#
# VERSION (or MOTION_CSR_VERSION): X.Y.Z or X.Y.Z-nightly.N; without one a development build.
# Tools: ANDROID_HOME (build-tools, platforms/android-34 or newer), the NDK in ANDROID_NDK_HOME
# (or ANDROID_NDK_LATEST_HOME, or the newest under $ANDROID_HOME/ndk), a JDK 17+ (JAVA_HOME or
# PATH), rustup, python3.
# Signing key: ANDROID_KEYSTORE (default android/debug.keystore), its password in
# ANDROID_KEYSTORE_PASSWORD (default "android"), alias ANDROID_KEY_ALIAS (default motioncsr).  An
# update installs over the installed app only when both are signed with the same key, so a missing
# key is an error here, not a new key.
set -eu
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(dirname -- "$HERE")
VERSION=${1:-${MOTION_CSR_VERSION:-}}
fail() { printf 'ERROR: %s\n' "$1" >&2; exit 1; }
step() { printf '== %s\n' "$1"; }

# ---------- version (as build_apk.ps1) ----------
if [ -n "$VERSION" ]; then
    CODE=$(python3 - "$VERSION" <<'PY'
import re, sys
m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:-nightly\.(\d+))?", sys.argv[1])
if not m:
    sys.exit("version %r: use X.Y.Z or X.Y.Z-nightly.N" % sys.argv[1])
x, y, z = (int(g) for g in m.group(1, 2, 3))
if x > 199 or y > 99 or z > 99:
    sys.exit("version %r: at most 199.99.99" % sys.argv[1])
n = min(int(m.group(4)), 998) if m.group(4) else 999
print(100000000 + x * 10000000 + y * 100000 + z * 1000 + n)
PY
) || fail "bad version"
    NAME=$VERSION
    export MOTION_CSR_VERSION="$VERSION"
else
    NAME=dev
    CODE=$(date -u +%y%m%d%H)
    unset MOTION_CSR_VERSION || true
fi

# ---------- tools ----------
SDK=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
[ -n "$SDK" ] && [ -d "$SDK" ] || fail "ANDROID_HOME is not set"
newest() { ls -1d "$1"/* 2>/dev/null | sort -V | tail -n 1; }
NDK=${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:-$(newest "$SDK/ndk")}}
[ -d "$NDK" ] || fail "no Android NDK (ANDROID_NDK_HOME)"
BT=$(newest "$SDK/build-tools")
[ -x "$BT/apksigner" ] || fail "no Android build-tools in $SDK/build-tools"
PLATFORM=$(newest "$SDK/platforms")
[ -f "$PLATFORM/android.jar" ] || fail "no Android platform in $SDK/platforms"
[ "$(basename "$PLATFORM" | tr -dc 0-9)" -ge 34 ] || fail "Android platform 34 or newer needed"
JAVAC=${JAVA_HOME:+$JAVA_HOME/bin/}javac
command -v "$JAVAC" >/dev/null || fail "no JDK (javac)"
ANDROID_JAR=$PLATFORM/android.jar
KS=${ANDROID_KEYSTORE:-$HERE/debug.keystore}
KS_PASS=${ANDROID_KEYSTORE_PASSWORD:-android}
export KS_PASS
KEY_ALIAS=${ANDROID_KEY_ALIAS:-motioncsr}
[ -f "$KS" ] || fail "no signing key ($KS)"
echo "SDK $SDK (build-tools $(basename "$BT"), $(basename "$PLATFORM"), NDK $(basename "$NDK"))"

# ---------- native programs ----------
# ARM64 (phones) and x86_64 (2026-12-21: emulators and x86 Chromebooks; an emulator's ARM
# translation covers libraries loaded into an app, not the programs the app starts): Android
# installs the programs of the device's own ABI (lib/<abi>/)
NDKBIN=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
export CARGO_TARGET_DIR="$ROOT/engine/target-android"
for T in aarch64-linux-android x86_64-linux-android; do
    step "Rust: optimizer and web launcher for $T"
    rustup target add "$T" >/dev/null
    CLANG=$NDKBIN/${T}29-clang
    [ -x "$CLANG" ] || fail "no $CLANG"
    U=$(echo "$T" | tr 'a-z-' 'A-Z_')
    L=$(echo "$T" | tr '-' '_')
    export "CARGO_TARGET_${U}_LINKER=$CLANG" "CC_$L=$CLANG" "CXX_$L=$CLANG++" "AR_$L=$NDKBIN/llvm-ar"
    (cd "$ROOT/engine" && cargo build --release --locked -p csr2-core --features builtin-http \
        --bin csr2-optimize --bin motion-csr --target "$T") || fail "Rust build failed ($T)"
done

# ---------- APK ----------
BUILD=$HERE/build
rm -rf "$BUILD"
mkdir -p "$BUILD/assets" "$BUILD/classes" "$BUILD/dex"
# the benchmark of android_test.bat only with its PC reference (development builds)
if [ -f "$HERE/bench_reference_pc.jsonl" ]; then
    cp "$HERE/bench_requests.jsonl" "$HERE/bench_reference_pc.jsonl" "$BUILD/assets/"
fi

step 'launcher icons (gen_icons.py)'
python3 "$HERE/gen_icons.py" || fail "gen_icons.py failed"
cp "$HERE/app/icons.json" "$BUILD/assets/"

step 'Java'
find "$HERE/app/src" -name '*.java' > "$BUILD/sources.txt"
"$JAVAC" -encoding UTF-8 -source 11 -target 11 -Xlint:-options -classpath "$ANDROID_JAR" \
    -d "$BUILD/classes" @"$BUILD/sources.txt" || fail "javac failed"
find "$BUILD/classes" -name '*.class' > "$BUILD/classes.txt"
"$BT/d8" --release --min-api 29 --lib "$ANDROID_JAR" --output "$BUILD/dex" @"$BUILD/classes.txt" \
    || fail "d8 failed"

step 'package and sign'
"$BT/aapt2" compile --dir "$HERE/app/res" -o "$BUILD/res.zip" || fail "aapt2 compile failed"
# one APK per ABI (2026-12-21): the same app and version, each with its own programs
for ABI in arm64-v8a x86_64; do
    case $ABI in arm64-v8a) T=aarch64-linux-android NAME_ABI=arm64 ;; *) T=x86_64-linux-android NAME_ABI=x86_64 ;; esac
    "$BT/aapt2" link -o "$BUILD/base.apk" -I "$ANDROID_JAR" --manifest "$HERE/app/AndroidManifest.xml" \
        -A "$BUILD/assets" --min-sdk-version 29 --target-sdk-version 34 --version-code "$CODE" \
        --version-name "$NAME" --debug-mode "$BUILD/res.zip" || fail "aapt2 link failed"
    python3 - "$BUILD/base.apk" "$BUILD/dex/classes.dex" "$CARGO_TARGET_DIR/$T/release" "$ABI" <<'PY'
import os, sys, zipfile
apk, dex, rel, abi = sys.argv[1:]
with zipfile.ZipFile(apk, "a", zipfile.ZIP_DEFLATED) as z:
    z.write(dex, "classes.dex")
    z.write(os.path.join(rel, "motion-csr"), f"lib/{abi}/libmotioncsr.so")
    z.write(os.path.join(rel, "csr2-optimize"), f"lib/{abi}/liboptimize.so")
PY
    "$BT/zipalign" -p -f 4 "$BUILD/base.apk" "$BUILD/aligned.apk" || fail "zipalign failed"
    APK=$HERE/MotionCSR-$NAME_ABI.apk
    "$BT/apksigner" sign --ks "$KS" --ks-pass env:KS_PASS --key-pass env:KS_PASS --ks-key-alias "$KEY_ALIAS" \
        --out "$APK" "$BUILD/aligned.apk" || fail "apksigner failed"
    "$BT/apksigner" verify "$APK" || fail "the signed APK does not verify"
    echo "Done: $APK ($NAME, version code $CODE, $ABI)"
done
