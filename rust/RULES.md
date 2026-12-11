# 迁移规则

本文件记录每个单元都必须遵守的规则。用户每次纠正行为后立即追加，后续单元与后续代理必须遵守。

## CI 触发门禁（最重要）

**仓库的所有构建与测试任务都只在客户端版本号实际变化时执行（版本事件）。** 普通代码提交不会启动任何构建或测试，这是用户的硬性要求，不是优化建议。

- 每个构建/测试工作流都有 `version-check` 任务：比较基线与当前 `python3 scripts/version.py show client --field version`，结果相同就跳过全部构建/测试任务。允许直接放行的只有两类：推送 `v*` 标签（发布事件）和 `workflow_dispatch`（人工显式触发）。新分支首次推送、强推等拿不到 `github.event.before` 的情况，改用当前提交与默认分支的 `merge-base` 作为基线；仍无法比较时按“未变化”处理，绝不因“无法判断”而运行普通提交。
- 所有工作流的 `push`/`pull_request` 触发路径只允许这七个版本相关文件：`version.json`（更新清单）、`scripts/version.py`（版本工具）、`apps/desktop-tauri/src-tauri/tauri.conf.json`、`apps/desktop-tauri/src-tauri/Cargo.toml`、`apps/android/gradle.properties`、`apps/ios/CaCrRemoteMobile.xcodeproj/project.pbxproj`、`apps/harmony/AppScope/app.json5`。不得加入 `rust/**`、`libs/**`、`apps/desktop-tauri/ui/**` 等代码路径。
- 新增测试、构建或发布任务时，必须 `needs: version-check` 并带 `if: needs.version-check.outputs.changed == 'true'`；不得为了“让 PR 有测试”而绕过版本门禁。
- 需要在不改版本的情况下验证时，手动触发对应工作流（`workflow_dispatch`）；修改本约定必须先写 `rust/DECISIONS.md` 并说明理由。

## 流程

1. 所有迁移工作在隔离工作树 `../CaCrRemote-rust`（分支 `rust-migration`）内推进；全部单元通过测试后才合并到 `main` 并推送。
2. 线协议单元的唯一 gate 是差分测试：C++ oracle 与 Rust 孪生逐字节一致（`rust/difftest/run.sh`）。
3. 出现差异时修 Rust 实现，绝不修改语料、oracle 或放宽比较。
4. 单元完成必须同时满足：`cargo test` 全绿、`cargo clippy -- -D warnings`、`cargo fmt --check`、差分测试全绿。
5. 提交信息沿用仓库风格：`[feat] ...` / `[fix] ...`，必要时附 `refs #NNN`。

## 线协议

6. JSON 编码/解码以 C++ `libs/wire` 为契约；浮点输出必须经 `nlohmann_float`（Grisu2），不得直接用 serde_json 的浮点格式。
7. 固定 C 缓冲区字段按字节截断（host_name 63、interactive_stage 31、reason 255、encoder/hevc_timeout_stream 127），遇到 NUL 停止，截断点回退到 UTF-8 字符边界。
8. 解码时枚举值超出定义域一律归一化（cursor render_mode/hidden_reason 回退 0，service command 非 0 视为 Lock 等）；负整数或浮点数写入整数字段视为非法消息，整条拒绝。
9. 文件传输文件名按原始字节处理（`&[u8]`），不要求 UTF-8。
10. 有意保留的差异只允许出现在非法输入上，且必须记录在 `rust/difftest/README.md` 的“已知差异”一节。

## 代码

11. 禁止 `unsafe`；确需时最小化、隔离并写 `// SAFETY:` 说明。
12. 可失败路径返回 `Option`/`Result`，不用 `unwrap`/`expect`/`panic!`（测试代码除外）。
13. 不新增依赖，除非标准库无法完成；新增依赖需在 `rust/DECISIONS.md` 记录理由。
14. 测试是交付的一部分：新逻辑必须有单元测试；协议代码必须有差分语料覆盖。

## 技术栈技能（Rust / Tauri）

迁移与后续维护必须参考以下技能；仓库规则优先于技能的通用建议，冲突处记录到 `rust/DECISIONS.md`。

