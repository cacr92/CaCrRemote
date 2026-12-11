import { useEffect, useState } from "react";
import type { PermissionStatus, SettingsDto } from "../lib/types";
import {
  formToSettings,
  isMacController,
  isValidSignalPort,
  settingsToForm,
  swapModifierText,
} from "../lib/settings";
import type { SettingsForm } from "../lib/settings";
import { SelfHostView } from "./SelfHostView";
import { useApp } from "../state/AppContext";

const EMPTY_SETTINGS: SettingsDto = {
  languageSetting: 10,
  directIpMode: false,
  enableIpDirect: false,
  ipDirectOnly: false,
  videoEncodeFormat: 0,
  directStartBitrateBps: 0,
  relayStartBitrateBps: 0,
  forceRelay: false,
  desktopRealtimeRateControl: false,
  proxyMode: 0,
  proxyUrl: "",
  proxyUsername: "",
  proxyCredential: "",
  signalServerHost: "",
  signalServerPort: 9099,
  selfHosted: false,
  autostart: false,
  daemon: false,
  privacyScreen: false,
  privacyLocalUnlock: false,
  privacyMode: 0,
  lockOnDisconnect: false,
  trustedDevicesOnly: false,
  saveRemotePreviews: false,
  autoVirtualDisplay: true,
  pauseVideoWhenMinimized: false,
  useRemoteCursor: false,
  clipboardSync: false,
  muteLocalAudio: false,
  muteLocalAudioAvailable: false,
  fileTransferSavePath: "",
  swapMacosCtrlCmd: false,
  swapMacosCtrlCmdAvailable: false,
  macosImmersiveFullscreen: true,
  macosImmersiveFullscreenAvailable: false,
};

const EMPTY_FORM = settingsToForm(EMPTY_SETTINGS);

