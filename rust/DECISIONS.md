# 迁移决策记录（ADR）

本文件记录 CaCrRemote 迁移到 Rust + Tauri 的关键决策。每条决策一旦确定，后续单元必须遵守；
如需推翻，先在此追加新的 ADR 说明原因，不得静默改变。

---

## ADR-001 迁移范围：桌面 + CLI + MCP + 共享库

**状态**：已接受（2026-12-09）

**背景**：仓库包含 6 个应用（desktop、cli、mcp、android、ios、harmony）和 3 个共享库
（wire、controller、terminal），另有仓库内的 MiniRTC 源码（约 7.5 万行 C++ WebRTC）。

**决策**：本次迁移覆盖
- `libs/wire`（协议契约）→ Rust crate
- `libs/controller`（控制端逻辑）→ Rust crate
- `libs/terminal`（终端模拟）→ Rust crate
- `apps/desktop` 的业务层（runtime/features/application）→ Rust + Tauri（原目录已删除，历史来源，见 ADR-015）
- `apps/cli`（C++）→ Rust CLI（已删除，见 ADR-015）
- `apps/mcp`（TypeScript）→ Rust MCP server（已删除，见 ADR-015）

**不在本次范围**：`apps/android`、`apps/ios`、`apps/harmony` 的移动端原生应用。
原因：Tauri 2 无法覆盖 HarmonyOS；Android/iOS 属于独立的移动端重写，与桌面端
UI 栈不同，混在一起无法逐单元验证。

**后果**：移动端继续使用现有 C++ 库（`libs/wire`、`libs/controller` 的 C++ 版本保留），
直到单独安排迁移。Rust crate 的线格式必须与 C++ 版本逐字节兼容，这样移动端与
新的 Rust 桌面端可以互连。

**结项确认（2026-12-11）**：用户确认保留移动端原生实现（Android/iOS/HarmonyOS），
桌面端与共享库的 Rust + Tauri 迁移到此交付；移动端若日后迁移需单独立项并配真机验证。

---

## ADR-002 原生能力：Rust 优先，C/C++ FFI 兜底

**状态**：已接受（2026-12-09）

**背景**：屏幕采集、输入注入、虚拟显示器、音频、系统服务等能力深度绑定操作系统，
部分只能用平台 C/C++/ObjC API 实现。

**决策**：纯逻辑（协议、状态机、编解码格式、配置、调度）一律用 Rust 重写。
必须调用操作系统或既有 C/C++ 库的部分，通过最小 FFI 边界暴露给 Rust：
- Windows：DXGI Desktop Duplication、usbmmidd 虚拟显示器、SERVICE 会话、SendInput
- macOS：ScreenCaptureKit / VideoToolbox、CGEvent、Metal
- Linux：PipeWire、NVENC、X11/Wayland portal、uinput
- 音频/剪贴板/显示器枚举：SDL3

FFI 边界必须：
- 有 `// SAFETY:` 注释说明不变量；
- 集中在单个 `*-sys` 风格模块，不扩散；
- 用 Rust 的安全封装对外暴露，调用方不接触裸指针。

**后果**：`gate` 的 "no unsafe" 规则适用于纯 Rust 模块；FFI 模块单独标注并逐个审查。

---

## ADR-003 MiniRTC 保留为 FFI 依赖

**状态**：已接受（2026-12-09）

**背景**：MiniRTC 是 C++ 实现的 WebRTC 栈，含打过补丁的 libnice
（`direct-peer-address` / `direct-peer-ipv6`），公开 C API `src/api/minirtc.h`（1216 行），
`src/` 约 7.5 万行。用纯 Rust 重写（webrtc-rs）会丢失现有补丁、ICE 行为和互通性，
风险不可控。

**决策**：MiniRTC 保持为 C++ 依赖，Rust 侧通过其 C ABI（`minirtc.h`）调用。
新增一个 `cacrremote-minirtc-sys` 绑定层，用 `bindgen` 或手写 `extern "C"` 声明，
再包一层安全 Rust API。

**后果**：桌面端二进制仍链接 C++ MiniRTC 静态库。构建系统需同时驱动 Cargo 与
现有 MiniRTC 的 xmake 构建（或预编译其静态库）。

---

## ADR-004 等价标准：功能等价，逐单元 gate

**状态**：已接受（2026-12-09）

**背景**：迁移必须"功能不变、功能完整"，不能靠人工目测。

**决策**：每个单元必须通过以下全部检查才算完成：
1. 单元测试：Rust 侧覆盖原 C++ 测试的全部断言；
2. 差分测试：对同一组输入，原 C++ 实现与 Rust 实现的输出逐字节一致
   （JSON 序列化、二进制线格式、版本比较结果等）；
3. `cargo fmt --check`、`cargo clippy -- -D warnings`、`cargo test` 全绿；
4. 集成测试：跨单元的真实流程（如 host_info 编解码 + 版本检查）通过；
5. 端到端测试：至少一次真实的协议往返（见各单元 TASK）。

**关于 rust-anything 工具**：`rust-anything analyze` 只识别 C，不识别 C++；
对本仓库报 `language: "c"`、14/14 parse errors，无法驱动 bridge/record/diff/gate。
因此本项目采用**自建差分测试**作为 `record`/`diff` 的等价物：
把原 C++ 代码编译成测试 harness，输出规范化结果，与 Rust 输出比对。
`gate` 的实质要求（fmt、clippy、测试、无 unwrap/panic、行为一致）由上述检查手工保证。

**后果**：验证不依赖工具自动生成，需为每个单元手写差分用例。工作量更大，但结论可信。

---

## ADR-005 密码学原语：RustCrypto（ed25519-dalek + sha2）

**状态**：已接受（2026-12-09）

**背景**：`libs/controller/src/mobile_device_trust.cpp` 用 OpenSSL 的
`EVP_PKEY_ED25519` 生成设备身份、签名配对挑战，并用 `SHA256` 计算公钥指纹。
迁移后需要同样的字节输出，否则已配对的移动端会拒绝新的桌面身份。

**决策**：Rust 侧使用 RustCrypto 的 `ed25519-dalek`（`default-features = false`，
启用 `std`、`fast`、`rand_core`）与 `sha2`；随机数用 `rand_core` 的 `OsRng`。
两者都遵循 RFC 8032，Ed25519 签名是确定性的，因此同一 seed 的私钥、公钥、
签名与 SHA-256 指纹和 OpenSSL 逐字节一致。

**验证**：`rust/difftest` 的 `device_trust` op 用固定 seed 比较 `fingerprint`、
`pairing` 和 `ChallengeResponse` 的完整 JSON（含 `signature`）。只有
`GeneratePrivateKey` 的随机结果无法比较，语料只断言其输出形状。

**后果**：新增 3 个直接依赖（`ed25519-dalek`、`sha2`、`rand_core`），均为纯 Rust、
无 C 依赖，跨平台（含 HarmonyOS/Android/iOS）构建更容易。平台仍负责把 seed
存入安全存储，与 C++ 版相同。

## ADR-006 终端渲染器：严格 IEEE 浮点与差分 oracle

**状态**：已接受（2026-12-09）

**背景**：`libs/terminal` 的面板/字符转换用面积重采样，采样权重与颜色误差都是
`double`。C++ 默认允许 FMA 收缩（`-ffp-contract=on`），同一表达式在有无 FMA
时可能在 `.5` 边界上取整到相邻整数，导致个别通道相差 1。

**决策**：Rust 移植按严格 IEEE 双精度实现，不做 FMA 收缩；差分 oracle 用
`-ffp-contract=off` 编译，使两边逐字节可比。正式 C++ 构建若启用 FMA，个别像素
可能与 Rust 相差 1 个 RGB 级（≤1/255），对显示无可见影响。

**验证**：`term_render` op 比较布局、全部单元格、逐行 ANSI、增量差异、
指针映射的 float 位模式与 RGB 像素缓冲。语料 73 条覆盖采样模式、色深、
native/pixel 模式、缩放裁剪、无效参数；随机 fuzz 三个 seed。

**后果**：渲染逻辑（`convert`/`lines`/`difference`/`image_pixels`）与 Sixel 编码已
gate；Kitty 输出在后续单元单独 gate（其 zlib 字节需与系统 zlib 对齐）。

## ADR-007 Kitty 压缩：flate2 + zlib-rs

**状态**：已接受（2026-12-09）

**背景**：Kitty 图协议要求 zlib 压缩的 RGB 缓冲。C++ 用系统 zlib 的
`compress2(..., Z_BEST_SPEED)`；若 Rust 直接用 FFI，需要为每个平台准备
zlib 头文件与链接，移动端构建更复杂。

**决策**：Rust 使用 `flate2` 的 `zlib-rs` 后端（纯 Rust，无 C 工具链）。
zlib-rs 与系统 zlib 对同一输入的压缩字节**不保证相同**（实测小缓冲一致、
图像缓冲不同），但都是合法 zlib 流，解压结果逐字节相同。

**验证**：`kitty` op 解码两侧输出的每个分块 base64，解压后比较完整 RGB
缓冲，同时比较图片头、`m=` 分块合法性、尾部 placement/delete 序列。
`kitty_shared`、`kitty_present`、`kitty_ack`、`kitty_reply` 仍逐字节比较。

**后果**：Kitty 传输的压缩流与 C++ 版本不再是同一串字节；终端解码后显示
完全一致。分块数量可能不同（取决于压缩率），但分块协议合法。若未来要求
线上字节完全一致，可改用系统 zlib 后端，代价是恢复 C 依赖。

## ADR-008 终端输入：`Session` trait 与记录桩

**状态**：已接受（2026-12-09）

**背景**：`input.cpp` 的按键/鼠标/粘贴状态机直接调用 `ControllerSession`
的 `SetControl`、`Key`、`Text`、`Pointer`。若 Rust 版同样硬绑定具体会话，
输入逻辑无法单独测试，也会拖入 MiniRTC 生命周期。

**决策**：Rust 定义最小 `Session` trait（四个方法），`Input` 只依赖 trait；
桌面端的 `ControllerSession` 后续实现该 trait。差分 oracle 反向使用记录桩：
在测试二进制里定义这四个成员函数，把调用记成文本事件，不构造真实会话
（仅取一个 `ControllerSession&` 引用）。

**验证**：`term_input` op 比较转发事件序列、退出/控制/命令模式状态、缩放与
中心点（f64 位模式）、鼠标计数器、Kitty 应答与错误文本。语料覆盖命令模式、
粘贴、SGR/legacy 鼠标、滚轮、方向键、UTF-8、Alt 组合键、缓冲上限与非法
视口；随机 fuzz 三个 seed。

**后果**：输入逻辑与网络会话解耦，可移植到 Tauri 前端事件循环。依赖墙钟的
80 ms 单独 ESC 超时不进入差分（只由 Rust 单测覆盖）；正式运行时仍按 80 ms
合键。

## ADR-009 文件浏览与控制器文件会话：线程、时间与错误文本

**状态**：已接受（2026-12-09）

**背景**：`file_browser.cpp` 用一条 worker 线程串行化文件系统操作，并通过
`generation` 丢弃断线后的旧任务；`controller_files.cpp` 在其上组合
`file_transfer_core` 与会话状态。两者都使用 C++20（`std::u8string`、
`requires`、`std::erase_if`、`std::string::starts_with`），并依赖本地时区
格式化目录时间。

**决策**：
- Rust 用 `std::thread` + `Mutex`/`Condvar` 复刻同一条 worker 与
  `VecDeque` 任务队列；`generation`、pending 12 s 超时、目录快照 30 s
  过期与 16 个/peer 上限逐项保留。任务 panic 被 `catch_unwind` 吞掉，与
  C++ `catch (...)` 一致。
