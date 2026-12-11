# 迁移地图

目标：把 CaCrRemote 的桌面端与共享库迁移到 Rust + Tauri，
**功能不变、功能完整**，逐单元验证，全部通过后才合并到 `main`。

工作分支：`rust-migration-lan`（隔离工作树 `../CaCrRemote-rust`）；2026-12-11
已 fast-forward 合并到 `main` 并推送，后续修正继续在该工作树进行。

迁移规则与 Rust/Tauri 技能清单见 `rust/RULES.md`；开始任何单元前必须先读该文件。

支持平台：**macOS、Windows、Android、HarmonyOS**。Linux 实现、MCP server 与
CLI 客户端已按用户要求移除（ADR-015），不再迁移；所有代码与依赖保留在本仓库。

## 规模（实测）

| 目录 | 文件 | 行数 | 语言 | 说明 |
| --- | ---: | ---: | --- | --- |
| `libs/wire` | 19 | 3,151 | C++ | 协议契约，复用最广 |
| `libs/controller` | 31 | 4,477 | C++ | 控制端会话/文件/诊断 |
| `apps/desktop`（已删除，历史来源） | 578 | 176,188 | C++ / Slint（已删除） | 桌面端（最大） |
| `deps/minirtc` | 428 | ~75,000 | C++ | WebRTC，保留 FFI |

## 单元索引

状态：`todo` / `porting` / `gated`（单元测试+差分+clippy 全绿）/ `done`（已合并）

合并状态（2026-12-11）：`rust-migration-lan` 已合并到 `main`。单元 2/6/7/8/9
的代码迁移已完成，全部子单元通过本地测试与 clippy（`gated`）；Windows 实机
验证单独跟踪（见「开放问题」6）。

| # | 单元 | 目标 | 状态 | 验证 |
| ---: | --- | --- | --- | --- |
| 1 | `libs/wire` | `rust/cacrremote-wire` | gated | 差分测试逐字节一致（移除已删功能语料后当前 508 条）+ 随机 fuzz |
| 2 | `libs/controller` | `rust/cacrremote-controller` | gated | 2a–2j 已 gate（2j：控制器推送文件 + 应答 trusted-only 主机的 device_trust 挑战，签名证明带 `supports_rejection_notice`，收到拒绝通知即失败）；诊断日志与 MiniRTC 日志 ABI 已 gate；2j 另含远端分辨率/视频设置协商；2k LAN 传输 I/O 已 gate（TLS 1.3/WebSocket/mDNS/接口枚举，7 项单测）；LAN 会话管理器（host/controller、密码与指纹校验、监听与保持活动）已 gate，集成测试覆盖 loopback TLS 双控制器并发 |
| 3 | `libs/terminal` | — | 已移除 | CLI/MCP 删除后终端渲染不再需要；crate 与 C++ 库已删除（ADR-015） |
| 4 | `apps/cli` | — | 已移除 | 用户不再需要 CLI；源码、crate、CI 与文档已删除（ADR-015） |
| 5 | `apps/mcp` | — | 已移除 | 用户不再需要 MCP；源码、crate、CI 与文档已删除（ADR-015） |
| 6 | desktop 业务层（runtime/features） | `rust/cacrremote-core` | gated | 6a–6az 已 gate（6ax：主机侧可信控制器门控，device_trust nonce 挑战/Ed25519 证明校验/10s 超时/准入与拒绝/早期 HostInfo 回放，7 项单测；6ay：诊断日志 ZIP 导出，6 项单测；6az：按设备保存远端分辨率与视频设置，4 项单测）；6d/6f/6h 随 2/8/9；新增集成测试（`tests/host_session_flow.rs`、`clipboard_flow.rs`、`trusted_device_flow.rs`、`file_transfer_flow.rs`）覆盖加入/显示列表、鼠标键盘流路由、剪贴板往返与授权门控、可信设备准入与文件传输 |
| 7 | desktop UI（旧 Slint（已删除）→ Tauri 2 + React + TypeScript） | `apps/desktop-tauri` | gated | 设置/本地化/可信设备/身份缓存；控制器会话经共享 `cacrremote-client`（CLI 身份登录、加入、预览订阅、能力协商、RGBA 帧通道、输入/剪贴板命令、状态事件）接通；被控端 `host.rs` 已接真实 MiniRTC Peer、ScreenCaptureKit 采集队列与 macOS 输入注入（`start_host`/`stop_host`/`host_snapshot` + 主机面板），剪贴板控制器已接入被控端主循环（`web-clipboard`/`clipboard`/`clipboard_files` 流、macOS 剪贴板采样、运行中同步开关）；viewer 侧同一控制器经窗口焦点门控（本地复制经 `clipboard` 流发出，远端包由 ticker 交给共享文本通道重组），22 项单测；macOS 原生文件 offer（marker + FSEvents）与 Windows OLE 文件 offer（`FileGroupDescriptorW`/`FileContents` 虚拟流、粘贴时下载、按所有者判定占用）已接入剪贴板后端，并在 `HostInformation` 中按平台广告 v2 文件剪贴板能力；远端音频经 s16le 通道送入 Web Audio（会话页“声音”开关，连接后按开关同步 AudioCapture）；最近连接在首次连上时写入元数据、断开时写入 1024px 预览（`save_remote_previews` 门控），设备面板列出主机名/平台/时间/预览并支持删除与一键回连；MiniRTC 应用信令（公告/在线状态）传输已接通（控制器有界队列 + 客户端桥转发，被控端 Init 前设置公告缓存目录）；被控端主循环接入公告收件箱（`Announcements`/`announcements_changed` 解析、signal 连接态同步、12s 截止的请求经 `MiniRtcSendSignalMessage` 发送、版本变化推送 `announcements` 事件），会话页公告面板支持未读角标、展开阅读、全部已读、删除、刷新、滚动加载更多与系统浏览器打开链接；在线状态已接入被控端（`recent_connections_presence` 订阅 30s 刷新/1s 重试、`presence`/`presence_update` 更新 60s 过期缓存、`presence` 事件刷新最近连接列表并显示在线/离线标记）；被控端已接收控制端的文件推送（`file` 流逐块写入 `$HOME/Desktop`、`file_feedback` 按控制器定向回 ACK、断开取消、进度经 `file-transfer` 事件推送并在“接收的文件”面板展示）；控制器侧拖入远端画面即可发送文件到被控端桌面（`session_files` 队列逐块发送、`file_feedback` ACK、`file-send` 进度提示）；启动即托管（ID 直连未禁用且已注册身份时自动 `start_host`）+ 系统托盘（显示主界面/设置/退出，关窗隐藏托管，macOS Dock 重开恢复窗口）；被控端按“仅允许可信设备”门控控制器（控制流拦截 device_trust 挑战/证明，未准入的数据丢弃，拒绝时通知并断开），viewer 用本机配对密钥应答挑战并在收到拒绝时结束会话；仅 IP 直连模式拒绝 ID 托管/连接，切换到该模式时停止 ID 信令会话；LAN 直连已接入两端：控制端 `connect_lan` 经 `SessionManager` 直连并复用会话页，被控端主循环持有 manager、每个入站控制器一个直连 Peer 并向全部控制器扇出同一份采集，`lan_status`/`lan_update`/`lan_new_password` 管理端口、监听地址、接受开关与密码，仅 IP 直连模式无身份也能启动托管，被控记录（`incoming_cloud`/`incoming_lan`）写入最近连接目录；保存设置时应用登录项（macOS `macos_autostart` LaunchAgent、Windows 提升权限登录任务，失败回滚偏好；登录启动带 `--autostart` 时只驻留托盘，见 ADR-027）；设置页“启用守护进程”保存即启停异常退出自动重启（`runtime_daemon`，同一二进制以 `--mac-daemon`/`--windows-daemon` 监视原进程，正常退出/注销/关机解除，见 ADR-034）；“关于”页可导出诊断 ZIP（`export_diagnostics`：有限日志尾部 + 版本/构建信息，经保存对话框选择位置）；最后一个控制器断开且开启“断线锁屏”时调用 macOS 锁屏（`gui_state::DisconnectLockPolicy` 跟踪连接集合，`macos_screen_lock` 走 `SACLockScreenImmediate`，保存设置即时更新）；会话页在多显示器时提供“显示器”下拉（`session_select_display`，快照带显示器列表与当前索引）；主机广告分辨率/视频设置能力后，会话页提供分辨率、画面质量、帧率与画面偏好下拉（`session_resolution`/`session_video_settings`，快照带模式列表/当前模式/待定与失败状态，确认的偏好按设备键写入 `remote_display_resolutions.json`）；会话页提供双栏文件浏览器（`session_file_browser` + `local_directory`：左栏本机目录、右栏远端目录，目录列表/分页、上传选中、下载到本机当前目录、传输状态与取消，`tauri-plugin-dialog` 仅作回退）；拖入远端画面时按落点映射到所选显示器坐标，经 `copy_to_point` 请求 `drop_directory` 并上传到 Finder 目标目录，无法识别时回退到默认目录；被控端主循环接入文件浏览器服务端（`FileBrowser`：目录分页、上传落盘、下载经每控制器发送会话走 `file`/`file_feedback`、取消与断开清理，macOS 落点解析 `macos_drop_directory`），回应控制器的 `capabilities` 请求（广告 `files`）并在 `HostInformation` 中设置 `supports_file_browser`；Windows 被控端已接 DXGI 采集（WGC/GDI 回退）、SendInput 输入、锁屏、主机名与合成指针触摸/笔注入（`windows_gdi_capture`/`windows_send_input`/`windows_screen_lock`/`windows_system_info`，`HostInformation` 在注入设备可用时广告 `supports_native_touch`）；Windows 隐私屏（每显示器排除采集的覆盖窗、提示/纯黑画面、低级键鼠钩子屏蔽本地输入、Ctrl+Alt+Shift+Esc 本机解锁）已接入主循环并广告 `supports_privacy_screen`；被控端每 2s 枚举显示器，拓扑变化（增删/移动/换分辨率）时重启采集、按新几何更新输入注入并重新公告 `HostInformation` 与分辨率列表，采集重启失败按 2s 退避重试（macOS 关闭显示器模式下跳过）；无显示器时被控端接入安装包准备的 usbmmidd 虚拟显示器（会话开始插入、停止时拔出自己插入的连接器，需管理员令牌）；Windows 服务/无人值守主机已接入（`--service`、`--session-helper`、`--unattended-host`；安装器注册按需服务并在卸载时移除，GUI 启动时启动服务）；关闭显示器隐私已由 8c-13 接入（Linux 已移除）；macOS 隐私屏（覆盖/黑屏/关闭显示器、控制器命令准入与状态广播、SCK 排除窗口、显示关闭采集切换）已接入 `host.rs` 主循环，设置页可选隐私屏模式且 Lock 命令回写本机解锁设置；viewer 侧隐私屏已接通（`ControllerSession` 保留主机最新状态/修订号/本地解锁提示并做 5s/15s 命令准入，快照带 `privacy` 字段，会话页“隐私屏”按钮按已开启/已关闭/不可用切换文案，解锁提示可确认或重新锁定；wire/controller 共 5 项单测）；DeskHub 设备墙已迁移（`cacrremote-core::gallery`/`gallery_workspace`，20 项单测：预览分辨率去抖/带宽分配/全屏过渡/分组名校验/排序/分页/工作区 JSON 逐字节一致），Tauri 侧 `gallery.rs` 持久化 `deskhub.json` 并提供 16 个命令，设备墙页支持分组筛选、添加/最近连接导入、拖拽排序、全选、分页、画面预设与连接/移除（LAN 直连会话已接入，见本行后段）；设置页新增“强制中继连接”（保存 `turn_mode`，`SessionOptions::relay_mode` 映射为 MiniRTC `TurnMode`，ADR-038）；Ctrl/Command 互换设置已接通（`macos_modifier_swap` 在发送前重写键盘动作并锁存到 chord 结束，设置页与连接会话页按远端平台显示开关，保存即时生效）；被控端已广告显示器分辨率列表并执行控制器请求（仅在已广告的显示键与模式内应用、失败回滚、最后一个控制端断开后恢复），控制端连接时在 hello 中携带按设备记住的偏好，被控端在其仍受支持时重新应用（Windows 侧同经 `windows_resolution` 后端）；控制端键盘按主机平台选择布局文本或按键边（`lib/keyboard.ts` 移植 `WindowsImeTypingKey` 与 AltGr 文本和弦；离屏 `textarea` 接收输入法/死键组合，上屏文本经 `session_text` 发送；`KeyboardEvent.code` 映射 Windows 扫描码/E0 扩展位并透传到主机；Windows 专用 `WH_KEYBOARD_LL` 在主窗口与远端键盘输入框同时有焦点且会话持有控制权时拦截 Win/左 Alt 系统快捷键与 Ctrl+Esc，`Ctrl+Alt+F` 由钩子吞掉并请求主窗口切换全屏（WebView 同组合回退），失焦释放仍按住的键；快照新增 `hostPlatform`/`textInput`，见 ADR-032，扫描码与快捷键策略单测及会话页交互测试）；会话页麦克风按钮经 `session_set_microphone` 切换共享（快照新增 `microphone` 字段，按钮按 待定/占用/不可用/本地失败/连接失败 显示状态与提示，1 项会话页测试），控制端 ticker 在 Ready 后采集默认输入并按 10ms 帧发送（失败回报并停止），被控端主循环把收到的 PCM 写入虚拟声卡（每主机一个控制端，Busy/Unavailable/Off/断开时释放）；控制端剪贴板同步在全局开关之外支持按设备关闭（`session_clipboard_sync`/`session_set_clipboard_sync` 读写 `preference_key` 停用标记，连接后会话页开关即时生效，保存设置时重算有效值，见 ADR-039，1 项会话页测试） |
| 8 | 平台 FFI（DXGI/ScreenCaptureKit…） | `rust/cacrremote-platform` | gated | 8a 采集缓冲所有权、8b-1 macOS 分辨率策略、8b-9/8b-10 macOS 剪贴板与文件 offer、8c-1/8c-2/8c-3 Windows 采集、光标与隐私策略、8e NV12 缩放已 gate；Windows GDI 采集（`windows_gdi_capture`）与 WGC 采集（`windows_wgc_capture`，WGC 优先、GDI 回退）、SendInput 输入与合成指针触摸/笔注入（`windows_send_input`）真实后端已接线；macOS 与 Windows 显示分辨率查询/应用/恢复已接入被控端（Windows 仅交叉编译验证）；Windows 隐私屏覆盖与输入屏蔽、OLE 文件剪贴板已接入；被控端每 2s 复核显示器拓扑，变化时重启采集、更新输入几何并重新公告主机信息；无显示器主机在启动时插入安装包准备的 usbmmidd 虚拟显示器并在停止时拔出，启动分辨率沿用上次物理显示器模式（HKLM/HKCU `LastAttachedDisplayModeV2` 原子记录，旧版打包 DWORD 可迁移）；macOS 无显示器主机按设置创建/释放自有虚拟屏（8b-19）；153 项 macOS 单测 + 80 项 Windows 服务单测（12 项策略 + 6 项注册 + 13 项 helper 协议/状态 + 16 项安全输入解析/命令 + 9 项共享采集 + 6 项会话 helper 进程 + 3 项安全桌面采集 + 10 项服务主机状态/输入路由 + 5 项 RDP 会话交接决策，macOS/CI 均运行）+ 10 项 Windows 专属单测（Windows CI 运行）+ 虚拟显示器记住模式 3 项；服务主机已移植会话/安全输入 helper 监督与状态/SAS/键鼠路由（8c-23），无人值守主机启动与 RDP handoff（8c-24）已接入；`--service`/`--session-helper`/`--secure-input-helper` 入口、helper 副本刷新与安装器服务注册已接线，运行时仍需 Windows 实机验证；Linux 后端已删除，X11/Wayland 光标映射不再提供 |
| 9 | MiniRTC 绑定 | `rust/cacrremote-minirtc-sys` + `rust/cacrremote-minirtc` | gated | bindgen + `libminirtc.a` 与全部 xmake 静态依赖已链接；安全 `Peer`（创建/Init/Join/Leave/销毁、信令交换、视频/音频/数据/网络/编码视频回调、加流、可靠/非可靠发送、NV12 视频与 960 字节 PCM 发送、远端关键帧请求）11 项单测；日志 ABI（`install_log_sink`/`disable_logging`）1 项单测并接入控制器诊断；`FitVideoResolution`/`EncoderResolutionSelector` 7 项单测、`SdrColor` 5 项单测 + 40 组随机差分逐字节一致；采集侧发送随单元 8；`MiniRtcSendSignalMessage`/`MiniRtcSetAnnouncementCacheDirectory` 已绑定（`Peer::send_signal_message`、`Peer::set_announcement_cache_directory`），信令消息经控制器有界队列与客户端桥转发，1 项单测 |
| 10 | 文档与 CI 同步 | 全部 README、docs、workflows | gated | 各单元随迁随改；根 README 与 `docs/BUILD*.md` 描述 Rust + Tauri 2 桌面端与 Xmake 构建的 MiniRTC 依赖，`docs/gui-architecture.md` 只描述当前实现，USER_GUIDE/FAQ 描述 Windows 服务、登录前远控与安全桌面控制；CI 对 `rust/*` 与 `apps/desktop-tauri/src-tauri` 逐一执行 fmt/clippy/test，macOS/Windows 打包 Tauri，UI 任务执行 typecheck/build/单测/Playwright |

