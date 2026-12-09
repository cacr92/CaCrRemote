#!/bin/sh
# Builds the C++ oracle and the Rust twin, runs both over the corpus, and
# fails on any byte difference.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
build="$here/.build"
mkdir -p "$build"

cxx=${CXX:-clang++}
deps=${DIFFTEST_DEPS:-}
if [ -z "$deps" ]; then
  if [ -f /tmp/difftest_deps/nlohmann/json.hpp ]; then
    deps=/tmp/difftest_deps
  else
    deps="$build/deps"
    if [ ! -f "$deps/nlohmann/json.hpp" ]; then
      mkdir -p "$deps/nlohmann"
      curl -fsSL -o "$deps/nlohmann/json.hpp" \
        https://github.com/nlohmann/json/releases/download/v3.11.3/json.hpp
    fi
  fi
fi

oracle="$build/oracle"
openssl_flags=
if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists openssl; then
  openssl_flags="$(pkg-config --cflags --libs openssl)"
  openssl_libdir=$(pkg-config --variable=libdir openssl)
  if [ -n "$openssl_libdir" ]; then
    openssl_flags="$openssl_flags -Wl,-rpath,$openssl_libdir"
  fi
fi
if [ ! -x "$oracle" ] || [ "$here/cpp/main.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/wire/src/remote_action.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/wire/src/app_version.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/wire/src/file_transfer.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/controller/src/mobile_game_layout.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/controller/src/mobile_device_trust.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/terminal/src/terminal_metrics.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/terminal/src/terminal_status.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/terminal/src/terminal_renderer.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/terminal/src/sixel_renderer.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/terminal/src/input.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/controller/src/controller_files.cpp" -nt "$oracle" ] ||
  [ "$repo/libs/controller/src/file_browser.cpp" -nt "$oracle" ] ||
  [ "$repo/apps/cli/automation_protocol.cpp" -nt "$oracle" ]; then
  "$cxx" -std=c++20 -O1 -ffp-contract=off -I "$repo/libs/wire/include" \
    -I "$repo/libs/controller/include" -I "$repo/libs/terminal/include" \
    -I "$repo/apps/cli" \
    -I "$repo/deps/submodules/minirtc/src/api" \
    -I "$deps" \
    "$here/cpp/main.cpp" \
    "$repo/libs/wire/src/remote_action.cpp" \
    "$repo/libs/wire/src/app_version.cpp" \
    "$repo/libs/wire/src/file_transfer.cpp" \
    "$repo/libs/controller/src/mobile_game_layout.cpp" \
    "$repo/libs/controller/src/mobile_device_trust.cpp" \
    "$repo/libs/terminal/src/terminal_metrics.cpp" \
    "$repo/libs/terminal/src/terminal_status.cpp" \
    "$repo/libs/terminal/src/terminal_renderer.cpp" \
    "$repo/libs/terminal/src/sixel_renderer.cpp" \
    "$repo/libs/terminal/src/input.cpp" \
    "$repo/libs/controller/src/controller_files.cpp" \
    "$repo/apps/cli/automation_protocol.cpp" -lz -pthread \
    $openssl_flags \
    -o "$oracle"
fi

cargo build --release --quiet --manifest-path "$here/Cargo.toml"
twin="$here/target/release/difftest"
corpus="$here/corpus/wire.jsonl"

fixture="$build/fixture"
rm -rf "$fixture"
mkdir -p "$fixture/sub"
printf 'hello' >"$fixture/a.txt"
printf 'bee' >"$fixture/B.txt"
printf 'binary' >"$fixture/sub/c.bin"
printf 'hidden' >"$fixture/.crossdesk-hidden"
ln -s a.txt "$fixture/link"
touch -t 202401020304.05 "$fixture/sub/c.bin" "$fixture/a.txt" "$fixture/B.txt" "$fixture/sub"
export DIFFTEST_FIXTURE="$fixture"

"$oracle" <"$corpus" >"$build/oracle.out"
"$twin" <"$corpus" >"$build/rust.out"

if cmp -s "$build/oracle.out" "$build/rust.out"; then
  echo "difftest: $(wc -l <"$corpus" | tr -d ' ') commands, all lines identical"
else
  echo "difftest: MISMATCH (oracle vs rust)" >&2
  diff -u "$build/oracle.out" "$build/rust.out" | head -80 >&2
  exit 1
fi
