# CaCrRemote desktop (Tauri)

Tauri 2 shell for the Rust desktop client. The window talks to the ported
business layer in `rust/cacrremote-core` and opens MiniRTC signaling sessions
through `rust/cacrremote-minirtc`; the controlled-host path uses the platform
capture/input backends. Each controller session belongs to one window: the
main window keeps its own session, and DeskHub opens `session-*` windows that
each run an independent session. Session events and focus are routed by window
label, and input commands can mirror to every connected session when group
control is on.

## Run

MiniRTC must be built once (its static library is linked into the shell):

```sh
cd deps/minirtc
xmake config -P . -m release
xmake build -P . minirtc
cd -
```

```sh
cd apps/desktop-tauri/ui
npm ci
npm run build
cd ../src-tauri
cargo run
```

The frontend is React + TypeScript built by Vite. Run `npm test` for the
Vitest unit/component suite and `npm run test:e2e` for the Playwright visual
and end-to-end suite.

Set `MINIRTC_DIR` / `MINIRTC_BUILD_DIR` when the vendored MiniRTC source or its
`build/macosx/arm64/release` output lives elsewhere. The first build compiles
the Tauri runtime. `tauri build` packages the app with the icon set under
`src-tauri/icons`; pass your signing identity through the usual Tauri
environment variables.

## Current surface

- Main window in `ui/` (React + TypeScript + Vite; Vitest for unit/component
  tests, Playwright for visual and end-to-end tests).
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
  while the "remote control" toggle is on. The offscreen keyboard input also
  carries layout-resolved characters and IME commits (`session_text`), choosing
  text or key edges from the host platform and its `supports_text_input` flag.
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
  downloads the package through the configured full proxy; a relocated copy of
  the app executable, started as the update helper, coordinates the macOS
  installer (administrator dialog, maintenance lock, restart) and, on Windows,
  the NSIS install (registry `InstallLocation` check, private staging, UAC,
  maintenance mutex, service stop/restore, restart) exactly like the C++
  updater.
- Saving settings applies the login item (macOS LaunchAgent, Windows logon
  task); the app starts hosting when an
  identity exists and shows a tray icon (show, settings, quit), hiding the
  window instead of exiting. One instance owns the same per-user `flock` roles
  as the C++ client, and the update helper waits on them after the window
  closes.

Release builds must set `CACRREMOTE_VERSION` and `CACRREMOTE_UPDATE_PUBLIC_KEY`
(the same variables the C++ build uses) so that the compiled signing key and
version match the release manifest; the app executable doubles as the update
helper, so the bundle needs no second binary. The bundle identifier is
`com.cacr92.cacrremote`, the C++ client's, so macOS keeps existing screen
recording and accessibility grants.

Hosting works on macOS (ScreenCaptureKit + CGEvent) and Windows (WGC → DXGI →
GDI capture with SendInput injection, text and file clipboard, per-user
autostart, the usbmmidd virtual display for headless hosts, and elevated NSIS
updates). Saving settings applies the login item on both platforms, and an
opt-in daemon (the same binary started with `--mac-daemon` or
`--windows-daemon`) restarts the client after an abnormal exit while a normal
quit, sign-out or power-off disarms it. The Windows service with
lock-screen/secure-desktop access is still being migrated; Linux is not
supported. Microphone capture and conversation
unlock still follow the platform units.