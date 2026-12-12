#!/bin/bash
# Build only; never mounts a display or opens a window.
set -euo pipefail
cd "$(dirname "$0")/../../.."
src=Tests/Integration/ScrollMatrix
out=.build/matrix
bin=.build/strict/debug
bash Tests/Integration/build-strict.sh
mkdir -p "$out"
fixture() {
    local app="$out/$1.app/Contents"
    mkdir -p "$app/MacOS"
    sed -e "s/CrossSpaceProbe/$2/" -e "s/StrictFixture/$1/" -e "s/strict-fixture/$3/" Tests/Integration/Fixture.plist > "$app/Info.plist"
    plutil -lint "$app/Info.plist"
}
fixture Native native strict-native
swiftc -swift-version 5 -target "$(uname -m)-apple-macos15.0" "$src/Native.swift" -o "$out/Native.app/Contents/MacOS/native"
swiftc -swift-version 5 -I "$bin/Modules" Tests/Integration/{WindowSampler,CrossSpaceFixture}.swift "$src/Run.swift" \
    "$bin"/MacCtlCore.build/*.swift.o -o "$out/runner"
cp "$src/fixture.js" "$out/"
if [[ ${1:-} != --native-only ]]; then
    cargo build --locked --manifest-path "$src/gp/Cargo.toml" --target-dir "$out/cargo"
    fixture GP gp-check strict-gp
    fixture Switch switch-check strict-gp
    cp "$out/cargo/debug/gp-check" "$out/GP.app/Contents/MacOS/"
    cp "$out/cargo/debug/switch-check" "$out/Switch.app/Contents/MacOS/"
fi
