# 从源码构建

[返回 README](../README_ZH.md) · [English](BUILD_EN.md)

下文按平台介绍依赖、编译参数、打包和签名。安装包见 [下载页面](../README_ZH.md#download)，版本同步和发布编号见 [版本管理](VERSIONING.md)。

克隆仓库后，构建和打包命令均在仓库根目录执行。构建依赖与参数以 [根 Xmake 配置](../xmake.lua) 和 [CI 工作流](../.github/workflows/build.yml) 为准。`1.7.9` 仅为本地构建示例版本号；调整时请同步修改配置命令与打包参数，避免程序内版本号与安装包不一致。

## 构建依赖

默认只构建桌面客户端。

- Git、[Xmake](https://xmake.io/guide/quick-start.html)（桌面端和移动端均要求 3.1.1 或更新版本）及下文对应平台的编译工具链。
- 桌面端使用 Rust 1.90+、Node.js 20+ 与 Tauri CLI 2.x；MiniRTC 的 C++ 依赖（libnice、OpenSSL、libdatachannel、openh264、dav1d、SVT-AV1 等）仍由 Xmake 下载和编译。首次构建需要下载工具与源码。
- 构建 Rust 绑定时需要 libclang（macOS 由 Xcode 提供，Windows 可安装 LLVM）。

## Rust / Tauri 桌面端

`apps/desktop-tauri` 是 Rust + Tauri 2 桌面端（React + TypeScript 前端），业务层与平台后端位于 `rust/`，迁移进度见 [`rust/MAP.md`](../rust/MAP.md)。MiniRTC 以静态库（Windows 为 DLL）链接，先编译它；根工程已包含 `deps/minirtc`：

```bash
xmake f -p macosx -a arm64 -m release --USE_CUDA=false -y
xmake b -vy minirtc
```

然后构建前端和桌面壳：

```bash
cargo install tauri-cli --version "^2" --locked   # 仅首次
cd apps/desktop-tauri/ui
npm ci
npm run build
cd ../src-tauri
cargo tauri build --bundles app
```

开发时在两个终端分别运行 `npm run dev`（Vite，127.0.0.1:1420）和 `cargo tauri dev`。前端测试：`npm test`（Vitest）与 `npm run test:e2e`（Playwright）。

直接运行 `cargo build` / `cargo test` 时需把 `MINIRTC_BUILD_DIR` 指向 MiniRTC 输出目录（根工程为 `build/macosx/<arch>/release`；`deps/minirtc` 独立构建为 `deps/minirtc/build/macosx/<arch>/release`），可用 `MINIRTC_DIR` 覆盖源码位置。发布构建设置 `CACRREMOTE_VERSION` 与 `CACRREMOTE_UPDATE_PUBLIC_KEY`；主程序以 `--coordinate` / `--install` 参数兼任 macOS 安装助手，更新检查与签名校验才会生效。Windows 平台后端已接通 WGC 采集（GDI 回退）、SendInput 输入、虚拟显示、Windows 服务、锁屏/安全桌面远控与无人值守主机；服务和无人值守的运行时行为仍需 Windows 实机验证。

## Windows

安装 Visual Studio 2022 的“使用 C++ 的桌面开发”工作负载、Windows SDK、LLVM（为绑定生成提供 libclang）、Node.js 20+、Rust 1.90+ 与 Xmake。x64 的 libyuv 使用 clang-cl 编译；Rust 主程序仍使用 MSVC。在开发者 PowerShell 中执行：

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

输出为 `build\rust-target\x86_64-pc-windows-msvc\release\CaCrRemote.exe` 与 `minirtc.dll`。Windows 版 MiniRTC 构建为 DLL，因此依赖库不需要出现在 Rust 的最终链接命令中。构建 32 位版本时，把 `x86_64-pc-windows-msvc` 换成 `i686-pc-windows-msvc`、`-a x64` 换成 `-a x86`，并先执行 `rustup target add i686-pc-windows-msvc`。

制作安装版需要 NSIS（确保 `makensis` 在 `PATH` 中）。驱动与脚本资源位于 [packaging/windows/resources](../packaging/windows/resources)：

```powershell
.\packaging\windows\pkg.ps1 -Version 1.7.9 -Arch x64 -ReleaseDir build\rust-target\x86_64-pc-windows-msvc\release
.\packaging\windows\pkg.ps1 -Version 1.7.9 -Arch x64 -ReleaseDir build\rust-target\x86_64-pc-windows-msvc\release -Portable
```

产物为 `packaging\windows\cacrremote-win-x64-1.7.9.exe` 与 `cacrremote-win-x64-portable-1.7.9.zip`。安装程序复用系统已有的 Amyuni 虚拟显示驱动与 VB-CABLE，安装时通过 `CaCrRemote.exe --install-display-driver` / `--install-audio-driver` 准备驱动；只有 CaCrRemote 自己安装的 usbmmidd 会在卸载时移除。卸载页可勾选删除 `%APPDATA%\CaCrRemote`（配置、身份、可信设备）与 `%LOCALAPPDATA%\CaCrRemote`（缓存、日志）。便携版解压后直接运行，驱动需自行安装。Tauri 界面依赖 Microsoft Edge WebView2 Runtime：Windows 11 自带，Windows 10 需预装。

构建工作流分别上传 x86 和 x64 的安装包与便携包。桌面版本标签会将产物发布到 GitHub Release，并把更新后的 `version.json` 提交回默认分支。

手动勾选 `sign_windows_test` 会分别提交两个安装程序进行测试签名。首次使用双架构签名时，将 SignPath 项目的制品配置同步为[仓库中的 XML](../packaging/windows/signpath-installer.xml)，以接受 `arch` 和 `version` 参数。

## macOS

安装 Xcode 及其命令行工具、Node.js 20+、Rust 1.90+、Tauri CLI 与 Xmake，然后执行：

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

Intel 构建把 `-a arm64` 与输出路径改为 `x86_64`。当前 CI 对两种架构均设置 macOS 14.0 为最低目标版本，使用的 Xcode/SDK 版本见 [CI 工作流](../.github/workflows/build.yml)。打包时按架构执行一个脚本：

```bash
# Apple Silicon
./packaging/macos/pkg_arm64.sh 1.7.9
# Intel
./packaging/macos/pkg_x64.sh 1.7.9
```

脚本默认读取 `${CARGO_TARGET_DIR:-apps/desktop-tauri/src-tauri/target}/release/bundle/macos/CaCrRemote.app`，可用 `CACRREMOTE_APP_BUNDLE` 指定其他位置，并生成包含虚拟麦克风的 `.app` 和 `.pkg`。正式版本持续使用同一团队的 Developer ID 签名、相同 Bundle ID 及兼容的签名要求时，正常升级通常可以沿用录屏、辅助功能等授权。测试被控能力时请使用固定路径下的应用包。

Developer ID 安装包的 `preinstall` 会检查覆盖前的旧应用。检测到未签名或 ad-hoc 的 CaCrRemote 时，把迁移标记原子写入目标卷的 `/Library/Application Support/CaCrRemote/permission-migration.json`，标记支持离线卷安装和稍后登录的其他用户；迁移失败不会阻止安装。Rust 版启动时会读取并消费该标记：按标记的迁移代号逐项检查辅助功能与录屏授权，未授权时弹出系统请求并记录进度；迁移失败时设置页“系统权限”面板会显示状态并提供重试。若系统仍要求重新授权，可在“系统设置 → 隐私与安全性”中手动开启。已完成安装后遗留的异常授权、更换证书签名身份等情况，参照 [macOS 权限排查](FAQ.md#macos-有连接但黑屏或无法操作键鼠)。

### Developer ID 签名与公证

默认打包对应用使用 ad-hoc 签名，不签名安装包，适用于本地开发。对外分发时，需要在钥匙串安装同一团队的 `Developer ID Application`、`Developer ID Installer` 证书及对应私钥，并设置以下环境变量（替换证书名称与团队 ID）：

```bash
export CACRREMOTE_MACOS_SIGN_IDENTITY='Developer ID Application: Your Organization (TEAMID)'
export CACRREMOTE_MACOS_INSTALLER_IDENTITY='Developer ID Installer: Your Organization (TEAMID)'

# 仅首次配置：按提示输入 Apple ID 和 App 专用密码，保存到本机钥匙串。
xcrun notarytool store-credentials cacrremote-notary --team-id TEAMID
export CACRREMOTE_MACOS_NOTARY_PROFILE=cacrremote-notary

# 先完成上面的 release 编译；Intel 改用 pkg_x64.sh。
./packaging/macos/pkg_arm64.sh 1.7.9
```

脚本签署应用包（以及包内可能存在的 Frameworks），启用 Hardened Runtime、安全时间戳及所需资源权限，再使用 Installer 证书签署 `.pkg`。配置公证 Profile 后会提交 Apple 公证，仅在返回 `Accepted` 后附加票据并校验 Gatekeeper。未配置 Profile 时只生成已签名但未公证的安装包；签名与公证不代替用户对屏幕录制、辅助功能等权限的授权。

已有签名安装包可以单独提交公证：

```bash
CACRREMOTE_MACOS_NOTARY_PROFILE=cacrremote-notary \
  bash packaging/macos/notarize_pkg.sh cacrremote-macos-arm64-1.7.9.pkg
```

上传成功后会立即显示提交 ID，并保存 `.notary-submit.json`；公证结果及日志保存在安装包旁的 `.notary.json`、`.notary-log.json` 文件中。失败或超时会终止打包并保留产物及提交 ID。默认等待 30 分钟，可用 `CACRREMOTE_MACOS_NOTARY_TIMEOUT` 调整。超时后可用 `xcrun notarytool wait <提交ID> --keychain-profile cacrremote-notary` 继续等待，确认 `Accepted` 后执行 `xcrun stapler staple <安装包>`、`xcrun stapler validate <安装包>` 和 `spctl --assess --type install --verbose=2 <安装包>`。

若加速上传出现连接超时，可设置 `CACRREMOTE_MACOS_NOTARY_S3_ACCELERATION=false`，使用普通 S3 上传通道重试；默认值为 `true`。上传失败也可能已在 Apple 端创建记录，重试前先用 `xcrun notarytool history --keychain-profile cacrremote-notary` 检查提交历史。

自定义钥匙串可通过 `CACRREMOTE_MACOS_KEYCHAIN` 指定，证书私钥与公证 Profile 都需要存放在该钥匙串。不要将私钥、P12 文件或密码提交到仓库。苹果说明：[Developer ID 证书](https://developer.apple.com/help/account/certificates/create-developer-id-certificates/)、[公证要求](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)。

### GitHub Actions 自动签名与公证

[Build and Release 工作流](../.github/workflows/build.yml) 对 `v*` 发布标签自动启用 macOS 签名、公证与票据附加；手动运行时可勾选 `sign_macos`。版本号变化引起的分支构建及未勾选的手动构建沿用 ad-hoc 签名。两种架构均在各自 runner 上完成处理，只有公证及 Gatekeeper 校验成功的签名构建才上传正式产物；缺少 Secrets 或公证失败会阻止发布。

先在本机“钥匙串访问 → 我的证书”中，分别将 `Developer ID Application` 和 `Developer ID Installer` **连同对应私钥**导出为两个 `.p12` 文件，并为这两个文件设置相同的导出密码。只有 `.cer` 证书文件不能用于 CI 签名。文件保存在工程之外，例如 `~/Downloads/cacrremote-application.p12` 和 `~/Downloads/cacrremote-installer.p12`。

在 GitHub 仓库 **Settings → Secrets and variables → Actions → New repository secret** 中配置：

| Secret | 内容 |
| --- | --- |
| `MACOS_APP_CERTIFICATE_P12_BASE64` | Application 证书及私钥的 `.p12` 文件的 Base64 |
| `MACOS_INSTALLER_CERTIFICATE_P12_BASE64` | Installer 证书及私钥的 `.p12` 文件的 Base64 |
| `MACOS_P12_PASSWORD` | 导出两个 `.p12` 时设置的共同密码 |
| `APPLE_ID` | 拥有该开发团队权限的 Apple 账户邮箱 |
| `APPLE_APP_SPECIFIC_PASSWORD` | 为公证生成的 App 专用密码 |
| `APPLE_TEAM_ID` | 两张证书所属的 10 位团队 ID |

在本机分别执行以下命令，将剪贴板内容粘贴到对应的 Base64 Secret。先保存第一项，再执行第二条命令：

```bash
base64 -i "$HOME/Downloads/cacrremote-application.p12" | pbcopy
base64 -i "$HOME/Downloads/cacrremote-installer.p12" | pbcopy
```

本机保存的 `cacrremote-notary` 钥匙串 Profile 不会同步到 GitHub runner。工作流使用上述 Secrets 在临时钥匙串中重建 Profile，自动选择与团队 ID 匹配的有效证书，配置签名工具无需交互访问这些临时私钥，并在任务结束时删除证书和公证凭据。无需额外设置钥匙串密码 Secret，也无需为当前 Developer ID 分发流程配置 provisioning profile。

配置后先手动运行工作流：填写 `desktop_version`，勾选 `sign_macos`，确认 ARM64、Intel 的 `Notarize and staple macOS installer` 步骤均成功，再推送发布标签。需要先将工作流和配套脚本提交、推送到 GitHub，新的开关和步骤才会生效。

CI 最多等待公证 60 分钟；若 Apple 仍在处理，任务失败并阻止发布，但会保留 `macos-pending-notarization-*` 安装包及 `macos-notarization-*` JSON 诊断产物 14 天。下载产物后，按上一节用已保存的提交 ID 查询并附加票据，无需重复上传同一个包。不要将 pending 产物当作已经完成公证的发布包。

## 通用编译选项

MiniRTC 的 C++ 选项在 `xmake f` 时传入：

```text
--USE_CUDA=true/false: 启用 CUDA 硬件编解码，默认不启用
--MINIRTC_ENABLE_AOM=true/false: 编译可选 libaom 后端，默认不启用；AV1 软件回退使用 SVT-AV1 / dav1d

# 示例
xmake f -p macosx -a arm64 -m release --USE_CUDA=true -y
xmake b -vy minirtc
```

Rust / Tauri 桌面壳在编译或打包时读取以下环境变量：

```text
MINIRTC_DIR: MiniRTC 源码目录，默认 deps/minirtc
MINIRTC_BUILD_DIR: libminirtc.a / minirtc.dll 所在目录
CARGO_TARGET_DIR: Rust 构建输出目录
CACRREMOTE_VERSION: 嵌入程序的版本号，默认 0.0.0
CACRREMOTE_UPDATE_PUBLIC_KEY: 可选的 Ed25519 更新验签公钥，64 个小写十六进制字符；默认为空，不启用自动安装更新
CACRREMOTE_MACOS_SIGN_IDENTITY / CACRREMOTE_MACOS_INSTALLER_IDENTITY / CACRREMOTE_MACOS_NOTARY_PROFILE: macOS 打包签名与公证
```

<a id="update-public-key"></a>

### 更新公钥（可选）

`CACRREMOTE_UPDATE_PUBLIC_KEY` 在编译时嵌入桌面客户端，用于验证升级清单的 Ed25519 签名。自行构建可以省略：程序仍可正常编译、运行和检查新版本，但只提供手动下载入口，不执行应用内自动安装。

需要应用内自动安装更新时，在编译前导出该环境变量（将占位符替换为实际公钥），再构建 Tauri 桌面壳：

```sh
export CACRREMOTE_UPDATE_PUBLIC_KEY="<64位小写十六进制公钥>"
(cd apps/desktop-tauri/src-tauri && cargo tauri build)
```

公钥必须是 32 字节 Ed25519 公钥的十六进制表示，共 64 个小写字符；非空但格式不正确时更新检查会失败。发布清单必须由对应私钥签名，并满足安装位置等升级条件；便携版始终使用手动下载。

GitHub Actions 从仓库变量 `CACRREMOTE_UPDATE_PUBLIC_KEY` 读取公钥；对应私钥仅用于签署发布清单。密钥生成、清单签名和安装条件见 [升级器构建与发布](UPDATER.md#升级器构建与发布)。

<a id="不使用-cuda-构建"></a>

## Windows 本机未安装 CUDA 时构建 CUDA 版本

对于**未安装 CUDA 环境的 Windows 开发者**，执行下面的命令安装 CUDA 编译环境：

```powershell
xmake require -vy "cuda 12.6.3"
```

安装完成后执行:

```powershell
xmake require --info "cuda 12.6.3"
```

在输出中查找 `installdir` 字段。

使用 `installdir` 指向的 CUDA 安装目录。将 CUDA_PATH 加入系统环境变量，或在终端中输入：

```powershell
$env:CUDA_PATH = "C:\path\to\cuda_installdir"
```

重新执行：

```powershell
xmake f -p windows -a x64 -m release --USE_CUDA=true -y
xmake b -vy minirtc
```

### 运行时连接问题

“未连接服务器”可能由网络、服务器配置或证书信任引起，不应只通过安装另一份客户端来排查。请按 [常见问题](FAQ.md) 和 [自托管证书说明](SELF_HOSTING.md) 检查。

## 关于 Xmake

### 安装 Xmake

使用 curl：

```bash
curl -fsSL https://xmake.io/shget.text | bash
```

使用 wget：

```bash
wget https://xmake.io/shget.text -O - | bash
```

使用 powershell：

```powershell
irm https://xmake.io/psget.text | iex
```

### 编译选项

```text
# 切换到 Debug；Release 构建将 debug 替换为 release
xmake f -m debug

# 可选编译参数
-r ：重新构建目标
-v ：显示详细的构建日志
-y ：自动确认提示

# 示例
xmake b -vy minirtc
```

更多使用方法可参考 [Xmake 官方文档](https://xmake.io/guide/quick-start.html)。

## iOS / iPadOS

原生客户端使用独立 Xcode 工程，可在 iOS 16+ 的 arm64 真机或 Apple Silicon Mac 上的 iOS 模拟器运行。构建与音视频、文件传输验证步骤见 [iOS 开发说明](../apps/ios/README.md)。

[iOS CI](../.github/workflows/build-ios.yml) 可手动运行，修改 iOS 相关文件的 PR 和主构建工作流也会触发。它构建真机版，校验 arm64 架构、版本、源码信息和隐私声明，将未签名应用与调试符号打成 ZIP。使用该产物安装到真机前需自行签名。

## 更新界面截图

README 的界面图片来自当前的 Tauri + React 界面；更新时用 `npm run dev` 启动界面后按相同尺寸截图。

## Android

原生控制端位于独立的 `apps/android` Gradle 工程，要求 Android 8.0+ arm64 设备，使用 SDK 36、NDK r28c 和 Xmake 3.1.1 或更新版本。构建、APK 安装与模拟器测试见 [Android 开发说明](../apps/android/README.md)。

[Android CI](../.github/workflows/build-android.yml) 可手动运行，修改 Android 相关文件的 PR 和主构建工作流也会触发。它上传使用临时调试密钥签名的 Debug APK 和未签名的 Release APK，检查包名、版本、arm64 架构、16 KB 对齐、隐私政策、源码信息和 Debug 签名。Lint、单元测试及设备测试按需在本地运行。

全平台和独立 Android 标签发布都会调用[签名工作流](../.github/workflows/sign-android.yml)，对外提供可直接安装的 Release APK。自行使用 CI 的未签名产物时，按 [Release 签名说明](../apps/android/README.md#release-签名) 签名后再安装。