export function SettingsView() {
  const {
    api,
    t,
    settings,
    saveSettings,
    saveStatus,
    view,
    languageSelection,
    showToast,
  } = useApp();
  const [form, setForm] = useState<SettingsForm>(EMPTY_FORM);
  const [unattended, setUnattended] = useState<{
    enabled: boolean;
    online: boolean;
    supported?: boolean;
  } | null>(null);
  const [unattendedBusy, setUnattendedBusy] = useState(false);
  const [permissions, setPermissions] = useState<PermissionStatus | null>(null);
  const windowsHost = navigator.userAgent.includes("Windows");
  const macHost = isMacController(navigator.userAgent);

  useEffect(() => {
    if (!macHost) return;
    let active = true;
    const load = () => {
      api
        .invoke<PermissionStatus>("macos_permission_status")
        .then((value) => {
          if (active) setPermissions(value);
        })
        .catch(() => undefined);
    };
    load();
    const timer = window.setInterval(load, 1000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [api, macHost]);

  useEffect(() => {
    if (settings) setForm(settingsToForm(settings));
  }, [settings]);

  useEffect(() => {
    if (!windowsHost) return;
    void api
      .invoke<{ enabled: boolean; online: boolean; supported?: boolean }>("unattended_status")
      .then(setUnattended)
      .catch(() => setUnattended(null));
  }, [api, windowsHost]);

  const toggleUnattended = async (enabled: boolean) => {
    setUnattendedBusy(true);
    try {
      await api.invoke<string>("set_unattended_startup", { enabled });
      const status = await api.invoke<{ enabled: boolean; online: boolean }>("unattended_status");
      setUnattended(status);
      showToast(t("已保存并生效。"));
    } catch (error) {
      showToast(String(error), true);
    } finally {
      setUnattendedBusy(false);
    }
  };

  const update = <K extends keyof SettingsForm,>(key: K, value: SettingsForm[K]) => {
    setForm((current) => ({ ...current, [key]: value }));
  };

  const macController = isMacController(navigator.userAgent);
  const swapText = swapModifierText(macController, t);
  const swapAvailable = Boolean(settings?.swapMacosCtrlCmdAvailable);
  const muteAvailable = Boolean(settings?.muteLocalAudioAvailable);

  const browse = async () => {
    try {
      const selected = await api.invoke<string | null>("plugin:dialog|open", {
        options: { directory: true, multiple: false, title: t("选择保存目录") },
      });
      if (typeof selected === "string" && selected) update("fileTransferSavePath", selected);
    } catch (error) {
      showToast(String(error), true);
    }
  };

  return (
    <section id="view-settings" className={"view" + (view === "settings" ? " is-active" : "")}>
      <form
        id="settings-form"
        className="settings-grid"
        autoComplete="off"
        onSubmit={(event) => {
          event.preventDefault();
          if (!settings) return;
          const next = {
            ...formToSettings(form, settings),
            languageSetting: languageSelection,
          };
          if (!isValidSignalPort(next.signalServerPort)) {
            showToast(t("请输入 1–65535 范围内的信令端口。"), true);
            return;
          }
          void saveSettings(next);
        }}
      >
        <article className="panel">
          <h2 data-i18n="连接模式">{t("连接模式")}</h2>
          <label className="row">
            <span data-i18n="ID 连接">{t("ID 连接")}</span>
            <input
              type="radio"
              name="connection-mode"
              value="id"
              checked={form.connectionMode === "id"}
              onChange={() => update("connectionMode", "id")}
            />
          </label>
          <label className="row">
            <span data-i18n="IP 连接">{t("IP 连接")}</span>
            <input
              type="radio"
              name="connection-mode"
              value="ip"
              checked={form.connectionMode === "ip"}
              onChange={() => update("connectionMode", "ip")}
            />
          </label>
          <label className="row">
            <span data-i18n="启用 IP 连接">{t("启用 IP 连接")}</span>
            <input
              type="checkbox"
              id="enable-ip"
              checked={form.enableIpDirect}
              onChange={(event) => update("enableIpDirect", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="仅 IP 直连模式下不能通过 ID 连接。">
              {t("仅 IP 直连模式下不能通过 ID 连接。")}
            </span>
            <input
              type="checkbox"
              id="ip-only"
              checked={form.ipDirectOnly}
              onChange={(event) => update("ipDirectOnly", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="强制中继连接">{t("强制中继连接")}</span>
            <input
              type="checkbox"
              id="force-relay"
              checked={form.forceRelay}
              onChange={(event) => update("forceRelay", event.target.checked)}
            />
          </label>
          <label className="field">
            <span data-i18n="服务器地址">{t("服务器地址")}</span>
            <input id="signal-host-input" type="text" readOnly value={form.signalServerHost} />
          </label>
          <label className="field">
            <span data-i18n="信令服务端口">{t("信令服务端口")}</span>
            <input
              id="signal-port-input"
              type="number"
              min={1}
              max={65535}
              value={form.signalServerPort}
              onChange={(event) => update("signalServerPort", event.target.value)}
            />
          </label>
          <SelfHostView
            checked={form.selfHosted}
            onChange={(checked) => update("selfHosted", checked)}
          />
        </article>

        <article className="panel">
          <h2 data-i18n="画面设置">{t("画面设置")}</h2>
          <label className="field">
            <span data-i18n="视频编码格式">{t("视频编码格式")}</span>
            <select
              id="video-format"
              value={String(form.videoEncodeFormat)}
              onChange={(event) => update("videoEncodeFormat", Number(event.target.value))}
            >
              <option value="0">H.264</option>
              <option value="1">H.265</option>
              <option value="2">AV1</option>
            </select>
          </label>
          <label className="row">
            <span data-i18n="低负载编码">{t("低负载编码")}</span>
            <input
              type="checkbox"
              id="desktop-rate-control"
              checked={form.desktopRealtimeRateControl}
              onChange={(event) => update("desktopRealtimeRateControl", event.target.checked)}
            />
          </label>
          <p
            className="muted"
            data-i18n="从下一次桌面连接起，优先使用编码器支持的低负载设置。已有连接沿用原设置。"
          >
            {t("从下一次桌面连接起，优先使用编码器支持的低负载设置。已有连接沿用原设置。")}
          </p>
          <label className="row" id="auto-virtual-display-row" hidden={!macController}>
            <span data-i18n="未连接显示器时自动创建虚拟屏">
              {t("未连接显示器时自动创建虚拟屏")}
            </span>
            <input
              type="checkbox"
              id="auto-virtual-display"
              checked={form.autoVirtualDisplay}
              onChange={(event) => update("autoVirtualDisplay", event.target.checked)}
            />
          </label>
          <label
            className="row"
            id="immersive-fullscreen-row"
            hidden={!settings?.macosImmersiveFullscreenAvailable}
          >
            <span data-i18n="沉浸式全屏">{t("沉浸式全屏")}</span>
            <input
              type="checkbox"
              id="immersive-fullscreen"
              checked={form.macosImmersiveFullscreen}
              onChange={(event) => update("macosImmersiveFullscreen", event.target.checked)}
            />
          </label>
          <p
            className="muted"
            id="immersive-fullscreen-hint"
            hidden={!settings?.macosImmersiveFullscreenAvailable}
          >
            {t("下次将远程会话切换到全屏时，Mac 的菜单栏和程序坞会保持隐藏，即使指针移到屏幕边缘。")}
          </p>
        </article>

        <article className="panel">
          <h2 data-i18n="网络代理">{t("网络代理")}</h2>
          <label className="field">
            <span data-i18n="网络代理">{t("网络代理")}</span>
            <select
              id="proxy-mode"
              value={String(form.proxyMode)}
              onChange={(event) => update("proxyMode", Number(event.target.value))}
            >
              <option value="0" data-i18n="不使用代理">
                {t("不使用代理")}
              </option>
              <option value="1" data-i18n="使用系统固定代理">
                {t("使用系统固定代理")}
              </option>
              <option value="2" data-i18n="手动设置">
                {t("手动设置")}
              </option>
              <option value="3" data-i18n="仅用于 ID（旧设置）">
                {t("仅用于 ID（旧设置）")}
              </option>
            </select>
          </label>
          <label className="field">
            <span data-i18n="代理地址">{t("代理地址")}</span>
            <input
              id="proxy-url"
              type="text"
              placeholder="proxy.example:8080"
              value={form.proxyUrl}
              onChange={(event) => update("proxyUrl", event.target.value)}
            />
          </label>
          <label className="field">
            <span data-i18n="代理用户名（可选）">{t("代理用户名（可选）")}</span>
            <input
              id="proxy-username"
              type="text"
              value={form.proxyUsername}
              onChange={(event) => update("proxyUsername", event.target.value)}
            />
          </label>
          <label className="field">
            <span data-i18n="代理密码">{t("代理密码")}</span>
            <input
              id="proxy-credential"
              type="password"
              value={form.proxyCredential}
              onChange={(event) => update("proxyCredential", event.target.value)}
            />
          </label>
        </article>

        <article className="panel">
          <h2 data-i18n="隐私">{t("隐私")}</h2>
          <label className="row">
            <span data-i18n="被连接时开启隐私屏">{t("被连接时开启隐私屏")}</span>
            <input
              type="checkbox"
              id="privacy-screen"
              checked={form.privacyScreen}
              onChange={(event) => update("privacyScreen", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="允许被控时解锁隐私屏">{t("允许被控时解锁隐私屏")}</span>
            <input
              type="checkbox"
              id="privacy-unlock"
              checked={form.privacyLocalUnlock}
              onChange={(event) => update("privacyLocalUnlock", event.target.checked)}
            />
          </label>
          <label className="field">
            <span data-i18n="隐私屏模式">{t("隐私屏模式")}</span>
            <select
              id="privacy-mode"
              value={String(form.privacyMode)}
              onChange={(event) => update("privacyMode", Number(event.target.value))}
            >
              <option value="0" data-i18n="隐私提示画面">
                {t("隐私提示画面")}
              </option>
              <option value="1" data-i18n="纯黑画面">
                {t("纯黑画面")}
              </option>
              <option value="2" data-i18n="关闭实体显示器">
                {t("关闭实体显示器")}
              </option>
            </select>
          </label>
          <label className="row">
            <span data-i18n="连接断开后锁屏">{t("连接断开后锁屏")}</span>
            <input
              type="checkbox"
              id="lock-on-disconnect"
              checked={form.lockOnDisconnect}
              onChange={(event) => update("lockOnDisconnect", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="仅允许可信设备控制">{t("仅允许可信设备控制")}</span>
            <input
              type="checkbox"
              id="trusted-only"
              checked={form.trustedDevicesOnly}
              onChange={(event) => update("trustedDevicesOnly", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="保存远程画面预览">{t("保存远程画面预览")}</span>
            <input
              type="checkbox"
              id="save-previews"
              checked={form.saveRemotePreviews}
              onChange={(event) => update("saveRemotePreviews", event.target.checked)}
            />
          </label>
        </article>

        {macHost && (
          <article className="panel" id="permission-panel">
            <h2 data-i18n="系统权限">{t("系统权限")}</h2>
            {(
              [
                ["accessibility", "辅助功能权限", permissions?.accessibility],
                ["screen", "屏幕录制权限", permissions?.screenRecording],
              ] as const
            ).map(([kind, label, granted]) => (
              <div className="row" key={kind}>
                <span data-i18n={label}>{t(label)}</span>
                {granted ? (
                  <span className="muted" data-i18n="已授权">
                    {t("已授权")}
                  </span>
                ) : (
                  <button
                    type="button"
                    className="ghost"
                    data-i18n="管理系统权限"
                    onClick={() =>
                      void api
                        .invoke("macos_request_permission", { kind })
                        .catch((error) => showToast(String(error), true))
                    }
                  >
                    {t("管理系统权限")}
                  </button>
                )}
              </div>
            ))}
            {permissions?.migrationRunning && (
              <p className="muted" data-i18n="正在迁移旧版权限…">
                {t("正在迁移旧版权限…")}
              </p>
            )}
            {permissions?.migrationFailed && (
              <>
                <p className="muted" data-i18n="权限迁移未完成。请重试，或在系统设置中移除旧 CaCrRemote 后重新添加。">
                  {t("权限迁移未完成。请重试，或在系统设置中移除旧 CaCrRemote 后重新添加。")}
                </p>
                <button
                  type="button"
                  className="ghost"
                  data-i18n="重试权限迁移"
                  onClick={() =>
                    void api
                      .invoke("macos_retry_permission_migration")
                      .then(() => showToast(t("已保存并生效。")))
                      .catch((error) => showToast(String(error), true))
                  }
                >
                  {t("重试权限迁移")}
                </button>
              </>
            )}
          </article>
        )}

        <article className="panel">
          <h2 data-i18n="输入">{t("输入")}</h2>
          <label className="row">
            <span data-i18n="使用远程光标">{t("使用远程光标")}</span>
            <input
              type="checkbox"
              id="remote-cursor"
              checked={form.useRemoteCursor}
              onChange={(event) => update("useRemoteCursor", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="剪贴板同步">{t("剪贴板同步")}</span>
            <input
              type="checkbox"
              id="clipboard-sync"
              checked={form.clipboardSync}
              onChange={(event) => update("clipboardSync", event.target.checked)}
            />
          </label>
          <label className="row" hidden={!muteAvailable}>
            <span data-i18n="仅在控制端播放音频">{t("仅在控制端播放音频")}</span>
            <input
              type="checkbox"
              id="mute-local-audio"
              checked={form.muteLocalAudio}
              onChange={(event) => update("muteLocalAudio", event.target.checked)}
            />
          </label>
          <label className="row">
            <span data-i18n="控制窗口最小化时暂停接收视频，降低本机解码资源占用。">
              {t("控制窗口最小化时暂停接收视频，降低本机解码资源占用。")}
            </span>
            <input
              type="checkbox"
              id="pause-minimized"
              checked={form.pauseVideoWhenMinimized}
              onChange={(event) => update("pauseVideoWhenMinimized", event.target.checked)}
            />
          </label>
          <label className="row" id="swap-modifier-row" hidden={!swapAvailable}>
            <span id="swap-modifier-label" data-i18n={swapText.label}>
              {swapText.label}
            </span>
            <input
              type="checkbox"
              id="swap-modifier"
              checked={form.swapMacosCtrlCmd}
              onChange={(event) => update("swapMacosCtrlCmd", event.target.checked)}
            />
          </label>
          <p className="muted" id="swap-modifier-hint" hidden={!swapAvailable}>
            {swapText.hint}
          </p>
        </article>

        <article className="panel">
          <h2 data-i18n="系统">{t("系统")}</h2>
          <label className="row">
            <span data-i18n="设置开机自启动">{t("设置开机自启动")}</span>
            <input
              type="checkbox"
              id="autostart"
              checked={form.autostart}
              onChange={(event) => update("autostart", event.target.checked)}
            />
          </label>
          {windowsHost && unattended && (
            <>
              <label className="row">
                <span data-i18n="登录前远控">{t("登录前远控")}</span>
                <input
                  type="checkbox"
                  id="unattended-startup"
                  checked={unattended.enabled}
                  disabled={unattendedBusy}
                  onChange={(event) => void toggleUnattended(event.target.checked)}
                />
              </label>
              <p className="muted" id="unattended-hint">
                {t(
                  "开机后无需登录即可连接；登录后继续使用同一 ID、密码和完整功能。建议为无人值守设备开启“连接断开后锁屏”。",
                )}
              </p>
            </>
          )}
          <label className="row">
            <span data-i18n="启用守护进程">{t("启用守护进程")}</span>
            <input
              type="checkbox"
              id="daemon"
              checked={form.daemon}
              onChange={(event) => update("daemon", event.target.checked)}
            />
          </label>
          <label className="field">
            <span data-i18n="文件接收保存路径">{t("文件接收保存路径")}</span>
            <div className="inline">
              <input
                id="file-save-path"
                type="text"
                readOnly
                placeholder={t("桌面")}
                data-i18n-placeholder="桌面"
                value={form.fileTransferSavePath}
              />
              <button
                id="file-save-path-browse"
                className="ghost"
                type="button"
                data-i18n="选择保存目录"
                onClick={() => void browse()}
              >
                {t("选择保存目录")}
              </button>
            </div>
          </label>
        </article>

        <div className="save-bar">
          <span id="save-status" className="muted">
            {saveStatus}
          </span>
          <button id="save" className="primary" type="submit" data-i18n="保存">
            {t("保存")}
          </button>
        </div>
      </form>
    </section>
  );
}