- 本地时间格式化使用 `chrono` 的 `Local`（不新增 C 绑定）；`modified_ms`
  仍是 `SystemTime` 相对 epoch 的毫秒数。
- 差分 oracle 以 `-std=c++20` 编译。`file_browser.cpp` 的 `Page`/
  `ParseCursor`/`Text`/`Destination`/`WireDirectory` 位于匿名命名空间，
  oracle 直接 `#include` 该 `.cpp` 以取得它们；`controller_files.cpp` 链接
  同一份 `FileBrowser` 符号。
- `controller_files::command` 返回 `Result<Json, String>`：C++ 的
  `std::invalid_argument("INVALID_ARGUMENT")` 等稳定错误码逐字保留；
  nlohmann 对缺字段/类型错误的 `out_of_range`/`type_error` 文本，
  以及 `fs::canonical` 的平台错误文本，不逐字复刻，统一为
  `INVALID_ARGUMENT` 或系统错误字符串。

**验证**：固定语料新增 52 条：目录（含固定 mtime 的 fixture、符号链接、
隐藏文件、根列表）、分页（512 条/45000 字节上限、截断与游标、超大条目）、
游标、路径文本校验、目标路径（分隔符 47/92/0、`..`、绝对路径、Windows
盘符）、以及两段 `ControllerFiles::Command` 序列（校验、列表生命周期、
上传/冲突/取消）。随机 fuzz 覆盖游标、文本、wire 路径与分页，四个 seed
全部逐字节一致。线程与超时路径由 Rust 单测覆盖。

**后果**：worker 的时序不进入差分（与 C++ 一样依赖调度）；Rust 侧
`Utf8` 用 `to_string_lossy`，Unix 上非法 UTF-8 文件名会被替换字符代替，
C++ 会原样输出字节，差异仅在非法文件名出现时。

---

## ADR-010 `cacrremote-core` 的依赖：getrandom、libc、serde_json

**状态**：已接受（2026-12-09）

**背景**：桌面业务层依次迁移 `private_file`、`config_center`。

**决策**：
- `getrandom`：私有文件（0600 凭据/锁文件）需要不可预测的临时文件名，
  与 `private_file.cpp` 用随机后缀一致。
- `libc`：Unix 侧的 `getuid`、`O_NOFOLLOW` 没有标准库等价物。
- `serde_json`：配置里的设备映射与窗口尺寸按 JSON 存储，格式必须与
  nlohmann::json 的数组/对象输出一致（`Map` 默认有序）。
- `ed25519-dalek`、`sha2`：更新信封签名与安装包摘要，与 ADR-005 的
  `cacrremote-controller` 使用同一实现，验证结果与 OpenSSL 逐字节一致。

**后果**：三者都是工作区常用 crate；不引入新的传递依赖风险。

---

## ADR-011 控制器会话与原生传输的边界

**状态**：已接受（2026-12-09）

**背景**：`ControllerSession` 的信令、能力协商、预览订阅、输入确认与剪贴板
规则必须能在没有 MiniRTC 的单元测试里验证，而桌面窗口需要真实 peer。

**决策**：
- `cacrremote-controller::controller_session` 持有 `Transport` trait 对象
  （`join`/`leave`/`send`/`request_video_keyframe`）。Tauri 侧用
  `PeerTransport` 包住 `Arc<Mutex<Peer>>`；单测用记录器。
- 库回调只把有界事件放进 `Mutex<VecDeque>`，`tick` 在所有者线程处理，
  与 C++ 的 `Enqueue`/`Tick` 一致；视频帧直接进 `LatestFrame`，音频进
  96 KiB 有界队列，编码视频进 `EncodedVideoTap`。
- 控制器以 `cli` 身份登录（与 `apps/cli` 一致），服务端分配的
  `cli-<9 位数字>` 身份只用于本次会话，不写入桌面身份缓存。
- 桌面窗口通过 Tauri `Channel<Response>` 接收 RGBA 帧：8 字节小端
  `width,height` 加像素，前端直接 `ImageData` 渲染。
- `Peer` 增加加流、可靠发送、远端关键帧请求与编码视频回调；采集与
  发送 NV12 的宿主侧仍随单元 8。

**后果**：控制器不需要平台采集即可看到并控制远端；宿主共享本机屏幕
仍需单元 8。键盘事件用浏览器 `keyCode` 映射到 0–255，与 C++ 平台
键码表在非 US 布局下可能不完全一致。

---

## ADR-012 桌面外壳采用 Tauri 2 + 纯 Web 资源

**状态**：已接受（2026-12-10）

**背景**：Slint（已删除）与 C++ 应用外壳无法直接复用 Rust 业务层；迁移要求界面与
功能保持不变，同时避免再引入 Node 构建链。

**决策**：
- `apps/desktop-tauri` 用 Tauri 2 承载前端（初始为纯 HTML/CSS/JS；ADR-014 起改为 React + TypeScript + Vite），
  窗口动作只通过 `#[tauri::command]` 调用 `cacrremote-core` /
  `cacrremote-controller`；平台差异留在 `cacrremote-platform`。
- 本地化仍以 `localization/catalog.json` 为唯一来源，编译期嵌入，
  Rust 与 Web 侧共享键；新增文案只改 catalog 并运行生成脚本校验。
- 文件浏览、诊断导出、登录项与断线锁屏以独立命令接入；需要系统对话框时
  使用 `tauri-plugin-dialog` 的最小权限（`dialog:default`）。
- 原始 C++/Slint（已删除）桌面端保留为迁移参考；Windows/Linux 后端完成前不删除，
  以免丢失未迁移的平台行为。（该参考实现现已删除，见 ADR-015；Linux 亦不再支持。）

**后果**：桌面端不再依赖 Slint（已删除）运行库；WebView 的渲染、字体与系统主题
需按平台实机验证。Tauri 安装包已接入：macOS 用 `cargo tauri build --bundles app`
生成 `.app`/`.pkg`，Windows 用 `packaging/windows` 的 NSIS 脚本生成安装包
（见 ADR-037 与 `docs/BUILD*.md`）。

---

## ADR-013 LAN 传输：tungstenite over OpenSSL + 平台接口枚举

**状态**：已接受（2026-12-10）

**背景**：`lan_transport.cpp` 用 websocketpp + asio 承载 LAN 直连的 WebSocket
长连接，TLS 由 OpenSSL 提供；接口枚举用 `getifaddrs` / `GetAdaptersAddresses`。
Rust 侧已有 `lan_tls`（OpenSSL 上下文与指纹校验）、`lan_channel_policy`、
`lan_dial_policy`、`lan_mdns_wire`，缺的是 socket I/O、线程与事件队列。

**决策**：
- WebSocket 帧用 `tungstenite = "0.24"`（工作区已在使用），
  直接跑在 `openssl::ssl::SslStream<TcpStream>` 上；不启用 tungstenite 的
  native-tls/rustls 特性，TLS 行为继续由 `lan_tls` 决定。
- 传输用每连接一个线程 + `std::sync::mpsc` 有界预算（256 条 / 1 MiB，与
  `lan_channel_policy` 一致），事件进 `Mutex<VecDeque>`。不引入 async 运行时。
- Windows 接口枚举用 `windows-sys 0.59` 的 `GetAdaptersAddresses`，Unix 用
  `libc` 的 `getifaddrs`；只在该模块内、带 `// SAFETY:` 注释，不扩散裸指针。
- mDNS 只用 IPv4 组播 `224.0.0.251:5353`，一个临时源端口的 UDP socket，
  报文构造/解析复用 `lan_mdns_wire`；`.local` 回退的启用平台与 C++ 保持一致。

**后果**：新增两个直接依赖：`tungstenite`（工作区已在用）与 target 限定的
`windows-sys`（仅 Windows 编译）。两者都无新的 C 传递依赖。Windows 枚举代码
在 macOS 上不参与编译，需 Windows 实机验证。

---

## ADR-014 桌面前端：React + TypeScript + Vite，Vitest 与 Playwright

**状态**：已接受（2026-12-10），取代 ADR-012 中「无打包步骤的纯 Web 资源」部分

**背景**：原 `ui/` 是 2000 余行命令式 DOM 脚本，只有静态页面检查，交互、
状态与 IPC 载荷缺少类型约束和回归测试。用户要求引入成熟测试框架与视觉框架。

**决策**：
- 前端改为 React 19 + TypeScript + Vite 7，入口 `ui/src/main.tsx`，组件按视图
  拆分；全部 IPC 载荷在 `ui/src/lib/types.ts` 定义类型，禁止 `any` 扩散。
- 所有 `invoke`/事件/Channel 经 `ui/src/lib/tauri.ts` 的可 mock 封装访问，
  组件与状态不直接触碰 `window.__TAURI__`。
- 测试三层：Vitest（jsdom + Testing Library）覆盖纯逻辑与关键组件；
  Playwright 覆盖视觉截图与端到端交互；Tauri 编译期检查（`cargo build`）。
- `tauri.conf.json` 使用 `frontendDist: "../ui/dist"`，
  `beforeDevCommand`/`beforeBuildCommand` 驱动 Vite；CSP 与 `freezePrototype`
  保持不变，`envPrefix` 仅 `VITE_`。
- i18n 仍以 `localization/catalog.json` 为唯一来源；公告链接用 React 节点渲染，
  不使用 `innerHTML`。

**后果**：构建需要 Node.js 22 与 `npm ci`；CI 增加 UI 构建、Vitest 与
Playwright 任务。二进制帧与音频通道在 e2e 中只能使用 mock，实机验证仍需
Tauri 窗口内运行。

---

## ADR-015 平台范围：仅 macOS、Windows、Android、HarmonyOS

**状态**：已接受（2026-12-10）

**背景**：用户明确不需要 Linux 桌面端，也不需要 MCP server 与 CLI 客户端；
项目只保留正常的远程控制（桌面与移动端）。所有端必须在本仓库内完成，
不引用其他仓库作为源码或依赖。

**决策**：
- 删除 Linux 平台实现与发布链路：`apps/desktop/src/platform/linux`（已删除）、
  Linux 资源/打包脚本、`docker/linux-build`、Linux CI 任务、Wayland/DRM
  构建选项、Linux 更新与 headless 文档。共享代码中残留的 `#ifdef __linux__`
  分支不再参与任何受支持平台的编译。
- 删除 MCP 与 CLI：`apps/mcp`、`apps/cli`、`libs/terminal` 与对应 Rust crate、
  CI、npm/发布文档；差分测试保留 wire/controller 语料，移除终端与自动化语料。
- 差分测试基线相应从 1108 条缩减为 508 条（仅删除被移除功能的语料，
  未修改任何保留语料的期望值）。
- 仅保留仓库内代码与依赖：MiniRTC 以 `deps/minirtc` 源码形式内联；
  构建不在线拉取其他项目仓库。第三方许可证与来源声明中的上游 URL 属于
  法律归属信息，保留。
- iOS 应用暂未删除；当前支持列表不含 iOS，是否移除待用户确认。

**后果**：`rust/MAP.md` 中 CLI/MCP 单元标记为移除；Windows 平台后端与
安装包仍需补齐。协议层保留 `HostPlatform::Linux` 等枚举值用于解码旧消息，
但不再有 Linux 实现。

---

## ADR-016 Windows 被控端后端采用 `windows-sys`（GDI 采集 + SendInput 输入）

**状态**：已接受（2026-12-10）

