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
- The connect panel logs in as a controller (`cli` identity), joins a remote
  device ID and runs `crossdesk_controller::ControllerSession`: capability
  exchange, preview subscription, clipboard and input acknowledgements.
- Decoded NV12 frames are converted to RGBA in Rust and streamed to the
  webview through a Tauri channel; the canvas renders them directly.
- Pointer, wheel and keyboard events on the canvas are sent to the remote host
  while the "remote control" toggle is on.
- Signal/connection state, endpoints, RTT and bitrates arrive as `session`
  events; `session_status` exposes the full controller state as JSON.
- Accept `device` or `device@credential` in the remote ID field; without an
  `@credential` the join uses an empty credential.
- The server-assigned `device@credential` identity for hosting is still read
  from `secure_cache*.enc`; controller sessions never overwrite it.

Screen capture and encoded-frame sending (the hosting side) need unit 8; until
then this window can view and control remote hosts but cannot share its own
screen. Device list and announcements follow the same units.