# CrossDesk desktop (Tauri)

Tauri 2 shell for the Rust desktop client. The window talks to the ported
business layer in `rust/crossdesk-core`; capture/input and MiniRTC sessions
arrive with platform units 8 and 9.

## Run

MiniRTC must be built once (its static library is linked into the shell):

```sh
cd deps/submodules/minirtc
xmake config -P . -m release
xmake build -P . minirtc
cd -
```

```sh
cd apps/desktop-tauri/src-tauri
cargo run
```

Set `MINIRTC_DIR` / `MINIRTC_BUILD_DIR` when the submodule or its
`build/macosx/arm64/release` output lives elsewhere. The first build compiles
the Tauri runtime. `tauri build` (via the Tauri CLI)
is not wired yet; `bundle.active` is off until installers are packaged.

## Current surface

- Main window in `ui/` (plain HTML/CSS/JS, no Node build step).
- Settings and identity commands in `src-tauri/src/lib.rs` persist
  `config.ini` through `crossdesk-core`.
- UI strings come from `localization/catalog.json`, embedded at compile time.
- `config.ini` lives in the same per-OS cache directory as the C++ client;
  `identity.json` is read from the trusted-devices directory.

Device list, hosting, streaming and announcements need the MiniRTC/unit 9
transport and are not wired into this shell yet.