**背景**：Tauri 被控端在 Windows 上仍使用占位实现。C++ 参考实现
（`apps/desktop/src/platform/windows/{screen_capturer,input}`，已删除，历史来源）依赖 Win32
（GDI、SendInput、显示器枚举、光标图标）。迁移单元 8c 要求至少移植 GDI
采集与 SendInput 注入，且不得新增跨仓库依赖。

**决策**：
- `cacrremote-platform` 增加 target 限定的 `windows-sys = 0.59` 依赖
  （仅 `cfg(target_os = "windows")` 编译），启用 `Win32_Foundation`、
  `Win32_Graphics_Gdi`、`Win32_System_Shutdown`、
  `Win32_System_SystemInformation`、`Win32_UI_Input_KeyboardAndMouse`、
  `Win32_UI_WindowsAndMessaging`。这一单元不引入 `windows` crate 或任何 C 传递依赖；
  系统声音（ADR-017）因 WASAPI 需要 COM 绑定，单独 target 限定引入 `windows` crate。
- 平台无关的坐标归一化、按键元数据/注入规则（`windows_input`）保持纯 Rust
  并在所有主机测试；Win32 调用集中在 `windows_gdi_capture`、
  `windows_send_input`、`windows_system_info`、`windows_screen_lock` 四个
  cfg(Windows) 模块，裸指针与句柄生命周期用 RAII（`Dib`、`IconBitmaps`）
  收口，逐处带 `// SAFETY:`。
- BGRA→NV12 不引入 libyuv：在 `windows_capture` 实现可移植的 BT.601
  有限范围 2x2 色度平均转换，macOS 上单测。
- 采集后端顺序：GDI 是最终回退，Auto 依次试 DXGI、WGC、GDI（ADR-026）；
  何时启用哪种后端的策略（`capture_backend_policy`）是纯 Rust 并已通过单测。
- `cacrremote-minirtc-sys/build.rs` 改用运行时读取 `CARGO_CFG_TARGET_OS`
  判断目标平台，避免交叉 `cargo check --target x86_64-pc-windows-msvc` 时
  在 macOS 主机上输出 Apple framework 链接指令。

**后果**：Windows 被控端具备可用的屏幕采集、输入注入、文本剪贴板与
登录自启动；Windows 目标 `cargo check` 不需 Windows SDK，但实际链接/运行
仍需 Windows 实机验证。GDI 在独占全屏、HDR、受保护内容等场景弱于
DXGI/WGC，因此 Auto 顺序依次为 DXGI、WGC、GDI。
自启动由提升权限的登录任务提供（ADR-027，调试构建仍用 `Run` 项）；
隐私屏由 ADR-020 提供，`HostInfo` 如实广告 `supports_privacy_screen`。
**后续更新（2026-12-11）**：Windows 服务与会话/安全输入 helper（ADR-037）、
共享主机配置、虚拟显示器创建（ADR-025/ADR-033）与原生文件剪贴板
（ADR-023、8c-9）均已补齐，`supports_file_clipboard` 随平台后端广告。
`src-tauri` 的 Windows 交叉 check 仍会被 `aws-lc-sys` 的 `windows.h` 需求
阻断（依赖链 `ureq → rustls-platform-verifier → rustls → aws-lc-rs`），
与被控端代码无关；Windows 构建与测试由 CI 的 `windows-2022` 作业覆盖。

## ADR-017 系统声音采集：可移植控制器 + 平台后端，经 `control_audio` 广播

**状态**：已接受（2026-12-10）

**背景**：控制端的“播放声音”开关只到 Web Audio 播放为止；被控端从未采集或
发送音频，远端声音一直是静音。C++ 参考实现由 `speaker_capture_controller`
统一管理平台采集器，macOS 用 ScreenCaptureKit 音频，Windows 用 WASAPI 进程
回环，按 10ms 分帧投递给 MiniRTC。

**决策**：
- `cacrremote-platform::speaker_capture` 提供平台无关控制器：独立 worker 线程，
  平台回调只入队；队列保留最新 80ms，按 480 样本（10ms）交付；启动失败最多
  3 次、1s 起指数退避；100ms 健康检查发现采集器停止即重建；代次与回调代数
  丢弃过期回调；关闭先发停止信号，5s 后允许脱离。
- macOS 后端 `macos_speaker` 复用 `macos_sck` 的可分享内容与启动等待：请求
  48kHz 单声道，`capturesAudio=YES`、`excludesCurrentProcessAudio=YES`；
  逐字段校验 ASBD（与原生一致），支持 float/int16、planar/interleaved 下混。
- Windows 后端 `windows_speaker` 使用 WASAPI 进程回环并排除本进程树（与原生
  相同语义），事件驱动 20ms 缓冲，请求 48kHz 单声道 S16；目标限定的
  `windows = 0.62` 仅用于 COM 绑定。
- 协议：`HostSession::data` 在控制流上把 `Payload::AudioCapture(bool)` 转为
  `DataOutcome::AudioCapture(bool)`。被控端维护请求者集合：任一控制端请求即
  启动共享采集，最后一个关闭或断线才停止；每帧 960 字节由 `Peer::send_audio`
  广播到 `control_audio`（MiniRTC 强制 10ms 帧长）。
- 不移植 CoreAudio 静音 tap：它只服务未在 Tauri UI 暴露的 `mute_local_audio`。
  （后续更新：ADR-041 已移植静音 tap 并在设置页暴露 `mute_local_audio`。）

**后果**：远端“声音”恢复为真实系统音频；控制端继续用既有 Web Audio 播放。
广播而非每控制端暂停意味着未请求音频的控制端也会收到帧，但控制端在开关关闭
时丢弃，不会播放。（后续更新：ADR-042 已按控制端暂停音频。）Windows 后端只做到目标交叉 check+clippy，需 Windows 实机
播放音频验证；macOS 已在本机完成单测、构建与真实系统提示音采集验证。Linux 相关采集已随 ADR-015 删除。

## ADR-018 被控端显示分辨率：在已广告的显示键与模式内同步切换，断开后恢复

**状态**：已接受（2026-12-10）

**背景**：控制端早已能展示分辨率下拉并发送 `display_resolution` 请求，但
Rust 被控端从不广告模式列表，也不处理请求，导致该功能两端都是死路。C++ 参考
实现由 `display_resolution_runtime` 在主线程串行查询/应用模式，控制器请求
经准入队列执行，最后一个控制端断开后恢复本轮首次调整前的模式。

**决策**：
- `macos_resolution` 在原有纯策略 `choose_display_modes` 之外补齐 CoreGraphics
  查询/应用/恢复：按显示 id 枚举（含 `kCGDisplayShowDuplicateLowResolutionModes`
  以便显示 Retina 缩放模式），只接受已广告的 `display_key` 与模式；应用后
  重新读取确认，失败立即回滚；恢复闭包持有原始 `CGDisplayMode`。
- 原生显示键用 `id|vendor:model:serial`，而不是 C++ 的 `id|UUID`：绑定的
  `objc2-core-graphics` 未导出 `CGDisplayCreateUUIDFromDisplayID`，而这三项
  同样标识同一物理输出，且键只在被控端与控制端之间回传，不跨实现兼容。
- `HostSession` 在 host-information 中附带模式列表；控制流上的
  `Payload::DisplayResolution` 成为 `DataOutcome::DisplayResolution`，并在
  `DataOutcome::HostInformation` 中一并透出控制端的记住偏好。
- Tauri 新增 `display_modes::HostResolution`：2s 轮询并对变化重新广告；
  请求在主循环内同步应用并回 `DisplayResolutionStatus`（回带最新列表）；
  启动偏好只应用一次；最后一个控制端断开后每 2s 重试恢复；停机强制恢复。
- Windows 后端 `windows_resolution` 以 `EnumDisplaySettingsW` 枚举、按桌面尺寸
  去重并取刷新率近邻，`ChangeDisplaySettingsExW` 先 `CDS_TEST` 再以 flags 0 动态
  切换（不写注册表），键为 `设备名|DeviceID`；`pixel_size` 在 Windows 无对应
  概念，请求中传了像素尺寸即视为不受支持。仅通过 `x86_64-pc-windows-msvc`
  交叉 check/clippy，尚未在 Windows 实机切换过。
- 控制端在 hello 中携带按远端设备记住的 `preferred_display_resolutions`；
  被控端在准入后重新应用仍受支持的模式。

**后果**：macOS 被控端的远程分辨率切换与重连恢复恢复为可用；切换不重启
ScreenCaptureKit 流（与原实现一致），输入坐标按归一化映射不受分辨率影响。
Windows 被控端已具备等价后端并可广告该能力，但只做了交叉编译验证；Windows
实机切换/恢复仍需补验。

## ADR-019 Windows 原生触控：合成指针注入，能力按设备创建结果公告

**状态**：已接受（2026-12-10）

**背景**：Android/鸿蒙控制端在游戏模式与“原生触控”下会发送 `TouchFrame`
（多点触点、压感、倾斜角、笔键），但 Rust 被控端此前把该消息当未知输入丢弃，
且 `HostInfo.supports_native_touch` 恒为 false，移动端因此从不显示该开关。
C++ 参考实现用 Win32 触摸注入处理，Windows 10 1803 起还提供合成指针注入
（可带笔的压感与倾斜）。

**决策**：
- 可移植映射放在 `windows_input::windows_touch_point`：触点相位映射为
  `POINTER_FLAG_*`（Down/Move/Stationary/Up/Cancel），归一化坐标落在所选显示器
  像素内，压感 0..1 → 0..1024，倾斜角按 ±90° 截断，笔键映射到
  `PEN_FLAG_ERASER`/`PEN_FLAG_BARREL`；触点 id 加一以避开 Windows 保留的 0。
- `windows_send_input` 在构造时为触摸（最多 10 点）与笔各创建一个
  `HSYNTHETICPOINTERDEVICE`，按设备类型分批调用 `InjectSyntheticPointerInput`；
  设备不可用（旧系统/无触摸支持）时触摸注入失败。
- 空 `TouchFrame` 视为取消手势；控制器断开或注入失败时由输入调度器触发
  `release_all`，对仍按下的触点补发 UP|CANCELED，避免 Windows 留下按住状态。
- `HostInfo.supports_native_touch` 取 `native_touch_available()`
  （创建并销毁探测设备）的结果，只有 Windows 且注入可用时为 true；
  macOS 仍按文档使用相对/绝对鼠标模式。

**后果**：Windows 被控端可接收移动端的原生触控与笔输入；仅做了
`x86_64-pc-windows-msvc` 交叉 check/clippy，实机注入、压感/倾斜与多控制端
同时触控（触点 id 可能重叠）仍需 Windows 实机验证。

## ADR-020 Windows 隐私屏：排除采集的点击穿透覆盖 + 低频键鼠钩子

**状态**：已接受（2026-12-10）

**背景**：隐私屏在 macOS 由 AppKit 覆盖窗与 CGEventTap 实现，Windows 被控端此前
没有后端，`supports_privacy_screen` 恒为 false。Windows 需要同时满足三件事：
本机看到覆盖画面、被控端采集与远端控制端仍看到真实桌面、本机键鼠被屏蔽但
远端注入与本地解锁组合键仍可用。

**决策**：
- 每个显示器创建一个 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE |
  WS_EX_LAYERED | WS_EX_TRANSPARENT` 覆盖窗，整屏填充提示或纯黑画面，并调用
  `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 从采集里排除。窗口点击穿透
  且不抢焦点，所以远端注入的鼠标仍落到应用窗口。
- 本地输入由 `WH_KEYBOARD_LL`/`WH_MOUSE_LL` 钩子吞掉；`dwExtraInfo` 等于本端
  注入标记（`INJECTED_KEYBOARD_INPUT_MARKER`/`INJECTED_MOUSE_INPUT_MARKER`）的事件
  放行，保证远程控制不被自己拦截。
