#!/bin/bash
# Builds fixtures only. No GUI, input or display changes.
set -euo pipefail
cd "$(dirname "$0")/../.."
src=Tests/Integration
app=.build/StrictFixture.app/Contents
mkdir -p "$app/MacOS"
cp "$src/Fixture.plist" "$app/Info.plist"
clang -fobjc-arc -Wall -Wextra -Werror -framework AppKit -framework CoreGraphics "$src/VirtualDisplayProbe.m" -o .build/display-probe
swift build --build-system native --scratch-path .build/strict
bin=.build/strict/debug
swiftc -swift-version 5 -I "$bin/Modules" "$src/WindowSampler.swift" "$src/CrossSpaceFixture.swift" "$src/CrossSpaceProbe.swift" \
    "$bin"/MacCtlCore.build/*.swift.o -o "$app/MacOS/CrossSpaceProbe"
