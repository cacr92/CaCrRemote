# 差分测试（线协议与控制器）

`rust/crossdesk-wire`、`rust/crossdesk-controller` 与对应的 C++ 源码行为必须逐字节一致。
本目录把两个实现放在同一份输入上运行并比较输出：

- `cpp/main.cpp`：C++ oracle。逐行读取 JSON 命令，调用 `libs/wire` 与
  `libs/controller` 的真实实现，每行输出一个规范化 JSON 结果。它**不是**重写的参考实现，
  而是直接链接 C++ 源码。
- `src/main.rs`：Rust 孪生。调用 `crossdesk-wire` 与 `crossdesk-controller`，输出必须与
  oracle 完全相同。
- `corpus/wire.jsonl`：固定语料，覆盖全部 60 个 op 的正常值、边界值和非法值。
- `fuzz.py`：随机差分测试。随机生成命令（含把 oracle 的编码结果回灌给 `ra_decode`、
  随机删除可选字段），比较两个实现。

## 运行

```sh
rust/difftest/run.sh              # 编译 oracle + Rust 孪生，跑固定语料并逐字节比较
rust/difftest/fuzz.py --seed 1 --count 4000
```

要求：`clang++`（或 `CXX` 指定编译器）、`cargo`、OpenSSL（`mobile_device_trust.cpp`
用 `pkg-config --cflags --libs openssl` 查找头文件与库）、zlib（终端渲染器的 Kitty
压缩）。oracle 需要 nlohmann/json 3.11.3：
脚本优先使用 `/tmp/difftest_deps`，否则下载到 `.build/deps/`（`DIFFTEST_DEPS` 可覆盖）。

oracle 的编译命令与仓库一致：

```sh
clang++ -std=c++20 -O1 -ffp-contract=off \
  -I libs/wire/include -I libs/controller/include -I libs/terminal/include \
  -I apps/cli -I deps/submodules/minirtc/src/api -I <nlohmann> \
  rust/difftest/cpp/main.cpp libs/wire/src/remote_action.cpp \
  libs/wire/src/app_version.cpp libs/wire/src/file_transfer.cpp \
  libs/controller/src/mobile_game_layout.cpp \
  libs/controller/src/mobile_device_trust.cpp \
  libs/controller/src/controller_files.cpp apps/cli/automation_protocol.cpp \
  libs/terminal/src/terminal_metrics.cpp libs/terminal/src/terminal_status.cpp \
  libs/terminal/src/terminal_renderer.cpp libs/terminal/src/sixel_renderer.cpp \
  libs/terminal/src/input.cpp -lz -pthread \
  $(pkg-config --cflags --libs openssl) -o oracle
```

`file_browser.cpp` 使用 C++20；oracle 在 `cpp/main.cpp` 里直接 `#include` 该文件，以便测试
其文件内匿名命名空间的 `Page`/`ParseCursor`/`Text`/`Destination`/`WireDirectory`；
`controller_files.cpp` 链接同一份 `FileBrowser` 符号。`apps/cli/automation_protocol.cpp` 只依赖
`frame_image.h` 里的 `ImageRegion`（经 `controller_session.h` 间接引入）；oracle 直接链接该源码，
无需桩。

`-ffp-contract=off` 让 oracle 与 Rust 都按严格 IEEE 双精度计算。C++ 正式构建默认
允许 FMA 收缩，面积重采样在个别像素上可能相差 1 个 RGB 级，属量化噪声。

Kitty 的 zlib 字节流取决于压缩实现；`kitty` op 因此比较图片头、分块合法性、
解压后的 RGB 缓冲与尾部放置序列，而不比较压缩流本身。

`term_input` 的 oracle 用记录桩替换 `ControllerSession` 的四个输入方法
（`SetControl`/`Key`/`Text`/`Pointer`），不启动真实会话。`Feed("")` 的
80 ms 逃逸键超时依赖墙钟，语料与 fuzz 只喂非空字节，超时路径由 Rust 单测覆盖。

## 命令

每个输入行是 `{"op": "...", ...}`。输出行是 `{"error": "..."}`（异常）、
`{"out": ...}` 或 `{"ok": bool, ...}`，键按字母序（两个实现都使用有序 map）。