- 本地解锁组合键 Ctrl+Alt+Shift+Esc 在键盘钩子里识别：先立即卸载两个钩子并上报
  `emergency_exit`，再交给系统，避免控制线程卡住时把本机用户困住。
- 覆盖窗与钩子由一个专用消息循环线程持有，后端只发命令并等待应答；屏幕拓扑每
  2s 复核并重建覆盖窗，断开/禁用/析构时销毁窗口并卸载钩子。
- 关闭显示器模式不在本单元：它依赖 Windows 虚拟显示驱动，`query_for_mode(true)`
  明确返回不支持；本机触摸/笔输入不经低级鼠标钩子，暂不屏蔽。

**后果**：Windows 隐私屏提供提示/纯黑画面、本地键鼠屏蔽与本机解锁；覆盖窗、
采集排除与钩子行为只有 `x86_64-pc-windows-msvc` 交叉 check/clippy，需 Windows
实机验证。若 `WDA_EXCLUDEFROMCAPTURE` 在旧系统不可用，启用会失败并报告需要
Windows 10 2004 或更新。

## ADR-021 Windows 采集：WGC 优先、GDI 回退

**状态**：已被 ADR-026 取代（DXGI 补上后 Auto 顺序恢复为 `DXGI, WGC, GDI`）

**背景**：Windows 被控端此前只有 GDI 采集；原实现的 Auto 顺序是
`DXGI, WGC, GDI`，而 DXGI Desktop Duplication 尚未移植。只用 GDI 会失去
GPU 侧采集与光标/受保护内容的正确路径，也不符合“功能不变”的要求。

**决策**：
- 新增 `windows_wgc_capture`：`IGraphicsCaptureItemInterop::CreateForMonitor`
  取得显示器项，`Direct3D11CaptureFramePool::CreateFreeThreaded` 以 BGRA8
  建池，`FrameArrived` 在 WGC 线程上把帧复制到 staging texture 并读回，
  经 `bgra_to_nv12_strided` 转 NV12（D3D 行距可大于 `width * 4`）。
- 启动采集前在调用线程按需 `CoInitializeEx(COINIT_MULTITHREADED)`：WinRT
  激活需要 COM apartment；GUI 线程已初始化 STA 时沿用并不做反初始化。
- 采集按请求的 `fps` 丢帧：帧到达早于单调时钟截止时间就关闭该帧，不排队，
  避免高刷新率显示器把延迟堆起来。
- 非 BGRA8（HDR/受保护表面）或过小的帧直接丢弃；`GraphicsCaptureSession::
  IsSupported` 为假、显示器项/帧池/会话创建失败、DRM 或安全桌面拒绝时
  `start` 返回错误，由被控端按 Auto 顺序回退 GDI。
- 不实现 DXGI Desktop Duplication：WGC 已覆盖显示器采集与光标，DXGI 的
  独占全屏/HDR 细节留待后续平台单元；HDR 帧目前仍回退 GDI 的 SDR 路径。

**后果**：Windows 被控端默认走 WGC，旧系统或不支持的桌面自动落到 GDI，
`supports_native_touch`/隐私屏等能力不受影响。WGC 路径只在
`x86_64-pc-windows-msvc` 下做过 check/clippy，帧读回、光标与分辨率变化时的
池行为需要 Windows 实机验证；显示器分辨率变化后帧池尺寸保持创建时的大小，
若 WGC 不再出帧，宿主会在下一次采集重启时重建。

## ADR-022 Windows 单实例：每用户每角色的命名互斥体

**状态**：已接受（2026-12-10）

**背景**：POSIX 端用 `/tmp` 上的 `flock` 保证 launcher/client 各一份；Windows
没有 flock，此前 Tauri 应用在 Windows 上可重复启动，两个实例会争用同一
LAN 监听端口和托管状态。原实现
（`platform/windows/single_instance.cpp`）用令牌 SID 与角色构造
`Global` 命名互斥体。

**决策**：
- `single_instance` 模块改为跨平台：角色、结果与名称校验共享，句柄类型按
  平台选择（Unix `File`、Windows `usize` 保存的 `HANDLE`）。
- Windows 侧读取当前进程令牌的 `TokenUser`，用
  `ConvertSidToStringSidW` 得到 SID，再以
  `Global\<application>.<sid>.<role>` 调用
  `CreateMutexExW(..., SYNCHRONIZE)`。只请求 `SYNCHRONIZE`，使非提权启动
  也能识别同用户的提权实例；`ERROR_ALREADY_EXISTS` 返回 `AlreadyRunning`。
- 互斥体句柄在 guard 析构时 `CloseHandle`，对象生命周期即租约；同一 guard
  重复获取仍返回 `Acquired`，与 POSIX 分支一致。
- Tauri `run` 在 macOS 与 Windows 上同样获取 launcher/client 两个角色；
  更新 helper 的角色锁仍是 macOS 专用（Windows 更新由 Tauri updater 负责）。

**后果**：Windows 上重复启动会记录 “already running”、向运行中的实例发送
激活通知后退出（见 ADR-028），第二个实例不再占用 LAN 端口。命名互斥体需要
令牌读取权限（普通用户可用）；互斥体名、获取/释放只有
`x86_64-pc-windows-msvc` 交叉 check 与 Windows 单测，需在 Windows 实机上
验证提权/非提权组合。

## ADR-023 Windows 文件剪贴板：OLE 虚拟文件数据对象

**状态**：已接受（2026-12-10）

**背景**：控制端的文件 offer 需要出现在本机剪贴板，供资源管理器粘贴。原
Windows 实现（`platform/windows/clipboard_file_offer.cpp`）在专用 STA 线程
上实现 `IDataObject`/`IDataObjectAsyncCapability`，以
`FileGroupDescriptorW` + `FileContents`（`TYMED_ISTREAM`）提供虚拟文件：
只有粘贴触发 `GetData` 时才下载，占用判定依赖 `GetClipboardOwner`。macOS
端则用 marker + FSEvents 检测粘贴后落盘。

**决策**：
- 抽出便携 trait `file_offer::{FileBatch, FileOfferTarget}`（含 `request`/
  `entries` 默认方法），macOS 与 Windows 后端共用；Tauri `clipboard.rs` 用
  同一 `PromiseOffer` 适配，`entries()` 直接映射 promise 的广告条目。
- Windows 侧在专用线程上 `OleInitialize` 并运行消息循环，创建消息窗口；
  `#[implement]` 手写 `IDataObject`/`IDataObjectAsyncCapability`：
  `FileGroupDescriptorW` 同步返回条目（名称按 Explorer 规则清洗、去尾部
  点/空格、空名回退、截断到 259 个 UTF-16 单元），`FileContents` 的
  `GetData` 只调用 `request()` 启动下载并立即返回 `CachedStream`，`IStream`
  首次读/定位/`Stat` 时才 `wait_files()`，再用 `SHCreateStreamOnFileEx`
  打开批次中的文件，批次由流持有以保住临时目录。
- 占用判定沿用原实现：发布时记录 `GetClipboardOwner()`，只有所有者仍是该
  窗口且 promise 有效才算我方内容；清除时仅在 `OleIsCurrentClipboard` 成立
  时 `OleSetClipboard(nullptr)`，并 `fail()` 解除仍在等待的流。
- 本机复制检测仍走 `CF_HDROP` 读取，与原 `clipboard.cpp` 一致：最多 128 项，
  任一条目读取失败即视为无文件。

**后果**：粘贴时才下载、发布时不产生文件、按剪贴板所有者判定占用，与原
C++ 实现语义一致；资源管理器拿到的是虚拟 `IStream` 而非临时路径。代价是
Rust 侧需维护两个 COM 对象与一段 STA 消息循环，unsafe 集中在窗口过程、
`STGMEDIUM` 组装与指针写入，均有 `SAFETY` 说明。接口签名由
`x86_64-pc-windows-msvc` 交叉 check/clippy 校验，`descriptor_bytes` 与
`descriptor_name` 有 2 项 Windows 单测；Explorer 复制、取消与占用切换仍需
Windows 实机验证。

## ADR-024 显示器拓扑变化：重启采集并重新公告，而不是冻结旧槽位

**状态**：已接受（2026-12-10）

**背景**：被控端在 `start_host` 时枚举一次显示器并创建等长的采集队列与输入
几何。Windows GDI 采集在 BitBlt 持续失败时只会空转，原 C++ 端则监听显示
拓扑变化并重建采集与 `DisplayN` 槽位。显示器热插拔、分辨率切换或主屏变更
后，Rust 被控端此前会永久冻结在旧画面，输入也会落在旧坐标。

**决策**：
- 主循环每 2s 调用 `capture_displays()`，与当前 `DisplaySpec` 列表比较
  `index/id/handle/bounds`；仅在变化时动作，避免无谓重启。
- 变化时依次：停止旧采集线程、替换显示器列表、`Queues::resize` 调整槽位、
  `HostSession::set_display_count` 调整发送窗口、注入后端 `set_displays`
  更新显示器矩形、按新列表重启采集，然后重建 `HostResolution` 并重新公告
  `HostInformation` 与分辨率列表。
- 采集重启为空（例如显示器尚未就绪）时按 2s 退避重试；macOS 复用已有的
  `capture_down`/`capture_retry` 状态，Windows 新增同形重试块。
- macOS 关闭显示器隐私模式接管采集目标时跳过拓扑复核，避免与原有的
  display-off 切换逻辑互相覆盖。

**后果**：热插拔后画面与输入跟随新拓扑恢复，控制器会收到新的显示器列表；
未连接控制器时公告为空操作。槽位按新列表重排，正在预览旧显示器的控制端
需要按新列表重新选择（原实现同样重建 `DisplayN`）。拓扑比较与队列伸缩各有
1 项单测；输入几何复用各平台已有 `set_displays`，仍需 Windows 实机验证
热插拔与分辨率切换。

## ADR-025 Windows 无显示器主机：会话开始时接入 usbmmidd 虚拟显示器

**状态**：已接受（2026-12-10）

**背景**：安装包会把 Amyuni usbmmidd_v2 驱动与 `deviceinstaller*.exe` 放在
可执行文件旁，并运行 `--install-display-driver` 安装驱动，但 Rust 被控端
启动时若 `capture_displays()` 为空就直接返回 “No capturable display”。
原 C++ 端在无显示器时由采集器调用 `ProvisionUsbmmiddDisplay` 插入一个虚拟
连接器（`enableidd 1`），再按驱动支持的模应用临时分辨率；会话结束或物理
显示器回来时 `enableidd 0` 拔掉自己插入的连接器。

**决策**：
- 新增 `cacrremote-platform::windows_virtual_display`：`choose_mode` 逐行
  移植 `ChooseVirtualDisplayMode`（精确匹配 → 请求内最大 → 最小模），适配器
  判定沿用硬件 ID `usbmmidd` 与描述 “USB Mobile Monitor Virtual Display”。
- `provision(DEFAULT_MODE)` 只在尚无已附着 usbmmidd 适配器时运行
  `enableidd 1`，等待 ≤10s 出现适配器，再对 `\\.\DISPLAYn` 应用临时模式；
  模式选择失败不算插入失败（与原实现“保留驱动默认模式”一致），返回本次
  插入的连接器数。
- `Host::start` 在 Windows 且显示器列表为空时调用 `provision`，成功后重新
  枚举并继续启动，记录“本次插入”标志；`Host::stop` 仅在标志为真时
  `release()`（`enableidd 0`）。用户自己或其它程序插入的连接器不动。
