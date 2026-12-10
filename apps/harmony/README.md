# CaCrRemote HarmonyOS

[使用指南](../../docs/USER_GUIDE.md#harmonyos) · [构建与安装](#构建) · [移动端功能](MOBILE_PARITY.md)

鸿蒙手机和平板使用独立 ArkUI 控制端，角色固定为 **仅控制**。鸿蒙 PC 的桌面被控端随旧 C++/Slint 桌面一起移除，当前版本不再提供。

| 设备 | 实现 | 要求与说明 |
| --- | --- | --- |
| 手机 / 平板 | ArkUI 移动控制端 | 兼容 API 20、目标 API 26、arm64；[功能对照与验收](MOBILE_PARITY.md) |

仍为开发版。已完成的模拟器验证及未完成的真机验收见 [移动端功能](MOBILE_PARITY.md)。

手机全屏会话默认开启“自动旋转屏幕”，随手机方向旋转；关闭后保持横屏。可在会话控制栏即时切换，也可在“设置 → 会话设置 → 屏幕方向”修改。开启设备专属设置后，选择随被控设备保存，否则使用全局默认值。平板和多窗口沿用系统方向。

## 移动端游戏模式

连接主机后，在会话悬浮菜单中打开「游戏模式」。左侧摇杆默认对应 WASD，支持斜向移动。动作键可绑定键盘或鼠标键，默认是鼠标左键、右键、空格和 R。接入支持相对鼠标输入的 Windows 或 macOS 主机时，滑动空白区域可以持续转向，按住 LMB 或 RMB 拖动可以边开火或瞄准边转向。连接较旧的主机时也可使用摇杆和动作键，鼠标按钮在客户端当前指针位置点击。

被控端支持触摸输入时，游戏模式下轻点控件外的画面即可选中地图传送点，也可以按住摇杆同时点选。滑动空白区域仍可转向。需要拖动地图或双指缩放时，可同时开启「原生触控」，让游戏直接处理控件外的手势。此时可按住 LMB 或 RMB 拖动转向。

在悬浮菜单中点「退出游戏模式」旁的「编辑游戏按键」，即可在当前画面调整布局。轻点按键或摇杆即可选中。黄色描边和百分比标出当前控件。单指拖动可移动位置，双指捏合或张开可在 50% 至 300% 之间缩放，抬起一指即保存。再点一次选中的控件，可以改键、指定大小或删除动作键。点「+」添加动作键，点「✓」完成编辑并返回游戏。在「布局方案」菜单中可以复制、命名和切换方案，每套最多 12 个动作键，本机可保存 12 套布局。

## 移动端快捷键

已连接时，系统返回会收起打开的面板或悬浮键盘，远控保持连接。要结束会话，请在悬浮菜单中选择「断开连接」并确认。系统接管实体 Esc 时，可用悬浮键盘发送 Esc。

手机和平板在现有悬浮键盘上提供常用快捷键栏和“更多”入口；更多面板替换按键区域，包含“常用 / 按键 / 系统 / 我的”。预设根据远端 Windows、macOS 适配。当前输入入口仍是 ArkUI 悬浮键盘，未改为系统输入法。

悬浮电脑键盘可以直接发送 F1–F12。连接 Windows 时，点 Win 可打开或收起远端开始菜单，点 Win+ 后再点另一个键可发送组合键。

管理页独立处理本地输入，支持 16 个自定义组合、每个远端平台 8 个固定项，以及排序、编辑和删除。配置保存在本机，组合键使用同一条原生队列任务发送，按反序释放修饰键，并校验连接代次。

## 移动端可信设备鉴权

手机和平板的“设置 → 本机配对信息”支持查看指纹和复制配对信息。在被控电脑的“管理可信设备 → 添加可信设备”中粘贴并核对指纹后，可以连接开启“仅允许可信设备控制”的电脑；连接密码仍需验证。

移动模式使用共享 Ed25519 挑战响应协议，私钥通过 AssetStore 持久保存并禁止同步，不放入缓存、日志或配对信息。重启、清理缓存、更换服务器和本机登录 ID 不改变公钥；已初始化的密钥损坏、不可用或丢失时报告错误，不自动换钥。清除应用数据或重新安装后需要重新配对。

## 构建

依赖仓库沿用 Windows/macOS 的 Xmake 策略：使用默认仓库或调用环境指定的 `XMAKE_GLOBALDIR` / `XMAKE_MAIN_REPO`，不固定或校验仓库提交。SDK、编译产物和依赖安装缓存按平台隔离。

在仓库根目录执行，当前构建脚本面向 macOS：

```bash
# 构建控制端原生库、ArkTS 工程并打包 HAP
python3 apps/harmony/scripts/build.py --mobile

# 仅构建原生库
python3 apps/harmony/scripts/build.py --mobile --native-only

# 使用已有原生库重新打包
python3 apps/harmony/scripts/build.py --mobile --hap-only
```

`--release` 选择 release HAP；原生依赖默认使用 release。

需要 DevEco Studio（SDK、Native SDK、Node、ohpm、hvigor、Java）、Xmake 3.1.1+、Python 3.10+ 和仓库内完整的 MiniRTC 源码。如果系统 Python 版本过旧，可使用 `/opt/homebrew/bin/python3`。

| 环境变量 | 用途 / 默认值 |
| --- | --- |
| `DEVECO_STUDIO_HOME` | `/Applications/DevEco-Studio.app/Contents` |
| `DEVECO_SDK_HOME` | `$DEVECO_STUDIO_HOME/sdk`，包含 `default/openharmony/native` |
| `XMAKE_BIN` | PATH 中的 `xmake`；本机也可指定 `$HOME/.local/bin/xmake` |

脚本使用独立的 Xmake 配置与包缓存，不切换仓库根目录的桌面配置。

## 工程与产物

生成的 DevEco 工程位于 `apps/harmony/.native/mobile-project`，HAP 位于 `entry/build/default/outputs/default/entry-default-unsigned.hap`。包名为 `com.cacr92.cacrremote`，名称为 **CaCrRemote**。

使用 DevEco 打开生成工程进行调试和签名。请修改本目录源码后重新执行脚本；生成工程不是源码入口。打包后检查实际 HAP 的设备类型、权限、ArkTS、ARM64 库、SONAME 和依赖。

签名材料与本机配置放在仓库外或已忽略的 `.native` 中。MiniRTC 源码位于 `deps/minirtc`，交付时需要保留其中的鸿蒙适配改动。

## 代码与验证

- `entry/src/main/`：ArkUI 页面与移动 N-API 桥接。
- `native/mobile_session.*`、`media.*`：移动控制会话、OHCodec Surface 直出及 NV12 GLES 显示回退。
- `native/audio.*`：OHAudio 播放服务；悬浮菜单可共享本机麦克风，切入后台、仅观看或断开时停止。
- `libs/wire`：仓库公共协议。
- `libs/controller/include/file_transfer_core.h`：与其他移动端共用的文件传输核心；`mobile_file_transfer_session.h` 仅保留移动端文件生命周期适配。

文件传输使用同一份分块、确认窗口、乱序重组、超时和取消逻辑，保持现有 wire 格式。移动端使用文件选择器生成的临时副本，并在完成或失败后清理副本，接收文件保存在独立子目录。

```bash
python3 apps/harmony/tests/run.py --mobile
python3 apps/harmony/tests/verify_hap.py --mobile \
  apps/harmony/.native/mobile-project/entry/build/default/outputs/default/entry-default-unsigned.hap
```

主机侧测试使用 SDK 声明与模拟系统接口；真机触摸、多指、外接键鼠、音频路由、硬件编解码及后台/长期会话仍需设备验收，详见 [移动端功能](MOBILE_PARITY.md)。
