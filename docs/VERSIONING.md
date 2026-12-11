# 版本与发布管理

[返回首页](../README_ZH.md) · [自行构建](BUILD.md)

## 查看已安装版本

桌面端打开 **菜单 → 关于**，移动端打开 **设置 → 关于**。反馈问题时同时提供控制端和被控端的版本。

下载页面的版本、应用显示的版本和仓库当前源码不一定相同。需要复现某个安装包时，优先使用关于页或开源信息中记录的源码标签、提交，而不是直接下载最新分支。

仅构建日期变化不会触发桌面升级提示，更新比较使用数字版本和补丁号。更新方式见 [更新指南](UPDATER.md)。

## 源码版本管理

在仓库根目录使用 `python3 scripts/version.py` 查看、修改和检查版本，需要 Python 3.9 或更新版本，无需安装第三方依赖。桌面、Android、iOS 和 HarmonyOS 共用客户端版本。脚本只修改源码配置，不会创建 Git 标签、提交代码、构建或发布安装包。

## 查看和检查

```sh
python3 scripts/version.py show
python3 scripts/version.py show client
python3 scripts/version.py show --json
python3 scripts/version.py show desktop --field version
python3 scripts/version.py check
```

`check` 校验版本格式、移动端构建号、重复字段和分组版本一致性。发现不一致时返回非零退出码并指出组件；用 `set client <版本>` 统一客户端。单独检查任一客户端都会检查全部客户端。

`Check component versions` GitHub Action 在 push、PR 和手动运行时执行全部检查。各构建工作流也会检查对应分组，不一致时停止。

构建与测试工作流（`Build and Release`、`Tests`、`Build iOS`、`Build Android`）只在客户端版本号实际变化、推送 `v*` 标签或手动运行时执行构建与测试；普通代码提交不会启动它们。版本校验（`Check component versions`）仍会在版本源文件被修改时运行。需要在不改版本的情况下验证，手动触发对应工作流（`workflow_dispatch`）。

## 可管理的组件

| 组件参数 | 版本来源及同步范围 |
| --- | --- |
| `client` | 统一管理所有客户端版本，分别保留 Android、iOS、HarmonyOS 的构建号；`mobile` 是同一分组的别名，也会同步桌面版本 |
| `desktop` | 修改版本时同步全部客户端；版本写入 `apps/desktop-tauri/src-tauri/tauri.conf.json` 与 `apps/desktop-tauri/src-tauri/Cargo.toml` |
| `android` | 修改版本时同步全部客户端；`--build` 和 `bump android build` 只指定 Gradle 的 `cacrremoteVersionCode` |
| `ios` | 修改版本时同步全部客户端；`--build` 和 `bump ios build` 只指定 `CURRENT_PROJECT_VERSION`，同步 Debug 和 Release |
| `harmony` | 修改版本时同步全部客户端；`--build` 和 `bump harmony build` 只指定 `AppScope/app.json5` 的 `versionCode` |

HarmonyOS 的模块描述、SDK `modelVersion` 和本地类型库版本不属于应用发布版本，保持各自的用途。

## 设置版本

以下均为命令示例，替换为准备发布的版本：

```sh
python3 scripts/version.py set client 1.7.7 --android-build 5 --ios-build 7 --harmony-build 10002
```

所有修改命令都支持 `--dry-run`，先显示将要修改的文件差异：

```sh
python3 scripts/version.py set client 1.7.7 --dry-run
```

版本参数填写 `X.Y.Z`，不包含标签前缀 `v`、日期或构建元数据。客户端共用版本各段限制在 `0–65535`，以适配 Windows 版本资源。

`set client` 可分别传入 `--android-build`、`--ios-build`、`--harmony-build`，不接受含义不明确的 `--build`。`set android 1.7.7 --build 5` 同样会将全部客户端发布版本设为 `1.7.7`，但 `--build 5` 只指定 Android 构建号，其余移动端按各自的构建号递增。`set ios`、`set harmony` 对称处理；`set desktop` 同样同步全部客户端，但不接受 `--build`。

各端发布版本变化而未显式指定构建号时，该端构建号自动加一；相同版本且未指定构建号时不改动文件。例如从所有客户端 `1.7.6`、Android / iOS / HarmonyOS 构建号分别为 `4` / `6` / `10001` 执行 `set client 1.7.7`，结果为所有客户端 `1.7.7`、构建号 `5` / `7` / `10002`。修复版本差异时，仅版本实际变化的端自动增加构建号。显式构建号不得降低，修改应用版本时构建号必须增加。脚本统一使用正整数构建号：Android 最大 `2100000000`，iOS 最大 `9999`，HarmonyOS 最大 `2147483647`。

修改前会先验证全部目标字段，验证失败不写文件；写入保留文件格式和权限，并使用逐文件原子替换。发生写入错误时会尝试还原已经写入的文件，修改后仍应检查 `git diff`。

## 递增版本

```sh
python3 scripts/version.py bump client patch
python3 scripts/version.py bump client major --dry-run
python3 scripts/version.py bump android build
```

`major`、`minor`、`patch` 递增对应数字，并清零较低位；例如 `1.2.3` 递增 `minor` 得到 `1.3.0`。`bump client patch` 和对任一客户端执行 `bump ... patch` 都会同步提升全部客户端发布版本，并分别增加移动端构建号。分组内原本不一致时，先使用 `set` 明确统一到哪个版本。

`bump android build`、`bump ios build`、`bump harmony build` 只增加指定端的构建号，其余端保持不变；不提供 `bump client build` 或 `bump mobile build`。

## 与构建和发布配合

每次发布桌面版本或补丁时，在 `packaging/release-notes.json` 中填写该版本面向用户的变更，每条一项，提供 `zh-CN` 和 `en-US` 两个数组。发布流程从该文件生成 GitHub Release 和更新清单中的中英文摘要；客户端的「更新内容」弹窗展示同一段摘要。

桌面版本同时控制 Tauri/Cargo 源码版本，以及 GitHub Actions 分支构建未填写 `desktop_version` 时的默认版本。发布构建通过 `CACRREMOTE_VERSION` 环境变量把完整版本传给 Cargo，Actions 的 `desktop_version` 和发布标签继续按原流程覆盖默认值。正式发布时应使标签的基础版本与客户端源码版本一致。日期和热修订后缀仍由发布流程处理，本脚本不修改既有标签格式。各端可分开构建和发布，但共用同一个源码发布版本。

修改并检查后，审阅、提交和推送源码，再按实际版本创建对应标签：移动端沿用 `android-v<版本>-YYYYMMDD`、`ios-v<版本>-YYYYMMDD`。已发布版本不能用不同内容覆盖；版本修改脚本不会替你判断某个版本是否已在注册表中使用。

相关说明：[桌面构建](BUILD.md)。