- 安装/插入命令用 `std::process` 在包目录内以 `CREATE_NO_WINDOW` 运行，
  20s 超时后终止；不移植会话 helper IPC 与隐私连接器归属簿记（服务会话
  尚未迁移），也不移植 `LastAttachedDisplayMode` 记忆。

**后果**：无显示器的 Windows 主机在驱动已安装且进程具备管理员令牌时能
直接得到采集画面，物理显示器恢复后拓扑复核（ADR-024）会跟随更新。代价：
标准用户会话里 `enableidd` 因缺少提权返回错误，`start` 仍按原行为报
“No capturable display”；原实现此时改走服务提供的 session helper。接口
签名由 `x86_64-pc-windows-msvc` 交叉 clippy 校验，纯策略与适配器判定有
6 项 Windows 单测；插入/拔出、模式切换与 Explorer 画面仍需 Windows 实机
验证。

## ADR-026 Windows 采集：DXGI Desktop Duplication 作为 Auto 首选（取代 ADR-021）

**状态**：已接受（2026-12-10），取代 ADR-021 中“不实现 DXGI”的决定

**背景**：ADR-021 让 Auto 顺序从 WGC 起步，DXGI Desktop Duplication 一直
未移植。原 C++ 的 `WindowsCaptureBackendOrder` 是 `DXGI, WGC, GDI`：DXGI
在独占全屏、全屏游戏与受保护桌面切换前的路径上延迟最低，WGC 则负责
DXGI 拒绝的旋转/HDR 输出。缺 DXGI 时被控端在 3D 全屏场景拿不到画面。

**决策**：
- 新增 `cacrremote-platform::windows_dxgi_capture`：按 `HMONITOR` 在
  `IDXGIFactory1` 的适配器/输出中定位显示器，`IDXGIOutput1::DuplicateOutput`
  建复制，帧经 staging texture `Map` 读回，行距补齐后 `pack_rows` 收成紧凑
  BGRA 再转 NV12。
- 接受 `DXGI_FORMAT_B8G8R8A8_UNORM`（HDR 输出改为 FP16，见 ADR-029）；
  输出旋转时按 `DXGI_OUTDUPL_DESC::Rotation` 在读取后顺时针旋转到逻辑
  方向（见 ADR-030）。
  复制不含指针，`GetCursorInfo` 在指针靠近该显示器时（64px 余量）把桌面
  拷进共享的 `Dib` 并用 `draw_cursor` 合成，与 GDI 后端同一套代码。
- 帧节奏沿用已有可移植策略的语义：`AcquireNextFrame(16ms)` 轮询，缓慢
  刷新时按单调时钟截止时间丢帧；桌面静止（`DXGI_ERROR_WAIT_TIMEOUT`）时
  每 1s 重发上一帧，让后加入的控制端有画面。
- `AcquireNextFrame` 返回访问丢失（UAC/锁屏/全屏切换）时丢弃旧复制并按
  500ms 节奏在原线程重建（与原实现的 `DXGI_ERROR_ACCESS_LOST` 处理一致），
  重建后清掉缓存帧，绝不重放丢失前的画面；输出被替换等持续失败就一直按
  该节奏重试，由宿主拓扑复核（ADR-024）在显示列表变化时整体重启。
- 采集顺序由 `windows_capture_backend_order(false)` 给出，宿主按
  `Dxgi → Wgc → Gdi` 逐个尝试，第一个启动成功的后端服务该显示器。

**后果**：Windows 被控端默认走 DXGI，独占全屏与高帧率桌面延迟更低；旋转
输出自动落到 WGC，旧系统或 DRM/安全桌面落到 GDI。接口与模块仅由
`x86_64-pc-windows-msvc` 交叉 clippy 校验（含 3 项 Windows 单测），复制
创建、画面、光标合成与访问丢失后的恢复仍需 Windows 实机验证。原 DXGI
实现的安全桌面光标快照与 `DxgiCursorState` 全局光标抑制尚未接到本后端
（策略函数已移植并有单测，见 8c-1）；HDR 见 ADR-029。

## ADR-027 Windows 登录自启动：提升权限的登录任务，并静默启动

**状态**：已接受（2026-12-10）

**背景**：`windows_autostart` 一直只写每用户 `Run` 项，注释里也承认这不如
原实现的“最高可用”令牌。原 C++ 用 Task Scheduler COM 注册 `LogonTrigger`
任务（InteractiveToken + HighestAvailable），这样登录后远程输入能进入
提权窗口；`Run` 项只在 portable/debug 构建里保留。同时登录任务会传
`--autostart`，原客户端据此只驻留托盘、不弹主窗口。

**决策**：
- 新增可移植的 `autostart_task`：`autostart_task_name`、`escape_task_xml`、
  `build_task_xml` 逐字移植 `autostart_task.h`（1.3 版 XML、`PT0S` 执行上限、
  电池/硬终止设置、`HighestAvailable`、无存储口令），因此 XML 形状在任何
  主机上都可单测（5 项）。
- `windows_autostart` 用 `ITaskService` 注册/删除
  `"<app> Autostart <SID>"` 任务：`CoInitializeEx(MTA)`（已有 apartment
  时不反初始化）、`CoCreateInstance`、`Connect`、`RegisterTask`
  （`TASK_CREATE_OR_UPDATE` + `TASK_LOGON_INTERACTIVE_TOKEN`），失败不动
  既有登录项；SID 复用 `single_instance::current_user_sid`。
- 构建策略沿用原实现：release 用登录任务，`cfg!(debug_assertions)` 用
  `Run` 项（便携/开发构建被手动提权时不应产生提权任务）。
- 读取时任务或旧 `Run` 项任一存在即视为启用，从旧版本升级的用户不会丢失
  登录项；注册成功后才删除旧 `Run` 项，停用时两者一起清除。
- Tauri 在 `setup` 中看到 `--autostart` 就隐藏主窗口（托盘仍可用），
  与 macOS LaunchAgent 的同一参数共用一条路径。

**后果**：Windows 登录后客户端以最高可用令牌常驻托盘，远程输入不再受
UAC 提权窗口阻挡；macOS 登录启动也不再弹出主窗口。安装包辅助入口
`--autostart-migrate` / `--autostart-uninstall` 已提供（本仓库的 NSIS 脚本
不调用；跨用户任务清理未移植）。任务注册、静默启动与提权后的输入仍需
Windows 实机验证；XML 与策略由 `cargo test` 覆盖，接口由
`x86_64-pc-windows-msvc` 交叉 clippy 校验。

## ADR-028 二次启动唤起已有窗口：macOS 数据报与 Windows 消息窗口

**状态**：已接受（2026-12-10）

**背景**：C++ 桌面端在第二个实例启动时把已有窗口带到前台
（`platform/posix_instance_activation.cpp`、
`platform/windows/gui/instance_activation.cpp`），而 Rust Tauri 端此前只
记录 “already running” 后退出，用户看不到任何反馈。

**决策**：
- 新增 `cacrremote-platform::instance_activation`，API 为
  `InstanceActivationReceiver::start/take_request` 与
  `request_activation`，错误以 `Result<_, String>` 返回。
- macOS：在私有目录 `/tmp/cacrremote-activation-<euid>`（0700、属主校验）
  绑定 FNV-1a 命名的非阻塞 `SOCK_DGRAM`；非 socket 或他人属主的端点拒绝
  覆盖，接收端析构时按 dev/ino 只删自己绑定的 socket。请求为裸
  `CaCrRemote.Activate.v1` 数据报（Linux 的 `XDG_ACTIVATION_TOKEN` 属已移除
  平台，不移植）。
- Windows：独立线程创建每用户 message-only 窗口
  (`<application>.Activation.<SID>`) 并泵消息，注册
  `CaCrRemote.ActivateMainWindow.v1` 并 `ChangeWindowMessageFilterEx` 放行
  低完整性进程的裸通知；发送端 `FindWindowExW` + `AllowSetForegroundWindow`
  + `PostMessageW`。接收端只置原子标志，由 UI 轮询取走，不在窗口过程中
  重入窗口系统。
- 发送端在 5 秒内每 50ms 重试，覆盖“启动早于接收端就绪”的竞态；
  Tauri `setup` 启动接收端，并以 250ms 轮询 `take_request` 后
  show/unminimize/focus 主窗口（窗口方法可跨线程调用）。

**后果**：第二个实例的启动时间最多多出一次 5 秒重试窗口，但正常路径在
一次数据报/消息后立即退出。macOS 有 3 项单测覆盖收发、权限与清理；Windows
有 3 项单测，但只有 `x86_64-pc-windows-msvc` 交叉 check，UIPI 与前台权限
仍需 Windows 实机验证。

## ADR-029 Windows HDR 采集：FP16 请求 + 逐行 SDR 色调映射

**状态**：已接受（2026-12-10）

**背景**：原实现在 HDR 输出上请求 FP16 复制/帧池，再用 GPU 着色器
（失败时 CPU 行映射）把 scRGB 映射到 SDR，避免高光在转 NV12 前被裁剪。
Rust 的 DXGI/WGC 后端此前一律请求 BGRA8 并拒绝 HDR 输出，HDR 桌面要么
落到 GDI，要么颜色失真。

**决策**：
- 新增 `windows_hdr_capture::read_hdr_white_scale(HMONITOR)`，移植
  `ReadHdrWhiteScale`：`IDXGIOutput6::GetDesc1` 的
  `RGB_FULL_G2084_NONE_P2020` 判定 HDR，再按 `DeviceName` 匹配
  `QueryDisplayConfig` 路径取 `DISPLAYCONFIG_SDR_WHITE_LEVEL`（默认
  200/80）。
- DXGI：HDR 输出改用 `IDXGIOutput5::DuplicateOutput1` 请求
  `R16G16B16A16_FLOAT`；DXGI 若仍协商成 BGRA8 则返回错误让 WGC 接手，
  与原生注释一致。
- WGC：帧池像素格式按 HDR 选择 `R16G16B16A16Float`。
- 两个后端读回后把 FP16 行交给可移植的
  `hdr_tone_map::tone_map_rows`（同一份 `ToneMapScRgbRow` 数学，含行距与
  短缓冲单测），产出 BGRA8 再走原有的指针合成与 NV12 转换。原实现的 GPU
  着色器是同一公式的加速路径，CPU 行映射是其回退；这里只移植回退路径。
- HDR 状态在启动时判定一次：会话中切换 HDR 需要重启采集（代码中以
  `shortcut:` 注明升级方式），原实现每秒轮询并重建。

**后果**：HDR 桌面的颜色与高光与原实现一致（CPU 换算，1080p@60 足够）；
未移植 GPU 着色器，极高分辨率/帧率下 CPU 占用高于原生路径。`DISPLAYCONFIG`
与 `DuplicateOutput1` 只有 `x86_64-pc-windows-msvc` 交叉 clippy 校验，需在
HDR 实机上验证白点、色彩与切换行为。

## ADR-030 DXGI 旋转输出：读取后按 Rotation 顺时针旋转

**状态**：已接受（2026-12-10）

**背景**：Desktop Duplication 的读回图是物理方向（未旋转），
`DXGI_OUTDUPL_DESC::Rotation` 指出该如何转到逻辑方向。原实现用 libyuv
`ARGBRotate` 在 BGRA 上旋转；Rust 后端此前直接拒绝旋转输出，宿主落到
WGC/GDI。

**决策**：
- `windows_capture` 新增可移植的 `BgraRotation`、`rotated_size`、
  `rotate_bgra`，按 90/180/270 顺时针逐像素重排紧凑 BGRA；2 项单测覆盖
  四种模式与短缓冲。
