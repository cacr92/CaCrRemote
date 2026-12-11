import type { SettingsDto } from "./types";
import type { Translator } from "./format";

export interface SettingsForm {
  connectionMode: "id" | "ip";
  enableIpDirect: boolean;
  ipDirectOnly: boolean;
  signalServerHost: string;
  signalServerPort: string;
  selfHosted: boolean;
  videoEncodeFormat: number;
  forceRelay: boolean;
  desktopRealtimeRateControl: boolean;
  proxyMode: number;
  proxyUrl: string;
  proxyUsername: string;
  proxyCredential: string;
  privacyScreen: boolean;
  privacyLocalUnlock: boolean;
  privacyMode: number;
  lockOnDisconnect: boolean;
  trustedDevicesOnly: boolean;
  saveRemotePreviews: boolean;
  autoVirtualDisplay: boolean;
  useRemoteCursor: boolean;
  clipboardSync: boolean;
  muteLocalAudio: boolean;
  pauseVideoWhenMinimized: boolean;
  swapMacosCtrlCmd: boolean;
  macosImmersiveFullscreen: boolean;
  autostart: boolean;
  daemon: boolean;
  fileTransferSavePath: string;
}

/** The window has the form populator and gatherer split; keep both pure. */
export function settingsToForm(settings: SettingsDto): SettingsForm {
  return {
    connectionMode: settings.directIpMode ? "ip" : "id",
    enableIpDirect: settings.enableIpDirect,
    ipDirectOnly: settings.ipDirectOnly,
    signalServerHost: settings.signalServerHost,
    signalServerPort: String(settings.signalServerPort),
    selfHosted: settings.selfHosted,
    videoEncodeFormat: settings.videoEncodeFormat,
    forceRelay: settings.forceRelay,
    desktopRealtimeRateControl: settings.desktopRealtimeRateControl,
    proxyMode: settings.proxyMode,
    proxyUrl: settings.proxyUrl,
    proxyUsername: settings.proxyUsername,
    proxyCredential: settings.proxyCredential,
    privacyScreen: settings.privacyScreen,
    privacyLocalUnlock: settings.privacyLocalUnlock,
    privacyMode: settings.privacyMode ?? 0,
    lockOnDisconnect: settings.lockOnDisconnect,
    trustedDevicesOnly: settings.trustedDevicesOnly,
    saveRemotePreviews: settings.saveRemotePreviews,
    autoVirtualDisplay: settings.autoVirtualDisplay,
    useRemoteCursor: settings.useRemoteCursor,
    clipboardSync: settings.clipboardSync,
    muteLocalAudio: settings.muteLocalAudio,
    pauseVideoWhenMinimized: settings.pauseVideoWhenMinimized,
    swapMacosCtrlCmd: settings.swapMacosCtrlCmd,
    macosImmersiveFullscreen: settings.macosImmersiveFullscreen,
    autostart: settings.autostart,
    daemon: settings.daemon,
    fileTransferSavePath: settings.fileTransferSavePath,
  };
}

export function formToSettings(form: SettingsForm, settings: SettingsDto): SettingsDto {
  return {
    ...settings,
    directIpMode: form.connectionMode === "ip",
    enableIpDirect: form.enableIpDirect,
    ipDirectOnly: form.ipDirectOnly,
    signalServerPort: Number(form.signalServerPort) || settings.signalServerPort,
    selfHosted: form.selfHosted,
    videoEncodeFormat: Number(form.videoEncodeFormat),
    forceRelay: form.forceRelay,
    desktopRealtimeRateControl: form.desktopRealtimeRateControl,
    proxyMode: Number(form.proxyMode),
    proxyUrl: form.proxyUrl.trim(),
    proxyUsername: form.proxyUsername.trim(),
    proxyCredential: form.proxyCredential,
    privacyScreen: form.privacyScreen,
    privacyLocalUnlock: form.privacyLocalUnlock,
    privacyMode: Number(form.privacyMode),
    lockOnDisconnect: form.lockOnDisconnect,
    trustedDevicesOnly: form.trustedDevicesOnly,
    saveRemotePreviews: form.saveRemotePreviews,
    autoVirtualDisplay: form.autoVirtualDisplay,
    useRemoteCursor: form.useRemoteCursor,
    clipboardSync: form.clipboardSync,
    muteLocalAudio: form.muteLocalAudio,
    pauseVideoWhenMinimized: form.pauseVideoWhenMinimized,
    swapMacosCtrlCmd: form.swapMacosCtrlCmd,
    macosImmersiveFullscreen: form.macosImmersiveFullscreen,
    autostart: form.autostart,
    daemon: form.daemon,
    fileTransferSavePath: form.fileTransferSavePath,
  };
}

export function isValidSignalPort(port: number): boolean {
  return port >= 1 && port <= 65535;
}

export function isMacController(userAgent: string): boolean {
  return userAgent.includes("Mac");
}

export function swapModifierLabels(macController: boolean): { labelKey: string; hintKey: string } {
  return macController
    ? {
        labelKey: "控制 Windows 或 Linux 时互换 Ctrl 与 Command",
        hintKey:
          "控制 Windows 或 Linux 时，Command 对应 Ctrl，Control 对应 Win 或 Super。",
      }
    : {
        labelKey: "控制 macOS 时互换 Ctrl 与 Command",
        hintKey: "控制 macOS 时，Ctrl 对应 Command，Win 或 Super 对应 Control。",
      };
}

export function swapModifierText(macController: boolean, t: Translator): {
  label: string;
  hint: string;
} {
  const { labelKey, hintKey } = swapModifierLabels(macController);
  return { label: t(labelKey), hint: t(hintKey) };
}
