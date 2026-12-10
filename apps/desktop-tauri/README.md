# CaCrRemote desktop (Tauri)

Tauri 2 shell for the Rust desktop client. The window talks to the ported
business layer in `rust/cacrremote-core` and opens one MiniRTC signaling session
through `rust/cacrremote-minirtc`; the controlled-host path uses the platform
capture/input backends.

## Run

MiniRTC must be built once (its static library is linked into the shell):

```sh
cd deps/minirtc
xmake config -P . -m release
xmake build -P . minirtc
cd -
```

```sh
cd apps/desktop-tauri/src-tauri
cargo run
```

Set `MINIRTC_DIR` / `MINIRTC_BUILD_DIR` when the vendored MiniRTC source or its
`build/macosx/arm64/release` output lives elsewhere. The first build compiles
the Tauri runtime. `tauri build` (via the Tauri CLI)
is not wired yet; `bundle.active` is off until installers are packaged.

## Current surface

- Main window in `ui/` (plain HTML/CSS/JS, no Node build step).
- Settings and identity commands in `src-tauri/src/lib.rs` persist
  `config.ini` through `cacrremote-core`.
- UI strings come from `localization/catalog.json`, embedded at compile time.
- `config.ini` lives in the same per-OS cache directory as the C++ client;
  the identity cache (`secure_cache*.enc`) is read and written there, and
  `identity.json` is read from the trusted-devices directory.
- The connect panel logs in as a controller (`cli` identity), joins a remote
  device ID and runs `cacrremote_controller::ControllerSession`: capability
  exchange, preview subscription, clipboard and input acknowledgements, plus
  live video quality/frame-rate/policy and per-display mode changes when the
  host advertises them. Confirmed preferences are stored per device in
  `remote_display_resolutions.json` next to the cache directory.
- Decoded NV12 frames are converted to RGBA in Rust and streamed to the
  webview through a Tauri channel; the canvas renders them directly.
- Pointer, wheel and keyboard events on the canvas are sent to the remote host
  while the "remote control" toggle is on.
- Signal/connection state, endpoints, RTT and bitrates arrive as `session`
  events; `session_status` exposes the full controller state as JSON.
- Accept `device` or `device@credential` in the remote ID field; without an
  `@credential` the join uses an empty credential.
- The server-assigned `device@credential` identity for hosting is read from
  `secure_cache*.enc`; controller sessions never overwrite it.
- The host panel starts a MiniRTC peer with that identity, announces host
  information, captures each display with ScreenCaptureKit, paces frames onto
  the registered `DisplayN` streams and injects mouse/keyboard/text on macOS.
  State arrives as `host` events; `host_snapshot` returns it directly.
- The host loop serves clipboard text/files, incoming file pushes, the remote
  file browser (`FileBrowser`, including `capabilities`), announcements and
  device presence, and requests the macOS screen lock after the last controller
  leaves (`DisconnectLockPolicy` + `SACLockScreenImmediate`).
- The window shows recent connections with previews and presence, a session
  panel with display selection, remote resolution and video settings, and a
  remote file browser, and an About page that exports a bounded diagnostic ZIP.
- The About page checks `raw.githubusercontent.com/cacr92/CaCrRemote/main`, verifies the signed envelope and
  downloads the package through the configured full proxy; the relocated
  `cacrremote_updater` helper coordinates the macOS installer (administrator
  dialog, maintenance lock, restart) exactly like the C++ updater.
- Saving settings applies the macOS login item; the app starts hosting when an
  identity exists and shows a tray icon (show, settings, quit), hiding the
  window instead of exiting. One instance owns the same per-user `flock` roles
  as the C++ client, and the update helper waits on them after the window
  closes.

Release builds must set `CACRREMOTE_VERSION` and `CACRREMOTE_UPDATE_PUBLIC_KEY`
(the same variables the C++ build uses) so that the compiled signing key and
version match the release manifest; the `cacrremote_updater` binary has to sit
next to the main executable inside the app bundle. The bundle identifier is
`com.cacr92.cacrremote`, the C++ client's, so macOS keeps existing screen
recording and accessibility grants.

Hosting currently requires macOS (ScreenCaptureKit + CGEvent). Windows and
Linux capture/input backends, the privacy overlay, microphone capture and
conversation unlock still follow the platform units.