## 单元 1：`libs/wire` 拆分

`libs/wire` 不是一个整体，按可独立验证的子单元推进：

| 子单元 | 源文件 | Rust 模块 | 验证方式 |
| --- | --- | --- | --- |
| 1a | `display_stream_id.h` | `display_stream_id.rs` | 纯函数，单测 |
| 1b | `display_resolution.h` | `display_resolution.rs` | 纯函数，单测 |
| 1c | `video_frame_rates.h`、`stream_names.h` | `constants.rs` | 常量断言 |
| 1d | `first_frame_retry.h` | `first_frame_retry.rs` | 时序状态机，单测 |
| 1e | `file_transfer_format.h` + `.cpp` | `file_transfer.rs` | 31/28 字节布局 + 差分 |
| 1f | `web_clipboard_protocol.h` | `web_clipboard.rs` | UTF-8 校验 + 分片重组差分 |
| 1g | `remote_cursor_shape.h`、`remote_cursor_presentation.h`、`remote_cursor_bitmap.h` | `cursor.rs` | 策略状态机单测 |
| 1h | `preview_subscription.h` | `preview_subscription.rs` | JSON 差分 |
| 1i | `display_resolution_preferences.h` | `resolution_prefs.rs` | JSON 差分 |
| 1j | `app_version.h` + `.cpp` | `app_version.rs` | 版本比较差分（用例最多） |
| 1k | `remote_action.h` + `.cpp` | `remote_action.rs` | JSON 往返差分（最大） |

## 单元 2：`libs/controller` 拆分

`libs/controller` 一半是可移植逻辑，另一半是文件系统、MiniRTC 与平台代码。按可独立
验证的子单元推进；纯逻辑用差分测试，平台/文件系统部分随后续单元落地。

| 子单元 | 源文件 | Rust 模块 | 状态 | 验证方式 |
| --- | --- | --- | --- | --- |
| 2a | `mobile_game_layout.h/.cpp` | `game_layout.rs` | gated | JSON 差分：103 条语料 + 随机 fuzz |
| 2b | `relative_mouse_motion.h` | `relative_mouse.rs` | gated | 差分：动作序列逐字节一致 |
| 2c | `mobile_video_timing.h` | `video_timing.rs` | gated | 差分：边界时间戳 |
| 2d | `mobile_controller_protocol.h` | `protocol.rs` | gated | 差分：5 个消息构造器（`NetworkReport` 待单元 9） |
| 2e | `mobile_cursor_presentation.h` | `cursor_presentation.rs` | gated | 单测 + `DisplayScale` 差分（PNG 解码待单元 8） |
| 2f | `mobile_game_input.h` | `game_input.rs` | gated | 差分：事件序列的输出动作逐字节一致 |
| 2g | `file_transfer_core.h` | `file_transfer_core.rs` | gated | 单测 14 项 + 20 条脚本化差分 + 随机 fuzz |
| 2h | `file_browser.h/.cpp`、`controller_files.cpp` | `file_browser.rs`、`controller_files.rs` | gated | 目录/分页/目标路径 + 控制器命令差分；线程语义由单测覆盖（ADR-009） |
| 2i | `mobile_device_trust.cpp` | `cacrremote-controller::device_trust` | gated | Ed25519/SHA-256 与 OpenSSL 逐字节一致（ADR-005） |
| 2j | `controller_session.*`、`latest_frame`、`encoded_video`、`frame_image`、音频、诊断 | `cacrremote-controller::{controller_session,diagnostics,latest_frame,encoded_video,frame_image}` | gated | 控制器状态机（登录/加入/能力/预览/输入确认/剪贴板/文件/帧槽/编码视频）14 项单测；原生剪贴板包的有界收取/发送与 chunked 能力标志 3 项；帧槽与截图 9 项、编码视频 7 项、诊断白名单与轮转 3 项；控制器推送文件（连接/常规文件校验、队列逐块发送、`file_feedback` ACK、进度回调）2 项单测；远端分辨率/视频设置（HostInfo 能力、首连自动请求一次、请求窗口与帧率门控、已应用/回退、10s 过期、当前模式偏好）4 项单测；隐私状态（修订号单调、本地解锁提示、命令准入与重发门控、relock 守卫）4 项单测；MiniRTC 日志 ABI 已接入审计白名单 |
| 2j-1 | `macos_modifier_swap.h`（原 `apps/desktop/src/gui/features/input/macos_modifier_swap.h`，已删除（历史来源）；Ctrl/Command 与 Win/Super/Control 互换，chord 内锁存） | `cacrremote-controller::macos_modifier_swap` | gated | 单测 6 项（Ctrl 按下/抬起映射 Command、chord 内切换偏好不生效、Win/右 Win 映射 Control、非映射键与非键盘动作直通、keyboard_state 泛 Ctrl/左 Ctrl 去重、按控制端平台判定 `applies_to`）+ 控制器集成 1 项（发出的按下/抬起包为映射后键值）；Tauri 设置页与会话页接线 |
| 2k | `mobile_microphone`、`mobile_direct_connection`、`mobile_id_proxy`、`history_server_endpoint` | `cacrremote-minirtc::history_server_endpoint`、`cacrremote-core::lan_identity` | gated | 历史服务器端点已 gate（小写/尾点/嵌入端口/WebSocket 路由/IPv6 规范化/非法回退）；LAN 端点解析/地址规范化/6 位口令格式/Argon2id 校验 4 项单测；证书、加密口令存储、mDNS/UDP 会话已由 `lan_certificate`/`lan_password_store`/`lan_mdns_wire` 与 LAN 会话管理器落地（6ab/6ac/6ag、单元 7） |
| 2k-1 | `network/lan/lan_identity.*`、`lan_password.*` 的解析与口令 | `cacrremote-core::lan_identity` | gated | 单测 4 项（端口/括号 IPv6/尾点 DNS、DNS 标签规则、口令字母表与随机生成、Argon2id 哈希/错误口令/损坏记录） |
| 2l | `mobile_microphone`、C++ `microphone_runtime` 的请求/状态协议、`virtual_microphone` | `cacrremote-controller::controller_session`（请求/状态/超时状态机）、`cacrremote-core::host_session`（控制流门控）、`cacrremote-platform::microphone`（cpal 采集/重采样/虚拟声卡播放） | gated | 控制器 5 项（Ready 跟随、Busy/Unavailable 停止、超时、本地失败、wire 类型）+ 平台 12 项（48k 直通/24k/96k 重采样、混音与 10ms 帧、队列上限、虚拟声卡匹配）+ host_session 1 项（仅控制流接受请求）；桌面 ticker 采集/发送、被控端每主机一个虚拟麦克风、会话页按钮与 1 项 UI 测试；Windows 交叉 clippy 通过，真机音频待验证 |

## 单元 5：`apps/mcp` 拆分

该单元已随 CLI/MCP 删除（ADR-015），下表为删除前的迁移记录。
Node 侧的 `src/*.ts` 迁到 Rust；`ui/*.ts` 是浏览器面板，作为 Web 资源保留（随单元 7）。
zod 校验由 serde 结构体 + 显式校验替代，错误码与字段名保持一致。

