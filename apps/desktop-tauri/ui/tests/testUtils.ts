import type { TauriApi, TauriChannel, TauriEvent } from "../src/lib/tauri";
import type {
  AnnouncementSnapshot,
  BuildInfo,
  GallerySnapshot,
  HostSnapshot,
  LanStatus,
  SessionSnapshot,
  SettingsDto,
} from "../src/lib/types";

export const sampleCatalog = JSON.stringify({
  languages: [
    "zh-Hans",
    "en",
    "ru",
    "zh-Hant",
    "ja",
    "ko",
    "de",
    "fr",
    "es",
    "pt-BR",
    "tr",
    "he",
  ],
  strings: {},
});

export const sampleSettings: SettingsDto = {
  languageSetting: 0,
  directIpMode: false,
  enableIpDirect: false,
  ipDirectOnly: false,
  videoEncodeFormat: 1,
  directStartBitrateBps: 2_500_000,
  relayStartBitrateBps: 1_500_000,
  forceRelay: false,
  desktopRealtimeRateControl: true,
  proxyMode: 2,
  proxyUrl: "  proxy.example:8080  ",
  proxyUsername: "  user  ",
  proxyCredential: "secret",
  signalServerHost: "signal.example",
  signalServerPort: 9099,
  selfHosted: false,
  autostart: true,
  daemon: false,
  privacyScreen: true,
  privacyLocalUnlock: true,
  privacyMode: 1,
  lockOnDisconnect: false,
  trustedDevicesOnly: false,
  saveRemotePreviews: true,
  autoVirtualDisplay: true,
  pauseVideoWhenMinimized: true,
  useRemoteCursor: false,
  clipboardSync: true,
  muteLocalAudio: false,
  muteLocalAudioAvailable: true,
  fileTransferSavePath: "/tmp/downloads",
  swapMacosCtrlCmd: false,
  swapMacosCtrlCmdAvailable: true,
  macosImmersiveFullscreen: true,
  macosImmersiveFullscreenAvailable: true,
};

export const idleSession: SessionSnapshot = {
  signal: "idle",
  peerId: "",
  connection: "",
  remoteId: "",
  localEndpoint: "",
  remoteEndpoint: "",
  inboundBitrate: 0,
  outboundBitrate: 0,
  rttMs: -1,
  srtp: false,
  displays: [],
  display: 0,
  displayResolution: {
    supported: false,
    pending: false,
    failed: false,
    modes: [],
    current: { width: 0, height: 0 },
    selected: -1,
  },
  videoSettings: {
    supported: false,
    pending: false,
    failed: false,
    saveFailed: false,
    quality: 0,
    frameRate: 30,
    preference: 0,
    frameRates: [],
  },
  privacy: {
    received: false,
    active: false,
    enabled: false,
    off: false,
    unsupported: false,
    canToggle: false,
    canLock: false,
    unlockNotice: false,
  },
  swapModifier: false,
  hostPlatform: "unknown",
  textInput: false,
  microphone: {
    supported: false,
    state: "off",
    pending: false,
    active: false,
    error: "",
  },
};

export function connectedSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    ...idleSession,
    signal: "connected",
    peerId: "peer",
    connection: "relay",
    remoteId: "987654321",
    localEndpoint: "10.0.0.1:5000",
    remoteEndpoint: "10.0.0.2:6000",
    inboundBitrate: 250000,
    rttMs: 12.4,
    displays: [
      { index: 0, name: "Built-in", left: 0, top: 0, right: 1920, bottom: 1080 },
      { index: 1, name: "External", left: 1920, top: 0, right: 4480, bottom: 1440 },
    ],
    display: 1,
    displayResolution: {
      supported: true,
      pending: false,
      failed: false,
      modes: [
        { width: 1920, height: 1080 },
        { width: 1280, height: 720 },
      ],
      current: { width: 1920, height: 1080 },
      selected: 0,
    },
    videoSettings: {
      supported: true,
      pending: false,
      failed: false,
      saveFailed: false,
      quality: 1,
      frameRate: 60,
      preference: 2,
      frameRates: [30, 60, 120],
    },
    privacy: {
      received: true,
      active: true,
      enabled: true,
      off: false,
      unsupported: false,
      canToggle: true,
      canLock: true,
      unlockNotice: true,
    },
    swapModifier: true,
    ...overrides,
  };
}

export const idleGallery: GallerySnapshot = {
  members: [],
  groups: [],
  wallIds: [],
  selected: [],
  page: 0,
  capacity: 8,
  streamResolution: 0,
  streamFrameRate: 0,
  streamBandwidthMbps: 0,
};

export const sampleAnnouncements: AnnouncementSnapshot = {
  items: [],
  total: 0,
  unread: 0,
  loaded: true,
  loading: false,
  failed: false,
  readSaveFailed: false,
  deleteFailed: false,
  version: 1,
};

export const sampleBuildInfo: BuildInfo = {
  version: "1.7.9",
  cacrremoteRevision: "abc123",
  cacrremoteState: "clean",
  minirtcRevision: "def456",
  minirtcState: "clean",
};

export const sampleLanStatus: LanStatus = {
  enabled: true,
  listening: true,
  error: "",
  identity: "123456789",
  password: "ABC123",
  passwordPending: false,
  port: 52888,
  listenAll: false,
  accepting: true,
  addresses: [{ address: "192.168.1.10", port: 52888 }],
  controllers: [],
};

export const runningHost: HostSnapshot = {
  running: true,
  signal: "listening",
  peerId: "123456789",
  controllers: [],
  displays: 1,
  error: "",
};