| op | 输入 | 输出 |
| --- | --- | --- |
| `ra_decode` | `json` | `ok`、`out`（成功时为重新编码的 JSON） |
| `ra_encode` | `spec` | `out` |
| `ra_make_host` | `host_name`、`displays`、`supports_privacy_screen`、`app_version`、`platform` | `out` |
| `ra_relative_mouse` | — | `out` |
| `ver_parse` | `json` | `ok`、`version`、`release_name`、`release_notes`、`release_date`、`patch` |
| `ver_valid` | `version` | `out` |
| `ver_newer` | `current`、`latest`、`date`、`patch` | `out` |
| `ver_available` | `current`、`latest{version,release_date,patch}` | `ok`、`out` |
| `ver_platform` | `current`、`manifest`、`platform` | `ok`、`out` |
| `ver_numeric` / `ver_date` | `version` | `out` |
| `ver_newer_date` | `a`、`b` | `out` |
| `file_encode_chunk` | `file_id`、`offset`、`total`、`data`(hex)、`name`、`first`、`last` | `out`(hex) |
| `file_decode_chunk` | `hex` | `ok`、`file_id`、`offset`、`total`、`chunk_size`、`name_len`、`flags`、`name`(hex)、`payload`(hex) |
| `file_cancel` | `file_id`、`total` | `out`(hex) |
| `file_ack_encode` | `magic`、`file_id`、`acked_offset`、`total_size`、`flags` | `out`(hex) |
| `file_ack_decode` | `hex` | `ok`、`magic`、`file_id`、`acked_offset`、`total_size`、`flags` |
| `preview_parse` | `json` | `ok`、`out` |
| `preview_to_json` | `sub` | `out` |
| `prefs_parse` | `text` | `ok`、`out` |
| `webclip_valid` | `hex`、`limit` | `out` |
| `webclip_send` | `text`(hex)、`id`、`message_limit` | `ok`、`frames`(hex) |
| `webclip_receive` | `frames`(hex)、`limit` | `out`(hex 数组) |
| `stream_resolve` | `reported`(可空)、`count`、`preferred`、`previous` | `out` |
| `stream_registered` | `id`、`count` | `out` |
| `cursor_events` | `events[{op:observe,now,state} / {op:note_input,now} / {op:resolve,now,platform}]` | `out`（光标形状数组） |
| `retry_events` | `events[{now,waiting}]` | `out`（bool 数组） |
| `layout_update` | `request`（JSON 文本） | `out`（`UpdateGameLayout` 的返回串，可能为空） |
| `relative_mouse_events` | `moves[[dx,dy]]` | `out`（每步鼠标动作 JSON 串） |
| `video_timing` | `captured_us`、`received_us`、`submitted_us` | `out`（毫秒或 -1） |
| `proto_privacy` | `flag`、`block_local_input` | `out` |
| `proto_sas` | — | `out` |
| `proto_relative_mouse` | `flag`、`dx`、`dy`、`wheel` | `out` |
| `proto_video_settings` | `quality`、`frame_rate`、`preference`、`request_id` | `out` |
| `proto_resolution` | `display_id`、`display_key`、`width`、`height`、`request_id` | `out` |
| `game_input_events` | `events[{control,x,y,binding,pointer?}]` | `out`（每个发送的动作 JSON 串） |
| `cursor_display_scale` | `width`、`height`、`rgba`(hex) | `out`（`DisplayScale` 的 float） |
| `device_trust` | `seed`、`device_id`、`name`、`challenges[]`、`checks[]`、`host`?、`secret`? | `ok`、`fingerprint`、`pairing`、`advertise`、`responses[]`、`challenges[]`、`secret_cleared`、`generated_ok` |
| `ft_session` | `files{}`(hex)、`steps[]{do,...}`、`list[]`、`remove_source`?、`receive_subdirectory`?、`max_incoming`? | `steps[]{do,ret,state?}`、`packets[]{stream,hex}`、`events[]`、`receives[]`、`state`、`files[]{path,content}` |
| `term_status` | `progress`、`compact_progress`、`error`、`view`、`network`、`fps`（hex）、`control`、`command_mode`、`columns` | `lines[]`（hex） |
| `term_metrics` | `events[]{do:begin/report,hex}`、`columns`、`rows` | `known`、`cell_aspect`、`pixel_width`、`pixel_height` |
| `term_render` | `width`、`height`、`seed`、`viewport{...}`、`points[]`、`previous_seed`?、`previous_viewport`?、`image`? | `layout{content,source,samples_x,samples_y}`、`cells`(hex)、`lines[]`(hex)、`difference`(hex)、`map[]`（float 位模式或 null）、`pixels{width,height,rgb}`（可选） |
| `term_sixel` | `width`、`height`、`seed`、`viewport{...}` | `out`（hex）或 `error` |
| `sixel_reply` | `hex`（终端回复） | `reply`（bool） |
| `kitty` | `width`、`height`、`seed`、`viewport{...}`、`alternate`? | `head`(hex)、`framing`(bool)、`rgb`(hex，解压后)、`tail`(hex) 或 `error` |
| `kitty_shared` | `name`(hex)、`width`、`height`、`alternate`?、`query`? | `out`(hex) 或 `error` |
| `kitty_present` | `viewport{...}`、`alternate`? | `out`(hex) |
| `kitty_ack` | `hex`（应答） | `parsed`、`image_id`、`ok` |
| `kitty_reply` | `hex`（应答） | `reply`（bool） |
| `term_input` | `steps[]`(hex)、`grid`?、`viewport{...}`、`width`、`height`、`seed`、`init{control,command_mode,native,zoom,center_x,center_y}`、`pointer_ok`?、`text_ok`? | `events[]`、`exit`、`control`、`native`、`command_mode`、`error`、`zoom`/`center_x`/`center_y`（位模式）、计数器、`kitty_ack` |
| `fb_directory` | `path`（`@fixture` 指向测试目录；`@roots` 列出根） | `out`（目录 JSON） |
| `fb_page` | `listing{path,parent,entries[]}`、`offset`、`snapshot` | `out`（分页 JSON）或 `error` |
| `fb_cursor` | `cursor` | `token`、`offset` 或 `error` |
| `fb_text` | `value{}`、`key` | `text` 或 `error` |
| `fb_wire` | `relative`、`windows` | `out` 或 `error` |
| `fb_destination` | `root`（`@dest`）、`relative`、`separator`（47/92/0） | `path`（相对 root）或 `error` |
| `cf_command` | `commands[]`（控制器请求序列） | `results[]{out}` / `{error}` |
| `auto_steps` | `action`、`geometry{width,height,source_width,source_height,region{x,y,width,height}}` | `steps[]{kind,delay,key,flag,wheel,x,y,down,text}` 或 `error` |
| `auto_sequence` | `action{type,actions[],interval_ms}`、`geometry` | `out`（步骤组数组）或 `error` |
| `auto_unlock` | `secret`、`macos` | `steps[]` 或 `error` |

