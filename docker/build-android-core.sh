#!/usr/bin/env bash
# Builds what the Android app (/workspace/cdrack, decision 62) takes from
# this repo, into dist/:
#   dist/android/jniLibs/<abi>/libcdrack_ffi.so   release libs (cargo-ndk)
#   dist/android/kotlin/nl/cdrack/ffi/*.kt        bindings and Tls.kt
#   dist/host/libcdrack_ffi.so                    host lib for the app's JVM tests
# Bindings come from an UNSTRIPPED debug build: UniFFI's library mode reads
# metadata symbols that the release profile's `strip = true` removes.
# Run by `make android-core` (in Docker) and by the app's release workflow.
set -euo pipefail
cd "$(dirname "$0")/.."

API="${ANDROID_API:-35}"   # = the app's minSdk
T="${CARGO_TARGET_DIR:-target}"
rm -rf dist/android dist/host
mkdir -p dist/android/kotlin dist/host

cargo build -p cdrack-ffi
cargo run -q -p cdrack-ffi --features cli --bin uniffi-bindgen -- \
  generate --library "$T/debug/libcdrack_ffi.so" --language kotlin --no-format --out-dir dist/android/kotlin
cp crates/ffi/kotlin/nl/cdrack/ffi/Tls.kt dist/android/kotlin/nl/cdrack/ffi/

cargo build -p cdrack-ffi --release
cp "$T/release/libcdrack_ffi.so" dist/host/

cargo ndk --platform "$API" -t arm64-v8a -t x86_64 -o dist/android/jniLibs build -p cdrack-ffi --release

# Hand ownership back to the host user when run as root in the container.
owner="$(stat -c '%u:%g' . 2>/dev/null || true)"
[ -n "$owner" ] && chown -R "$owner" dist 2>/dev/null || true
find dist -type f | sort