| 子单元 | 源文件 | Rust 模块 | 状态 | 验证方式 |
| --- | --- | --- | --- | --- |
| 5a | `common.ts`、`environment.ts`、`browser-host.ts` | `common.rs`、`environment.rs`、`browser_host.rs` | gated | 单测 12 项 |
| 5b | `store.ts`（配置/凭据/锁） | `store.rs` | gated | 单测 8 项（内存凭据桩 + 真实临时目录） |
| 5c | `native.ts` | `native.rs` | gated | 单测 5 项（Python 假 agent，覆盖 RPC/超时/协议校验） |
| 5d | `sessions.ts` 视图模型、`describe`、面板选择、连接错误映射、解锁状态、观察/快照作用域、`wait_ui` 匹配 | `sessions.rs` | gated | 单测 11 项 |
| 5e | `sessions.ts` 会话引擎：连接/状态/断开/视图绑定 | `engine.rs` | gated | 单测 4 项（Python 假 agent，覆盖连接、失败映射、鉴权前置） |
| 5f | `sessions.ts` 输入与观察动作：截图、动作+等待、多屏捕获、拖拽、音频、视频设置、剪贴板、文件分页、桌面/`wait_ui`、系统、解锁流程、窗口、预览 | `engine.rs` | gated | 单测 4 项（观察 id 作用域、文件分页、快照/UI 匹配、解锁验证+视频票据+捕获/拖拽） |
| 5g | `sessions.ts` 恢复与监视：`setRecovery`/`startRecovery`/`monitor`/`recover`/`waitForSession` | `engine.rs` | gated | 单测 1 项（closed→reconnecting→新会话，视图重映射） |
| 5h | `common.ts` 的 zod 校验层、`connectUI`、`waitForConnection` | `schema.rs`、`engine.rs` | gated | 单测 4 项（动作/等待/截图/面板输入/连接参数校验，UI 连接与视图等待） |
| 5i | `ui-actions.ts` 面板动作分派 | `engine.rs` | gated | 单测 1 项（设备列表、ready、参数校验、连接与控制） |
| 5j | `terminal.ts` 本地终端通道（Unix 域套接字 + JSON 行协议 + 描述符文件） | `terminal.rs` | gated | 单元 1 项 + 集成 1 项（socket 往返、帧校验、ready/connect） |
| 5k | `terminal-view.ts`（交互式终端渲染，`cacrremote-mcp view`） | `terminal_view.rs` | gated | 单元 4 项（帧行/视口校验、按键、颜色深度）；TTY 交互需人工验证 |
| 5l | `browser.ts`（HTTP 面板、配对、一次性启动器、setup IPC） | `browser.rs` | gated | 单元 4 项 + 集成 1 项（Host/Origin/CSRF 拒绝、配对 Cookie、状态动作）；Windows 命名管道待平台单元 |
| 5m | `server.ts`（MCP 工具/资源注册、JSON-RPC stdio）、`main.ts`（CLI：serve/setup/view） | `server.rs`、`main.rs`、`tool_text.rs` | gated | 单元 5 项 + CLI 冒烟（initialize/tools-list/call、apps 投影 42 工具） |

## 单元 8：平台层拆分

平台代码按“可移植所有权/协议”与“每 OS 后端”拆分；后端需在对应平台补跑。

