<div align="center">
  <img src="docs/images/cacrremote-banner.svg" width="420" alt="CaCrRemote 标志：图标在左，双色文字在右" />
  <p>轻量、跨平台的远程桌面，支持电脑和移动端连接，用桌面墙集中查看多台设备。</p>
  <p><a href="https://github.com/cacr92/CaCrRemote">GitHub</a> · <a href="https://github.com/cacr92/CaCrRemote/releases">下载客户端</a> · <a href="#quick-start">快速连接</a> · <a href="#build">构建指南</a> · <a href="README.md">English</a> · <a href="README_RU.md">Русский</a> · <a href="README_JA.md">日本語</a></p>
</div>

<div align="center">

[![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Android%20%7C%20iOS%20%7C%20HarmonyOS-blue?style=flat)](#download)

[![Clients](https://img.shields.io/badge/client-Desktop%20%7C%20Mobile-2ea44f?style=flat)](#download)

[![Release](https://img.shields.io/github/v/release/cacr92/CaCrRemote?style=flat)](https://github.com/cacr92/CaCrRemote/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/cacr92/CaCrRemote/build.yml?style=flat&label=build)](https://github.com/cacr92/CaCrRemote/actions/workflows/build.yml)
[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat)](LICENSE)
[![Stars](https://img.shields.io/github/stars/cacr92/CaCrRemote?style=flat&label=stars)](https://github.com/cacr92/CaCrRemote/stargazers)

</div>



## 项目简介

CaCrRemote 让你从电脑或手机连接远端电脑，也能通过桌面墙集中查看多台设备。项目基于 [MiniRTC](https://github.com/cacr92/minirtc)，支持自托管。

[主要功能](#features) · [下载与平台支持](#download) · [构建指南](#build) · [快速连接](#quick-start) · [IP 直连](#lan-direct) · [可信设备](#trusted-devices) · [界面预览](#preview) · [使用指南](docs/USER_GUIDE.md) · [文档导航](docs/README.md) · [自托管](#self-hosting) · [文档与反馈](#development)

<a id="features"></a>

## 主要功能

- **跨平台远控：** Windows、macOS 桌面互控，原生 Android、iOS 与鸿蒙客户端访问电脑；鸿蒙支持仍在开发中。
- **局域网 IP 直连：** 桌面客户端和 Android、iOS、鸿蒙移动端可通过 IP、端口和六位密码连接电脑，无需云端信令服务；支持独立端口并按模式显示近期设备。
- **桌面墙：** 分组整理多台设备，已连接的设备实时预览并可在放大视图中接管；每台在独立窗口中完整控制，支持批量连接、断开、静音、分发文件和键鼠群控。
- **画面与声音：** 桌面端默认在两端支持时优先使用 H.265，否则使用 H.264。也可手动选择 H.264 或 AV1。Windows 可在兼容硬件上使用 AV1 硬编和硬解，支持的 Mac 可硬解 AV1。具备 HEVC 硬解能力的原生移动端可接收 H.265。会话中可开关远端声音、切换画质和远端显示器分辨率，支持高帧率的被控端最高可选 144 FPS。
- **日常协作：** 多显示器切换、键鼠与组合键、文本剪贴板；双栏文件浏览支持目录导航、文件与文件夹双向传输、拖放和任务管理。
- **可信设备：** 桌面端可选开启可信设备限制，在连接密码之外校验设备身份；支持复制、粘贴配对信息，提前添加允许访问本机的设备。
- **部署与运维：** P2P 直连、TURN 中继、SRTP 媒体加密、自托管，以及无显示器主机的虚拟显示驱动。

<a id="download"></a>

## 下载与平台支持

从 [GitHub Releases](https://github.com/cacr92/CaCrRemote/releases) 下载与你的系统和 CPU 架构匹配的安装包。

| 平台 | 支持范围与安装要求 |
| --- | --- |
| Windows | **控制 / 被控**；Windows 10+，x64 和 x86 均支持安装版和便携版。[构建说明](docs/BUILD.md#windows) |
| macOS | **控制 / 被控**；macOS 14.0+；按 Intel / Apple Silicon 选择 x64 / arm64 `.pkg` |
| Android | **仅控制**；Android 8.0+，arm64；下载已签名 APK 安装，或自行构建 |
| iOS / iPadOS | **仅控制**；iOS 16+；从 App Store 安装，或使用 Xcode 构建并签名 |
| 鸿蒙手机 / 平板（开发版） | **仅控制**；API 20+，arm64；使用 DevEco 构建并签名 HAP，仍在进行真机验收 |

本文介绍当前开发分支的功能。下载安装包时，请以对应版本的发行说明为准。

- **macOS：** 首次运行时按提示授予屏幕录制及辅助功能权限；前者用于桌面采集，后者用于远程键鼠输入。[权限说明](docs/USER_GUIDE.md#installation)
- **鸿蒙：** 需使用 DevEco 构建并签名，见 [鸿蒙说明](apps/harmony/README.md)。

<a id="build"></a>

## 构建指南

桌面客户端使用 Rust + Tauri 2 构建，MiniRTC 依赖由 Xmake 编译。准备 Git、Xmake 3.1.1 或更新版本、Rust、Node.js 及对应平台工具链，然后获取源码：

```bash
git clone https://github.com/cacr92/CaCrRemote.git
cd CaCrRemote
```

- **桌面客户端：** Rust + Tauri 2 桌面端（React + TypeScript 前端）位于 [apps/desktop-tauri](apps/desktop-tauri/README.md)，MiniRTC 由 Xmake 编译；按 [Windows](docs/BUILD.md#windows) 或 [macOS](docs/BUILD.md#macos) 的步骤构建，打包、签名与 CI 配置见 [完整构建指南](docs/BUILD.md)。
- **移动端与鸿蒙：** [iOS / iPadOS](apps/ios/README.md)、[Android](apps/android/README.md)、[鸿蒙手机 / 平板](apps/harmony/README.md)。

<a id="quick-start"></a>

## 快速连接

### 通过设备 ID 连接

1. **准备被控电脑。** 安装并运行 CaCrRemote，切换至 ID 连接模式，等待显示“已连接服务器”，查看“本桌面”中的本机 ID 和密码。
2. **发起连接。** 在另一台电脑的 CaCrRemote 中输入被控电脑的 9 位 ID，点击“连接”；也可使用原生移动端。
3. **验证密码。** 在桌面端的“密码”框输入被控电脑当前的连接密码，等待远程画面出现。

客户端默认连接 `127.0.0.1:9099`，需在同机部署服务端或填写你的服务器地址。使用自建服务器时，两端需要接入同一服务；升级客户端前请先更新服务端。更多连接和密码操作见 [使用指南](docs/USER_GUIDE.md#quick-start)，连接失败、黑屏或无法操作键鼠时见 [常见问题](docs/FAQ.md)。

**需要通过代理连接时**，在桌面端的 **设置 → 常规 → 网络连接** 中选择系统代理，或手动填写 HTTP 或 SOCKS5 代理。手机和平板在 **设置 → 服务器 → 网络代理** 中填写无需认证的代理，并开启 **远控数据也使用代理**。代理需能访问信令服务和 TURN 中继。[代理设置与检测](docs/USER_GUIDE.md#settings)

<a id="lan-direct"></a>

### 通过局域网 IP 直连

1. **在被控电脑上显示地址。** 默认使用 **ID/IP 双模式**，点击主窗口左上角的模式按钮即可查看直连地址和端口。若当前仅允许 ID 连接，可在 **设置 → 常规 → 网络连接** 中选择双模式并保存。纯内网部署也可选择 **仅 IP 直连**，保存后会断开现有 ID 会话并停止 ID 信令。
2. **在控制端输入地址。** 桌面端打开 IP 直连界面，手机或平板使用首页的 **设备 ID、IP 或域名**。输入被控电脑显示的地址并点击 **连接**。可用 IPv4、IPv6 或域名，如 `192.168.1.20:52888`、`[2001:db8::20]:52888` 或 `home.example.net`。省略端口时使用 `52888`。
3. **输入直连密码。** 使用被控电脑 IP 直连界面显示的 6 位密码，由区分大小写的英文字母或数字组成。IP 模式的近期连接可用于重连；勾选“记住密码”后由系统凭据库取回密码，否则需要重新输入。

局域网或 VPN 需允许两端通过 TCP 和 UDP 通信。被控电脑默认在所有本机接口上监听同一端口，选择 **仅 ID 连接** 并保存会断开 IP 会话并停止监听。[地址、端口与防火墙设置](docs/USER_GUIDE.md#lan-direct)

<a id="trusted-devices"></a>

### 仅允许可信设备连接（可选）

桌面端的可信设备限制**默认关闭**，适用于 ID 连接和 IP 直连。开启后，控制端仍需通过原有密码验证，并持有可信名单中设备的配对私钥；仅知道 ID 和密码不能通过这项限制。

1. **在控制端复制配对信息。** 打开 **设置 → 常规 → 隐私保护 → 管理可信设备**，在 **本机配对信息** 中点击 **复制配对信息**。
2. **在被控端添加控制端。** 打开同一管理界面，将收到的信息粘贴到 **添加可信设备** 输入框，点击 **添加** 即可加入，无需再次确认，也无需先建立远程连接。
3. **在被控端开启限制。** 返回设置，勾选 **仅允许可信设备控制** 并保存。之后照常通过 ID 或 IP 发起连接、验证密码。

配对信息只包含公钥、设备名称和 ID，不含私钥或密码，应通过可信渠道传递。添加后可点击 **查看指纹** 与控制端核对；也允许添加本机，同一公钥不会重复加入。信任是单向的，如需互相控制，应在双方分别添加对方。

添加和移除会立即保存；开启限制时，**移除信任** 会断开对应设备的会话，名单为空则拒绝所有控制端。也可以从管理界面的已连接设备中添加完成身份验证的控制端。

**兼容范围：** 使用支持配对的新版桌面端、Android、iOS 或鸿蒙移动端。手机和平板从“设置 → 本机配对信息”复制配对信息，再添加到被控电脑。旧客户端无法连接开启此限制的被控端。

重装、清除应用数据或迁移电脑前，请先查看 [身份备份与迁移](docs/CONNECTIONS.md#backup)。仅保存 ID 和密码不足以恢复已绑定的桌面身份；更换设备身份后需要重新配对。

<a id="preview"></a>

## 界面预览

### 桌面客户端

本机凭据、远程连接和近期设备集中在主窗口，左上角提供连接模式切换和桌面墙入口。

<p align="center">
  <img src="docs/images/desktop-main-zh.png" width="800" alt="CaCrRemote ID 连接模式：模式切换、本机 ID、远程连接入口和近期设备" />
</p>

### IP 直连模式

切换本机 IP、修改端口与密码，通过对方地址连接；下方展示独立的局域网近期设备。

<p align="center">
  <img src="docs/images/desktop-lan-zh.png" width="800" alt="CaCrRemote IP 直连模式：本机 IP 和端口编辑入口、六位密码、远端地址输入和局域网近期设备" />
</p>

<a id="deskhub"></a>

### 桌面墙（DeskHub）

点击 **添加 → 通过设备 ID 添加** 或 **添加 → 通过 IP 添加** 将设备加入桌面墙，也可从近期连接导入。局域网设备填写地址和 IP 直连密码即可。按分组查看设备，拖动卡片调整顺序，全选当前分页，并统一设置分辨率上限、帧率和视频总带宽。点击卡片上的 **连接** 会在独立窗口中打开该设备的完整会话，可同时控制多台设备。勾选设备后，工具栏提供 **批量连接**、**批量断开**、**静音全部** 和 **分发文件**；会话中的 **群控** 开关会把键鼠操作同步到其他已连接会话。点击画面可放大预览，并从放大视图直接 **接管**。

<p align="center">
  <img src="docs/images/desktop-deskhub-zh.png" width="960" alt="DeskHub 桌面墙：六台设备的远程画面与管理工具栏" />
</p>

桌面墙用于集中管理多台设备，每台设备在独立会话窗口中运行。详细用法见 [桌面墙使用指南](docs/USER_GUIDE.md#deskhub)。

### 双栏文件传输

在会话工具栏打开文件传输，同时浏览本机与远端目录，选择文件或文件夹后发送，也可在两栏之间拖放；任务列表显示进度并支持取消未完成任务。远端目录浏览需要兼容的被控端。

<p align="center">
  <img src="docs/images/desktop-files-zh.png" width="960" alt="双栏文件传输：本机与远端路径、文件列表、发送按钮和任务列表" />
</p>

<a id="session"></a>
<a id="settings"></a>

## 会话操作与设置

在桌面控制窗口中，点击标题栏的显示器标签即可切换远端屏幕。工具栏可查看网络状态或开关隐私屏。

要在被控电脑上开会或录音，可点击桌面会话工具栏的麦克风按钮，或在 Android、鸿蒙移动端的悬浮菜单中选择 **共享麦克风**。每次连接时共享默认关闭，同一台被控电脑同时只能接收一个控制端的麦克风。[Windows、macOS 被控端的麦克风设置](docs/USER_GUIDE.md#microphone-forwarding)

被控端为 Windows 或 macOS 时，可在 **画面设置 → 分辨率** 中选择当前显示器支持的模式，无需重连。桌面和原生移动端会记住远端确认成功的选择，重连时在仍受支持的情况下重新应用；最后一个控制端断开后，被控端恢复本轮连接首次调整前的显示模式。

<p align="center">
  <img src="docs/images/desktop-stream-video-settings-zh.png" width="960" alt="会话画面设置：质量、帧率、远端显示器分辨率和画面偏好" />
</p>

- [会话操作](docs/USER_GUIDE.md#session)：工具栏、文本剪贴板、文件保存和隐私屏。
- [客户端设置与更新](docs/USER_GUIDE.md#settings)：常规设置及版本检查。
- [桌面墙使用说明](docs/deskhub.md)：整理设备、调整桌面墙及降低带宽占用。

<a id="mobile"></a>

## 移动端

Android、iOS 和鸿蒙手机或平板的会话悬浮菜单提供 **原生触控**。被控端支持时，可用双指直接缩放远端应用中的地图或图片。**游戏模式** 提供可自定义的摇杆和动作键。适用条件和切换方法见 [手机和平板的触控方式](docs/USER_GUIDE.md#mobile-input)。

<a id="android"></a>

### Android

原生控制端支持触控与外接键鼠、多屏切换、文件收发、文本剪贴板和画面设置。支持画中画的设备默认在切换应用时进入小窗，可在设置中关闭。不使用画中画时，客户端会尝试通过带通知的前台服务保持连接。悬浮菜单可开关电脑的隐私屏。Android 手机和平板当前不能作为被控端。

[使用说明](docs/USER_GUIDE.md#android) · [源码构建](apps/android/README.md)

<a id="ios"></a>

### iOS / iPadOS

原生 iPhone 和 iPad 控制端支持触控与外接键鼠、多屏切换、文件收发、文本剪贴板、画面设置、画中画和可信设备配对。它使用与桌面端相同的信令与媒体协议，不依赖浏览器运行时。iOS 和 iPadOS 设备当前不能作为被控端。

[使用说明](docs/USER_GUIDE.md#ios) · [构建与签名](apps/ios/README.md)

<a id="harmonyos"></a>

### 鸿蒙 HarmonyOS（开发版）

手机和平板使用原生 ArkUI 控制端，支持触控、外接键鼠、多屏、文本剪贴板和文件收发。鸿蒙 PC 被控端随旧桌面实现移除，当前版本不提供；真机和长期会话验收仍在进行。

[使用与限制](docs/USER_GUIDE.md#harmonyos) · [构建与签名](apps/harmony/README.md) · [移动端功能](apps/harmony/MOBILE_PARITY.md)

<a id="windows-service"></a>

## 无人值守与无头运行

- **Windows：** Rust 桌面端已支持 WGC 被控采集（不可用时回退 GDI）、SendInput 输入注入、本机锁屏、剪贴板（含文件）同步和系统托盘托管；安装包会准备 Amyuni usbmmidd_v2 虚拟显示驱动；没有显示器时，被控端在开始托管时插入该虚拟显示器，停止托管时再拔出（需要管理员权限）。安装版可启用 **Windows 服务与登录前远控**：开机后无需登录即可用同一 ID 和密码连接，提供画面、键鼠、多屏和安全桌面控制（含 `Ctrl+Alt+Del`）；声音、文件、剪贴板与隐私遮罩在登录后提供。详见 [用户指南](docs/USER_GUIDE.md#windows-service)。
- **macOS** 在已登录且未连接显示器的 Mac 上，CaCrRemote 可自动创建虚拟屏，无需单独安装 Snug。内置虚拟屏的实现改编自 [Snug 2.8.0](https://github.com/zephyr4123/snug/tree/v2.8.0)。

<a id="self-hosting"></a>

## 自托管

可自行部署信令与 TURN 中继服务，并在客户端“设置 → 常规 → 自托管配置”中启用。控制端与被控端需要接入同一服务。

[部署指南](docs/SELF_HOSTING.md) · [客户端配置](docs/USER_GUIDE.md#self-hosting)

<a id="development"></a>

## 文档与反馈

- [使用指南](docs/USER_GUIDE.md)：安装、连接、会话操作、设置和无人值守。
- [常见问题](docs/FAQ.md)：连接失败、黑屏、系统权限及文件位置。
- [连接与可信设备](docs/CONNECTIONS.md)：选择连接方式、配对及迁移身份。
- [更新客户端](docs/UPDATER.md)：检查更新、安装与失败后的处理。
- [源码构建](docs/BUILD.md)：依赖、编译、打包和签名。
- [架构与集成](docs/README.md#构建与集成)：GUI 和连接架构、各平台适配。
- [版本与发布](docs/VERSIONING.md)：组件版本同步、发布编号及更新清单。

在桌面端打开 **主菜单 → 反馈与建议 → 导出诊断日志**。在 Android 或鸿蒙移动端排查 ID 连接问题时，可在 **设置 → 关于** 中复制诊断 ID 或最近故障信息。提交问题时请注明故障时间、两端系统和版本、连接方式及复现步骤，分享前请检查日志和截图中的私人信息。[提交问题](https://github.com/cacr92/CaCrRemote/issues) · [桌面诊断日志说明](docs/USER_GUIDE.md#feedback)

## 许可

Copyright (c) 2026 JUNKUN DI and CaCrRemote contributors.

CaCrRemote 使用 [GPL-3.0-only](LICENSE) 许可。隐私说明见 [隐私政策](PRIVACY.md#中文)。

### Code signing policy

本仓库构建的 Windows 发布包可通过 SignPath.io 签名；需在仓库中配置对应项目与密钥。

**Windows 代码签名通过 [SignPath.io](https://signpath.io/) 配置；是否可用取决于你的 SignPath 项目与证书。**

- **Committers and reviewers（代码提交与审核）：** [cacr92](https://github.com/cacr92)
- **Approvers（签名审批）：** [cacr92](https://github.com/cacr92)
