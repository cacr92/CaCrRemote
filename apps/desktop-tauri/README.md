# CrossDesk desktop (Tauri)

Tauri 2 shell for the Rust desktop client. The window talks to the ported
business layer in `rust/crossdesk-core` and opens one MiniRTC signaling session
through `rust/crossdesk-minirtc`; platform capture/input arrives with unit 8.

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
  the identity cache (`secure_cache*.enc`) is read and written there, and
  `identity.json` is read from the trusted-devices directory.
- The connect panel starts the signaling session, joins a remote device ID,
  and shows signal/connection state, endpoints, RTT and inbound bitrate from
  MiniRTC callbacks (`session` events).
- The server-assigned `device@credential` identity is persisted on first login.

Screen capture, encoded-frame rendering and remote input need unit 8; until
then a joined session has no video to present. Device list, hosting and
announcements follow the same units.