| 子单元 | 源文件 | Rust 模块 | 状态 | 验证方式 |
| --- | --- | --- | --- | --- |
| 8a | `screen_capturer/captured_nv12_frame.*` | `cacrremote-platform::captured_nv12_frame` | gated | 单测 4 项（奇数/溢出尺寸拒绝、短缓冲拒绝、描述符字段、retain 跨帧释放与短目标拒绝） |
| 8b-1 | `display_resolution_mac.h`（模式枚举/筛选/排序/截断、应用与恢复） | `cacrremote-platform::macos_resolution` | gated | 单测 8 项（密度/刷新率/IO 模式排序、不可用/隔行/拉伸过滤、Retina 像素尺寸、非法当前模式、截断保留活动模式、原生显示键、像素尺寸匹配、实机枚举自洽）；本机实测枚举到 26 个模式（当前 1920×1080，Retina 3840×2160），应用当前模式、错误显示键拒绝、恢复闭包空操作均通过；实机切换分辨率未执行 |
| 8b-2 | `screen_capturer_sck_impl.mm` 像素缓冲/错误分类 | `cacrremote-platform::macos_capture` | gated | 单测 4 项（SCStream 错误分类、带 stride 的 NV12 紧凑拷贝、全范围归一化、短缓冲/坏 stride 拒绝） |
| 8b-3 | `screen_capturer_sck.cpp` / `screen_capturer_sck_impl.mm` SCStream 采集 | `cacrremote-platform::macos_sck` | gated | 屏幕枚举、按显示启动/停止、帧回调（NV12）、帧率更新、中断上报；单测 1 项（零帧率拒绝）；被控端主循环消费中断并在 2s 后重建采集（显示丢失先使隐私滤镜重新确认）；本机终端无屏幕录制权限，未实机采集 |
| 8b-4 | `macos/input/{mouse,keyboard}/*`（CGEvent 注入） | `cacrremote-platform::macos_input` | gated | 单测 4 项（绝对坐标裁剪、连击链/距离/超时、104 键映射与修饰键 flags、Win VK→CGKeyCode 唯一性）；需辅助功能权限实机验证 |
| 8b-5 | `macos/autostart.mm`（LaunchAgent plist、标记迁移、原子写入） | `cacrremote-platform::macos_autostart` | gated | 单测 4 项（新 plist 字段、迁移不创建/不重复、保留 launchd 覆盖键、异 Label/坏 plist 不接管）；`_NSGetExecutablePath` 由 `current_exe` 替代 |
| 8b-6 | `macos/path_backend.cpp`（配置/缓存/日志/可执行目录） | `cacrremote-platform::macos_paths` | gated | 单测 3 项（绝对 XDG 优先、相对值回退、日志与缓存布局） |
| 8b-7 | `macos/system_info.cpp`（en0 MAC、主机名、Wayland=false） | `cacrremote-platform::macos_system_info` | gated | 单测 3 项（主机名、12 位大写十六进制 MAC 或空、非 Wayland）；`getifaddrs`/`gethostname` 直接 FFI，sdl_alen 有界读取 |
| 8b-8 | `macos/privacy/privacy_capture_state.h`（修订号、排除窗口、滤镜应用确认、显示关闭） | `cacrremote-platform::macos_privacy_capture` | gated | 单测 3 项（发布需匹配确认、显示关闭阻断、空窗口与失效语义）；覆盖窗口与 SCK 排除滤镜已在 `macos_privacy` 与 Tauri 被控端 `host.rs` 接线 |
| 8b-9 | `macos/clipboard.mm`（NSPasteboard 文本/文件 URL、128 文件上限、changeCount） | `cacrremote-platform::macos_clipboard` | gated | 单测 1 项（通用剪贴板可访问、changeCount 稳定）；`RunClipboardMonitor`/`WakeClipboardMonitor` 的职责由 `cacrremote-core::clipboard_controller` 的采样轮询承担并已在被控端主循环接线；写盘/读文件需剪贴板权限实机验证 |
| 8b-10 | `macos/clipboard_file_offer.mm`（marker + token 的 Finder 粘贴检测、FSEvents 全盘监听、16 任务上限、`.cacrremote-receiving-*` 暂存与 `renameatx_np(RENAME_EXCL)` 重名副本） | `cacrremote-platform::macos_file_offer` | gated | 单测 3 项（复制的 marker 触发批次落盘并删除 marker、错误 token 的伪造 marker 不消费、同名文件保留为 " (1)" 副本）；Finder 实机粘贴需剪贴板权限验证 |
| 8b-14 | `privacy/privacy_controller.*`（宿主隐私屏状态机：能力刷新、显式/自动激活、显示关闭帧确认、本机解锁、拒绝命令、恢复） | `cacrremote-platform::privacy_controller` | gated | 单测 9 项（能力发布与无采集失败、启用/禁用恢复、本机解锁组合键、采集丢失失败、自动激活与取消、显示关闭帧、拒绝命令保留覆盖、文本热更新、关闭时恢复后端） |
| 8b-15 | `macos/privacy/*`（AppKit 覆盖/光标面板、CGEventTap 输入拦截、私有 CGS 光标隐藏、显示关闭守卫子进程） | `cacrremote-platform::{macos_privacy,macos_privacy_display}` | gated | 单测 4+2 项（注入事件放行、本机解锁组合键、未拦截放行、tap 掩码覆盖键盘/鼠标/媒体键；显示关闭守卫参数）；需屏幕录制与辅助功能权限实机验证 |
| 8b-11 | `macos/screen_lock.cpp`（`CGSessionCopyCurrentDictionary` 控制台/锁屏查询、login.framework `SACLockScreenImmediate` 运行时解析） | `cacrremote-platform::macos_screen_lock` | gated | 单测 1 项（查询返回三态之一）；锁屏调用有副作用，未在测试中执行 |
| 8b-17 | `common/posix_instance_activation.cpp`、`windows/gui/instance_activation.cpp`（二次启动唤起已有窗口） | `cacrremote-platform::instance_activation`、Tauri `run`/`setup` | gated | macOS 3 项单测（发送的激活被接收且只消费一次、socket 私有 0700 并随接收端删除、非法应用名拒绝），Windows 3 项单测（窗口名含用户 SID、非法名拒绝、同进程收发往返）；macOS 在私有目录 `/tmp/cacrremote-activation-<uid>` 绑定 FNV-1a 命名的非阻塞 `SOCK_DGRAM`，Windows 在独立线程建 message-only 窗口并用 `ChangeWindowMessageFilterEx` 放行低完整性进程的裸通知；二次启动 `request_activation` 在 5 秒内每 50ms 重试（覆盖启动竞态）后退出，运行中的实例每 250ms 轮询并 show/unminimize/focus 主窗口；`x86_64-pc-windows-msvc` check+clippy 通过，Windows 运行时仍需实机验证 |
| 8b-18 | `macos/runtime_daemon.mm`、`windows/runtime_daemon.cpp`（异常退出守护进程：看门狗握手、1s 重启、正常退出/注销/关机解除） | `cacrremote-platform::{runtime_daemon,runtime_daemon_macos,runtime_daemon_windows}`、Tauri `run`/`save_settings` | gated | macOS 用 fd 3 socketpair + kqueue `EVFILT_PROC`/`NOTE_EXIT` + `posix_spawn`（CLOEXEC 默认、仅继承 stdio 与控制套接字）、`NSWorkspaceWillPowerOffNotification` 解除；Windows 用可继承的停止/就绪事件 + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` + 隐藏窗口处理 `WM_QUERYENDSESSION`/`WM_ENDSESSION`；两平台 `set_enabled` 保存即生效、失败回滚偏好；1 项参数单测 + 1 项 macOS 集成测试（真实二进制经 fd 3 完成 `R`/`A`/`A` 握手并随 `S` 退出）；Windows 重启路径仍需实机验证，见 ADR-034 |
| 8b-19 | `macos/virtual_display/headless_display.mm`（无显示器 Mac 自有虚拟屏：合成输出过滤、创建/释放、刷新率跟随、延迟释放） | `cacrremote-platform::macos_headless_display`、Tauri `host.rs`/设置页 | gated | 4 项单测（合成输出 `'unkn'/'virt'` 判定、更新策略保留活动流/空闲释放/离线替换、刷新目标不低于 60Hz、刷新差阈值）；复用隐私屏 `create_virtual_display`（串号 1），2s 检查、失败 8s 重试、2.5s 延迟释放；启动前创建、运行中随 2s 拓扑检查更新、停止后释放；设置页 macOS 显示“未连接显示器时自动创建虚拟屏”，保存即时生效（ADR-040）；无显示器与热插拔仍需实机验证 |
| 8b | macOS 隐私 / 托盘 / 解锁 / 权限迁移 | 已落地（8b-5 自启动、8b-11 断线锁屏、8b-12 单实例、8b-13 更新 helper 平台、8b-14/8b-15 隐私屏、8b-17 二次启动激活、8b-18 异常退出守护进程、8b-19 无显示器虚拟屏） | gated | 单实例（launcher/client `flock`、符号链接/属主拒绝；Windows 命名互斥体见 8c-8）5 项单测；二次启动激活 3 项 macOS 单测（Windows 3 项见 8b-17）；更新平台 helper（私有临时目录、job 目录、引号、维护 FIFO、锁前缀、提权安装）6 项单测；macOS 隐私屏已接入 Tauri 被控端（控制器命令准入、自动激活、状态广播、覆盖/黑屏/关闭显示器、SCK 排除窗口、中断恢复：显示丢失使滤镜重新确认，采集失败标记 Failed 并 2s 后重启）；安装器的权限迁移标记由 `macos_permissions` 在启动时消费（逐服务进度、系统请求、设置页“系统权限”面板显示状态并可重试，3 项单测）；沉浸式全屏由 `macos_window` 按窗口在全屏与默认演示选项间切换（设置页开关）；Windows 隐私后端见 8c-6；Windows 侧与辅助功能/屏幕录制授权的实机验证仍待；display-off 开始/结束时按实际采集重新公告 `HostInformation`、分辨率列表与输入几何（隔离期只公告虚拟屏单显示器，退出恢复物理列表，见 ADR-045） |
| 8f | `speaker_capturer/*`（系统声音采集控制器、macOS ScreenCaptureKit 音频、Windows WASAPI 进程回环、10ms 分帧与 80ms 队列、重试与代次） | `cacrremote-platform::{speaker_capture,macos_speaker,windows_speaker}`、`cacrremote-core::host_session`、`apps/desktop-tauri/src-tauri/src/host.rs` | gated | 控制器：独立 worker 线程，48kHz 单声道 S16，保留最新 80ms，按 480 样本（10ms）出帧；启动失败重试 3 次（1s 起指数退避），100ms 健康检查，代次/回调代数取消，关闭 5s 宽限；6 项假后端单测（分帧、重试、停用、静音重启、静音失败、关闭）。macOS：ScreenCaptureKit `capturesAudio` + `excludesCurrentProcessAudio`，48k 单声道；按原生规则校验 ASBD，float/int16、planar/interleaved 下混，5 项转换/尺寸单测；已在本机用 `afplay` 播放系统提示音实测采到非静音 PCM（约 3.9 万样本）。Windows：WASAPI 进程回环（`ActivateAudioInterfaceAsync` + `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`，排除本进程树），事件驱动 20ms 缓冲，48k 单声道 S16；platform crate 已通过 `x86_64-pc-windows-msvc` check+clippy，运行时仍需 Windows 实机验证。接线：`DataOutcome::AudioCapture(bool)` 控制命令；被控端维护请求者集合，任一请求即启动、最后一人关闭即停止；每帧 960 字节经 `Peer::send_audio` 广播到 `control_audio`，控制端既有 Web Audio 播放链路接收。静音本地输出（“仅在控制端播放音频”）：设置页开关 `mute_local_audio`（macOS 14.2+ 才显示，`platform_supports_muted_output`）；任一控制端收听且开关开启时重启采集并切入静音后端，最后一人停止收听或断开即恢复。macOS 用 Core Audio 进程 tap（`CATapDescription` mono global exclude self、`CATapMutedWhenTapped`、私有 aggregate、线性重采样到 48k，3 项重采样单测）；Windows 用默认渲染端点 `IAudioEndpointVolume::SetMute`，外部手动取消静音后不再强制恢复；静音采集重试耗尽上报 `host-warning` 提示。每控制端暂停：控制器切换收听时经 `Peer::set_audio_send_paused`（`MiniRtcSetAudioSendPaused`）按 remote id 暂停/恢复该控制器的音频流，共享采集、视频与数据不受影响；Host 单测断言暂停调用向 cloud/direct 两端 fan-out。 |
| 8e | `common/nv12_scaler.cpp`（I420 分离色度后缩放） | `cacrremote-platform::nv12_scaler` | gated | 单测 3 项（同尺寸恒等、双向缩放、非法几何/短缓冲拒绝）；与 C++ 参考实现 25 组随机输入 × 4 种滤波逐字节一致 |
| 8b-16 | `gui/runtime/display_resolution_runtime.cpp`（被控端分辨率：广告模式列表、请求准入与应用、失败回滚、最后控制端断开后恢复、重连偏好） | `cacrremote-platform::macos_resolution`、`cacrremote-core::host_session`、Tauri `display_modes.rs`、`cacrremote-controller` | gated | 单测 10 项（控制器 hello 携带记住的偏好；host session 只接受控制流的分辨率请求并透出偏好；Tauri 侧广告模式列表、仅在已广告的显示键/模式内应用、状态回复回带当前列表、变更后向全部控制端重新广告、启动偏好只应用一次、空闲 2s 后恢复原模式、失败请求回滚并释放恢复记录）；`PlatformResolution` 在 macOS 调用 CoreGraphics、Windows 调用 `windows_resolution`（`EnumDisplaySettingsW`/`ChangeDisplaySettingsExW` 动态切换，设备名|DeviceID 作显示键，`pixel_size` 在 Windows 无对应项而忽略）；分辨率变更后的采集几何沿用原实现（不重启 ScreenCaptureKit） |
| 8c-4 | `platform/windows/screen_capturer/display_resolution_win.h`（模式枚举/去重与刷新率近邻、动态切换与校验、失败回滚、恢复） | `cacrremote-platform::windows_resolution` | gated | 单测 4 项（无设备名的显示器解析为空、UTF-16 设备名截断与读取、仅有效分辨率进入 wire、display flags 联合体往返）；`x86_64-pc-windows-msvc` check+clippy 通过，运行时仍需 Windows 实机验证 |
| 8c-5 | `platform/windows/input/touch.*`、`pen.*`（触点相位→指针标志、显示内像素定位、压感/倾斜/笔键、断开抬起、合成指针设备能力探测） | `cacrremote-platform::{windows_input,windows_send_input}`、Tauri `host.rs` | gated | 单测 4 项（相位→`POINTER_FLAG_*`、归一化坐标落点与末像素、压感/倾斜/笔键与 id 偏移、非法触点拒绝）；`CreateSyntheticPointerDevice` + `InjectSyntheticPointerInput` 按触摸/笔设备分批注入，空帧/断开以 CANCEL 抬起；被控端按设备创建成功与否公告 `supports_native_touch`；`x86_64-pc-windows-msvc` check+clippy 通过，运行时仍需 Windows 实机验证 |
| 8c-8 | `platform/windows/single_instance.cpp`（每用户每角色命名互斥体、令牌 SID、`Global` 命名空间） | `cacrremote-platform::single_instance`、Tauri `run` | gated | Windows 2 项单测（互斥体名含用户 SID 与角色、同角色独占且释放后可再获取、跨角色独立）；`OpenProcessToken` + `GetTokenInformation(TokenUser)` + `ConvertSidToStringSidW` 取当前用户 SID，`CreateMutexExW("Global\\<app>.<sid>.<role>", SYNCHRONIZE)`，`ERROR_ALREADY_EXISTS` 视为已在运行；POSIX 分支保持原 flock 行为与 5 项单测；`x86_64-pc-windows-msvc` check+clippy 通过，运行时仍需 Windows 实机验证 |
| 8c-9 | `platform/windows/clipboard_file_offer.cpp`（`IDataObject`/`IDataObjectAsyncCapability` 虚拟文件、STA 消息循环、占用判定与清除） | `cacrremote-platform::{file_offer,windows_file_offer}`、Tauri `clipboard.rs` | gated | 单测 2 项（`FILEGROUPDESCRIPTORW` 条目/大小/标志，名称清洗、尾部点空格裁剪、空名回退与 259 字符截断）；专用 STA 线程 `OleInitialize` + 消息循环，注册 `FileGroupDescriptorW`/`FileContents`/`Preferred DropEffect`；`GetData(FileContents)` 仅启动下载并返回惰性 `IStream`（首次读写才等待批次、`SHCreateStreamOnFileEx` 打开），描述符同步返回；`GetClipboardOwner` 判定占用、`OleIsCurrentClipboard` 成立才清空；本机读取仍走 `CF_HDROP`（≤128 项、读取不完整视为无文件）；与 macOS 共用 `FileBatch`/`FileOfferTarget` 便携 trait；`x86_64-pc-windows-msvc` check+clippy 通过，Explorer 粘贴需 Windows 实机验证 |
| 8c-10 | `platform/windows/screen_capturer/screen_capturer_dxgi.*`（`IDXGIFactory1` 适配器/输出定位、`DuplicateOutput`、staging 读回、指针合成、静止重发、访问丢失退出） | `cacrremote-platform::windows_dxgi_capture`、Tauri `host.rs` | gated | 单测 3+2 项（行距补齐裁剪为紧凑行、短行不越界、指针 64px 余量边界；90/180/270/无旋转像素布局与短缓冲拒绝）；按 `HMONITOR` 遍历适配器输出取已附着桌面的输出，`IDXGIOutput1::DuplicateOutput` 建复制，接受 BGRA8；HDR 输出改用 `DuplicateOutput1` 请求 FP16 并逐行色调映射（见 8c-11），旋转输出按 `Rotation` 在 BGRA 上顺时针旋转（见 8c-11 的 ADR-030），`AcquireNextFrame(16ms)` + staging `Map` 读回 + `pack_rows` 去行距 + BGRA→NV12，桌面静止每 1s 重发上一帧，指针靠近时经共享 `Dib` + `draw_cursor` 合成；自动顺序 `DXGI → WGC → GDI`，访问丢失（UAC/锁屏/全屏切换）按 500ms 节奏在原线程重建复制并清空缓存帧，持续失败等宿主拓扑复核整体重启；`x86_64-pc-windows-msvc` check+clippy 通过，运行时仍需 Windows 实机验证 |
| 8c-11 | `hdr_capture.cpp` / `hdr_tone_map_math.h`（SDR 白点检测、FP16 复制/帧池、scRGB→SDR 色调映射） | `cacrremote-platform::{windows_hdr_capture,hdr_tone_map}`、`windows_dxgi_capture`、`windows_wgc_capture` | gated | 单测 2 项（设备名截断、FP16 行按行距映射到 BGRA8；`tone_map_sc_rgb_row` 原有 7 项）；`IDXGIOutput6::GetDesc1` 的 `RGB_FULL_G2084_NONE_P2020` 判定 HDR，按设备名匹配 `QueryDisplayConfig` 取 `DISPLAYCONFIG_SDR_WHITE_LEVEL`（默认 200/80）；DXGI 用 `IDXGIOutput5::DuplicateOutput1([FP16,BGRA8])` 且拒绝被协商成 BGRA8 的复制，WGC 帧池改用 `R16G16B16A16Float`；读回行经 CPU `ToneMapScRgbRow` 转 BGRA8（原 GPU 着色器的回退路径，未移植着色器），HDR 只在启动时判定、会话中切换需重启采集；`x86_64-pc-windows-msvc` check+clippy 通过，HDR 实机色彩/白点仍需验证 |
| 8c-12 | `platform/windows/updater/update_platform.cpp`（InstallLocation 注册表定位、私有更新目录 ACL、UAC 提升、维护互斥体、服务停止/恢复、NSIS 静默安装） | `cacrremote-platform::windows_update`、Tauri `update.rs` | gated | Windows 3 项单测（引号规则、程序自身兼任 helper、互斥体 SHA-256 命名）；按 64 位及旧版 32 位注册表视图读取 `InstallLocation` 并要求与当前程序一致，非提升用户建 SDDL 保护的私有目录（提权时用 ProgramData），协调进程持有 `Global\CaCrRemoteUpdate-<sha256>` 互斥体、只读锁定 relocated helper、发布 ready 后等待 commit 与主程序退出，再经 `ShellExecuteExW(runas)` 运行 `--install`；安装侧复制包到私有目录并复验、停止 `CaCrRemoteService`、等待同名进程退出、以 `/S /CACRREMOTE_UPDATE /D=<安装目录>` 运行 NSIS，结束后恢复服务；`x86_64-pc-windows-msvc` check+clippy 通过，UAC/服务/安装运行时仍需 Windows 实机验证 |
| 8c-7 | `platform/windows/screen_capturer/wgc_capturer.*`（Graphics Capture 显示器项、自由线程帧池、光标采集、BGRA8 帧读回与 NV12 转换、按帧率丢帧） | `cacrremote-platform::windows_wgc_capture`、Tauri `host.rs` | gated | 单测 1 项（带行距补齐的 BGRA 帧与紧凑帧逐字节一致，行距不足/缓冲过短拒绝）；`IGraphicsCaptureItemInterop::CreateForMonitor` + `CreateFreeThreaded` 帧池 + `FrameArrived` 回调，帧经 staging texture `Map` 读回、`bgra_to_nv12_strided` 转换；启动时按需 `CoInitializeEx(MTA)`（已有 STA 时沿用），`SetIsCursorCaptureEnabled(show_cursor)`、非 BGRA8/过小帧丢弃、按单调时钟间隔丢帧；被控端按 Auto 顺序在 DXGI 之后尝试 WGC，失败（旧系统、安全桌面、DRM）回退 GDI；`x86_64-pc-windows-msvc` check+clippy 通过，运行时仍需 Windows 实机验证 |
| 8c-6 | `platform/windows/privacy/*`（每显示器排除采集覆盖窗、提示/纯黑画面、`WH_KEYBOARD_LL`/`WH_MOUSE_LL` 本地输入屏蔽与本机解锁、屏幕变化重建、后端线程生命周期） | `cacrremote-platform::windows_privacy_screen`、Tauri `host.rs` | gated | 单测 3 项（类名以 NUL 结尾、关闭显示器模式报告支持、后端正常创建/析构）；关闭显示器模式启动 `windows_privacy_display` 守卫（见 8c-13），健康检查失败或断开时立即停止并恢复桌面；覆盖窗以 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 排除采集并点击穿透，远程注入按 `dwExtraInfo` 标记放行，Ctrl+Alt+Shift+Esc 立即卸载钩子并上报 emergency exit；`x86_64-pc-windows-msvc` check+clippy 通过，覆盖窗/输入屏蔽/排除采集需 Windows 实机验证；本地触摸不经低级鼠标钩子，未屏蔽 |
| 8c-13 | `platform/windows/privacy/privacy_display_off.*`（父进程/停止/就绪句柄、CCD 布局快照与隔离、usbmmidd 归属追踪、最大化窗口恢复、退出/失联恢复） | `cacrremote-platform::windows_privacy_display`、`windows_virtual_display`、Tauri `main`/`host` | gated | 守卫以 `--windows-privacy-display-guard` 复用同一二进制，仅继承父进程、停止、就绪三个句柄；独占 `Local\CaCrRemote.PrivacyDisplayOff` 互斥体并发布 `Local\CaCrRemote.PrivacyIsolatedOutput` 事件；先把已连接 usbmmidd 目标隔离为唯一输出（活动路径按精确源模式应用，否则插入并重取），失败时回滚布局；退出或父进程消失后恢复原 CCD 快照、Taskbar 与最大化窗口；1 项参数单测，`x86_64-pc-windows-msvc` clippy 通过，实际显示隔离需 Windows 实机验证 |
| 8c-14 | `platform/windows/service/{unattended_policy,desktop_transition_policy,interactive_state,shutdown_order}.h`、服务注册/修复/启停/卸载 | `cacrremote-platform::windows_service` | gated | 18 项单测（12 项策略：心跳启动预算与进展重置、控制台会话目标矩阵、UAC 同意界面与提权进程的输入路径、注入前失败判定、锁屏事件后样本失效、投递/重试/桌面切换只发生一次、安全桌面阶段集合、裸锁屏才归一化、helper 先于 host 关停；6 项注册：服务命令行引号与大小写/分隔符归一化、注册状态判定、helper 同目录、无人值守自启动类型）；服务注册移植 `QueryServiceConfig`/`CreateService`/`ChangeServiceConfig`、认证用户启动 ACL、失败恢复动作、启停与卸载；命名管道查询移植单一截止时间（连接/写入/每个响应块共享，重叠 I/O 取消后等待完成）；`x86_64-pc-windows-msvc` clippy 通过；服务主循环与会话 helper 监督已由 8c-23 完成，无人值守主机已接入（见 8c 行） |
| 8c-15 | `platform/windows/service/service_host.cpp`（SCM 生命周期、命名管道 IPC、会话事件） | `cacrremote-platform::windows_service::host` | gated | 服务主循环注册 `StartServiceCtrlDispatcher`/`RegisterServiceCtrlHandlerEx`，处理 STOP/SHUTDOWN/INTERROGATE/SESSIONCHANGE 并上报 START_PENDING/RUNNING/STOP_PENDING/STOPPED；消息模式命名管道沿用单一实例与 1s 读写截止时间，认证用户可连（SDDL `SY/BA/GA`、`AU/GRGW`），当前处理 `ping`/`status`/`sas`（`sas.dll!SendSAS` 前临时把 `SoftwareSASGeneration` 设为 1、调用后精确恢复，客户端会话必须等于活动控制台会话），命令集由 8c-23 扩展为安全桌面键鼠/文本与 helper 路由；`x86_64-pc-windows-msvc` clippy 通过；
| 8c-16 | `platform/windows/service/{session_helper_shared.h,interactive_desktop.h,session_ui_processes.h}`、`session_helper_main.cpp` 的状态/阶段构建 | `cacrremote-platform::windows_service`（helper） | gated | 单测 11 项（helper/安全输入管道名、共享帧映射与事件名带会话号、56/68 字节帧头布局与 magic/版本 3、桌面切换注入错误集合、非 Default 桌面即安全桌面、阶段优先级 credential-ui>lock-screen>secure-desktop>user-desktop、凭据 UI 矩阵、UI 进程只统计本会话并可提前结束、WTS 锁屏回退、状态 JSON 字段/字母序与转义、错误 JSON 省略 0 错误码）；Windows FFI：`OpenInputDesktop`+`UOI_NAME` 读取输入桌面、`WTSQuerySessionInformationW(WTSSessionInfoEx)` 锁屏三态、`CreateToolhelp32Snapshot` 枚举会话内 LogonUI/Consent/LockApp；`x86_64-pc-windows-msvc` clippy 通过（2026-12-11 复核：`cargo test --lib windows_service` 中 helper 13 项通过）；
| 8c-17 | `session_helper_main.cpp` 的 `ParseSecureInput{Keyboard,Mouse,Capture,CaptureStart}Command`、`ParseInteractionTail`、`BuildMouseInputs` 决策与 `secure_text_input.h` | `cacrremote-platform::windows_service::secure_input` | gated | 单测 14 项（键盘全字段/最小形式与畸形行拒绝、stoi/stoul 前缀解析与 32 位环绕、鼠标绝对/相对与桌面名保留冒号、捕获宽高偶数掩码与零尺寸拒绝、capture-start fps 缺省 30、交互尾 stage:desktop、文本字段边界 16 KiB/64/256/NUL 与 6×+1024 缓冲、GUI 文本命令字母序生成、阶段到 Winlogon/Default 桌面、鼠标 flag 0..10 到移动/按键/滚轮（精确滚轮 9/10）矩阵、失败码 0→31 与桌面明细、键盘/鼠标成功回包）；安全桌面注入（INPUT 构建与 SendInput）随 helper 进程单元；2026-12-11 复核：`cargo test --lib windows_service` 中 secure_input 16 项通过（文件共 16 项），`x86_64-pc-windows-msvc` clippy 通过 |
| 8c-18 | `session_helper_main.cpp` 的 `Inject{Keyboard,Mouse,Text}Input`、`BuildMouseInputs`/`BuildAbsoluteMouseMoveInput` 与 `interactive_desktop.h` 的 `ScopedInteractiveDesktop` | `cacrremote-platform::windows_service::secure_input::injection` | gated | `ScopedInteractiveDesktop` 经 `OpenInputDesktop`（回退 stage 名）以 `DESKTOP_CREATEWINDOW/WRITEOBJECTS/READOBJECTS/SWITCHDESKTOP/JOURNALPLAYBACK` 绑定线程桌面，`UOI_IO` 要求桌面接收输入，注入结束恢复原桌面；键盘复用 `BuildWindowsKeyboardInput`（新增 4 参数命令入口，普通后端 `send_key` 改为同源），鼠标按 `mouse_plan` 先绝对定位再按键/滚轮（精确滚轮 9/10 传原始增量，0..8 乘 `WHEEL_DELTA`），文本复用抽出的 `build_text_inputs`/`send_text_inputs`（部分批次释放悬挂 down）；失败码 0→31 并刷新当前桌面；`x86_64-pc-windows-msvc` clippy 通过，安全桌面实机注入仍需 Windows 验证 |
| 8c-19 | `screen_capturer/secure_desktop_nv12_cache.h`、`service/{shared_capture_configuration,shared_capture_lifecycle}.h` | `cacrremote-platform::windows_service`（shared_capture） | gated | 单测 7 项（NV12 缓存：同尺寸未变化复用不重转、变化重转、奇数尺寸/短行距/短缓冲拒绝；配置仅 fps 不同时 same_surface、宽或光标变化不等；生命周期：prepare→capture 线程→stop join 后 cleanup 一次、prepare 失败仅 cleanup 不建线程、reuse 命中保留运行中生产者且不调用 prepare、reuse 拒绝重启、shutdown 后 start 返回 ShuttingDown）；票号排队保证慢 join 期间排队的 stop 不被新 start 越过；`x86_64-pc-windows-msvc` clippy 通过 |
| 8c-20 | `session_helper_shared.h` 的共享帧发布与 `PrepareSecureDesktopSharedCapture` 尺寸/头部初始化 | `cacrremote-platform::windows_service`（shared_capture） | gated | 单测 2 项（2×2 帧映射 68+6 字节、buffer_size/payload_size 初值、零/负/溢出尺寸拒绝；发布器在 `writing=1` 下写头部与负载、`buffer_size` 保留、sequence 递增、`writing=0` 收尾、短视图拒绝）；`x86_64-pc-windows-msvc` clippy 通过；共享内存映射/事件与帧生产者线程由 8c-22 完成 |
| 8c-21 | `session_helper_main.cpp`（`--session-helper` 入口、状态采样循环、桌面切换事件、状态管道、虚拟显示子协议）、`service_lifetime.h`、`usbmmidd_policy.h` 命令常量与 `QueryUsbmmiddStatus` | `cacrremote-platform::windows_service::{session_helper,helper,pipe}`、`windows_virtual_display` | gated | 入口沿用原参数（`--session-helper`/`--secure-input-helper`/`--session-id`/`--stop-event`/`--service-lifetime`，stoul 前缀与负数 DWORD 环绕）、`SetProcessShutdownParameters(0x100)`、每线程 DPI、服务生命周期互斥量丢失即终止进程、停止事件；状态循环每 1s 采样 UI 进程→输入桌面→WTS 锁屏，`EVENT_SYSTEM_DESKTOPSWITCH` 钩子经 `MsgWaitForMultipleObjects(QS_ALLINPUT)` 提前唤醒并泵消息；状态管道单实例消息模式、认证用户可连（SDDL `SY/BA/GA`、`AU/GRGW`，与 service 管道共用 `PipeListener`/`PipeSecurity`）、1s 截止读写，处理 `status`/`ping` 与 `virtual-display-status/plug/unplug`（含 privacy 变体，nlohmann 字母序 JSON，忙时返回 `virtual_display_busy`）；插拔作为 SYSTEM 任务在 worker 运行，仅接受本目录 `CaCrRemote.exe` 客户端（进程映像路径大小写不敏感比较），排队 unplug 在 plug 完成后执行且只释放本 helper 插入的显示器；`QueryUsbmmiddStatus` 用 SetupAPI 硬件 ID 判驱动是否安装（适配器列表回退）+ 包目录 + 已连接数；单测 6 项（参数、状态采样、plug/status、忙时排队 unplug、隐私插拔、未受信任/未知命令）+ 虚拟显示命令解析/状态 JSON 2 项；`x86_64-pc-windows-msvc` clippy 通过；secure input helper（安全桌面采集）由 8c-22 完成 |
| 8c-1 | `capture_backend_policy.h`、`screen_capture_method.h`、`display_info.h`、`display_presence.h`、`display_label.h`、`hdr_tone_map_math.h`、`dxgi_capture_schedule.h`、`dxgi_cursor_state.h`、`secure_desktop_cursor_state.h`、`headless_recovery.h` | `cacrremote-platform::{windows_capture,hdr_tone_map}` | gated | 单测 17 项（后端顺序、显示存在性矩阵、合盖 GDI、目标身份、无头去抖/重试、光标修订、安全桌面 28 字节快照与 1.5s 失效、DXGI 节奏与超时、HDR 半精度解码/色调映射/短缓冲）
| 8c-22 | `session_helper_main.cpp`（`SecureDesktopCaptureResources`、`CaptureSecureDesktopFrame`、`SecureDesktopSharedCaptureThread`、`Prepare/Start/StopSecureDesktopSharedCapture`、`HandleSecureInputHelperCommand`/`HandleSecureInputHelperPipeClient`/`SecureInputHelperIpcServerLoop`、`--secure-input-helper` 接线）、`secure_desktop_dxgi_capture.h`、`secure_desktop_wgc_capture.h`、`windows_cursor_state.h` | `cacrremote-platform::windows_service::secure_capture`、`secure_input::injection`、`windows_input`、`pipe`、`shared_capture` | gated | 安全输入 helper 现在实际启动（不再返回 2）：无限实例消息管道 + 每客户端 detached 线程、1s 截止读写、`GetNamedPipeClientProcessId`+`OpenProcess(SYNCHRONIZE)` 绑定内核身份；命令顺序与原实现一致（`text:` JSON 经 serde_json 校验、`ping`、`capture-stop`、`capture-start:`、`keyboard:`、`mouse:`、`capture:`）；`ScopedInteractiveDesktop` 绑定输入桌面并新增 `IsInputDesktop`；一次性帧绑定桌面→DXGI/WGC/GDI 采集→光标采样（形状、隐藏原因、无指针设备探测）→必要时合成指针→NV12，返回 56 字节头 + NV12；共享采集用 `SharedCaptureLifecycle` 在 START 时建 `Global\CaCrRemoteSecureDesktopFrame-<sid>` 映射与受限 SDDL 的 ready 事件（AU 仅 SYNCHRONIZE），生产者线程 4s owner 租约/进程句柄看护、桌面切换重建、`CaptureFramePacer` 配速，`writing`/`sequence` 头在 `SecureDesktopSharedFrameWriter` 下发布（像素未变仅更新元数据），停止时 join 后清理映射与事件；DXGI 区域采集保留未合成像素以支持静态锁屏，光标 embedded 状态由 `SecureDesktopDxgiCursorState` 判定；WGC 复用 `WgcCapturer` 全屏 NV12 后按偶数区域裁剪；GDI 为末级回退；单测 3 项（DXGI 光标 embedded 状态、NV12 区域裁剪、start/stop/error JSON 契约）；`x86_64-pc-windows-msvc` clippy 通过；统计日志与 WGC 插件级 reset 语义未逐字节移植（不影响帧协议） |
| 8c-23 | `platform/windows/service/service_host.cpp` 的主机监督与输入路由（`SessionStateLoop`/`ClientProcessMonitorLoop`、`EnsureSessionHelper`/`RefreshSessionHelperReportedState`、`RefreshInteractiveState`/`Launch{Session,SecureInput}Helper`/Stop/Reap、`BuildStatusResponse`、`SendSecureAttentionSequence`、`ResolveSecureInputTarget`、`HandleIpcCommand`、SCM/控制台控制处理器、服务生命周期互斥体） | `cacrremote-platform::windows_service::host` | gated | 单测 10 项（helper 状态回包分类、会话/进程身份与单调样本校验、锁屏/解锁事件与 RDP 集合、预登录阶段与桌面解析、SAS 15s 宽限、状态 JSON 字段顺序与转义、错误 JSON/参数引号/命令归一化、GUI 键鼠 IPC 解析、计时常量）；宿主线程按 250ms（活动）/2s 空闲采样会话（WTS 会话 + UI 进程 + 输入桌面 + WTS 锁屏），监督会话 helper 与 SYSTEM 安全输入 helper（用户令牌 / 会话 SYSTEM 令牌、受限 SDDL 停止事件、3s 停止后 `TerminateProcess`），按锁定/凭据/安全桌面矩阵决定阶段与桌面并路由 `secure-input-key/mouse/relative-mouse`、`text:`、`status`、`sas`、`ping`；非控制台模式每 1s 检查 `cacrremote.exe`（5s 启动宽限）无人后自行停止；无人值守主机启动（`--unattended-host`）与 RDP 会话 handoff（8c-24）已接入，`host-presence` 返回机器主机心跳；`x86_64-pc-windows-msvc` clippy 通过，SCM/多会话/安全桌面运行时需 Windows 实机验证 |
| 8c-24 | `platform/windows/service/rdp_session_handoff.{h,cpp}`（`HandoffDisconnectedRdpSession`、`IsCurrentProcessSessionDisconnected`、`ValidateSessions`） | `cacrremote-platform::windows_service::rdp_handoff`、`host::HandleIpcCommand` | gated | 单测 5 项（断开 RDP 请求、已见通知跳过协议查询、控制台自身不移交、查询失败、非断开/非 RDP 拒绝、控制台被占用拒绝）；`resume-rdp-session` 取代占位错误：要求 SYSTEM、管道客户端 PID/会话绑定、客户端路径等于服务同目录 `cacrremote.exe`（`CompareStringOrdinal` 忽略大小写）、进程与 `WTSQueryUserToken` SID 一致；源会话必须已断开且为 RDP 协议（服务已见远程连接通知时可跳过）、控制台无登录用户且状态为 Connected/Active；异步 `WTSConnectSessionW` 前重查进程存活/属主/控制台未变，成功后唤醒状态线程并返回 `{"ok":true,"rdp_handoff":"requested|already_console","session_id":<sid>}`；错误串与 C++ 一致（`rdp_handoff_requires_service`/`client_denied`/`process_query_failed`/`client_path_mismatch`/`owner_unverified`/`state_unavailable`/`session_not_disconnected`/`console_busy`/`console_changed`/`connect_failed`）；`x86_64-pc-windows-msvc` clippy 通过，真实 WTS 移交需 Windows 实机验证 |
| 8c-2 | `capture_frame_pacer.h`、`stable_display_slots.h`、`secure_desktop_frame_schedule.h`、`captured_cursor_state.h`、`cursor_draw.h` 的几何部分 | `cacrremote-platform::{windows_capture,windows_gdi_capture}` | gated | 单测 6 项（分数帧周期与慢帧不补发、DisplayN 槽位保持与单输出重绑、共享帧 1s 停滞/启动 1s 退避/剩余帧延迟、待定管道错误分类、帧元数据线程作用域、光标变化与热点矩形外裁剪）；Win32 图标查询/绘制与 DIB 合成已由 GDI 后端实现（`GetCursorInfo`/`GetIconInfo`/`DrawIconEx`，图标位图 RAII） |
| 8c-3 | `windows_cursor_shape.h`、`windows_cursor_state.h`、`absolute_mouse_coordinates.h`、`locked_mouse_motion.h`、`privacy_topology.h`、`privacy_capture_exclusion.h` 的常量 | `cacrremote-platform::{windows_input,windows_send_input,windows_privacy}` | gated | 单测 9 项（系统光标→wire 形状映射、隐藏原因与嵌入/抑制分类、设备缺失需 1s 间隔两次确认、绝对坐标 16 位归一化与首尾像素、受限指针同窗口/同显示器位移、隐私覆盖与显示器拓扑一一匹配；新增扩展键扫描码元数据、键盘/文本注入规则）；SendInput 注入已实现（绝对/相对鼠标、滚轮、按键掩码释放、扫描码/侧别 VK、VK_PACKET 与 CRLF/Tab 文本）；触摸/笔注入见 8c-5；Win32 光标采样由 `windows_gdi_capture` 接线，隐私覆盖窗由 8c-6 提供 |
| 8c | Windows DXGI/WGC/GDI 采集、输入、剪贴板、自启动、服务、共享配置、`CaptureDib` | `cacrremote-platform::{windows_dxgi_capture,windows_gdi_capture,windows_wgc_capture,windows_send_input,windows_clipboard,windows_file_offer,windows_autostart,windows_system_info,windows_screen_lock,windows_virtual_display}` | gated | 已移植 GDI 采集（`EnumDisplayMonitors`、桌面 DC、自上而下 32bpp DIB、`BitBlt`、光标合成、BGRA→NV12、分帧节奏、每显示线程）、WGC 采集（显示器项、自由线程帧池、staging 读回、按帧率丢帧，见 8c-7）、SendInput 输入（鼠标/键盘/文本、注入标记、按键掩码释放、断线全释放）、文本剪贴板（`GetClipboardSequenceNumber` 轮询、`CF_UNICODETEXT` 读写、缓冲区截断规则 3 项单测）、提升权限的登录任务自启动（`autostart_task` XML 5 项单测 + `ITaskService` 注册/删除，调试构建仍用 Run 键，4 项 Windows 单测），系统主机名与锁屏；已接线 Tauri 被控端 `host.rs` 与 `clipboard.rs`（采集队列、显示器切换、输入后端、HostInfo、文本剪贴板、文件剪贴板见 8c-9）以及设置页自启动。Windows 隐私屏（覆盖/纯黑/输入屏蔽/本机解锁）已由 8c-6 提供，关闭显示器模式由 8c-13 隔离虚拟输出；虚拟显示器创建已移植（`windows_virtual_display`：模式选择、适配器判定、`enableidd` 插入/拔出、临时模式应用；无头启动按上次物理显示器模式解析：HKLM/HKCU `LastAttachedDisplayModeV2` 16 字节原子记录取最新、旧版 `width<<16|height` 迁移、CCD 活动路径 + 显示器身份校验排除 RDP/镜像/usbmmidd 幻影目标，3 项单测，ADR-033；含会话 helper 与服务端归属簿记）；共享主机配置已接线（`export_shared_host_config`/`apply_shared_host_config` 发布到无人值守机器快照并在 GUI 与服务间应用）；Windows `SessionMicrophoneDefaults` 在共享期间保存/恢复原录音端点，并把 VB-CABLE 设为 console/multimedia/communications 默认输入，接入主机麦克风开始/停止生命周期（状态机 6 项单测、注册表快照 2 项 Windows 单测）；控制端普通键盘采样由 ADR-032 的浏览器事件和扫描码映射承担，Windows `WH_KEYBOARD_LL` 补充拦截 Win/Alt 系统快捷键（AltGr 除外）与 Ctrl+Esc，并在远端画面取得键盘焦点时把 `Ctrl+Alt+F` 作为本机全屏快捷键吞掉；死键交由本地 IME 组合后发文本；更新安装见 8c-12；自启动在 release 构建用提升权限登录任务（ADR-027），`--autostart-migrate`/`--autostart-uninstall` 入口已保留（当前 NSIS 不调用，跨用户任务清理未移植）；`src-tauri` Windows 交叉 check 被 `aws-lc-sys` 需要 `windows.h` 阻断（platform crate 已通过） |
| 8d-1 | `platform/linux/common/linux_cursor_shape.*`、`common/captured_cursor_image.h`（光标名归一化/别名、预乘像素还原） | — | 已移除 | Linux 平台删除，`cacrremote-platform::linux_cursor` 一并删除（ADR-015） |
| 8d | Linux X11/Wayland/PipeWire / 输入 / 解锁 | — | 已移除 | 用户不再需要 Linux（ADR-015） |

## 单元 6：`apps/desktop` 业务层拆分

桌面端 17.6 万行，按不依赖 MiniRTC/平台的模块先落地；UI（旧 Slint（已删除）→ Tauri）在单元 7。

| 子单元 | 源文件 | Rust 模块 | 状态 | 验证方式 |
| --- | --- | --- | --- | --- |
| 6a | `version_checker/update_checker.*`、`log/build_identity.h` | `update_checker.rs`、`build_identity.rs` | gated | 单测 7 项（新版本/相同版本、5/30/60 分钟退避、证书错误、非法版本、首次到期检查）；HTTP 获取随网络单元 |
| 6b | `config_center/config_center.*`（INI、默认值、迁移、设置读写） | `ini.rs`、`config_center.rs` | gated | 单测 24 项 + INI 单测 5 项（迁移、语言映射、连接策略、JSON 设备表、原子保存） |
| 6f | `config_center/proxy_settings.*`、`ExportSharedHostConfig`/`ApplySharedHostConfig` | `cacrremote-minirtc`（代理/地址规范化、校验）、`cacrremote-core::config_center` | gated | 代理规范化与 `ValidProxySettings` 已通过 FFI 单测；共享主机配置已由 `ConfigCenter::{export,apply}_shared_host_config` 实现，并接入无人值守机器快照与 GUI/服务应用；凭据存储见 6bb |
| 6e | `common/private_file.*`（0600 私有文件、原子替换、目录 0700） | `private_file.rs` | gated | 单测 4 项（往返/0600、拒绝 0644 与符号链接、64KiB 上限、目录 0700）；Windows ACL 随单元 8 |
| 6c | `log/rd_log.*` | `rd_log.rs` | gated | 单测 5 项（格式、5MiB×3 轮转、路径规范化、时间戳）；时间取 UTC、控制台整行着色 |
| 6d | runtime/features（会话、隐私、缩略图、自动启动…） | 已拆分至 6z（会话）、6m（隐私）、6av（缩略图）、8b-5（自动启动） | gated | 无剩余独立逻辑；隐私覆盖窗口随单元 8b |
| 6g | `updater/update_core.*`（签名信封、发布文件名、包校验、安装顺序） | `updater.rs` | gated | 单测 8 项（Ed25519 签名/篡改、平台/版本/URL 规则、SHA-256、包与文本、安装顺序） |
| 6h | `updater/update_controller.*`、`update_platform.h`、`DownloadPackage` | `update_controller.rs`、`cacrremote-platform::{macos_update,windows_update}`、Tauri `update.rs`（主程序兼任安装助手） | gated | 状态机 9 项单测 + macOS 平台 6 项（私有 0700 临时目录、job 目录属主/权限/符号链接、shell/AppleScript 引号、维护 FIFO 探测、锁前缀）+ Windows 3 项（Windows 引号规则、程序自身兼任 helper、维护互斥体 SHA-256 命名）；Tauri 侧 ureq 下载（进度/取消/代理/不跟随重定向）、helper 协调与提权安装（macOS osascript + `/usr/sbin/installer`，Windows UAC + NSIS 静默安装，见 8c-12）、关于页检查/下载/安装/取消；发布构建需传 `CACRREMOTE_VERSION` 与 `CACRREMOTE_UPDATE_PUBLIC_KEY` |
| 6i | `gui/runtime/` 小型状态机（host_ip_policy、disconnect_lock_policy、connection_latency、device_presence_cache、confirmed_video_frame_rate、cursor_position、display_resolution_state、display_resolution_restoration） | `gui_state.rs` | gated | 单测 16 项（策略/去抖/过期/帧率确认/光标映射/分辨率握手与回滚） |
| 6j | `gui/runtime/device_identity_store.*` | `identity_store.rs` | gated | 单测 7 项（私有 0600 文档、flock 争用、损坏/超限拒绝、无变化不重写）；Windows 锁随单元 8 |
| 6k | `gui/runtime/announcement_inbox.*` | `announcement_inbox.rs` | gated | 单测 9 项（scope 分文件、摘要 200/正文 20 分页、12s 截止、pending_catalog、协议校验、已读/忽略持久化）；主机名规范化由单元 9 的 MiniRTC 适配层提供；Tauri 信令接线与公告面板见单元 7 |
| 6l | `gui/runtime/preview_subscriptions.h`、`session_lifecycle.*` | `preview_subscriptions.rs`、`session_lifecycle.rs` | gated | 单测 8 项（订阅版本比较、采集帧率、音视频请求、15/8 FPS 节流、回调门禁与关闭等待） |
| 6m | `gui/runtime/received_video_stats.h`、`privacy_control_state.h`、`privacy_session_policy.h`、`connection_auth_state.h` | `received_video_stats.rs`、`privacy.rs`、`connection_auth.rs` + `cacrremote-wire::privacy_control` | gated | 单测 7 项（1s/3s 窗口、多控制器支持、自动激活一次、重试窗口与拒绝分类；隐私按钮状态单项在 `cacrremote-wire::privacy_control`，控制器与桌面端共用）；`MiniRtcParseJoinFailure` 由单元 9 注入 |
| 6n | `gui/runtime/legacy_display_input.*` | `legacy_display_input.rs` | gated | 单测 5 项（选择串行化、确认/失败、悬停合并、文本 RPC、2s 超时与 128 上限）；发送由单元 9 注入 |
| 6o | `gui/runtime/trusted_devices.*` | `trusted_devices.rs` | gated | 单测 7 项（Ed25519 身份与指纹、v1→v2 迁移、证明/配对、列表增删持久化、require_existing、密钥不匹配拒绝） |
| 6p | `gui/runtime/device_login.*` | `device_login.rs` | gated | 单测 4 项（挑战签名 transcript、本地账户密码拆分与要求、nonce/容量/无身份拒绝、失败后注册一次与取消）；`MiniRtcSignalExchangeStage` 由单元 9 映射为 `ExchangeStage` |
| 6q | `gui/runtime/device_presence_request.h` | `device_presence.rs` | gated | 单测 2 项（历史键剥离、去重、LAN 跳过、probe 追加、订阅标志）；Tauri 订阅与在线标记接线见单元 7 |
| 6r | `gui/runtime/local_host_status.h` | `local_host_status.rs` | gated | 单测 2 项（按 section 置脏、自托管联动、诊断路径保留、递归合并） |
| 6s | `gui/runtime/cursor_image.*` | `cursor_image.rs` | gated | 单测 3 项（FNV id 覆盖几何/缩放/像素、Base64 PNG 往返、非法尺寸拒绝）；PNG 编码器与 stb 字节不同但解码一致 |
| 6t | `gui/runtime/cursor_image_decode.*` | `cursor_image_decode.rs` | gated | 单测 3 项（Base64/PNG 校验、尺寸一致、有界 inflate、热点裁剪、非法输入拒绝） |
| 6u | `common/credential_cache.h`、`settings_manager.*`（身份缓存） | `identity_cache.rs` | gated | 单测 7 项（v3 448 字节布局与 FNV 校验、v1/v2/v3 原子写入 0600、v2→v3 迁移、损坏回退、身份格式校验、pending 变更暂存/拒绝覆盖/提升/清除）；Linux 加密读取属平台单元，Windows 私有文件保护已由 6u1 提供，共享身份发布仍随平台单元 |
| 6u1 | `common/private_file.*` 的 Windows 实现（`PrivateSecurityDescriptor`、`OpenCheckedPrivatePath`、`CreatePrivateDirectory`、`ReplaceTemporaryFile`） | `cacrremote-core::private_file::windows_imp` | gated | 目录创建带 `O:<sid>D:P(A;OICI;FA;;;<sid>)`；`protect_existing` 校验所有者为当前用户或 Administrators，再以 `DACL_SECURITY_INFORMATION|PROTECTED_DACL_SECURITY_INFORMATION` 覆盖 DACL；读取要求路径非重解析点、类型匹配、单硬链接，DACL 仅含 ACCESS_ALLOWED_ACE_TYPE 且 ACE 属于当前用户，旧版 Administrators 所有者且单 ACE/FILE_ALL_ACCESS/标志匹配才允许 `WRITE_OWNER` 修复所有者；写入先建 `.write-<32 位随机>` 私有临时文件（零共享、CREATE_NEW）并 `FlushFileBuffers`，再 `MoveFileExW(MOVEFILE_REPLACE_EXISTING|WRITE_THROUGH)`，失败按原实现探测 ERROR_SHARING_VIOLATION；文件上限 64 KiB；`x86_64-pc-windows-msvc` clippy 通过（在临时独立 crate 中交叉校验；`cacrremote-core` 全量交叉被 `openssl-sys` 需要 Windows OpenSSL 阻断），Windows 运行时 ACL 行为需实机验证 |
| 6v | `gui/runtime/unlock_exchange.*`（账户校验、消息类型、transcript、vault 目标、HPKE 封装） | `unlock_exchange.rs`、`hpke.rs` | gated | 单测 5 项（Windows SID、Linux uid/控制字符、transcript、vault 目标）与 HPKE 单测 4 项 + OpenSSL 4.1 交叉向量 2 项（`OSSL_HPKE_seal` → Rust `open`、Rust `seal` → OpenSSL `OSSL_HPKE_open`，X25519/HKDF-SHA256/AES-128-GCM）；凭据库与提示 UI 随 8 |
| 6w | `gui/runtime/net_traffic_stats_cache.h` | `net_traffic_stats.rs` | gated | 单测 5 项（完整快照、远端编解码分离、3 秒报告过期、RTT 平滑/不可用值/重置、重置清空端点与编码器） |
| 6x | `common/shared_cursor_state.*` | `shared_cursor_state.rs` | gated | 单测 1 项（发布/隐藏/未知原因/清除后代数递增、位图共享、清除后不可用、重新发布） |
| 6y | `gui/features/input/remote_input_dispatcher.*`（输入串行化、合并、溢出清理、重试退避） | `remote_input.rs` | gated | 单测 7 项（顺序注入、重复/绝对移动合并、128 上限溢出清理、断开释放与显示复位、失败退避+阻塞、按键抬起定向释放、拒绝非法动作） |
| 6z | `gui/runtime/peer_data_callbacks.cpp`、`peer_event_handler.cpp`（被控端数据回调：流白名单、隐私/视频设置暂存、显示切换、按显示帧率推流、连接时主机信息公告） | `host_session.rs` | gated | 单测 5 项（控制流才接受输入、隐私/设置/显示请求、按显示节流与暂停采集、断开释放且不再推流、连接/刷新公告主机信息）；真实 MiniRTC 接线随 8/9 |
| 6aa | `network/lan/lan_auth_limiter.*`（失败预算、在途预留、凭据工作量准入） | `lan_auth_limiter.rs` | gated | 单测 7 项（源/目标预算与窗口恢复、空源归入 unknown、在途预留计入上限、panic 后预留释放、零上限拒绝、每分钟凭据准入） |
| 6ab | `network/lan/lan_identity.cpp`（口令记录 AES-256-GCM、独立密钥文件） | `lan_password_store.rs` | gated | 单测 4 项（JSON 往返、错密钥/上下文/篡改拒绝、畸形记录拒绝、密钥文件 0600 且只生成一次）；证书生成/指纹随 TLS 单元 |
| 6ac | `network/lan/lan_mdns.cpp`（A/AAAA 探测报文与回复解析） | `lan_mdns_wire.rs` | gated | 单测 6 项（问题报文、A/AAAA 与包内大小写、链路本地 v6 scope、压缩指针、错误 id/flags/问题数/类型、截断/前向指针/零 TTL）；套接字与定时器随平台单元 |
| 6ad | `network/lan/lan_session_manager.cpp`（版本/能力/peer-id、auth 请求/结果/错误回复校验、信号队列、端点冷却） | `lan_signal.rs` | gated | 单测 7 项（信封版本/类型/云端字段、能力与 auth 字段、auth_result 请求匹配与 peer 去重、retry_after 窗口、失败回复错误码、256 条/1MiB 信号队列、64 端点冷却与倒计时）；阶段机与传输随会话单元 |
| 6ae | `network/lan/lan_identity.cpp`（identity.json 状态、端口表迁移、口令生命周期与设置保存） | `lan_identity_store.rs` | gated | 单测 6 项（新目录生成证书与状态、损坏/残缺不重建、旧设置内存迁移、旧单端点端口迁移、口令设置/读取/校验、接口与端口校验）；证书经 6ag 的 `IdentityFiles` 实现接入 |
| 6af | `network/lan/lan_transport.cpp`（监听地址策略、Socket 地址文本、绑定失败文案） | `lan_transport_policy.rs` | gated | 单测 2 项（v4-mapped 归一、IPv6 scope、通配/本机接口/非法端口校验）；套接字、双栈探测与 TLS 随平台单元 |
| 6ag | `network/lan/lan_identity.cpp`（EC P-256 自签证书、SHA-256 公钥指纹、有效期/自签/EKU/KU 校验、密钥匹配） | `lan_certificate.rs` | gated | 单测 5 项（生成与 0600、指纹稳定、异密钥拒绝、垃圾/篡改 PEM 拒绝、`LanIdentity::open` 真实证书往返）；TLS 握手与信任绑定随传输单元 |
| 6ah | `network/lan/lan_session_manager.cpp`（阶段机、序列校验、准备期排队、超时、ready 授权） | `lan_session.rs` | gated | 单测 8 项（出站 auth、入站 auth 提交、auth_result 与拒绝、offer/candidate、准备期 answer/candidate 排队与序列、auth 错误重试、ready 条件、超时文案）；传输/MiniRTC/线程与管理器接线随 LAN 管理器单元 |
| 6ai | `network/lan/lan_transport.cpp`（错误分级、候选地址交错/去重/上限、错峰延迟、拨号超时文案） | `lan_dial_policy.rs` | gated | 单测 5 项（错误分级、地址族交错与去重、多播优先、v4-mapped 跳过与 16 上限、错峰与超时文案）；套接字/TLS/多播查询随平台传输单元 |
| 6aj | `network/lan/lan_transport.cpp`（消息计数/字节预算、心跳、打开超时、通道与预认证准入） | `lan_channel_policy.rs` | gated | 单测 4 项（256 条/1MiB 预算、8s 打开与 15s 心跳超时、5s 空闲心跳、24 通道/64 事件/16 预认证准入）；套接字与 TLS 接线随平台传输单元 |
| 6ak | `network/lan/lan_transport.cpp`（TLS 1.3 上下文、证书校验回调、指纹固定） | `lan_tls.rs` | gated | 单测 4 项（TLS1.3/无压缩/无私钥缓存上下文、坏证书/坏密钥拒绝、自签校验与指纹固定、客户端上下文构建）；WebSocket 握手与真实 TLS 流随传输接线 |
| 6al | `gui/features/clipboard/clipboard_text_channels.h`（按对端的分片支持、连接代次、单包/分片发送、旧格式接收） | `clipboard_text_channels.rs` | gated | 单测 6 项（4MiB 上限、单包发送、分片需对端支持且协议 128KiB 上限、分片按序重组、NUL/超长包取消、代次变更丢弃半包、`forget` 使连接令牌失效） |
| 6am | `thumbnail/thumbnail.*`（历史记录键：SHA-256、LAN 端点、控制端匿名化、记录代次） | `recent_connection_ids.rs` | gated | 单测 6 项（小写 sha256、LAN 键稳定性与格式、云端 id 公有/匿名映射、LAN 规范化地址与云端合法性、旧文件名、代次 claim/stale 写入不覆盖）；预览编解码见 6av，凭据库与历史文件读写随 8 |
| 6an | `gui/features/clipboard/clipboard_file_transfer.cpp`（v2 包类型/token、offer 校验、令牌回绕、队列预算） | `clipboard_file_protocol.rs` | gated | 单测 7 项（包编解码与撤销包、入站尺寸、offer 新旧比较与回绕、合法 offer 顺序、畸形/重复/越界/路径穿越/超量拒绝、总大小溢出、包数/字节预算）；文件会话引擎与缓存目录随 8 |
| 6ao | `thumbnail/thumbnail.cpp`（旧文件名记录、AES-128-CBC 单块口令解密、主机名与尾部解析） | `legacy_history.rs` | gated | 单测 4 项（单块解密与尾部 NUL/大写 hex、长度/非 hex/坏填充拒绝、Y/N 文件名与 `@` 主机名、空/超长/NUL 口令与错密钥拒绝）；旧记录导入与历史文件迁移随 8 |
| 6ap | `common/desktop_automation.*`（快照协议、元素引用、30s 过期/8 份上限、UI 文本清洗） | `desktop_automation.rs` | gated | 单测 8 项（UTF-8 边界截断与控制字符、能力/启动/URL 校验、快照重建索引与变更后失效、owner 隔离、越界/secure/无处理器、tree 参数校验与 inspect、过期与淘汰、元素/字节上限）；平台 provider（Windows/UIA、macOS AX、Linux AT-SPI）随 8 |
| 6aq | `thumbnail/thumbnail.cpp`（v4 历史记录结构、旧 v3 域凭据结构校验、记录序列化） | `history_record.rs` | gated | 单测 7 项（入站记录解析/回写、文件名与身份校验、LAN 原生端点与旧 device_id、云端 id、delete 标记约束、v3 域凭据结构、v4 DNS pin）；凭据库读写与缩略图文件随 8 |
| 6as | `thumbnail/thumbnail.cpp`（最近连接目录：`<id>.json` 读取/校验、按写入时间排序、原子保存、删除记录与预览） | `recent_connections_store.rs` | gated | 单测 2 项（保存/列举过滤坏 JSON 与杂项、加载、删除记录与预览）；PNG 预览编解码见 6av，旧文件迁移随 8 |
| 6ar | `gui/rendering/video_latency.h`（帧延迟样本、节奏桶、帧间隙、流水线阶段与窗口诊断） | `video_latency.rs` | gated | 单测 10 项（节奏桶边界与均值、呈现优先/估计回退与升级、非法捕获时间、1s/240 样本裁剪、按估计分槽的间隙与进行中间隙、阶段去重与提交等待、tick/wake 统计、乱序到达、重置尾部快照与 id 失效、主机时钟换算）；渲染器与主机时钟接入随 Tauri 单元 |
| 6at | `gui/features/clipboard/clipboard_file_transfer.cpp`、`tools/clipboard_file_promise.*`（poll 驱动的文件会话：offer 校验/令牌、分块与 ACK、缓存目录、超时、撤销代次、进度聚合） | `clipboard_file_transfer.rs` | gated | 单测 7 项（入站队列预算、畸形 offer 拒绝、绝对路径/常规文件校验、promise 只请求一次并可取消、未解析 promise 失败与缓存目录清理、撤销撤回 offer 并清空队列、双引擎回环收发两个文件）；`clipboard_files` 流与原生剪贴板 offer 接入随 Tauri 单元 |
| 6au | `gui/features/clipboard/clipboard_controller.{h,cpp}`、`clipboard_files_controller.cpp`（原生/网页剪贴板与文件会话编排：同步代次、本地采样轮询 250ms/2s、web HELLO/READY/READ/CLEAR、pending 替换与 32 读取上限、文件 offer 发布/撤销/通知、设备级同步开关） | `clipboard_controller.rs` | gated | 单测 8 项（本地复制基线与去重、失焦延迟后补发、web 握手与 READ 文本/EMPTY、web 写入 APPLIED、旧写 REJECTED 仅最新生效、禁用同步拒绝 READ 且丢弃半包、超限文本通知去重与关闭、文件 offer 发布与撤销）；被控端已被 Tauri 主循环接入（7 项接线单测），Windows/Linux 平台剪贴板后端与原生文件粘贴随 8 |
| 6av | `thumbnail/thumbnail.cpp`（NV12→I420 平面缩放→ABGR、1024 长边预览、RGBA PNG、`DecodeImage` 居中 cover-crop + 通道盒式缩放） | `thumbnail_image.rs` | gated | 单测 4 项（长边上限不放大、NV12 预览往返 PNG、居中裁剪只取源中列、短缓冲/缺失文件/零目标拒绝）；libyuv `kFilterBox` 由整数盒式滤波替代，像素值可能略有差异 |
| 6aw | `tools/file_transfer.*`（桌面接收目录策略 `$HOME/Desktop` 并创建、显式目录、保留目录、取消、进度转发） | `file_receiver.rs` | gated | 单测 3 项（默认目录创建/无 HOME、回环发送落到输出目录并完成、保留目录覆盖默认）；协议/ACK/超时由 2g 引擎承担；Tauri 被控端接线见单元 7 |
| 6ay | `gui/features/feedback/diagnostic_export.*`（24MiB 日志预算、轮转权重分配、按行对齐的尾部、固定 ASCII 名的存储 ZIP、environment/manifest 与覆盖率） | `diagnostic_export.rs` | gated | 单测 6 项（文件名形状、缺失/空日志覆盖、导出的 ZIP 含环境信息与带时间范围的日志尾部、根路径不可读→读取失败、半行尾部裁剪、无时间戳回退）；Tauri“关于”页经保存对话框导出 |
| 6az | `gui/features/settings/remote_display_settings_store.*`（按设备键保存分辨率偏好与视频设置、8MiB 上限、版本 1、每设备模式上限淘汰） | `remote_display_settings_store.rs` | gated | 单测 4 项（分辨率往返、视频设置往返与非法值拒绝、版本/损坏文件拒绝、最旧显示淘汰）；Tauri 会话以 `["signal", host, port, remote_id]` 为键读写 |
| 6ba | `gui/rendering/video_geometry.h`、`gui/features/input/pointer_motion.h`、`gui/features/input/scroll_accumulator.h`（视频帧几何/DPR 边缘吸附、指针增益与过界逃逸、滚轮累计与灵敏度） | `video_geometry.rs`、`pointer_motion.rs`、`scroll_accumulator.rs` | gated | 单测 19 项（边缘独占与 `last_point`、DPI 边缘吸附、letterbox 居中与非法几何、边缘偏移/回入、坐标归一化；指针增益缩放、8px 过界释放、回退清零、换帧重启；滚轮首事件吸附/200ms 手势间隔、低灵敏度跨孤立档保留余量、反向清零、灵敏度变更重置、precise 设备 120 单位/档与 i16 截断、双轴独立）；Tauri 滚轮经 `Session::wheel` 按设备灵敏度累计成整档后以行数发送（修复原每次事件固定 ±120 的问题），会话页滚轮灵敏度滑杆 10–500% 写入 `device_wheel_sensitivity`，JS 以 `deltaY/X` 定方向、`wheelDelta` 定幅度并按 `deltaMode` 缩放 |
| 6bb | `common/credential_store.{h,cpp}`、`platform/macos/credential_store.mm`（连接密码存入系统凭据库：macOS 通用钥匙串项、Windows 凭据管理器通用项；账号名按配置目录与记录 ID 摘要，避免明文列出设备 ID） | `credential_store.rs` | gated | 单测 4 项（账号名稳定且不含设备 ID、不同配置/ID 分离、空/超长密码不落库、macOS 钥匙串真实往返并在锁定时跳过）；设备记录侧在 `session.rs` 绑定端点与 DNS pin，云端/局域网各 1 项集成测试 |

## 单元 4：`apps/cli` 拆分

| 子单元 | 源文件 | Rust 模块 | 状态 | 验证方式 |
| --- | --- | --- | --- | --- |
| 4a | `automation_protocol.h/.cpp` | `automation.rs` | gated | 单测 4 项 + 54 条差分语料 + 随机 fuzz |
| 4b | `agent.cpp`、`main.cpp`、`video_server.cpp`、`terminal_io_*.cpp` | `terminal_io.rs`、`view.rs`、`bridge.rs`、`agent.rs`、`main.rs`、`cacrremote-client` | gated | 终端 IO 4 项 + 桥协议 5 项 + View 辅助逻辑 3 项 + VideoServer 5 项 + agent 协议/校验 6 项 = 27 项单测；View、`bridge --stdio`、`agent --stdio`（握手、状态、截图/终端、动作序列、观察/等待、音频、剪贴板、文件、桌面/系统、viewer 控制、视频票据、退出排空）、`diagnostics`（MiniRTC 诊断报告 FFI）、loopback WebSocket 预览通道可用；Windows 控制台随单元 8 |

## 单元 3：`libs/terminal` 拆分

终端渲染器只依赖帧数据与视口参数，输出是可逐字节比较的 ANSI 字节串。先迁移不依赖
`ControllerSession` 的部分，输入层随单元 2j 落地。

| 子单元 | 源文件 | Rust 模块 | 状态 | 验证方式 |
| --- | --- | --- | --- | --- |
| 3a | `terminal_status.cpp` | `status.rs` | gated | 差分：柱状状态栏 3 行 × 25 种宽度 |
| 3b | `terminal_metrics.cpp` | `metrics.rs` | gated | 差分：查询周期与非法回复 |
| 3c | `terminal_renderer.cpp`（Fit/Layout/Convert/Lines/Difference/MapPointer/ImagePixels） | `render.rs` | gated | 差分：单元格、ANSI、增量、像素缓冲 |
| 3d | `sixel_renderer.cpp` | `sixel.rs` | gated | 差分：六像素编码与能力回复 |
| 3e | `terminal_renderer.cpp`（Kitty） | `kitty.rs` | gated | 差分：图片头/分块/解压 RGB/放置 |
| 3f | `input.cpp` | `input.rs` | gated | 差分：记录桩比较全部输入转发；`Session` trait 解耦 |


## 开放问题

1. **构建系统并存**：Cargo 与 xmake 需要共存一段时间。桌面端最终用 Tauri CLI，
   但 MiniRTC 仍需 xmake 或预编译静态库。
2. **Slint（已删除）→ Tauri**：UI 需从 Slint 声明式重写为 Web 前端。视觉与交互必须保持一致，
   需逐窗口对照（main_window / stream_window / gallery_view / file_browser / server_window）。
3. **移动端互通**：Rust 桌面端必须与现有 C++/Kotlin/Swift/ArkTS 移动端线格式兼容。
   单元 1 的差分测试是这条保证的基础。
4. **桌面端 17.6 万行**：这是最大的风险。必须按 `runtime/` 和 `features/` 逐模块推进，
   每个模块单独 gate，不能一次性重写。
5. **rust-anything obligations**：2026-12-11 已按用户决定 waive vendored
   `deps/minirtc/src/inih/ini.c` 的 4 个 export 并 attest 6 个 family
   （ADR-043/ADR-044）；新增仅测试源文件使 ledger 指纹变化后，2026-12-11 以同一理由重新 attest 6 个 family（ADR-049），`obligations --check` 返回 clear。`app lift` 不适用：
   本仓库按单元直接手写 Rust/Tauri 并删除了原桌面端，没有 `rust/app` 前门
   与 app replay 语料；该步骤保留给保留原程序的 whole-app 流程。
6. **Windows 实机验证**：服务、无人值守主机、安全桌面输入、端点静音、
   分辨率与虚拟显示器等已通过交叉 check/clippy 与单测，仍需 Windows 实机
   跑通；display-off 的几何公告已按实际采集对齐（ADR-045），仍待实机确认。
7. **MiniRTC 构建依赖**：`libminirtc.a` 由 xmake 构建（macOS arm64 release），
   `cacrremote-minirtc-sys/build.rs` 从 `~/.xmake/packages` 解析全部静态依赖
   （可用 `MINIRTC_DEPS_DIR` 覆盖）。Windows 的包路径与系统框架尚未适配，
   单元 8/9 的跨平台 gate 需在对应平台补跑。

## 不在范围

- `apps/android`、`apps/ios`、`apps/harmony`（见 ADR-001）。
- 用纯 Rust 重写 MiniRTC（见 ADR-003）。

## 规则

见 `rust/RULES.md`。用户每次纠正行为后立即追加，后续单元必须遵守。