`auto_steps` 的 `x`/`y` 是 f32 位模式（`memcpy` 到 `uint32_t`），`text` 是十六进制；两者都
避免浮点格式化差异。
浮点参数除 JSON 数字外还接受字符串 `"nan"`、`"inf"`、`"-inf"`、`"bits:<hex>"`，
与 C++ oracle 的读取方式一致。所有二进制输入输出都是小写十六进制。
`cursor_display_scale` 的 `rgba` 必须正好是 `width * height * 4` 字节，与 C++ 的
`CapturedCursorImage` 约定一致。`device_trust` 用 `seed` 重建身份：`fingerprint`、`pairing`
与 `responses`（Ed25519 签名是确定性的，RFC 8032）必须逐字节相同；`generated_ok` 只比较
`GeneratePrivateKey` 的输出形状（64 位小写十六进制），因为随机种子本身无法比较。
`ft_session` 在各自的临时根目录里执行同一脚本，输出只包含**相对路径**：staging 目录名、
子目录 token 与冲突时间戳都被归一化（`.crossdesk-staging` / `token` / `_stamp`），
`.partial` 暂存文件不参与列表比较（C++ 的 `ofstream` 尚未刷新，内容不可比）。
目录列表按路径排序。

## 语料约定

- 语料只使用协议定义域内的值。`ra_encode` 的 spec 与线上消息同构；`ra_decode` 的
  `json` 是线上 JSON 文本。
- 修改 `corpus/wire.jsonl` 必须同时说明原因；不允许为了通过而删除或放宽用例。
- `fuzz.py` 的生成器同样只产生定义域内的值；它发现差异时以非零退出。

## 已知差异（有意保留，仅限非法输入）

Rust 的 `String`/枚举无法表示 C++ 的某些未定义或非法状态。以下差异只在
**对端发送非法消息**时出现，正常协议流量完全一致：

1. **枚举越界**：`ra_encode` 的 `keyboard.flag=7`、`service_command.flag=9` 等，
   C++ 原样输出 7/9，Rust 归一化为 1（`KeyUp`/`LockWorkstation`）。
   线上定义域只有 0/1。
2. **负整数写入无符号字段**：`ra_decode` 的 `key_value:-1`、`scan_code:-1`、`seq:-1`、
   `revision:-1`，C++ 回绕为 2^64-1 / 2^32-1，Rust 整条拒绝（`ok:false`）。
3. **浮点数写入整数字段**：`scan_code:1.5`，C++ 截断为 1，Rust 拒绝。
4. **超出 i32 的 type**：`type:4294967296`，C++ 截断为 0（mouse），Rust 拒绝。
5. **C 缓冲区截断切断 UTF-8**：`interactive_stage` 超过 31 字节且第 31 字节落在多字节
   字符中间时，C++ 的 `strncpy` 产生非法 UTF-8，`dump()` 抛异常（整行变成
   `{"error":"[json.exception.type_error.316] ..."}`）；Rust 回退到字符边界并正常输出。
   `host_name`（63 字节）同理，但仅当截断点切断多字节字符时。
6. **`ControllerFiles::Command` 的畸形请求**：缺少字段或字段类型错误时，C++ 抛出
   nlohmann 的 `out_of_range`/`type_error`（消息含 `[json.exception...]` 前缀），Rust
   统一返回 `INVALID_ARGUMENT`；不存在的目录在 `download` 的 `canonical` 中也只保证
   “报错”，不保证平台错误文本。语料只覆盖两边的稳定错误码。
7. **游戏布局的畸形 `saved`**：C++ 只捕获 `json::exception`；Rust 的 `serde_json` 同样
   拒绝非法 JSON 与孤立代理项，两者都会回退到默认 WASD 布局，输出一致。损坏到无法
   解析的 `saved` 在两边都回退；类型错误的 `saved`（如数字）在两边都返回空串。

这些差异是 Rust 侧更严格/更安全的输入校验，不影响任何合法消息的字节输出；
固定语料与模糊测试都只覆盖定义域内的输入。