- DXGI `Session` 保存 `Rotation`；每帧在色调映射（HDR）或去行距（SDR）
  之后旋转到 `rotated`，再以逻辑尺寸做指针合成与 NV12 转换。帧的
  width/height 随旋转交换，静止重发与指针刷新走同一条 `present` 路径。
- 旋转后指针位置仍按显示器逻辑矩形计算，与原生 `ARGBRotate` 后
  `CursorFrameCompositor` 的顺序一致。

**后果**：竖屏/旋转显示器不再落到 GDI，DXGI 覆盖全部方向；CPU 旋转每帧
多一次复制（1080p@60 可接受）。布局由 macOS 单测覆盖，`Rotation` 取值与
合成顺序仍需 Windows 实机验证。

## ADR-031 Windows 应用内更新：UAC + NSIS，主程序兼任助手

**状态**：已接受（2026-12-10）

**背景**：Rust 迁移后的更新控制器只实现了 macOS 助手路径，Windows
`run_helper` 是返回 2 的空实现，`docs/UPDATER.md` 因此声明 Windows 只能
手动安装。原 C++ 的 Windows 路径用独立 `cacrremote_updater.exe`：注册表
`InstallLocation` 定位安装、私有 ACL 目录暂存、`Global` 维护互斥体、
UAC 重启协调进程、停止服务、`/S /CACRREMOTE_UPDATE` 静默运行 NSIS。

**决策**：
- 新增 `cacrremote-platform::windows_update`，逐项移植上述调用。助手就是
  主程序自身（`helper_path` 返回 application），与 macOS 及本仓库
  “不再有独立升级器”的文档一致；GUI 在 job 目录暂存一份副本，提权安装
  运行的是该副本，因此覆盖安装目录中的主程序是安全的。
- `InstallLocation` 先读 64 位视图，再回退旧安装程序的
  `WOW6432KEY` 视图；只有指向当前程序时才启用应用内更新，便携目录永不
  成为提权安装目标。
- 协调流程与 C++ 相同：校验下载包 → 持有
  `Global\CaCrRemoteUpdate-<sha256(规范路径)>` 互斥体 → 只读锁定 relocated
  helper → 写 `ready` → 等 GUI `commit` → 等单实例锁全部释放（主程序退出）
  → `ShellExecuteExW(runas)` 运行 `--install`。安装侧复制到私有目录后
  复验、停止 `CaCrRemoteService`、等待同名进程退出、静默运行 NSIS，结束
  后恢复服务。
- `update.rs` 的助手模式改为 macOS/Windows 共用；安装与协调的差异用
  `#[cfg]` 分支表达，macOS 的 osascript/`installer` 路径不变。

**后果**：Windows 安装版恢复应用内更新，便携版仍按文档手动更新。3 项
Windows 单测覆盖引号、helper 与互斥体命名，`x86_64-pc-windows-msvc`
交叉 clippy 通过；`src-tauri` 的 Windows 交叉检查仍被 `aws-lc-sys` 需要
`windows.h` 阻断，UAC、服务停止/恢复、NSIS 静默安装与实际升级仍需
Windows 实机验证。

## ADR-032 控制端键盘：布局文本与输入法上屏走文本通道

**状态**：已接受（2026-12-10）

**背景**：原 C++ 控制端用平台键盘捕获器读取物理扫描码，并按
`KeyboardLayoutMode` 处理布局文本：远端为 Windows 时用
`WindowsImeTypingKey` 保留拼音按键边，由远端输入法组字；远端为 macOS 时
把可打印字符作为文本发送；其余情况发按键边。Tauri 迁移只把
`keydown`/`keyup` 的 `keyCode` 转成按键边，既没有文本通道，也没有输入法
组合事件，因此中文、日文、韩文以及非美式布局字符无法输入远端。

**决策**：
- `ui/src/lib/keyboard.ts` 移植上述判定：`keyboardMode`（Windows →
  `windows-ime`，macOS → `text`，其他或主机未广告 `supports_text_input`
  → `physical`）、`typedText`、`WindowsImeTypingKey` 与 AltGr 文本和弦
  规则。主机平台与文本能力经会话快照的 `hostPlatform`/`textInput` 暴露。
- 会话画面外挂一个离屏 `textarea`，点击画面时获得焦点；它接收键盘边沿
  和输入法 `compositionend`。被文本通道消费的按键记录在集合中，其
  `keyup` 不再发按键边；组合中的 `keyCode 229` 直接忽略。
- 上屏文字（含中文等 IME 提交）一律经既有的 `session_text` 命令发送，
  主机按 `Payload::TextInput` 注入；文本发送失败或主机不支持时按键边仍
  照发，不会静默丢字符以外的输入。
- 与 C++ 的差异：Windows 远端不再收到拼音候选按键边，组字和候选在控制
  端本地输入法完成，提交后才发给远端。Windows 另用 `WH_KEYBOARD_LL` 仅
  拦截浏览器无法收到的 Win、Alt 系统快捷键（Ctrl+右 Alt 的 AltGr 除外）和
  Ctrl+Esc；普通按键仍由 WebView 事件处理，`KeyboardEvent.code` 映射为
  Set-1 扫描码及 E0 扩展标记，
  死键由本地输入法组合后经文本通道提交。`Ctrl+Alt+F` 沿用原
  `WindowsFullscreenShortcut`：仅当远端画面取得键盘焦点、会话持有控制权、
  无 Shift/Win/AltGr 且非重复边时，由钩子吞掉 `F` 并异步请求主窗口切换
  全屏；每次按下只切换一次。WebView 侧按平台做本机回退（Windows
  `Ctrl+Alt+F`、macOS `Globe+F`，沿用原 `MacFullscreenShortcut` 的
  Fn 独占语义），Windows 钩子正常时浏览器收不到该键。钩子只在主窗口与
  远端键盘输入框同时有焦点且
  会话持有控制权时拦截；失焦会释放仍按住的钩子按键。

**后果**：控制端可以输入非美式布局字符与输入法上屏文本，4 项策略单测、
扫描码映射单测、7 项快捷键策略单测及会话页交互测试覆盖；真实 IME、
非美式布局、Windows 系统快捷键、`Ctrl+Alt+F` 全屏与各远端平台的文本注入
仍需实机验证。

## ADR-033 Windows 虚拟显示器：无头启动沿用上次物理显示器分辨率

**状态**：已接受（2026-12-10）

**背景**：原 C++ 被控端在无显示器主机插入 usbmmidd 虚拟显示器时，用
`ResolveVirtualDisplayMode` 读取上次真实屏幕的像素模式，而不是固定的
1080p，否则远端画面会与用户平时的桌面比例/分辨率不一致。Tauri 迁移的
`provision` 只接受硬编码的 `DEFAULT_MODE`。

**决策**：
- `windows_virtual_display::resolve_virtual_mode(remember_attached)` 移植
  原逻辑：同时读 HKLM 与 HKCU 的 `SOFTWARE\CaCrRemote`，`LastAttachedDisplayModeV2`
  为 16 字节原子记录（`i32` 宽、`i32` 高、`u64` FILETIME 观测时间），取
  时间戳最新的有效记录；没有 V2 时迁移旧版 `LastAttachedDisplayMode`
  打包 DWORD（`width << 16 | height`）。两侧都按 64 位视图读写。
- 仅在没有任何 usbmmidd 输出附着桌面时才观测当前物理显示器，避免重新
  插回的真实屏幕短暂克隆回退显示器的模式被记住；观测到新值或首次值
  时刷新时间戳，并只在记录不一致时写入两侧注册表（稳态探测不写）。
- `query_attached_physical_mode` 排除 RDP 会话、镜像/远程适配器与
  usbmmidd 适配器，并要求 GDI 适配器出现在 CCD 活动路径（按源设备名
  匹配），每个适配器还须有带真实 `DeviceID` 的已激活显示器，以过滤
  转换器残留的幻影目标；优先取主显示器。
- Tauri 被控端 `host.rs::ensure_display` 改为 `provision(resolve_virtual_mode(true))`。

**后果**：无头 Windows 主机插入虚拟显示器时沿用用户上次的桌面分辨率；
3 项单测覆盖记录往返、旧版打包迁移与尺寸边界，`x86_64-pc-windows-msvc`
交叉 clippy 通过；注册表写入与真实多显示器/热插拔场景仍需 Windows
实机验证。

## ADR-034 桌面异常退出守护进程：同二进制看门狗，保存即启停

**状态**：已接受（2026-12-10）

**背景**：原 C++ 桌面端有可选的“守护进程”：GUI 以 `--mac-daemon`/`--windows-daemon`
启动同一可执行文件作为看门狗，GUI 异常退出时 1 秒后重新拉起，正常退出、
注销或关机则解除。Tauri 迁移已有配置项和设置页开关，但没有平台监督进程，
开关保存后无任何效果。

**决策**：
- `cacrremote-platform::runtime_daemon` 只识别 argv[1]，转发到
  `runtime_daemon_macos` / `runtime_daemon_windows`；Tauri `run()` 在隐私
  守卫之后、单实例锁之前处理它，看门狗不会创建窗口或占用实例角色。
- macOS：GUI 建 `socketpair`，子进程经 `posix_spawn` 把控制端放到 fd 3，
  仅继承 stdio 与控制套接字（`POSIX_SPAWN_CLOEXEC_DEFAULT`）；看门狗校验
  `SOCK_STREAM`、`getpeereid` 与 euid，用 kqueue `EVFILT_PROC`/`NOTE_EXIT`
  等待原进程，收到 `S` 或对端关闭即退出，`A` 表示已武装。`NSWorkspace`
  关机/注销通知使看门狗在 GUI 退出后不重启。
- Windows：GUI 以可继承的停止/就绪事件和
  `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 启动子进程，子进程只继承这两个事件
  和原进程句柄；隐藏的普通窗口处理 `WM_QUERYENDSESSION`/`WM_ENDSESSION`，
  循环用 `MsgWaitForMultipleObjectsEx` 同时等原进程、停止事件与窗口消息。
  命令行按原 C++ 算法引号化，重启时复用原 GUI 参数。
- `set_enabled` 在保存设置时立即启停；失败回滚配置并返回
  “Cannot configure restart after abnormal exit”。`save_settings` 只在开关
  变化时调用，避免每次保存都重建看门狗。
- `run()` 在 `RunEvent::Exit` 调用 `shutdown(false)`；启动时若配置已开启则
  在 `initialize()` 后立即武装。正常退出期间到进程真正结束只有毫秒级窗口，
  与原实现一致。

**后果**：设置页的守护进程开关恢复原行为。1 项参数单测 + 1 项集成测试
（启动真实二进制、经 fd 3 完成 `R`/`A`/`A` 握手，`S` 后以 0 退出）通过；
macOS 与 `x86_64-pc-windows-msvc` clippy 通过。异常退出后的实际重启、
注销/关机解除与 Windows 会话结束路径仍需在对应平台实机验证。

## ADR-035 Windows「关闭实体显示器」隐私模式：独立隔离守卫进程

**状态**：已接受（2026-12-10）

**背景**：原 C++ 桌面端在 Windows 选择「关闭实体显示器」后，由独立进程把
物理输出隔离为虚拟显示器，退出隐私屏或断开连接时恢复布局。Tauri 迁移已
有隐私屏覆盖/纯黑与设置项，但「关闭实体显示器」在 Windows 上仍按提示画面
处理，没有真正的输出隔离。

**决策**：
- `cacrremote-platform::windows_privacy_display` 识别首个参数
  `--windows-privacy-display-guard <parent> <stop> <ready>`，在
  `main()` 最前面处理，不创建窗口。Tauri 隐私屏在 `display_off` 模式下用
  隐藏的该参数启动同一可执行文件。
- 父子进程只继承三个句柄（父进程、停止事件、就绪事件），经
  `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 限定；父进程每 100ms 复核子进程仍
  存活并等待就绪事件。父进程退出、停止事件置位或就绪超时都会结束守卫，
  守卫自身 `Drop` 恢复布局。
