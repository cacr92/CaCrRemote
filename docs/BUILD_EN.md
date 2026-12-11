# Build from source

[Back to README](../README.md) · [中文](BUILD.md)

Build dependencies, configuration, packaging, and signing are organized by platform below. Prebuilt packages are available from [downloads](../README.md#download).

After cloning, run build and packaging commands from the repository root. The [root Xmake project](../xmake.lua) and [CI workflow](../.github/workflows/build.yml) define the build configuration. `1.7.9` is an example version for local builds; change both the embedded version and the packaging argument together so the app and package versions match.

## Build requirements

The default configuration builds the desktop client.

- Git, [Xmake](https://xmake.io/guide/quick-start.html) (3.1.1 or newer for both desktop and mobile), and the platform toolchain listed below.
- The desktop uses Rust 1.90+, Node.js 20+ and Tauri CLI 2.x; MiniRTC's C++ dependencies (libnice, OpenSSL, libdatachannel, openh264, dav1d, SVT-AV1, and others) are still fetched and built by Xmake. The first build downloads tools and source archives.
- Generating the Rust bindings needs libclang (provided by Xcode on macOS; install LLVM on Windows).

## Rust / Tauri desktop

`apps/desktop-tauri` is the Rust + Tauri 2 desktop client (React + TypeScript frontend); its business layer and platform backends live under `rust/`, with progress tracked in [`rust/MAP.md`](../rust/MAP.md). MiniRTC is linked as a static library (a DLL on Windows), so build it first; the root project already includes `deps/minirtc`:

```bash
xmake f -p macosx -a arm64 -m release --USE_CUDA=false -y
xmake b -vy minirtc
```

Then build the frontend and the desktop shell:

```bash
cargo install tauri-cli --version "^2" --locked   # first time only
cd apps/desktop-tauri/ui
npm ci
npm run build
cd ../src-tauri
cargo tauri build --bundles app
```

For development, run `npm run dev` (Vite on 127.0.0.1:1420) and `cargo tauri dev` in two terminals. Frontend tests: `npm test` (Vitest) and `npm run test:e2e` (Playwright).

When running `cargo build` / `cargo test` directly, point `MINIRTC_BUILD_DIR` at the MiniRTC output directory (`build/macosx/<arch>/release` for the root project, `deps/minirtc/build/macosx/<arch>/release` for a standalone build); `MINIRTC_DIR` overrides the source location. Release builds set `CACRREMOTE_VERSION` and `CACRREMOTE_UPDATE_PUBLIC_KEY`; the main executable doubles as the macOS installer helper when started with `--coordinate` / `--install`, so the signed update check and installer work. Windows host backends already capture through Windows Graphics Capture with a GDI fallback, inject input through SendInput, and provide the virtual display, Windows service, lock-screen/secure-desktop control and unattended host; service and unattended runtime behavior still needs validation on real Windows machines.

## Windows

Install Visual Studio 2022 with the **Desktop development with C++** workload, Windows SDK, LLVM (libclang for bindgen), Node.js 20+, Rust 1.90+ and Xmake. Windows x64 builds use clang-cl for libyuv to enable SIMD conversion and scaling; the Rust application still uses MSVC. In a developer PowerShell, run:

```powershell
git clone https://github.com/cacr92/CaCrRemote.git
cd CaCrRemote
rustup target add x86_64-pc-windows-msvc
xmake f -p windows -a x64 -m release --USE_CUDA=false -y
xmake b -vy minirtc
$env:MINIRTC_BUILD_DIR = "$PWD\build\windows\x64\release"
$env:CARGO_TARGET_DIR = "$PWD\build\rust-target"
$env:CACRREMOTE_VERSION = "1.7.9"
cd apps\desktop-tauri\ui
npm ci
npm run build
cd ..\src-tauri
cargo tauri build --no-bundle --target x86_64-pc-windows-msvc
cd ..\..\..
```

The output is `build\rust-target\x86_64-pc-windows-msvc\release\CaCrRemote.exe` plus `minirtc.dll`. Windows builds MiniRTC as a DLL, so its dependencies stay off Rust's final link line. For 32-bit builds, replace `x86_64-pc-windows-msvc` with `i686-pc-windows-msvc`, `-a x64` with `-a x86`, and run `rustup target add i686-pc-windows-msvc` first.

Installer packaging requires NSIS with `makensis` on `PATH`. Driver and script resources live in [packaging/windows/resources](../packaging/windows/resources):

```powershell
.\packaging\windows\pkg.ps1 -Version 1.7.9 -Arch x64 -ReleaseDir build\rust-target\x86_64-pc-windows-msvc\release
.\packaging\windows\pkg.ps1 -Version 1.7.9 -Arch x64 -ReleaseDir build\rust-target\x86_64-pc-windows-msvc\release -Portable
```

The outputs are `packaging\windows\cacrremote-win-x64-1.7.9.exe` and `cacrremote-win-x64-portable-1.7.9.zip`. The installer reuses an existing Amyuni virtual display driver and VB-CABLE and prepares drivers through `CaCrRemote.exe --install-display-driver` / `--install-audio-driver`; only a usbmmidd driver CaCrRemote installed is removed on uninstall. The uninstall page can delete `%APPDATA%\CaCrRemote` (settings, identity, trusted devices) and `%LOCALAPPDATA%\CaCrRemote` (cache, logs). The portable build runs after extraction; install the drivers yourself. The Tauri interface needs the Microsoft Edge WebView2 Runtime, included in Windows 11 and required as a separate install on some Windows 10 systems.

The build workflow uploads installers and portable ZIPs for both x86 and x64. Desktop version tags publish the artifacts to GitHub Releases and commit the updated `version.json` back to the default branch.

The manual `sign_windows_test` option submits both installers for test signing. Before using it for both architectures, sync the SignPath project's artifact configuration with the [repository XML](../packaging/windows/signpath-installer.xml) so it accepts the `arch` and `version` parameters.

## macOS

Install Xcode and its command-line tools, Node.js 20+, Rust 1.90+, Tauri CLI and Xmake, then run:

```bash
git clone https://github.com/cacr92/CaCrRemote.git
cd CaCrRemote
xmake f -p macosx -a arm64 -m release --target_minver=14.0 --USE_CUDA=false -y
xmake b -vy minirtc
export MINIRTC_BUILD_DIR="$PWD/build/macosx/arm64/release"
export CARGO_TARGET_DIR="$PWD/build/rust-target"
export CACRREMOTE_VERSION=1.7.9
(cd apps/desktop-tauri/ui && npm ci && npm run build)
(cd apps/desktop-tauri/src-tauri && cargo tauri build --bundles app)
```

For Intel, use `-a x86_64` and the matching output path. The current CI sets macOS 14.0 as the minimum target for both architectures. Check the [workflow](../.github/workflows/build.yml) for its Xcode/SDK versions. Package with the script matching your architecture:

```bash
# Apple Silicon
./packaging/macos/pkg_arm64.sh 1.7.9
# Intel
./packaging/macos/pkg_x64.sh 1.7.9
```

The scripts read the Tauri bundle from `${CARGO_TARGET_DIR:-apps/desktop-tauri/src-tauri/target}/release/bundle/macos/CaCrRemote.app` (override with `CACRREMOTE_APP_BUNDLE`) and create an `.app` and `.pkg` with the virtual microphone. Release updates can normally retain Screen Recording, Accessibility and other grants when they use Developer ID signing from the same team, the same bundle ID and compatible code signing requirements. Use a consistent application path when testing host functionality.

Developer ID installers inspect the old app in `preinstall`. For unsigned or ad-hoc builds, they atomically record a migration marker at `/Library/Application Support/CaCrRemote/permission-migration.json` on the target volume; the marker supports offline target volumes and users who log in later, and a failure to record it never blocks installation. The Rust build consumes the marker at startup: it checks Accessibility and Screen Recording for the marker's migration id, prompts for access where missing and records progress; if migration fails, the Settings page's system-permission panel shows the state and offers a retry. If macOS still asks again, grant access in System Settings → Privacy & Security. For stale grants from earlier installations or changes between certificate signing identities, see [macOS permission repair](FAQ.md#repair-macos-permissions).

### Developer ID signing and notarization

By default, packaging uses ad-hoc app signatures and leaves the installer unsigned for local development. For distribution, install both `Developer ID Application` and `Developer ID Installer` certificates and their private keys from the same team in your keychain. Configure their full names and your team ID:

```bash
export CACRREMOTE_MACOS_SIGN_IDENTITY='Developer ID Application: Your Organization (TEAMID)'
export CACRREMOTE_MACOS_INSTALLER_IDENTITY='Developer ID Installer: Your Organization (TEAMID)'

# One-time setup: enter your Apple ID and app-specific password when prompted.
xcrun notarytool store-credentials cacrremote-notary --team-id TEAMID
export CACRREMOTE_MACOS_NOTARY_PROFILE=cacrremote-notary

# Build in release mode first, as above. Use pkg_x64.sh for Intel.
./packaging/macos/pkg_arm64.sh 1.7.9
```

The scripts sign the app bundle (and any bundled Frameworks), enable Hardened Runtime with secure timestamps and required resource entitlements, and sign the `.pkg` using the Installer certificate. When a notary profile is configured, they submit to Apple, staple only an `Accepted` result, and verify Gatekeeper assessment. Without a profile, the result is signed but not notarized. Signing and notarization do not replace user consent for Screen Recording, Accessibility or other protected resources.

To notarize an existing signed installer separately:

```bash
CACRREMOTE_MACOS_NOTARY_PROFILE=cacrremote-notary \
  bash packaging/macos/notarize_pkg.sh cacrremote-macos-arm64-1.7.9.pkg
```

After a successful upload, the submission ID is printed immediately and saved in `.notary-submit.json`. The result and log are saved next to the installer as `.notary.json` and `.notary-log.json`. Failure or timeout stops packaging and preserves the artifact and submission ID. The default wait is 30 minutes; override it with `CACRREMOTE_MACOS_NOTARY_TIMEOUT`. After a timeout, resume waiting with `xcrun notarytool wait <submission-id> --keychain-profile cacrremote-notary`; after confirming `Accepted`, run `xcrun stapler staple <package>`, `xcrun stapler validate <package>` and `spctl --assess --type install --verbose=2 <package>`.

If accelerated uploads time out, set `CACRREMOTE_MACOS_NOTARY_S3_ACCELERATION=false` to retry using the standard S3 upload endpoint; the default is `true`. A failed upload may still allocate a submission record at Apple, so check `xcrun notarytool history --keychain-profile cacrremote-notary` before retrying.

Set `CACRREMOTE_MACOS_KEYCHAIN` to use a custom keychain containing both signing identities and the notary profile. Never commit private keys, P12 files or passwords. See Apple's [Developer ID certificate guide](https://developer.apple.com/help/account/certificates/create-developer-id-certificates/) and [notarization requirements](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).

### Signing and notarization in GitHub Actions

The [Build and Release workflow](../.github/workflows/build.yml) automatically signs, notarizes and staples macOS installers for `v*` release tags. Manual runs can enable `sign_macos`; branch builds triggered by a version change and unchecked manual runs retain ad-hoc signing. Each architecture is processed on its own runner. Signed builds upload their normal artifacts only after notarization and Gatekeeper verification succeed; missing secrets or notarization failures block publication.

In **Keychain Access → My Certificates**, export the `Developer ID Application` and `Developer ID Installer` identities **with their private keys** into two `.p12` files, using the same export password for both. A `.cer` file alone is insufficient. Keep these files outside the repository, for example `~/Downloads/cacrremote-application.p12` and `~/Downloads/cacrremote-installer.p12`.

Add these repository secrets under **Settings → Secrets and variables → Actions → New repository secret**:

| Secret | Value |
| --- | --- |
| `MACOS_APP_CERTIFICATE_P12_BASE64` | Base64 of the Application certificate/private-key `.p12` |
| `MACOS_INSTALLER_CERTIFICATE_P12_BASE64` | Base64 of the Installer certificate/private-key `.p12` |
| `MACOS_P12_PASSWORD` | Shared export password for both `.p12` files |
| `APPLE_ID` | Apple account email with access to the developer team |
| `APPLE_APP_SPECIFIC_PASSWORD` | App-specific password generated for notarization |
| `APPLE_TEAM_ID` | The 10-character team ID of both certificates |

Run these commands separately and paste each clipboard value into its corresponding Base64 secret. Save the first secret before running the second command:

```bash
base64 -i "$HOME/Downloads/cacrremote-application.p12" | pbcopy
base64 -i "$HOME/Downloads/cacrremote-installer.p12" | pbcopy
```

Your local `cacrremote-notary` profile does not synchronize to GitHub runners. The workflow recreates it in a temporary keychain, selects valid identities matching the team ID, allows signing tools to access only those imported keys without interactive prompts, and deletes signing/notarization credentials at the end of the job. No extra keychain password secret or provisioning profile is required for the current Developer ID distribution setup.

After committing and pushing the workflow and supporting scripts, first run it manually with `desktop_version` set and `sign_macos` enabled. Confirm that `Notarize and staple macOS installer` succeeds for both ARM64 and Intel before pushing a release tag.

CI waits up to 60 minutes for notarization. If Apple is still processing, the job fails and blocks publication, while preserving `macos-pending-notarization-*` installer artifacts and `macos-notarization-*` JSON diagnostics for 14 days. Download them and use the saved submission ID as described above to resume checking and staple the package without uploading it again. Pending artifacts are not completed notarized releases.

## Common build options

MiniRTC's C++ options are passed to `xmake f`:

```text
--USE_CUDA=true/false: Enable CUDA hardware codec acceleration, disabled by default
--MINIRTC_ENABLE_AOM=true/false: Build the optional libaom backend, disabled by default. AV1 software fallback uses SVT-AV1 and dav1d.

# Example
xmake f -p macosx -a arm64 -m release --USE_CUDA=true -y
xmake b -vy minirtc
```

The Rust / Tauri desktop shell reads these environment variables at build and packaging time:

```text
MINIRTC_DIR: MiniRTC source directory, default deps/minirtc
MINIRTC_BUILD_DIR: directory containing libminirtc.a / minirtc.dll
CARGO_TARGET_DIR: Rust build output directory
CACRREMOTE_VERSION: version embedded in the app, default 0.0.0
CACRREMOTE_UPDATE_PUBLIC_KEY: optional Ed25519 update verification key, 64 lowercase hex characters; empty by default, disabling in-app update installation
CACRREMOTE_MACOS_SIGN_IDENTITY / CACRREMOTE_MACOS_INSTALLER_IDENTITY / CACRREMOTE_MACOS_NOTARY_PROFILE: macOS packaging, signing and notarization
```

<a id="update-public-key"></a>

### Update public key (optional)

`CACRREMOTE_UPDATE_PUBLIC_KEY` is embedded in the desktop client at build time to verify Ed25519 signatures on update manifests. Your own builds can omit it: the app still builds, runs, and checks for new versions, but only offers manual downloads without in-app update installation.

For in-app update installation, export the variable before building the Tauri shell, with the placeholder replaced by your actual public key:

```sh
export CACRREMOTE_UPDATE_PUBLIC_KEY="<64 lowercase hex characters>"
(cd apps/desktop-tauri/src-tauri && cargo tauri build)
```

The value must encode a 32-byte Ed25519 public key as 64 lowercase hexadecimal characters. A nonempty value with an invalid format makes update checks fail. Update manifests must be signed with the matching private key, and the installation must meet the other updater requirements, including a supported installation location. Portable builds always use manual downloads.

GitHub Actions reads `CACRREMOTE_UPDATE_PUBLIC_KEY` from repository variables. The matching private key is needed only when signing release manifests. See [updater build and release](UPDATER.md#升级器构建与发布) for key generation, manifest signing, and installation requirements.

<a id="build-without-cuda"></a>

## Build with CUDA on Windows without the toolkit

For **Windows developers without a CUDA environment** installed, run the following command to install the CUDA build environment:

```powershell
xmake require -vy "cuda 12.6.3"
```

After the installation is complete, execute:

```powershell
xmake require --info "cuda 12.6.3"
```

Find the `installdir` field in the output.

From the output above, locate the CUDA installation directory — this is the path pointed to by installdir.
Add this path to your system environment variable CUDA_PATH, or set it in the terminal using:

```powershell
$env:CUDA_PATH = "C:\path\to\cuda_installdir"
```

Then re-run:

```powershell
xmake f -p windows -a x64 -m release --USE_CUDA=true -y
xmake b -vy minirtc
```

### Connection issues at runtime

A disconnected status can result from network, server configuration, or certificate trust problems. See the [FAQ](FAQ.md#english) and [self-hosted TLS guide](SELF_HOSTING_EN.md) before changing the installation.

## About Xmake

### Installing Xmake

You can install Xmake using one of the following methods:

Using curl:

```bash
curl -fsSL https://xmake.io/shget.text | bash
```

Using wget:

```bash
wget https://xmake.io/shget.text -O - | bash
```

Using powershell:

```powershell
irm https://xmake.io/psget.text | iex
```

### Build Options

```text
# Select Debug; replace debug with release for a Release build
xmake f -m debug

# Optional build parameters
-r : Rebuild the target
-v : Show detailed build logs
-y : Automatically confirm prompts

# Example
xmake b -vy minirtc
```

For more information, please refer to the [official Xmake documentation](https://xmake.io/guide/quick-start.html).

## iOS / iPadOS

The native client has a separate Xcode project. Run it on an arm64 iPhone or iPad with iOS 16+ or in the iOS simulator on an Apple Silicon Mac. See the [iOS development guide](../apps/ios/README.md) for build and media/file-transfer checks.

[iOS CI](../.github/workflows/build-ios.yml) runs on relevant pull requests, from the main workflow, or manually. It builds for physical devices, verifies the arm64 architecture, version, source metadata and privacy declarations, and packages the unsigned app and debug symbols in a ZIP. Sign this build before installing it on a device.

## Refreshing screenshots

The README screenshots come from the current Tauri + React interface; start it with `npm run dev` and capture at the same sizes when updating them.

## Android

The native controller is a separate Gradle project in `apps/android`, targeting Android 8.0+ arm64 with SDK 36, NDK r28c, and Xmake 3.1.1 or newer. See the [Android development guide](../apps/android/README.md) for APK builds, installation, and emulator tests.

[Android CI](../.github/workflows/build-android.yml) runs on relevant pull requests, from the main workflow, or manually. It uploads a Debug APK signed with a temporary debug key and an unsigned Release APK. It checks the package name, version, arm64 architecture, 16 KB alignment, privacy policy, source metadata and Debug signature. Run lint, unit tests and device tests locally as needed.

Both combined and standalone Android tag releases use the [signing workflow](../.github/workflows/sign-android.yml) to publish an installable Release APK. To install the unsigned CI artifact yourself, follow the [Release signing instructions](../apps/android/README.md#release-签名) first.
