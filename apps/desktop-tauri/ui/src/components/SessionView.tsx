import { useEffect, useRef, useState } from "react";
import type { KeyboardEvent, PointerEvent as ReactPointerEvent } from "react";
import {
  formatBitrate,
  formatRtt,
  mouseFlag,
  pointerPosition,
  sessionStatusKey,
  wheelPixels,
} from "../lib/format";
import { keyboardMode, scanCodeFor, sendsText, typedText } from "../lib/keyboard";
import type { KeyboardMode } from "../lib/keyboard";
import { useApp } from "../state/AppContext";

export function SessionView() {
  const {
    api,
    t,
    settings,
    saveSettings,
    remoteId,
    setRemoteId,
    idPassword,
    setIdPassword,
    idRemember,
    setIdRemember,
    session,
    connectBusy,
    controlEnabled,
    audioEnabled,
    groupControl,
    setGroupControl,
    connectionMode,
    setConnectionMode,
    lanAddress,
    setLanAddress,
    lanPort,
    setLanPort,
    lanPassword,
    setLanPassword,
    lanRemember,
    setLanRemember,
    connectLan,
    wheelSensitivity,
    fileProgress,
    canvasRef,
    connectSession,
    stopSession,
    setControl,
    setAudio,
    setMicrophone,
    saveWheelSensitivity,
    selectDisplay,
    changeResolution,
    changeVideoSettings,
    togglePrivacy,
    dismissPrivacyUnlock,
    openFileBrowser,
  } = useApp();

  const [wheelSlider, setWheelSlider] = useState(wheelSensitivity);
  const [clipboardSync, setClipboardSync] = useState(false);
  const [displayValue, setDisplayValue] = useState("0");
  const [resolutionValue, setResolutionValue] = useState("-1");
  const [qualityValue, setQualityValue] = useState("0");
  const [frameRateValue, setFrameRateValue] = useState("30");
  const [preferenceValue, setPreferenceValue] = useState("0");
  const wheelSensitivityRef = useRef(wheelSensitivity);
  const screenRef = useRef<HTMLCanvasElement | null>(null);
  const keyboardRef = useRef<HTMLTextAreaElement | null>(null);
  const keyboardModeRef = useRef<KeyboardMode>("physical");
  // Keys whose key-down travelled as text, so their key-up must stay silent.
  const textKeysRef = useRef(new Set<number>());

  const connected = session?.signal === "connected";
  const ipEnabled = Boolean(settings?.enableIpDirect);
  const lanMode = ipEnabled && connectionMode === "lan";
  const displays = Array.isArray(session?.displays) ? session.displays : [];
  const resolution = session?.displayResolution;
  const modes = Array.isArray(resolution?.modes) ? resolution.modes : [];
  const video = session?.videoSettings;
  const privacy = session?.privacy;
  const microphone = session?.microphone;
  const microphoneVisible = Boolean(connected && microphone?.supported);
  const microphoneActive = Boolean(microphone?.active);
  const microphonePending = Boolean(microphone?.pending);
  const microphoneTooltip = microphone?.error
    ? microphone.error === "local_error"
      ? "无法使用本机麦克风。请检查默认输入设备和麦克风权限。"
      : "麦克风连接失败，点击重试"
    : microphone?.state === "busy"
      ? "另一会话正在共享麦克风，请稍后重试"
      : microphone?.state === "unavailable"
        ? session?.hostPlatform === "windows"
          ? "在被控端的设置中重试安装 VB-CABLE，并确认其录音和播放设备均已启用。"
          : session?.hostPlatform === "macos"
            ? "被控 Mac 的麦克风不可用。请在那台 Mac 的 CaCrRemote 设置中打开“管理系统权限”。"
            : "被控电脑的虚拟麦克风不可用。请检查该电脑的音频设备后重试。"
        : microphoneActive
          ? "停止共享麦克风"
          : session?.hostPlatform === "windows"
            ? "共享麦克风。首次使用时，被控端会准备 VB-CABLE。"
            : "共享麦克风";
  const supported = Boolean(connected && video?.supported);
  const rates =
    Array.isArray(video?.frameRates) && video.frameRates.length ? video.frameRates : [30, 60];
  const resolutionMessage = resolution?.failed
    ? "调整失败，请重试。"
    : resolution?.pending
      ? "正在应用…"
      : "";
  const videoMessage = video?.failed
    ? "调整失败，请重试。"
    : video?.pending
      ? "正在应用…"
      : video?.saveFailed
        ? "保存失败，请重试"
        : "";

  useEffect(() => {
    if (!session) return;
    setDisplayValue(String(session.display));
    setResolutionValue(String(session.displayResolution?.selected ?? -1));
    const settingsSnapshot = session.videoSettings;
    if (settingsSnapshot) {
      setQualityValue(String(settingsSnapshot.quality));
      setFrameRateValue(String(settingsSnapshot.frameRate));
      setPreferenceValue(String(settingsSnapshot.preference));
    }
  }, [session]);

  useEffect(() => {
    wheelSensitivityRef.current = wheelSensitivity;
    setWheelSlider(wheelSensitivity);
  }, [wheelSensitivity]);

  useEffect(() => {
    keyboardModeRef.current = keyboardMode(
      session?.hostPlatform ?? "unknown",
      Boolean(session?.textInput),
    );
  }, [session?.hostPlatform, session?.textInput]);

  useEffect(
    () => () => {
      api.invoke("session_keyboard_focus", { focused: false }).catch(() => undefined);
    },
    [api],
  );

  useEffect(() => {
    if (!connected) return;
    api
      .invoke<boolean>("session_clipboard_sync")
      .then((value) => setClipboardSync(value === true))
      .catch(() => undefined);
  }, [api, connected]);

  const setRemoteKeyboardFocus = (focused: boolean) => {
    api.invoke("session_keyboard_focus", { focused }).catch(() => undefined);
  };

  const toggleLocalFullscreen = () => {
    const window = api.currentWindow();
    if (!window) return;
    window
      .isFullscreen()
      .then((fullscreen) => window.setFullscreen(!fullscreen))
      .catch(() => undefined);
  };

  const setCanvasRef = (node: HTMLCanvasElement | null) => {
    screenRef.current = node;
    canvasRef.current = node;
  };

  useEffect(() => {
    const screen = screenRef.current;
    if (!screen) return;
    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      const bounds = screen.getBoundingClientRect();
      const { x, y } = pointerPosition(event.clientX, event.clientY, bounds);
      for (const [vertical, delta] of [
        [true, wheelPixels(event, true)],
        [false, wheelPixels(event, false)],
      ] as const) {
        if (delta) {
          api.invoke("session_wheel", { x, y, vertical, delta }).catch((error) => {
            console.warn(error);
          });
        }
      }
    };
    screen.addEventListener("wheel", handleWheel, { passive: false });
    return () => screen.removeEventListener("wheel", handleWheel);
  }, [api]);

  const sendPointer = (
    event: ReactPointerEvent<HTMLCanvasElement>,
    flag: number,
  ) => {
    const bounds = event.currentTarget.getBoundingClientRect();
    const { x, y } = pointerPosition(event.clientX, event.clientY, bounds);
    api.invoke("session_pointer", { x, y, flag, wheel: 0 }).catch((error) => {
      console.warn(error);
    });
  };

  const sendKey = (event: KeyboardEvent<HTMLElement>, down: boolean) => {
    if (event.key === "Dead") return;
    const key = event.keyCode;
    if (!key || key > 255) return;
    event.preventDefault();
    // The remote screen owns its fullscreen shortcut: Ctrl+Alt+F on Windows and
    // Globe+F on macOS. AltGr stays with the IME, and the Windows hook swallows
    // this combination before the WebView sees it.
    const globe =
      (event.getModifierState?.("Fn") ?? false) &&
      !event.ctrlKey &&
      !event.altKey &&
      !event.shiftKey &&
      !event.metaKey;
    const ctrlAlt =
      event.ctrlKey &&
      event.altKey &&
      !event.shiftKey &&
      !event.metaKey &&
      !(event.getModifierState?.("AltGraph") ?? false);
    if (key === 70 && (globe || ctrlAlt)) {
      if (connected && controlEnabled && down && !event.repeat) toggleLocalFullscreen();
      return;
    }
    // An IME owns this key; the composed text arrives at compositionend.
    if (event.nativeEvent.isComposing || key === 229) {
      if (down) textKeysRef.current.add(key);
      return;
    }
    if (down) {
      const modifiers = {
        shift: event.shiftKey,
        control: event.ctrlKey,
        alt: event.altKey,
        altGraph: event.getModifierState?.("AltGraph") ?? false,
        meta: event.metaKey,
      };
      if (sendsText(keyboardModeRef.current, event.key, modifiers)) {
        textKeysRef.current.add(key);
        api.invoke("session_text", { text: typedText(event.key) }).catch(() => undefined);
        return;
      }
      textKeysRef.current.delete(key);
      const scan = scanCodeFor(event.code);
      api
        .invoke("session_key", {
          key,
          down: true,
          scanCode: scan?.scanCode ?? 0,
          extended: scan?.extended ?? false,
        })
        .catch((error) => {
          console.warn(error);
        });
      return;
    }
    if (textKeysRef.current.delete(key)) return;
    const scan = scanCodeFor(event.code);
    api
      .invoke("session_key", {
        key,
        down: false,
        scanCode: scan?.scanCode ?? 0,
        extended: scan?.extended ?? false,
      })
      .catch((error) => {
        console.warn(error);
      });
  };

  const commitWheel = async () => {
    const value = wheelSlider;
    if (value === wheelSensitivityRef.current) return;
    if (!(await saveWheelSensitivity(value))) setWheelSlider(wheelSensitivityRef.current);
  };

  const changeVideo = (quality: string, frameRate: string, preference: string) => {
    setQualityValue(quality);
    setFrameRateValue(frameRate);
    setPreferenceValue(preference);
    changeVideoSettings(Number(quality), Number(frameRate), Number(preference));
  };

  const privacyText = privacy?.unsupported
    ? t("隐私屏：不可用")
    : privacy?.enabled
      ? t("隐私屏：已开启")
      : privacy?.off
        ? t("隐私屏：已关闭")
        : t("隐私屏");

  const progressText = fileProgress
    ? fileProgress.status === "completed"
      ? t("已发送") + " " + fileProgress.name
      : fileProgress.status === "failed"
        ? t("发送失败") + " " + fileProgress.name
        : t("正在发送") +
          " " +
          Math.max(0, Math.round(fileProgress.percent * 100)) +
          "% " +
          fileProgress.name
    : "";

  return (
    <article className="panel session">
      <div className="panel-heading">
        <h2 data-i18n="连接">{t("连接")}</h2>
        <span id="session-status" className="badge">
          {session ? t(sessionStatusKey(session)) : t("未连接")}
        </span>
      </div>
      {ipEnabled ? (
        <div className="tabs connection-modes" role="tablist" aria-label={t("连接模式")}>
          <button
            id="mode-id"
            className={"tab" + (lanMode ? "" : " is-active")}
            type="button"
            role="tab"
            aria-selected={!lanMode}
            onClick={() => setConnectionMode("id")}
          >
            {t("ID 连接")}
          </button>
          <button
            id="mode-lan"
            className={"tab" + (lanMode ? " is-active" : "")}
            type="button"
            role="tab"
            aria-selected={lanMode}
            onClick={() => setConnectionMode("lan")}
          >
            {t("IP 连接")}
          </button>
        </div>
      ) : null}
      {lanMode ? (
        <form
          id="lan-connect-form"
          className="lan-form"
          autoComplete="off"
          onSubmit={(event) => {
            event.preventDefault();
            void connectLan();
          }}
        >
          <label className="field">
            <span data-i18n="地址">{t("地址")}</span>
            <input
              id="lan-address"
              type="text"
              autoCapitalize="none"
              autoComplete="off"
              spellCheck={false}
              placeholder={t("填写主机名或 IPv4 地址，不含协议和路径")}
              data-i18n-placeholder="填写主机名或 IPv4 地址，不含协议和路径"
              value={lanAddress}
              disabled={connectBusy}
              onChange={(event) => setLanAddress(event.target.value)}
            />
          </label>
          <div className="lan-form-grid">
            <label className="field">
              <span data-i18n="端口">{t("端口")}</span>
              <input
                id="lan-connect-port"
                type="number"
                inputMode="numeric"
                min={1}
                max={65535}
                placeholder={t("填写端口")}
                data-i18n-placeholder="填写端口"
                value={lanPort}
                disabled={connectBusy}
                onChange={(event) => setLanPort(event.target.value)}
              />
            </label>
            <label className="field">
              <span data-i18n="密码">{t("密码")}</span>
              <input
                id="lan-connect-password"
                type="password"
                maxLength={6}
                autoComplete="off"
                spellCheck={false}
                placeholder={t("密码必须为 6 位英文字母或数字。")}
                data-i18n-placeholder="密码必须为 6 位英文字母或数字。"
                value={lanPassword}
                disabled={connectBusy}
                onChange={(event) => setLanPassword(event.target.value)}
              />
            </label>
          </div>
          <label className="remember-row">
            <input
              id="lan-remember"
              type="checkbox"
              checked={lanRemember}
              disabled={connectBusy}
              onChange={(event) => setLanRemember(event.target.checked)}
            />
            <span data-i18n="记住密码">{t("记住密码")}</span>
          </label>
          <div className="device-id-row">
            <button
              id="lan-connect"
              className="primary"
              type="submit"
              data-i18n="连接"
              disabled={
                connectBusy ||
                session?.signal === "connected" ||
                session?.signal === "connecting"
              }
            >
              {t("连接")}
            </button>
            <button
              id="session-stop"
              className="ghost"
              type="button"
              data-i18n="断开"
              disabled={session?.signal === "idle"}
              onClick={() => void stopSession()}
            >
              {t("断开")}
            </button>
          </div>
        </form>
      ) : (
        <>
        <div className="device-id-row">
          <input
            id="remote-id"
            type="text"
            inputMode="numeric"
            maxLength={9}
            placeholder={t("设备 ID")}
            data-i18n-placeholder="设备 ID"
            value={remoteId}
            onChange={(event) => setRemoteId(event.target.value)}
          />
          <input
            id="id-connect-password"
            type="password"
            autoComplete="off"
            placeholder={t("密码")}
            data-i18n-placeholder="密码"
            value={idPassword}
            onChange={(event) => setIdPassword(event.target.value)}
          />
          <button
            id="session-connect"
            className="primary"
            type="button"
            data-i18n="连接"
            disabled={
              connectBusy || session?.signal === "connected" || session?.signal === "connecting"
            }
            onClick={() => void connectSession()}
          >
            {t("连接")}
          </button>
          <button
            id="session-stop"
            className="ghost"
            type="button"
            data-i18n="断开"
            disabled={session?.signal === "idle"}
            onClick={() => void stopSession()}
          >
            {t("断开")}
          </button>
        </div>
        <label className="remember-row">
          <input
            id="id-remember"
            type="checkbox"
            checked={idRemember}
            onChange={(event) => setIdRemember(event.target.checked)}
          />
          <span data-i18n="记住密码">{t("记住密码")}</span>
        </label>
        </>
      )}
      <dl className="facts">
        <div>
          <dt data-i18n="本机 IP / 端口">{t("本机 IP / 端口")}</dt>
          <dd id="session-local">
            {session
              ? [session.localEndpoint, session.remoteEndpoint].filter(Boolean).join(" → ") || "—"
              : "—"}
          </dd>
        </div>
        <div>
          <dt>RTT</dt>
          <dd id="session-rtt">{session ? formatRtt(session.rttMs) : "—"}</dd>
        </div>
        <div>
          <dt data-i18n="码率">{t("码率")}</dt>
          <dd id="session-bitrate">
            {session ? formatBitrate(session.inboundBitrate) : "—"}
          </dd>
        </div>
      </dl>
      <label id="session-display-field" className="field" hidden={!connected || displays.length < 2}>
        <span data-i18n="显示器">{t("显示器")}</span>
        <select
          id="session-display"
          value={displayValue}
          onChange={(event) => {
            setDisplayValue(event.target.value);
            selectDisplay(Number(event.target.value));
          }}
        >
          {displays.map((display) => (
            <option key={display.index} value={String(display.index)}>
              {display.name || "Display " + (display.index + 1)}
            </option>
          ))}
        </select>
      </label>
      <label
        id="session-resolution-field"
        className="field"
        hidden={!connected || !resolution?.supported || !modes.length}
      >
        <span data-i18n="分辨率">{t("分辨率")}</span>
        <select
          id="session-resolution"
          value={resolutionValue}
          disabled={Boolean(resolution?.pending)}
          onChange={(event) => {
            setResolutionValue(event.target.value);
            changeResolution(Number(event.target.value));
          }}
        >
          {modes.map((mode, index) => (
            <option key={index} value={String(index)}>
              {mode.width + " × " + mode.height}
            </option>
          ))}
        </select>
      </label>
      <p id="session-resolution-feedback" className="muted" hidden={!resolutionMessage}>
        {resolutionMessage ? t(resolutionMessage) : ""}
      </p>
      <label id="session-quality-field" className="field" hidden={!supported}>
        <span data-i18n="画面质量">{t("画面质量")}</span>
        <select
          id="session-quality"
          value={qualityValue}
          disabled={Boolean(video?.pending)}
          onChange={(event) => changeVideo(event.target.value, frameRateValue, preferenceValue)}
        >
          <option value="0" data-i18n="低">
            {t("低")}
          </option>
          <option value="1" data-i18n="中">
            {t("中")}
          </option>
          <option value="2" data-i18n="高">
            {t("高")}
          </option>
        </select>
      </label>
      <label id="session-frame-rate-field" className="field" hidden={!supported}>
        <span data-i18n="帧率">{t("帧率")}</span>
        <select
          id="session-frame-rate"
          value={frameRateValue}
          disabled={Boolean(video?.pending)}
          onChange={(event) => changeVideo(qualityValue, event.target.value, preferenceValue)}
        >
          {rates.map((rate) => (
            <option key={rate} value={String(rate)}>
              {rate + " fps"}
            </option>
          ))}
        </select>
      </label>
      <label id="session-preference-field" className="field" hidden={!supported}>
        <span data-i18n="画面偏好">{t("画面偏好")}</span>
        <select
          id="session-preference"
          value={preferenceValue}
          disabled={Boolean(video?.pending)}
          onChange={(event) => changeVideo(qualityValue, frameRateValue, event.target.value)}
        >
          <option value="0" data-i18n="帧率优先">
            {t("帧率优先")}
          </option>
          <option value="1" data-i18n="平衡">
            {t("平衡")}
          </option>
          <option value="2" data-i18n="画质优先">
            {t("画质优先")}
          </option>
        </select>
      </label>
      <p id="session-video-feedback" className="muted" hidden={!videoMessage}>
        {videoMessage ? t(videoMessage) : ""}
      </p>
      <label
        id="session-swap-field"
        className="toggle"
        hidden={!connected || !session?.swapModifier}
      >
        <input
          id="session-swap"
          type="checkbox"
          checked={settings?.swapMacosCtrlCmd ?? false}
          onChange={(event) => {
            if (!settings) return;
            void saveSettings({ ...settings, swapMacosCtrlCmd: event.target.checked });
          }}
        />
        <span data-i18n="互换 Ctrl 与 Command">{t("互换 Ctrl 与 Command")}</span>
      </label>
      <label id="session-wheel-field" className="field" hidden={!connected}>
        <span>
          <span data-i18n="滚轮灵敏度">{t("滚轮灵敏度")}</span> ·{" "}
          <output id="session-wheel-value">{wheelSlider}%</output>
        </span>
        <input
          id="session-wheel"
          type="range"
          min={10}
          max={500}
          step={1}
          value={wheelSlider}
          onInput={(event) => setWheelSlider(Number(event.currentTarget.value))}
          onPointerUp={() => void commitWheel()}
          onKeyUp={() => void commitWheel()}
          onBlur={() => void commitWheel()}
        />
      </label>
      <textarea
        id="session-keyboard"
        ref={keyboardRef}
        className="session-keyboard"
        tabIndex={-1}
        aria-label="远程键盘输入"
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        onFocus={() => setRemoteKeyboardFocus(true)}
        onKeyDown={(event) => sendKey(event, true)}
        onKeyUp={(event) => sendKey(event, false)}
        onCompositionEnd={(event) => {
          const text = event.data;
          event.currentTarget.value = "";
          if (text) {
            api.invoke("session_text", { text }).catch(() => undefined);
          }
        }}
        onBlur={(event) => {
          event.currentTarget.value = "";
          setRemoteKeyboardFocus(false);
        }}
      />
      <canvas
        id="remote-screen"
        ref={setCanvasRef}
        width={1280}
        height={720}
        tabIndex={0}
        className={connected ? "is-live" : ""}
        onFocus={() => keyboardRef.current?.focus({ preventScroll: true })}
        onPointerMove={(event) => sendPointer(event, 0)}
        onPointerDown={(event) => {
          keyboardRef.current?.focus({ preventScroll: true });
          event.currentTarget.setPointerCapture(event.pointerId);
          sendPointer(event, mouseFlag(event.button, true));
        }}
        onPointerUp={(event) => sendPointer(event, mouseFlag(event.button, false))}
      />
      <label className="toggle">
        <input
          id="session-control"
          type="checkbox"
          checked={controlEnabled}
          onChange={(event) => setControl(event.target.checked)}
        />
        <span data-i18n="远程控制">{t("远程控制")}</span>
      </label>
      <label className="toggle" hidden={!connected}>
        <input
          id="session-group-control"
          type="checkbox"
          checked={groupControl}
          onChange={(event) => setGroupControl(event.target.checked)}
        />
        <span data-i18n="群控">{t("群控")}</span>
      </label>
      <label className="toggle">
        <input
          id="session-audio"
          type="checkbox"
          checked={audioEnabled}
          onChange={(event) => setAudio(event.target.checked)}
        />
        <span data-i18n="声音">{t("声音")}</span>
      </label>
      <label className="toggle" hidden={!connected}>
        <input
          id="session-clipboard-sync"
          type="checkbox"
          checked={clipboardSync}
          onChange={(event) => {
            const enabled = event.target.checked;
            setClipboardSync(enabled);
            api
              .invoke<boolean>("session_set_clipboard_sync", { enabled })
              .then((value) => setClipboardSync(value === true))
              .catch((error) => {
                setClipboardSync(!enabled);
                console.warn(error);
              });
          }}
        />
        <span data-i18n="剪贴板同步">{t("剪贴板同步")}</span>
      </label>
      <div className="device-id-row">
        {microphoneVisible && (
          <button
            id="session-microphone"
            className="ghost"
            type="button"
            disabled={!controlEnabled || microphonePending}
            data-i18n={microphoneActive ? "停止共享麦克风" : "共享麦克风"}
            title={t(microphoneTooltip)}
            onClick={() => setMicrophone(!microphoneActive)}
          >
            {microphoneActive
              ? t("停止共享麦克风")
              : microphonePending
                ? t("连接中…")
                : t("共享麦克风")}
          </button>
        )}
        <button
          id="session-privacy"
          className="ghost"
          type="button"
          disabled={!privacy?.canToggle}
          data-i18n="隐私屏"
          onClick={() => togglePrivacy(false)}
        >
          {privacyText}
        </button>
      </div>
      <div id="session-privacy-unlock" className="session-notice" hidden={!privacy?.unlockNotice}>
        <strong data-i18n="隐私屏已被解锁">{t("隐私屏已被解锁")}</strong>
        <p
          className="muted"
          data-i18n="被控端已通过组合键解除隐私屏。点击“锁定”将重新开启隐私屏，并禁止本机使用组合键解锁。"
        >
          {t("被控端已通过组合键解除隐私屏。点击“锁定”将重新开启隐私屏，并禁止本机使用组合键解锁。")}
        </p>
        <div className="device-id-row">
          <button
            id="session-privacy-unlock-dismiss"
            className="ghost"
            type="button"
            data-i18n="确认"
            onClick={() => dismissPrivacyUnlock()}
          >
            {t("确认")}
          </button>
          <button
            id="session-privacy-unlock-lock"
            className="primary"
            type="button"
            data-i18n="锁定"
            disabled={!privacy?.canLock}
            onClick={() => togglePrivacy(true)}
          >
            {t("锁定")}
          </button>
        </div>
      </div>
      <div className="device-id-row">
        <button
          id="session-files"
          className="ghost"
          type="button"
          data-i18n="文件"
          disabled={!connected}
          onClick={openFileBrowser}
        >
          {t("文件")}
        </button>
      </div>
      <p id="file-send-hint" className="muted" data-i18n="拖入文件即可发送到被控电脑的桌面" hidden={!connected}>
        {t("拖入文件即可发送到被控电脑的桌面")}
      </p>
      <p id="file-send-status" className="muted" hidden={!fileProgress}>
        {progressText}
      </p>
    </article>
  );
}