- 守卫持有 `Local\CaCrRemote.PrivacyDisplayOff` 互斥体，保证同一会话只有
  一个隔离者；发布 `Local\CaCrRemote.PrivacyIsolatedOutput` 事件告知父进程
  隔离已完成。CCD 布局快照后，把 usbmmidd 目标设为唯一活动的输出路径并
  应用精确模式，最大化窗口记录矩形并挪到隔离输出；恢复时先还原布局，再
  按任务栏位置把窗口放回原显示器。
- usbmmidd 归属按「启动前已连接的目标集合 + 本次新增的目标」追踪，退出时
  只恢复自己改过的布局、只移除自己插入的连接器，不拔掉用户或其他程序
  已连接的虚拟显示器。
- 隐私屏 `Shared` 增加 `ready` 标志：父进程在守卫就绪前报告「未就绪」，
  就绪失败或守卫中途退出时 `maintain()` 禁用隐私屏并返回错误，而不是静默
  继续显示提示画面。

**后果**：Windows 的三种隐私屏模式都可用；无实体显示器的主机复用已有的
usbmmidd 虚拟显示器。Windows 专属单测覆盖参数顺序与显示模式选择，平台侧
145 项 macOS 单测、桌面 47 项单测 + 1 项集成测试通过，
`x86_64-pc-windows-msvc` 交叉 clippy 通过；CCD 隔离、最大化窗口恢复、
热插拔与真实显示器拔插仍需 Windows 实机验证。

## ADR-036 麦克风透传：控制器状态机 + cpal 采集与虚拟声卡播放

**状态**：已接受（2026-12-11）

**背景**：原 C++ 桌面端由 `microphone_runtime`、`microphone_capture` 与
`virtual_microphone` 实现控制端采集、10ms/48kHz 单声道 PCM 经 MiniRTC 发送、
被控端写入虚拟声卡。迁移后需要保持与移动端一致的线格式，同时不引回 SDL 音频依赖。

**决策**：
- 控制器侧状态机放在 `cacrremote-controller::controller_session`：
  `set_microphone` 发送 `MicrophoneRequest`（request_id 从 1 递增），收到匹配的
  `MicrophoneStatus::Ready` 才进入 active；`Busy`/`Unavailable` 立即停止并回 `Off`；
  `Off` 或超时（macOS 5s、Windows 150s）清除请求。`MicrophoneView` 进入会话快照，
  供窗口显示待定/占用/不可用/错误状态。
- 采集与播放放在 `cacrremote-platform::microphone`，用 `cpal`（macOS CoreAudio /
  Windows WASAPI）替代原 SDL 音频：采集按设备默认格式读取，混为单声道并流式
  重采样到 48kHz，按 480 样本（960 字节）切帧；播放把 48kHz 单声道 PCM 重采样到
  虚拟声卡格式。两端队列上限 250ms，积压时丢弃旧语音。
- 虚拟声卡沿用安装包提供的设备：macOS 为 `CaCrRemote Microphone`（兼容旧名
  `CrossDesk Microphone`），Windows 为 VB-CABLE 的 `CABLE Input` 播放端点
  （兼容 16 通道备用引脚）。驱动由完整安装包安装，运行时不再自动安装；被控端
  只负责打开/关闭音频流。
- 被控端同一时刻只接受一个控制端的麦克风：其他控制端请求回 `Busy`；控制端断开、
  拒绝准入或音频流出错时释放虚拟声卡并通知 `Unavailable`。
- 会话页以按钮切换共享；`HostInformation` 的 `supports_microphone` 在 macOS/Windows
  被控端为 true。

**后果**：与 C++ 桌面端和移动端的线格式一致。控制器 5 项、平台 12 项、`host_session`
1 项与桌面 UI 1 项单测通过，macOS 与 `x86_64-pc-windows-msvc` 交叉 clippy 通过；
被控端 `SessionMicrophoneDefaults` 已移植注册表快照恢复、VB-CABLE 默认录音端点切换，
并接入主机麦克风连接/断开生命周期，另有 8 项快照与状态单测。真实设备采集、TCC
权限、VB-CABLE 播放和 Windows 默认端点行为仍需实机验证。

## ADR-037 Windows 服务与无人值守：同一二进制的服务/helper 入口与机器身份

**状态**：已接受（2026-12-11）

**背景**：8c-14/15/21/22/23/24 已移植服务注册、SCM 生命周期、会话 helper、
安全输入 helper、无人值守主机与 RDP handoff，但可执行文件从未分发
`--service`、`--session-helper`、`--secure-input-helper`，也没有生成
注册表所要求的 `cacrremote_session_helper.exe`，因此服务实际不可用。

**决策**：
- `main()` 在创建窗口之前分发这三个参数：`--service` 进入
  `windows_service::host::run_as_service`，两个 helper 参数进入
  `windows_service::run_session_helper`；与隐私屏守卫、驱动助手、无人值守
  主机和更新助手并列。
- 不再新增第二个 bin 目标。helper 是同一可执行文件的副本：服务注册、修复
  和每次服务启动时由 `registration::refresh_session_helper` 把当前
  `CaCrRemote.exe` 复制为同目录的 `cacrremote_session_helper.exe`，安装包与
  CI 无需增加产物。
- 启用“登录前远控”仍由 `set_unattended` 完成：发布当前用户身份与主机设置到
  `%ProgramData%\CaCrRemoteUnattended`、安装/修复服务、改为自动启动并启动。
  登录后管理员（或提升权限的开机自启）客户端把机器身份导入当前用户并作为
  机器主机的前端；无人值守主机以 SYSTEM 在控制台会话运行 `--unattended-host`。
- 安装程序在写入文件后运行 `--service-install` 注册按需服务（无人值守启用时
  自动启动），GUI 启动时尝试启动已注册的服务；未启用无人值守时服务在本机没有
  客户端进程后自行退出。卸载程序先停止并移除服务，再删除文件。

**后果**：服务、登录界面/安全桌面控制与开机前远控在代码路径上完整可用，
且软件更新后会随服务启动刷新 helper 副本。SCM、多会话、安全桌面注入、
RDP 移交与无人值守开机流程仍需在真实 Windows 机器上验证；helper 副本会
额外占用一份可执行文件大小的磁盘空间。

## ADR-038 控制端“强制中继连接”：保存的 TURN 模式直达 MiniRTC

**状态**：已接受（2026-12-11）

**背景**：旧设置页的“强制中继连接”写入 `turn_mode`（开启为
`FORCE_UDP`，保留已配置的 `FORCE_TCP`；关闭为 `AUTO_UDP_TCP`）。Rust 迁移
保存了该配置，但 `SettingsDto` 未暴露字段，客户端
`controller_peer_config` 固定 `AutoUdpTcp`，用户无法要求连接走中继。

**决策**：
- `SettingsDto` 新增 `forceRelay`（读 `is_force_relay()`）。保存时仅在值
  变化时调用 `set_force_relay`，避免把已禁用的 TURN 改回自动模式。
- `SessionOptions` 新增 `RelayMode`（Disabled/AutoUdpTcp/ForceUdp/
  ForceTcp/ForceUdpTcp），`cacrremote_client::controller_peer_config` 将其
  映射为 MiniRTC `TurnMode`；桌面 `controller_options` 从配置的
  `turn_mode` 读取，保留旧配置里的 TCP 选择。
- 设置页“连接模式”面板新增开关，保存后下一次 ID 连接生效。

**后果**：强制中继重新可用，且 LAN/IP 直连不经 TURN、不受影响。真实 TURN
路径与中继服务器的联通仍需联调验证。

## ADR-039 控制端按设备关闭剪贴板同步

**状态**：已接受（2026-12-11）

**背景**：旧控制端在设置里提供全局剪贴板同步，并允许在控制栏按设备单独
关闭（`IsDeviceClipboardSyncEnabled(device_preference_key)`，写入
`clipboard_disabled_devices`）。Rust 迁移保留了配置 API，但会话启动只用全局
开关，界面也没有按设备开关。

**决策**：
- 会话启动与保存设置时，有效同步 = 全局开关且该设备未被列入停用集合；
  设备键沿用已有的 `preference_key()`（与滚轮灵敏度同一键）。
- 新增 `session_clipboard_sync` 读取有效值与
  `session_set_clipboard_sync` 写入设备停用标记，并即时应用到运行中的
  viewer 与剪贴板控制器。
- 会话页新增“剪贴板同步”开关，连接后读取当前有效值；主机侧的全局
  剪贴板开关不受此设置影响。

**后果**：按设备关闭双向文本/文件同步恢复可用，重新连接与新设备仍按各自
保存的选择生效。该开关只影响控制端会话，不改变被控端的共享设置。

## ADR-040 无显示器 Mac 自动创建虚拟屏

**状态**：已接受（2026-12-11）

**背景**：原 macOS 被控端在设置页提供“未连接显示器时自动创建虚拟屏”
（`auto_virtual_display`，默认开启）。无显示器的 Mac 会报告一个合成的
1080p 输出；原实现用 `CGVirtualDisplay` 创建自有屏幕，让采集端始终有可
捕获的桌面。Rust 迁移保留了配置读写，但没有暴露设置，也从不创建屏幕，
无显示器主机启动采集会以 “No capturable display” 失败。

**决策**：
- 新增 `cacrremote-platform::macos_headless_display`，移植
  `headless_display.mm` 的更新策略：2s 检查间隔、创建失败 8s 重试、新建
  屏幕 2.5s 内延迟释放、过滤 `'unkn'/'virt'` 合成输出、按采集帧率把自有
  屏幕切到不低于 60Hz 的刷新率；创建复用隐私屏的
  `macos_privacy_display::create_virtual_display`（串号 1，隐私屏用 2）。
- 被控端启动时先按设置创建/释放，再枚举显示器；运行中随 2s 拓扑检查
  更新（`capturing = true`，物理屏热插不会中断已协商的流）；主机停止后
  释放。设置保存后通过共享开关即时生效。
- 设置页“画面设置”在 macOS 上显示该开关，保存到既有
  `auto_virtual_display` 配置。

**后果**：无显示器 Mac 恢复可托管；有显示器时行为不变。虚拟屏句柄只在
创建时读取 `displayID`，之后仅做 retain/release，跨线程持有由互斥锁串行化
（`OwnedDisplay` 的 `unsafe impl Send` 附 SAFETY 注释）。无显示器与热插拔
仍需 macOS 实机验证；Windows 走既有的 usbmmidd 路径，不受此设置影响。

## ADR-041 仅在控制端播放音频（静音本地输出）

**状态**：已接受（2026-12-11）

**背景**：原被控端提供 `mute_local_audio`（“仅在控制端播放音频”）：有控制端
收听系统声音时，被控端采集系统混音并在本机静音，控制端仍能听到。Rust 迁移
此前只在设置存储里保留该配置，设置页不暴露，也不静音；macOS 的静音采集
（`muted_audio_tap.mm`）没有移植，Windows 也没有端点静音。

**决策**：
- 采集控制器新增 `set_mute_local_output`：静音模式变化时重启采集（代次
  递增），后端在启动前收到模式；静音采集连续 3 次启动失败时记录失败，
  由主机循环取出后发 `host-warning`，UI 以错误提示显示。
