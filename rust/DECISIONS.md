# 迁移决策记录（ADR）

本文件记录 CrossDesk 迁移到 Rust + Tauri 的关键决策。每条决策一旦确定，后续单元必须遵守；
如需推翻，先在此追加新的 ADR 说明原因，不得静默改变。

---

## ADR-001 迁移范围：桌面 + CLI + MCP + 共享库

**状态**：已接受（2026-12-09）

**背景**：仓库包含 6 个应用（desktop、cli、mcp、android、ios、harmony）和 3 个共享库
（wire、controller、terminal），另有 MiniRTC 子模块（约 7.5 万行 C++ WebRTC）。

**决策**：本次迁移覆盖
- `libs/wire`（协议契约）→ Rust crate
- `libs/controller`（控制端逻辑）→ Rust crate
- `libs/terminal`（终端模拟）→ Rust crate
- `apps/desktop` 的业务层（runtime/features/application）→ Rust + Tauri
- `apps/cli`（C++）→ Rust CLI
- `apps/mcp`（TypeScript）→ Rust MCP server

**不在本次范围**：`apps/android`、`apps/ios`、`apps/harmony` 的移动端原生应用。
原因：Tauri 2 无法覆盖 HarmonyOS；Android/iOS 属于独立的移动端重写，与桌面端
UI 栈不同，混在一起无法逐单元验证。

**后果**：移动端继续使用现有 C++ 库（`libs/wire`、`libs/controller` 的 C++ 版本保留），
直到单独安排迁移。Rust crate 的线格式必须与 C++ 版本逐字节兼容，这样移动端与
新的 Rust 桌面端可以互连。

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
新增一个 `crossdesk-minirtc-sys` 绑定层，用 `bindgen` 或手写 `extern "C"` 声明，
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
