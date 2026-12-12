#!/bin/bash
# Optional arm64 test dependency. No installation, no browser profile.
set -euo pipefail
cd "$(dirname "$0")/../../../.build/matrix"
[[ $(uname -m) == arm64 && ! -e electron ]] || exit 2
work=$(mktemp -d ./electron-download.XXXXXX)
trap 'rm -rf "$work"' EXIT
zip=electron-v39.2.7-darwin-arm64.zip
curl -fsSL --max-time 180 "https://github.com/electron/electron/releases/download/v39.2.7/$zip" -o "$work/$zip"
echo "bda657a77c074ee0c6a0e5d5f6de17918d7cf959306b454f6fadb07a08588883 *$work/$zip" | shasum -a 256 -c -
ditto -x -k "$work/$zip" "$work/runtime"
mv "$work/runtime" electron
