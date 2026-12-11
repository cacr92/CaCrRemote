# 桌面端（Tauri）架构与职责

> 桌面端已完全迁移到 Rust + Tauri 2。界面在 [`apps/desktop-tauri/ui`](../apps/desktop-tauri/ui)，Tauri 外壳与命令层在 [`apps/desktop-tauri/src-tauri`](../apps/desktop-tauri/src-tauri)，业务逻辑与平台后端在 [`rust/`](../rust/MAP.md)。旧的 C++/Slint 桌面端已删除，本文只描述当前实现。

界面操作见 [桌面使用指南](USER_GUIDE.md)，连接协议见 [连接架构](connection-architecture.md)。

## 目录结构

```text
apps/desktop-tauri/
├── ui/                                # React + TypeScript + Vite 前端
│   ├── src/
│   │   ├── main.tsx                   # React 入口
│   │   ├── App.tsx                    # 视图切换
│   │   ├── components/                # 视图组件
│   │   │   ├── SessionView.tsx        # 远程会话（画面、控制栏、文件、视频设置）
│   │   │   ├── HostView.tsx           # 被控主机面板
│   │   │   ├── GalleryView.tsx        # 桌面墙
│   │   │   ├── SettingsView.tsx       # 常规设置
│   │   │   ├── FileBrowser.tsx        # 双栏文件传输
│   │   │   ├── RecentConnectionsView.tsx
│   │   │   ├── TrustedDevicesView.tsx
│   │   │   ├── AnnouncementsView.tsx
│   │   │   ├── AboutView.tsx          # 版本、更新与诊断导出
│   │   │   └── ConnectView.tsx · IdentityPanel.tsx · Titlebar.tsx · Toast.tsx
│   │   ├── state/                     # AppContext 与 AppProvider（全部前端状态）
│   │   └── lib/                       # tauri.ts 调用封装、类型、i18n、格式化
│   └── tests/                         # Vitest 组件测试与 Playwright 端到端/截图
└── src-tauri/                         # Tauri 2 外壳
    ├── src/main.rs                    # 入口，分派 --install / --coordinate 助手模式
    ├── src/lib.rs                     # AppState、命令、托盘、窗口生命周期
    ├── src/session.rs                 # 控制端会话外壳
    ├── src/host.rs                    # 被控端主循环
    ├── src/gallery.rs                 # 桌面墙持久化与命令
    ├── src/clipboard.rs               # 被控端剪贴板
    ├── src/viewer_clipboard.rs        # 控制端剪贴板
    ├── src/transfers.rs               # 文件推送状态
    ├── src/update.rs                  # 更新检查、下载与安装助手
    └── src/windows_drivers.rs         # Windows 驱动安装助手
```

## Rust 分层

| crate | 职责 |
| --- | --- |
| `cacrremote-wire` | 线上协议与共享数据结构（消息、线格式、版本比较） |
| `cacrremote-controller` | 控制端会话状态机：登录、加入、能力协商、预览、输入、文件、剪贴板、诊断 |
| `cacrremote-client` | 用真实 MiniRTC Peer 实现 `ControllerSession` 的传输层 |
| `cacrremote-core` | 桌面业务层：配置、身份、可信设备、剪贴板、桌面墙、LAN 直连、更新状态机、诊断导出 |
| `cacrremote-platform` | 每操作系统的采集、输入、隐私屏、锁屏、登录项、更新与文件系统后端 |
| `cacrremote-minirtc(-sys)` | MiniRTC C ABI 的安全 Rust 封装 |

依赖方向保持单向：`src-tauri` → `cacrremote-client`/`cacrremote-core` → `cacrremote-controller`/`cacrremote-wire`；平台差异只出现在 `cacrremote-platform`。前端不直接依赖 Rust 类型，IPC 载荷集中在 `ui/src/lib/types.ts`。

## Tauri 外壳

`AppState` 持有以下状态：

