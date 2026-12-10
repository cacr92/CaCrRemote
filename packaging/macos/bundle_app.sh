#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "Usage: $0 <app-bundle> <expected-architecture>" >&2
    exit 2
fi

APP_BUNDLE="$1"
EXPECTED_ARCH="$2"
APP_EXECUTABLE="$APP_BUNDLE/Contents/MacOS/CaCrRemote"
RESOURCES_DIR="$APP_BUNDLE/Contents/Resources"

for command_name in codesign install_name_tool lipo otool; do
    if ! command -v "$command_name" >/dev/null 2>&1; then
        echo "Required bundling command is missing: $command_name" >&2
        exit 1
    fi
done

if [[ ! -x "$APP_EXECUTABLE" ]]; then
    echo "Missing app executable: $APP_EXECUTABLE" >&2
    exit 1
fi

if ! lipo "$APP_EXECUTABLE" -verify_arch "$EXPECTED_ARCH" >/dev/null 2>&1; then
    echo "App executable does not contain the expected architecture: $EXPECTED_ARCH" >&2
    lipo -archs "$APP_EXECUTABLE" >&2 || true
    exit 1
fi

mkdir -p "$RESOURCES_DIR"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bash "$SCRIPT_DIR/bundle_microphone.sh" "$RESOURCES_DIR/CaCrRemoteMicrophone.pkg"
bash "$SCRIPT_DIR/sign_app.sh" "$APP_BUNDLE"

echo "Bundled the microphone driver and signed $APP_BUNDLE"