| 技能 | 用途 | 何时使用 |
| --- | --- | --- |
| `rust-anything` | 逐单元 bridge / record / diff / gate | 每个迁移单元 |
| `rust-best-practices` | 借用、错误处理、迭代器、clippy、测试 | 编写或审查 Rust |
| `rust-systems` | 分层 crate、错误分层、并发、CLI、CI | 设计 crate 边界与服务 |
| `tauri` | 能力、CSP、IPC 校验、更新签名、性能 | 改动 `apps/desktop-tauri` |
| `typescript-best-practices` | 仅限 Tauri UI 的 JS | 改动 `apps/desktop-tauri/ui` |

15. Rust 代码遵循借用优先：参数用 `&str`/`&[T]`，避免循环内 `clone`；`Cow` 用于可能借用也可能分配的场景；小 `Copy` 类型按值传递。
16. 错误分层：库 crate 用 `thiserror` 定义可匹配的错误；二进制/顶层用 `anyhow` 加 `.context`；不用 `Box<dyn Error>` 作为库 API；`?` 优先于手写 `match` 链；lint 抑制用 `#[expect(..., reason = "...")]`，不用 `#[allow]`。
17. 新增逻辑必须带测试；测试名描述行为而非实现；断言错误时优先 `matches!(..., MyError::Variant(_))`；不为了变绿删除或弱化测试与语料。
18. crate 依赖只能向内：`wire` ← `controller` ← `core`，`core` 可依赖 `platform`/`controller`/`wire`；叶子类型 crate 不依赖其他工作区 crate；新增能力缺失时必须显式报错，不得静默降级。
19. 异步与并发：不阻塞运行时（CPU/阻塞 IO 走 `spawn_blocking`）；`tokio::sync::Mutex` 仅用于跨 `.await` 持锁；通道默认有界；长任务检查取消信号。
20. 日志统一走仓库现有日志设施，新代码不用 `println!`/`log::` 直接输出。
21. Tauri 改动遵守最小权限：capability 按窗口与目录收敛，禁止 `fs:default`/整个主目录；CSP 保持限制性并开启 `freezePrototype`；前端 `envPrefix` 不含 `TAURI_`。
22. 所有 Tauri IPC 命令校验输入（长度、范围、路径规范化后必须位于允许目录内）；敏感命令校验窗口来源；重活使用 async 命令，禁止阻塞主线程。
23. Tauri 共享状态用 `State<Arc<T>>` 或等价结构，避免每次命令克隆大对象；窗口销毁时清理关联资源，复用已有窗口而不是重复创建。
24. 更新器必须验证签名、大小、哈希与精确下载地址；签名覆盖版本、平台、包名、URL；禁止同版本安装与降级。
25. 交付前运行并报告：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、全部测试；Tauri 相关改动另跑 `cargo audit`。无法运行的平台测试必须如实说明原因。
26. 每个迁移单元结束后，把新踩到的坑与用户纠正追加为一条规则；技能内容随迁移进展补充，保持本文件与代码同步。
27. Tauri 前端使用 React + TypeScript + Vite；组件按视图拆分，IPC 载荷必须有类型定义，禁止 `any` 扩散；纯逻辑与格式化函数放 `src/lib/` 并配 Vitest 单测。
28. 前端测试分三层：Vitest 单元/组件测试（jsdom + Testing Library）、Playwright 端到端与截图回归、Tauri 编译期检查；新增交互必须至少覆盖其中一层。
29. 前端不得绕过 i18n 目录（`localization/catalog.json`）新增硬编码文案；不得用 `innerHTML` 渲染远端内容，链接由 React 节点构造。
30. 支持平台只有 macOS、Windows、Android、HarmonyOS。不得新增 Linux 实现、构建分支、CI 任务、安装包或文档；遇到 Linux 专属代码直接删除，不迁移。协议解码所需的 `HostPlatform::Linux` 等枚举值保留。
31. 所有端与代码必须在本仓库内完成：不得新增子模块、跨仓库源码依赖或构建期 clone 其他项目仓库；新增第三方库走包管理器并在 `DECISIONS.md` 记录。第三方许可证与来源声明中的上游 URL 不算依赖，保留。
32. 已移除的能力（MCP、CLI、终端渲染）不得重新引入；差分语料只随功能删除而删除，禁止为通过测试修改保留语料的期望值。

## 交付完整性

16. 功能对等以原客户端的桌面墙为准：实时预览、群控、批量操作、放大接管和独立会话窗口必须实现并有测试覆盖，不能用“后续支持”或占位说明交付；仅实机才能验证的路径要在 `rust/DECISIONS.md` 记录验证条件与已完成的替代验证。