- `config`：`ConfigCenter`，读写 `config.ini`；
- `identity`：身份缓存与 `identity.json`；
- `session`：控制端 `ControllerSession` 与帧/音频订阅；
- `host`：被控端 Peer、采集队列、输入后端与隐私屏；
- `gallery`：桌面墙成员、分组与布局；
- `updates`：更新检查、下载与安装状态。

`lib.rs` 中的 `#[tauri::command]` 是唯一 IPC 入口，按职责分组：

| 命令组 | 代表命令 |
| --- | --- |
| 设置与身份 | `settings`、`save_settings`、`identity`、`local_identity`、`trusted_devices` |
| 控制端会话 | `start_session`、`connect_lan`、`stop_session`、`session_snapshot`、`session_pointer`、`session_key`、`session_text`、`session_set_control`、`session_set_audio`、`session_select_display`、`session_resolution`、`session_video_settings`、`session_toggle_privacy`、`session_group_control` |
| 多会话/桌面墙 | `open_session_window`、`session_connect_pending`、`session_set_group_control`、`sessions_set_audio`、`sessions_queue_files`、`sessions_close`、`gallery_previews`、`apply_wall_previews` |
| 帧与音频 | `subscribe_frames`、`subscribe_audio` |
| 文件 | `session_files`、`session_file_progress`、`session_file_browser`、`file_transfers` |
| 被控端 | `start_host`、`stop_host`、`host_snapshot`、`lan_status`、`lan_update`、`lan_new_password`、`announcements` |
| 桌面墙 | `gallery_*`（快照、增删、分组、排序、分页、带宽与端点） |
| 维护 | `build_info`、`export_diagnostics`、`update_*`、`open_url` |

命令只做参数校验和状态转发，业务规则仍在 `rust/` crate 内，便于单元测试。连接密码只经 `cacrremote-core::credential_store` 进入 macOS 钥匙串或 Windows 凭据管理器，不写入设置、日志或历史记录。

### 凭据存储

`credential_store.rs` 以配置目录与记录 ID 的 SHA-256 作为钥匙串账号名，读取时限制 1 KiB；局域网记录把端点 ID 和 DNS 证书 pin 作为账号值前缀，pin 变化后旧密码不会自动取回。其他平台报告“不可用”，连接表单每次要求输入。

### 事件与通道

后端通过 Tauri 事件推送状态，前端在 `AppProvider` 中统一订阅：

| 事件 | 内容 |
| --- | --- |
| `session` | 控制端会话快照：连接状态、端点、RTT、码率、显示器、分辨率、隐私屏 |
| `host` | 被控端快照：Peer 状态、显示器、连接数、隐私屏 |
| `announcements` | 公告列表与未读状态 |
| `presence` | 在线状态变化，触发最近连接与桌面墙刷新 |
| `file-transfer` | 被控端接收文件列表 |
| `file-send` | 控制端推送文件进度 |
| `open-settings` | 托盘菜单打开设置 |
| `settings-changed` | 设置被外部修改后重新加载 |

二进制数据不走事件：`subscribe_frames` 用 Tauri Channel 发送 8 字节小端宽高加 RGBA 像素，`subscribe_audio` 发送 48 kHz s16le PCM，前端分别交给 canvas 和 Web Audio。视频帧、音频和命令回调都在各自模块内按有界队列排队，避免阻塞 MiniRTC。

## 窗口、托盘与生命周期

- 主窗口 `main` 默认 1040 × 720；会话、桌面墙、设置和文件浏览都是同一窗口内的 React 视图。桌面墙连接设备时通过 `open_session_window` 创建 `session-*` 窗口，每个窗口运行独立会话；关闭窗口即结束对应连接。
- 托盘提供“显示主界面”“设置”“退出”。托盘存在时关闭窗口只隐藏前端并保持托管；退出走托盘菜单或应用退出。
- 启动时若已注册身份或处于“仅 IP 直连”模式，自动开始被控托管；失败（例如尚未授予录屏权限）只记录警告，仍可在界面手动启动。
- 聚焦窗口的会话会标记为前台，用于剪贴板门控和 Windows 键盘捕获路由。
- 单实例通过平台锁保证；退出时按会话、被控端、更新任务的顺序释放资源。

## 主要流程

