<div align="center">
  <img src="docs/images/cacrremote-banner.svg" width="420" alt="CaCrRemote logo with the icon on the left and a two-tone wordmark on the right" />
  <p>A lightweight, cross-platform remote desktop for computers, browsers, and mobile devices, with DeskHub for viewing and controlling multiple desktops.</p>
  <p><a href="https://github.com/cacr92/CaCrRemote">GitHub</a> · <a href="https://github.com/cacr92/CaCrRemote/releases">Download</a> · <a href="#quick-start">Quick start</a> · <a href="#build">Build guide</a> · <a href="README_ZH.md">中文</a> · <a href="README_RU.md">Русский</a> · <a href="README_JA.md">日本語</a></p>
</div>

<div align="center">

[![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Android%20%7C%20HarmonyOS-blue?style=flat)](#download)

[![Clients](https://img.shields.io/badge/client-Desktop%20%7C%20Mobile-2ea44f?style=flat)](#download)

[![Release](https://img.shields.io/github/v/release/cacr92/CaCrRemote?style=flat)](https://github.com/cacr92/CaCrRemote/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/cacr92/CaCrRemote/build.yml?style=flat&label=build)](https://github.com/cacr92/CaCrRemote/actions/workflows/build.yml)
[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat)](LICENSE)
[![Stars](https://img.shields.io/github/stars/cacr92/CaCrRemote?style=flat&label=stars)](https://github.com/cacr92/CaCrRemote/stargazers)

</div>



## Overview

CaCrRemote connects your computers from desktop, browser, and mobile clients, with a desktop wall for viewing and controlling multiple devices together. It is built on [MiniRTC](https://github.com/cacr92/minirtc) and supports self-hosting.

[Features](#features) · [Download and platforms](#download) · [Build guide](#build) · [Quick start](#quick-start) · [Direct IP](#lan-direct) · [Trusted devices](#trusted-devices) · [Preview](#preview) · [User guide](docs/USER_GUIDE_EN.md) · [Self-hosting](#self-hosting) · [Documentation and feedback](#development)

<a id="features"></a>

## Features

- **Cross-platform access:** control Windows and macOS desktops from computers, browsers, or native Android clients. HarmonyOS PC and mobile clients are in development.
- **Direct IP over LAN:** connect to a desktop from Android, HarmonyOS, or another desktop using an IP address, port, and six-character password without a cloud signaling service. You can change the port, remember passwords, and view recent devices separately by mode.
- **DeskHub:** live multi-device previews, groups, enlarged control, group input, and batch file distribution.
- **Video and audio:** The default desktop setting prefers H.265 when both peers support it and falls back to H.264. You can also select H.264 or AV1. Compatible Windows systems can encode and decode AV1 in hardware. Supported Macs can decode it in hardware. Native mobile clients with hardware HEVC decoding can receive H.265. Web controllers can receive H.265 or AV1 when the browser supports the host’s selected codec, with H.264 as the fallback. Session controls include remote audio, quality, capture rates up to 144 FPS on supported hosts, and remote display resolution.
- **Everyday controls:** monitor switching, keyboard and mouse input, shortcuts, and text clipboard. A dual-pane file browser supports directory navigation, bidirectional file and folder transfers, drag and drop, and transfer management.
- **Trusted devices:** optionally restrict desktop access to trusted device identities in addition to the connection password. Copy and paste pairing information to approve devices before they connect.
- **Deployment:** direct P2P connections, TURN relay, SRTP media encryption, self-hosting, and Windows access before sign-in.

<a id="download"></a>

## Download and platform support

Get a package matching your OS and CPU architecture from [GitHub Releases](https://github.com/cacr92/CaCrRemote/releases).

| Platform | Support and installation |
| --- | --- |
| Windows | **Control + host**. Windows 10+, x64 and x86. Installer and portable packages for both architectures. [Build instructions](docs/BUILD_EN.md#windows). |
| macOS | **Control + host**. macOS 14.0+; x64 / arm64 `.pkg` for Intel / Apple Silicon |
| Android | **Control only**. Android 8.0+, arm64; install the signed APK or build from source |
| HarmonyOS PC (development) | **Control + host**. API 26, arm64; build and sign a HAP with DevEco; physical-device validation is ongoing |
| HarmonyOS phones / tablets (development) | **Control only**. API 20+, arm64; build and sign a HAP with DevEco; physical-device validation is ongoing |
| Web | **Control only**. Requires a separately deployed web client; this repository contains no web client |

This README describes the current development branch. Check the release notes for the features included in your download.

- **macOS:** grant Screen Recording and Accessibility when prompted on first launch. These enable desktop capture and remote keyboard/mouse input. See [permissions](docs/USER_GUIDE_EN.md#installation).
- **HarmonyOS:** requires a signed DevEco build; see the [HarmonyOS guide](apps/harmony/README.md) (Chinese).

<a id="build"></a>

## Build guide

The desktop client uses Xmake. Install Git, Xmake 3.1.1 or newer, and the toolchain and dependencies for your platform, then clone the source:

```bash
git clone https://github.com/cacr92/CaCrRemote.git
cd CaCrRemote
```

- **Desktop:** follow the [Windows](docs/BUILD_EN.md#windows) or [macOS](docs/BUILD_EN.md#macos) steps to configure, build, and run. See the [full build guide](docs/BUILD_EN.md) for packaging, signing, and CI configuration.
- **Rust / Tauri desktop:** the Rust + Tauri 2 rewrite (React + TypeScript UI) lives in [apps/desktop-tauri](apps/desktop-tauri/README.md); see [Rust / Tauri desktop](docs/BUILD_EN.md#rust--tauri-desktop) for build steps.
- **Mobile and HarmonyOS:** [iOS / iPadOS](apps/ios/README.md), [Android](apps/android/README.md), [HarmonyOS phones / tablets](apps/harmony/README.md), and [HarmonyOS PC](apps/harmony/desktop-port/README.md) (Chinese).

<a id="quick-start"></a>

## Quick start

### Connect by device ID

1. **Prepare the host.** Install and run CaCrRemote on the computer to control, select ID mode, and wait for the server-connected status, then find its ID and password under **Local Desktop**.
2. **Connect.** On another computer, enter the host's 9-digit ID and click **Connect**. Native mobile clients can also connect.
3. **Verify the password.** Enter the host's current connection password and wait for the desktop to appear. On desktop, select **Remember password** to reconnect later from **Recent Connections**.

The client defaults to `127.0.0.1:9099`, so deploy the server on the same machine or enter your own server address. For self-hosting, connect both ends to the same service and update the server before upgrading clients. See the [user guide](docs/USER_GUIDE_EN.md#quick-start) for connection steps and the [FAQ](docs/FAQ.md#english) for connection, video, and input problems.

**If your network requires a proxy**, open **Settings → General → Network** on the desktop and select the system proxy or enter an HTTP or SOCKS5 proxy. On phones and tablets, enter a proxy that allows unauthenticated access under **Settings → Server → Network proxy** and enable **Use proxy for remote sessions**. The proxy must allow access to both the signaling service and the TURN relay. [Proxy setup and checks](docs/USER_GUIDE_EN.md#settings)

<a id="lan-direct"></a>

### Connect directly over LAN

1. **Find the address on the host.** With the default **ID and direct IP** setting, click the top-left mode button to see the address and port. If the host is set to **ID connections only**, select the dual mode under **Settings → General → Network** and save. For a LAN-only setup, you can select **IP direct only** there. Saving that setting closes active ID sessions and stops ID signaling.
2. **Enter the address on the controller.** On a desktop, open the Direct IP view. On a phone or tablet, use **Device ID, IP or hostname** on the home screen. Enter the host’s address and select **Connect**. You can use IPv4, IPv6 or a hostname, such as `192.168.1.20:52888`, `[2001:db8::20]:52888` or `home.example.net`. The default port is `52888`.
3. **Enter the direct IP password.** Use the six-character password shown in the host’s Direct IP view. Letters are case-sensitive. Select **Remember password** to reconnect from the Direct IP history.

The LAN or VPN must allow TCP and UDP traffic between the devices. By default the host listens on the same port across all local interfaces. Selecting **ID connections only** and saving disconnects active IP sessions and stops listening for new ones. [Addresses, ports and firewall settings](docs/USER_GUIDE_EN.md#lan-direct)

<a id="trusted-devices"></a>

### Allow only trusted devices (optional)

The desktop trusted-device restriction is **off by default** and applies to both ID and direct IP connections. When enabled, the controller must pass the existing password verification and prove possession of a pairing private key recognized by the host. Knowing the ID and password alone does not satisfy this restriction.

1. **Copy pairing information on the controller.** Open **Settings → General → Privacy → Manage trusted devices**. Under **This device’s pairing info**, click **Copy pairing info**.
2. **Add the controller on the host.** Open the same management dialog, paste the information into **Add a trusted device**, and click **Add**. It is saved immediately, with no second confirmation or prior remote connection required.
3. **Enable the restriction on the host.** Return to settings, select **Only allow trusted devices**, and save. Connect by ID or IP and verify the password as usual.

Pairing information contains only the public key, device name, and ID, with no private key or password. Exchange it through a trusted channel. After adding a device, use **View fingerprint** to compare it with the controller. You can also add the local device; the same public key is not added twice. Trust is one-way: to control each other, add the other device on both computers.

Adding or removing a device takes effect immediately. With the restriction enabled, **Remove trust** disconnects that device’s sessions, and an empty list rejects all controllers. The dialog also lets you add connected controllers that have completed identity verification.

**Compatibility:** Use a recent desktop, Android, or HarmonyOS mobile client with pairing support. On a phone or tablet, copy the pairing information under **Settings → This device’s pairing info** and add it on the host computer. Older clients cannot connect to a host with this restriction enabled.

Before reinstalling, clearing application data, or moving to another computer, see [identity backup and migration](docs/CONNECTIONS.md#backup) (Chinese). An ID and password alone cannot restore a bound desktop identity; a changed identity must be paired again.

<a id="preview"></a>

## Preview

### Desktop client

Local credentials, remote connections, and recent devices share the main window. The top-left controls switch connection modes and open DeskHub.

<p align="center">
  <img src="docs/images/desktop-main-en.png" width="800" alt="CaCrRemote ID mode with the mode switch, local ID, remote connection controls, and recent devices" />
</p>

### Direct IP mode

Select the local IP, edit its port and password, and connect using the other desktop's address. Recent LAN devices have their own list below.

<p align="center">
  <img src="docs/images/desktop-lan-en.png" width="800" alt="CaCrRemote Direct IP mode with local IP and port editing, a six-character password, remote address input, and recent LAN devices" />
</p>

<a id="deskhub"></a>

### DeskHub

Choose **Add → Add by device ID** or **Add → Add by IP** to build a wall of devices. For a LAN host, enter its address and direct IP password. View devices by group, click a preview to enlarge it, and take control when needed. Batch actions include connecting, muting, and sending files.

<p align="center">
  <img src="docs/images/desktop-deskhub-en.png" width="960" alt="DeskHub with six remote desktops and its management toolbar" />
</p>

Group control sends input to all connected devices; closing DeskHub disconnects all remote connections. See the [DeskHub user guide](docs/USER_GUIDE_EN.md#deskhub) for exact scopes and controls.

### Dual-pane file transfers

Open file transfer from the session toolbar to browse local and remote directories side by side. Send selected files or folders, or drag them between panes; the task list shows progress and lets you cancel unfinished transfers. Remote directory browsing requires a compatible host.

<p align="center">
  <img src="docs/images/desktop-files-en.png" width="960" alt="Dual-pane file transfer with local and remote paths, file lists, send controls, and a transfer task" />
</p>

<a id="session"></a>
<a id="settings"></a>

## Session controls and settings

On a desktop controller, select a monitor tab in the title bar to switch remote screens. Use the tab’s detach button to view and control that monitor in a separate window. Closing the window returns the tab to the main window. The session toolbar also shows network statistics and lets you toggle the privacy screen.

To use your microphone in a meeting or recording app on the host, click the microphone button in the desktop session toolbar or select **Share microphone** from the floating menu on Android or HarmonyOS. Sharing starts off in each session. One controller at a time can share its microphone with a host. [Microphone setup for Windows and macOS hosts](docs/USER_GUIDE_EN.md#microphone-forwarding)

For Windows and macOS hosts, **Video settings → Resolution** selects a mode supported by the current remote display without reconnecting. Desktop and native mobile controllers remember confirmed choices and reapply them on reconnection when still supported. When the last controller disconnects, the host restores the display mode used before the first change in that connection period.

<p align="center">
  <img src="docs/images/desktop-stream-video-settings-en.png" width="960" alt="Session video settings: quality, frame rate, remote display resolution, and video preference" />
</p>

- [Session controls](docs/USER_GUIDE_EN.md#session): toolbar, text clipboard, received files, and privacy screens.
- [Client settings and updates](docs/USER_GUIDE_EN.md#settings): general options, DeskHub video settings, and version checks.
- [DeskHub guide](docs/deskhub.md) (Chinese): organize devices, use group control, distribute files, and reduce bandwidth use.

<a id="mobile"></a>

## Mobile and HarmonyOS

On Android and HarmonyOS phones and tablets, open the floating session menu to use **Native touch** with a compatible host. Pinching then zooms inside a remote app that supports the gesture. **Game mode** provides a configurable stick and action buttons. See [mobile input modes and host requirements](docs/USER_GUIDE_EN.md#mobile-input).

<a id="android"></a>

### Android

The native controller supports touch, external keyboards and mice, monitor switching, file transfers, text clipboard, and video settings. By default, switching apps opens Picture in Picture when available. You can turn this off in Settings. When Picture in Picture is inactive, the client tries to keep the session connected with a foreground service and notification. Use the floating menu to toggle the computer’s privacy screen. Android phones and tablets cannot currently act as hosts.

[User guide](docs/USER_GUIDE_EN.md#android) · [Build from source](apps/android/README.md) (Chinese)

<a id="harmonyos"></a>

### HarmonyOS (development)

The PC client acts as both controller and host, sharing the desktop UI and DeskHub. Phones and tablets use a native ArkUI controller with touch, external input devices, monitors, text clipboard, and file transfers. PC screen capture and input control require system authorization. Physical-device and long-session validation are ongoing.

[Usage and limits](docs/USER_GUIDE_EN.md#harmonyos) · [Build and signing](apps/harmony/README.md) · [PC guide](apps/harmony/desktop-port/README.md) · [Mobile features](apps/harmony/MOBILE_PARITY.md) (platform guides in Chinese)

<a id="windows-service"></a>

## Unattended and headless access

- **Windows:** CaCrRemote Service supports lock screens, sign-in, and secure desktops. Enable **Auto Start** in an installed Release build to connect before sign-in. In ID mode the same ID and password work before and after sign-in. In **IP direct only** mode, use the host’s LAN address, port and direct IP password, even if it has never obtained a device ID. After sign-in, the client starts in the system tray, and the existing remote connection continues. Portable and Debug builds do not offer this switch. Without a monitor, the host attempts to prepare a virtual display and restore a previously recorded resolution. See the [Windows unattended guide](docs/USER_GUIDE_EN.md#windows-service) for capabilities, limits, and commands.
- **macOS:** CaCrRemote can automatically create a virtual display on a signed-in Mac with no monitor attached. This feature is built into CaCrRemote and uses code adapted from [Snug 2.8.0](https://github.com/zephyr4123/snug/tree/v2.8.0).

<a id="self-hosting"></a>

## Self-hosting

Host your own signaling and TURN services, then enable them under **Settings → General → Self-Hosted Config**. Both the controller and host must use the same service.

[Deployment guide](docs/SELF_HOSTING_EN.md) · [Client setup](docs/USER_GUIDE_EN.md#self-hosting)

<a id="development"></a>

## Documentation and feedback

- [Documentation index](docs/README.md) (Chinese): find help by task.
- [User guide](docs/USER_GUIDE_EN.md): installation, connections, session controls, settings, and unattended access.
- [FAQ](docs/FAQ.md#english): connection failures, blank video, permissions, and received files.
- [Connections and trusted devices](docs/CONNECTIONS.md) (Chinese): connection modes, pairing, and identity migration.
- [Client updates](docs/UPDATER.md) (Chinese): check, install, and recover from update failures.
- [Build from source](docs/BUILD_EN.md): dependencies, compilation, packaging, and signing.
- [Architecture and integration](docs/README.md#构建与集成) (Chinese): GUI and connection architecture, and platform support.
- [Versions and releases](docs/VERSIONING.md) (Chinese): component version synchronization, release numbering, and update manifests.

On a desktop, open **Main menu → Feedback & suggestions → Export diagnostic logs**. For ID connection issues on Android or HarmonyOS mobile, open **Settings → About** to copy the diagnostic ID or the last error details. Include the time of the failure, both operating systems and client versions, the connection mode, and steps to reproduce. Review logs and screenshots for private information before sharing. [Report an issue](https://github.com/cacr92/CaCrRemote/issues) · [Desktop diagnostic logs](docs/USER_GUIDE_EN.md#feedback)

<a id="sponsor"></a>

## Acknowledgements and license

Thanks to [HelloGitHub](https://hellogithub.com/), [Ruanyf Weekly](https://github.com/ruanyf/weekly), and the [LinuxDo](https://linux.do) community for featuring CaCrRemote and contributing feedback.

Copyright (c) 2026 JUNKUN DI.

CaCrRemote is licensed under [GPL-3.0-only](LICENSE). See the [Privacy Policy](PRIVACY.md#english).

### Code signing policy

Windows releases built from this repository can be signed through SignPath.io; configure the project and secrets in your repository.

**Windows code signing is configured through [SignPath.io](https://signpath.io/); availability depends on your SignPath project and certificate.**

- **Committers and reviewers:** [cacr92](https://github.com/cacr92)
- **Approvers:** [cacr92](https://github.com/cacr92)
