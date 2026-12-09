# 迁移规则

本文件记录每个单元都必须遵守的规则。用户每次纠正行为后立即追加，后续单元与后续代理必须遵守。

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