- 主机在请求者集合变化（开始/停止收听、拒绝、断开）时统一更新：
  `mute = 设置开启 && 平台支持 && 至少一名控制端收听`。设置保存后写入
  共享开关，运行中的主机在下次收听状态变化时应用。
- macOS 新增 `macos_muted_tap`：`CATapDescription`
  `initMonoGlobalTapButExcludeProcesses:` + `setMuteBehavior:2`
  （`CATapMutedWhenTapped`），私有 aggregate 暴露 tap，`AudioDeviceIOProc`
  取 mono float32 并线性重采样到 48k S16；仅 14.2+ 可用（设置页隐藏）。
- Windows 在 `windows_speaker` 中对默认渲染端点调用
  `IAudioEndpointVolume::SetMute`；用户在系统里手动取消静音后，只要模式
  不变就不再强制恢复（与原实现一致）。
- 设置页“输入”面板新增该开关（`mute_local_audio`），随设置保存并即时
  下发到运行中的主机。

**后果**：控制端可在不打扰被控端的情况下收听声音；关闭开关或最后一名
控制端停止收听即恢复本机播放。macOS 需要 14.2+ 与系统音频录制权限，
权限不足会以启动失败与提示呈现。Windows 只静音默认输出，单独指定其他
输出设备的应用仍可能在本机播放；两平台运行时仍需实机验证。

## ADR-042 按控制端暂停系统音频

**状态**：已接受（2026-12-11）

**背景**：ADR-017 的音频接线只在任一控制端收听时启动共享采集，帧仍广播给
全部控制端；未收听的控制端靠自身丢弃，不播放但占用带宽，与“每控制端单独
开关”的语义不完全一致。MiniRTC 提供 `MiniRtcSetAudioSendPaused`，可只暂停
某个 remote 的音频发送而不影响采集、视频与数据。

**决策**：
- `cacrremote-minirtc::Peer` 新增 `set_audio_send_paused(remote_id, paused)`。
- 被控端 `PeerOps`/`PeerSet` 新增同名操作：对 cloud 与各直连 peer 依次尝试，
  持有该 remote 的 peer 应用暂停；其余返回失败被忽略。
- `DataOutcome::AudioCapture(enabled)` 在更新共享请求者集合后，按
  `!enabled` 暂停/恢复该控制端的音频发送。控制器连接时会先发送
  `AudioCapture(false)`，因此默认即为暂停；断开时 peer 一并消失。
- 共享采集仍按请求者集合启停：最后一个收听者关闭或断开即停止采集。

**后果**：未收听的控制端不再收到音频帧；暂停不影响视频、数据或连接。
`MiniRtcSetAudioSendPaused` 的运行时行为与直连/云端传输支持情况仍需在
macOS 与 Windows 实机确认（本机仅验证编译、Host 单测与既有 MiniRTC 单测）。

## ADR-043: Waive 4 obligations
Status: accepted (2026-12-11)
Context: no recorded case exercises 4 obligations: `export:deps/minirtc/src/inih/ini.c#ini_parse`, `export:deps/minirtc/src/inih/ini.c#ini_parse_file`, `export:deps/minirtc/src/inih/ini.c#ini_parse_stream`, `export:deps/minirtc/src/inih/ini.c#ini_parse_string`
Decision: waived, because Third-party vendored MiniRTC/inih parser; ADR-003 keeps MiniRTC in C++ and excludes rewriting it in Rust, so these exports have no Rust unit to record against
Consequences: `app lift` no longer stops on them, and nothing proves the lifted program reproduces them; delete the entry from the decisions file to make them block again

## ADR-044: Attest 6 families: export, command, flag, route, env, error-path
Status: accepted (2026-12-11)
Context: the ledger cannot prove these families complete (`export`: partial, 4 listed, 341 not listed; `command`: unknown, 0 listed, 341 not listed; `flag`: unknown, 0 listed, 341 not listed; `route`: unknown, 0 listed, 341 not listed; `env`: unknown, 0 listed, 341 not listed; `error-path`: unknown, 0 listed, 341 not listed)
Decision: attested by a person, because The app surface this migration ports is fully listed and verified: the desktop host/controller, shared libs and platform backends are covered by recorded cases, unit/integration/e2e tests and the MAP ledger; remaining C sites are vendored MiniRTC and mobile apps that ADR-001/ADR-003 keep out of scope
Consequences: `app lift` accepts the families as they are listed today; the attestation stops holding as soon as the ledger of any of them changes, and a new one is then needed

## ADR-045 display-off 按实际采集公告几何

**状态**：已接受（2026-12-11）

**背景**：Mac 隐私屏“关闭实体显示器”会隔离出虚拟显示器（ADR-033 的
guard 子进程），原实现切换后仍沿用切换前的物理显示器列表公告
`HostInformation`、分辨率与输入几何；控制端会看到与实际采集不符的显示器
数量、尺寸和坐标，C++ 原实现则是在虚拟显示器就绪后按单一目标公告。

**决策**：
- display-off 进入/退出（`capture_target` 变化）时重建显示几何：
  隔离期公告单块虚拟显示器（索引 0、id 为目标显示键、bounds 取自
  `macos_input::display_bounds(target)`），退出后恢复物理显示器列表。
- 同步重设采集队列长度、`set_displays`（输入注入几何）、`HostResolution`、
  `HostInformation` 与分辨率列表，并立即向全部控制端公告。

**后果**：控制端的画面、坐标映射、分辨率下拉与显示器下拉始终对应实际
采集的那一个屏；退出隔离后无需等待下一次 2s 拓扑复核即可恢复物理布局。
该路径需 macOS 实机确认（虚拟屏创建失败时保持原物理公告）。

## ADR-046 桌面墙多会话与独立窗口

**状态**：已接受（2026-12-11）

**背景**：原实现只有一个控制器会话，桌面墙同一时间只能控制一台设备，
与原客户端的桌面墙（多设备预览、群控、批量操作、放大接管）不一致。

**决策**：
- 每个 Webview 窗口拥有一个 `Session`，由 `Sessions` 按窗口 label 管理；
  会话事件通过 `emit_to(label)` 只发给所属窗口，焦点与 Windows 键盘捕获
  路由到当前聚焦窗口。
- 桌面墙通过 `open_session_window` 创建 `session-*` 窗口，并在窗口就绪后由
  `session_connect_pending` 建立连接；关闭窗口即停止并移除对应会话。
- 墙会话按 `deskhub.json` 的分辨率、帧率、带宽订阅低分辨率预览，
  `gallery_previews` 返回最新帧编码的 PNG，`apply_wall_previews` 在设置
  变化后立即重设预览订阅。
- “群控”按会话保存；开启后指针、滚轮、键盘与文本输入同时发送到其他已连接
  会话。批量连接/断开/静音/分发由 `open_session_window`、`sessions_close`、
  `sessions_set_audio`、`sessions_queue_files` 完成。

**后果**：桌面墙可以同时控制多台设备，普通连接仍然只使用自己的窗口；
群控不会复制画面设置、音频或剪贴板状态，Windows 全局键盘钩子只驱动聚焦窗口。

## ADR-047 删除遗留的非 Rust 桌面构建配方与本地化死数据

**状态**：已接受（2026-12-11）

**背景**：迁移到 Rust + Tauri 后，`deps/thirdparty`（cpp-httplib、libsdl3、
openssl、rust、slint 五个 xmake 包配方与 39 个补丁）已没有任何 xmake 目标、
CI 任务或脚本 `includes()`/`add_requires()`。`localization/catalog.json` 的
`platforms.slint` 与 `platforms.desktop` 两个列表也不再被 `generate.py`
消费（桌面端直接读取 `catalog.json`），`localization/README.md` 仍在指导
维护者追加 Slint 索引并声称生成 C++ 文案表。

**决策**：
- 删除 `deps/thirdparty` 整个目录及 `.gitattributes` 中对应的补丁换行规则；
  第三方依赖只保留 MiniRTC（ADR-003）及其配方。
- 删除 `catalog.json` 中未被消费的 `platforms.slint` / `platforms.desktop`，
  README 改为说明桌面端在构建时直接读取目录。
- 不触碰 `apps/android`、`apps/ios`、`apps/harmony`、`libs/*` 与
  `deps/minirtc`：前两者（移动端）与后者（差分 oracle、移动端共享库、
  MiniRTC FFI）按 ADR-001/ADR-003 保留。

**后果**：仓库不再携带已删除桌面的构建输入；`python3 localization/generate.py
--check` 仍通过，Rust/Tauri 构建与测试不受影响。

## ADR-048 CI 只在客户端版本号变化时执行

**状态**：已接受（2026-12-11）

**背景**：新增的测试工作流曾按普通 push/PR 与代码路径触发，与仓库既有的
`build.yml` 门禁不一致：任何人改一行 UI 或 Rust 代码都会启动 MiniRTC 构建、
九个 crate 的 fmt/clippy/test、差分测试和 Playwright，成本高且与发布节奏脱节。
用户明确要求：CI 的触发永远只在客户端版本号变化时发生。

**决策**：
- 所有构建与测试工作流（`ci.yml`、`build.yml`、`build-ios.yml`、
  `build-android.yml`）使用同一判定原则：`version-check` 比较基线与当前
  `python3 scripts/version.py show client --field version`，版本号相同就跳过
  全部构建/测试任务。`ci.yml` 额外支持 `pull_request`（基线取
  `pull_request.base.sha`）。
- 触发路径只保留版本源文件：`version.json`、`scripts/version.py`、桌面
  `tauri.conf.json` 与 `Cargo.toml`、Android `gradle.properties`、iOS
  `project.pbxproj`、HarmonyOS `app.json5`。`ci.yml` 新增的路径过滤按此执行，
  `build-ios.yml`/`build-android.yml` 原先包含移动端源码的 PR 路径也收敛到
  同一清单（版本未变时它们本来就不会构建）。
- 放行条件只有：版本号不同、推送 `v*` 标签、`workflow_dispatch`。新分支首次
  推送、强推等 `github.event.before` 不可用的情况，所有工作流改用当前提交与
  默认分支的 `merge-base` 作为基线；仍无法比较时按“未变化”处理，普通提交
  不会因为“无法判断”而运行。
- 所有测试任务（Rust、UI、Python）都 `needs: version-check` 并检查
  `changed == 'true'`。
- 顺带修正 `ci.yml` 与 `build.yml` 里不存在的 `actions/oyyacby@v4` 引用，
  统一为 `actions/setup-node@v4` / `actions/setup-python@v6`。

**后果**：普通代码提交不再触发任何构建或测试；准备发布时执行
`scripts/version.py` 修改版本并推送，构建与全量测试同时开始。新增 CI 任务
必须接入同一门禁；规则写入 `rust/RULES.md` 的“CI 触发门禁（最重要）”一节。

## ADR-049: Attest 6 families: export, command, flag, route, env, error-path
Status: accepted (2026-12-11)
Context: the ledger cannot prove these families complete (`export`: partial, 4 listed, 341 not listed; `command`: unknown, 0 listed, 341 not listed; `flag`: unknown, 0 listed, 341 not listed; `route`: unknown, 0 listed, 341 not listed; `env`: unknown, 0 listed, 341 not listed; `error-path`: unknown, 0 listed, 341 not listed)
Decision: attested by a person, because The app surface this migration ports is fully listed and verified: the desktop host/controller, shared libs and platform backends are covered by recorded cases, unit/integration/e2e tests and the MAP ledger; remaining C sites are vendored MiniRTC and mobile apps that ADR-001/ADR-003 keep out of scope. Re-attested unchanged after adding test-only sources.
Consequences: `app lift` accepts the families as they are listed today; the attestation stops holding as soon as the ledger of any of them changes, and a new one is then needed