type MockResponse = unknown | ((args?: Record<string, unknown>) => unknown);

export interface MockCall {
  command: string;
  args?: Record<string, unknown>;
}

export interface MockApi {
  api: TauriApi;
  calls: MockCall[];
  setResponse(command: string, response: MockResponse): void;
  emit(event: string, payload: unknown): void;
}

const GALLERY_COMMANDS = new Set([
  "gallery_snapshot",
  "gallery_add",
  "gallery_add_many",
  "gallery_remove",
  "gallery_forget",
  "gallery_set_groups",
  "gallery_rename_group",
  "gallery_delete_group",
  "gallery_swap",
  "gallery_select",
  "gallery_select_all",
  "gallery_page",
  "gallery_capacity",
  "gallery_stream",
]);

export function createMockApi(responses: Record<string, MockResponse> = {}): MockApi {
  const calls: MockCall[] = [];
  const listeners = new Map<string, Array<(event: TauriEvent<unknown>) => void>>();
  let gallery: GallerySnapshot = { ...idleGallery };

  const base: Record<string, MockResponse> = {
    localization_catalog: sampleCatalog,
    settings: sampleSettings,
    save_settings: undefined,
    identity: { device_id: "123456789" },
    local_identity: {
      deviceId: "123456789",
      selfHostedId: "self",
      registered: true,
    },
    build_info: sampleBuildInfo,
    session_snapshot: idleSession,
    host_snapshot: {
      running: false,
      signal: "idle",
      peerId: "",
      controllers: [],
      displays: 0,
      error: "",
    },
    announcements: sampleAnnouncements,
    file_transfers: [],
    session_file_progress: { name: "", percent: 0, sending: false, status: "idle" },
    gallery_snapshot: idleGallery,
    update_state: { state: "idle", progress: 0, error: "" },
    update_check: {
      status: "up-to-date",
      currentVersion: "1.7.9",
      version: "",
      releaseName: "",
      releaseNotes: "",
      releaseDate: "",
      downloadUrl: "",
      envelope: "",
    },
    trusted_devices: [],
    recent_connections: [],
    connect_lan: idleSession,
    lan_status: sampleLanStatus,
    lan_update: sampleLanStatus,
    lan_new_password: sampleLanStatus,
    wheel_sensitivity: 100,
    start_session: idleSession,
    stop_session: undefined,
    session_set_control: undefined,
    session_set_audio: undefined,
    session_set_microphone: undefined,
    session_select_display: undefined,
    session_resolution: undefined,
    session_video_settings: undefined,
    session_toggle_privacy: undefined,
    session_dismiss_privacy_unlock: undefined,
    session_pointer: true,
    session_wheel: true,
    session_key: true,
    session_text: true,
    session_files: 1,
    save_wheel_sensitivity: undefined,
    start_host: {
      running: true,
      signal: "listening",
      peerId: "123456789",
      controllers: [],
      displays: 1,
      error: "",
    },
    stop_host: undefined,
    wheel_sensitivity_value: 100,
    announcement_refresh: sampleAnnouncements,
    announcement_load_more: sampleAnnouncements,
    announcement_read: sampleAnnouncements,
    announcement_read_all: sampleAnnouncements,
    announcement_dismiss: sampleAnnouncements,
    remove_trusted_device: undefined,
    remove_recent_connection: undefined,
    open_url: true,
    diagnostic_file_name: "diagnostics.zip",
    export_diagnostics: undefined,
    update_start: false,
    update_cancel: undefined,
    "plugin:dialog|open": null,
    "plugin:dialog|save": null,
  };

  const invoke = async <T,>(
    command: string,
    args?: Record<string, unknown>,
  ): Promise<T> => {
    calls.push({ command, args });
    const override = responses[command];
    const response = override !== undefined ? override : base[command];
    let value: unknown;
    if (GALLERY_COMMANDS.has(command)) {
      const current = { ...gallery };
      if (command === "gallery_snapshot") value = override !== undefined ? override : current;
      else if (command === "gallery_page") value = { ...current, page: Number(args?.page ?? 0) };
      else if (command === "gallery_capacity") {
        value = { ...current, capacity: Number(args?.capacity ?? current.capacity) };
      } else if (command === "gallery_select") {
        const id = String(args?.remoteId ?? "");
        const selected = new Set(current.selected);
        if (args?.selected) selected.add(id);
        else selected.delete(id);
        value = { ...current, selected: [...selected] };
      } else value = override ?? current;
      gallery = value as GallerySnapshot;
      return value as T;
    }
    if (typeof response === "function") {
      value = (response as (a?: Record<string, unknown>) => unknown)(args);
    } else if (response !== undefined) {
      value = response;
    } else {
      value = undefined;
    }
    return value as T;
  };

  const listen = async <T,>(
    event: string,
    handler: (event: TauriEvent<T>) => void,
  ): Promise<() => void> => {
    const entries = listeners.get(event) ?? [];
    entries.push(handler as (event: TauriEvent<unknown>) => void);
    listeners.set(event, entries);
    return () => {
      listeners.set(
        event,
        (listeners.get(event) ?? []).filter(
          (entry) => entry !== (handler as (event: TauriEvent<unknown>) => void),
        ),
      );
    };
  };

  const api: TauriApi = {
    available: true,
    invoke,
    listen,
    createChannel(onMessage): TauriChannel {
      return { onmessage: onMessage };
    },
    currentWindow: () => null,
  };

  return {
    api,
    calls,
    setResponse(command, response) {
      responses[command] = response;
    },
    emit(event, payload) {
      for (const handler of listeners.get(event) ?? []) handler({ payload });
    },
  };
}