### 建立控制端会话

```text
SessionView 用户输入 / ConnectView 连接
  → invoke("start_session")（含 remember 标志）
  → 密码为空时从系统凭据库取回；首次连接成功后按 remember 写入或删除
  → session.rs 创建 ControllerSession（cacrremote-client 的 MiniRTC 传输）
  → cacrremote-controller 完成登录、加入、能力协商
  → 帧回调写入 LatestFrame，经 subscribe_frames 通道送到 canvas
  → session 事件按窗口 label 发送，SessionView 更新控制栏
```

### 桌面墙多会话

```text
GalleryView 连接 / 批量连接
  → invoke("open_session_window")：分配 session-N label，记录待连接目标，创建窗口
  → 窗口加载 index.html?sessionWindow=1，SessionView 自动调用 session_connect_pending
  → 连接目标写入该 label 的 Session；帧、音频和 session 事件只发给这个窗口
  → 会话中的“群控”开启后，session_pointer / session_key / session_text 同时发送到其他已连接会话
  → 批量断开调用 sessions_close：停止会话并关闭对应窗口
  → 会话按桌面墙的分辨率/帧率/带宽设置订阅低分辨率预览；gallery_previews 每 2 秒返回最新 NV12 转成的 PNG
  → 修改桌面墙画面设置后调用 apply_wall_previews，立即更新已打开的墙会话
```

### 被控端采集与输入

```text
invoke("start_host")
  → host.rs 创建 MiniRTC Peer 并公告 HostInfo
  → cacrremote-platform 采集后端按显示器取帧（macOS ScreenCaptureKit / Windows WGC，GDI 回退）
  → 帧按 DisplayN 流发送；输入回调交给平台注入（CGEvent / SendInput）
  → 剪贴板、文件推送、文件浏览、公告与在线状态在主机循环内处理
  → host 事件与 host_snapshot 返回状态
```

### 局域网直连

```text
控制端：ConnectLan 表单 / 最近连接 → invoke("connect_lan")
  → 密码为空时用记录中的端点与 DNS pin 校验并取回系统凭据库里的密码
  → session.rs 用 cacrremote_core::lan_manager::SessionManager 连接 IP:端口
  → 管理器校验地址与 6 位密码，建立 TLS 1.3 直连并派生 MiniRTC 直连会话
  → 成功后复用普通会话页（帧、音频、输入、剪贴板、文件）
被控端：HostView 的局域网面板 → invoke("lan_status"/"lan_update"/"lan_new_password")
  → host.rs 主循环持有 SessionManager，每个入站控制器一个直连 Peer
  → 同一份采集与 HostSession 向全部已连接控制器扇出
  → 被控记录（incoming_cloud / incoming_lan）写入最近连接目录
```

直连信令不经过云端账号；“仅 IP 直连”模式下被控端无需注册身份即可启动监听。密码错误等鉴权失败由管理器上报，会话立即失败而不是等待连接超时。

### 更新安装

主程序以 `--coordinate` 启动自身作为协调进程，再以 `--install` 提权完成安装；详细流程见 [更新指南](UPDATER.md)。

## 新代码归属

| 功能 | 位置 |
| --- | --- |
| 视图、交互与前端状态 | `ui/src/components/`、`ui/src/state/` |
| IPC 调用与类型 | `ui/src/lib/tauri.ts`、`ui/src/lib/types.ts` |
| Tauri 命令与状态组装 | `src-tauri/src/lib.rs` |
| 控制端会话外壳 | `src-tauri/src/session.rs` |
| 被控端主循环 | `src-tauri/src/host.rs` |
| 桌面墙持久化 | `src-tauri/src/gallery.rs` |
| 业务状态机与配置 | `rust/cacrremote-core` |
| 协议与线格式 | `rust/cacrremote-wire` |
| 控制端会话逻辑 | `rust/cacrremote-controller` |
| 操作系统后端 | `rust/cacrremote-platform` |

平台相关调用必须留在 `cacrremote-platform` 或对应的 `src-tauri` 模块内，不向前端或 `cacrremote-wire` 扩散。