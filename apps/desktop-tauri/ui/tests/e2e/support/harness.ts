// Shared Playwright harness: installs a mocked `window.__TAURI__` before the
// app boots, records every invoke in `window.__invoked`, and lets tests change
// responses or fire events while the page runs. Fixtures mirror src/lib/types.
import type { Page } from "@playwright/test";
import type {
  AnnouncementSnapshot,
  BuildInfo,
  FileTransferDto,
  GallerySnapshot,
  HostSnapshot,
  SessionSnapshot,
  SettingsDto,
  TrustedDeviceDto,
} from "../../../src/lib/types";

export const catalog = JSON.stringify({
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

export const baseSettings: SettingsDto = {
  languageSetting: 0,
  directIpMode: false,
  enableIpDirect: false,
  ipDirectOnly: false,
  videoEncodeFormat: 1,
  directStartBitrateBps: 2500000,
  relayStartBitrateBps: 1500000,
  forceRelay: false,
  desktopRealtimeRateControl: true,
  proxyMode: 0,
  proxyUrl: "",
  proxyUsername: "",
  proxyCredential: "",
  signalServerHost: "signal.example",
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
  muteLocalAudioAvailable: true,
  fileTransferSavePath: "",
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

export function connectedSession(
  overrides: Partial<SessionSnapshot> = {},
): SessionSnapshot {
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

export const idleHost: HostSnapshot = {
  running: false,
  signal: "idle",
  peerId: "",
  controllers: [],
  displays: 0,
  error: "",
};

export const runningHost: HostSnapshot = {
  running: true,
  signal: "listening",
  peerId: "123456789",
  controllers: ["987654321", "222333444"],
  displays: 2,
  error: "",
};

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

export const sampleGallery: GallerySnapshot = {
  members: [
    {
      id: "123456789",
      group: "Work",
      hostName: "Desk",
      platform: "macOS",
      connectedAt: 1,
      preview: null,
      online: true,
    },
    {
      id: "987654321",
      group: "",
      hostName: "Laptop",
      platform: "Windows",
      connectedAt: 2,
      preview: null,
      online: false,
    },
  ],
  groups: ["Work"],
  wallIds: ["123456789", "987654321"],
  selected: [],
  page: 0,
  capacity: 8,
  streamResolution: 0,
  streamFrameRate: 0,
  streamBandwidthMbps: 0,
};

export const sampleTransfers: FileTransferDto[] = [
  {
    id: 7,
    remote: "111111111",
    name: "report.pdf",
    total: 2000,
    received: 500,
    status: "receiving",
  },
  {
    id: 8,
    remote: "222222222",
    name: "photo.png",
    total: 1024,
    received: 1024,
    status: "completed",
  },
];

export const sampleTrustedDevice: TrustedDeviceDto = {
  publicKey: "pk-1",
  name: "My Phone",
  deviceId: "222333444",
  fingerprint: "AA:BB:CC:DD",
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

export interface MockInvocation {
  command: string;
  args: Record<string, unknown> | null;
}

export interface HarnessOptions {
  settings?: SettingsDto;
  session?: SessionSnapshot;
  host?: HostSnapshot;
  gallery?: GallerySnapshot;
  transfers?: FileTransferDto[];
  trustedDevices?: TrustedDeviceDto[];
  /** Command-name response overrides applied before the app boots. */
  responses?: Record<string, unknown>;
  /** Commands whose invocations reject, to exercise error paths. */
  errors?: string[];
}

export interface TauriHarness {
  calls(): Promise<MockInvocation[]>;
  callsOf(command: string): Promise<MockInvocation[]>;
  setResponse(command: string, response: unknown): Promise<void>;
  emit(event: string, payload: unknown): Promise<void>;
}

export async function installTauriMock(
  page: Page,
  options: HarnessOptions = {},
): Promise<TauriHarness> {
  const responses: Record<string, unknown> = {
    localization_catalog: catalog,
    settings: options.settings ?? baseSettings,
    identity: { device_id: "123456789" },
    local_identity: {
      deviceId: "123456789",
      selfHostedId: "self",
      registered: true,
    },
    build_info: sampleBuildInfo,
    session_snapshot: options.session ?? idleSession,
    host_snapshot: options.host ?? idleHost,
    announcements: sampleAnnouncements,
    file_transfers: options.transfers ?? [],
    session_file_progress: { name: "", percent: 0, sending: false, status: "idle" },
    gallery_snapshot: options.gallery ?? idleGallery,
    update_state: { state: "idle", progress: 0, error: "" },
    trusted_devices: options.trustedDevices ?? [],
    recent_connections: [],
    wheel_sensitivity: 100,
    start_session: idleSession,
    start_host: runningHost,
    lan_status: {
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
    },
    "plugin:dialog|open": null,
    "plugin:dialog|save": null,
    open_url: true,
    diagnostic_file_name: "diagnostics.zip",
    ...options.responses,
  };

  await page.addInitScript(
    ({ responses, errors }) => {
      const calls: MockInvocation[] = [];
      const responsesByName: Record<string, unknown> = { ...responses };
      let gallery = responsesByName.gallery_snapshot as Record<string, unknown>;
      delete responsesByName.gallery_snapshot;
      const listeners = new Map<string, Array<(event: { payload: unknown }) => void>>();

      class Channel {
        onmessage: ((payload: unknown) => void) | null = null;
      }

      const galleryCommands = new Set([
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

      const failing = new Set(errors);

      const invoke = async (command: string, args?: Record<string, unknown>) => {
        // Channels and other non-cloneable args are reduced to JSON so the
        // Node side can read the recorded calls.
        let recorded: unknown = null;
        try {
          recorded = args === undefined ? null : JSON.parse(JSON.stringify(args));
        } catch {
          recorded = null;
        }
        calls.push({ command, args: recorded as Record<string, unknown> | null });
        if (failing.has(command)) throw new Error(`mock failure: ${command}`);

        if (command === "gallery_snapshot") {
          return Object.prototype.hasOwnProperty.call(responsesByName, command)
            ? responsesByName[command]
            : gallery;
        }
        if (galleryCommands.has(command)) {
          if (Object.prototype.hasOwnProperty.call(responsesByName, command)) {
            return responsesByName[command];
          }
          const current = { ...gallery };
          if (command === "gallery_page") {
            gallery = { ...current, page: Number(args?.page ?? 0) };
          } else if (command === "gallery_capacity") {
            gallery = {
              ...current,
              capacity: Number(args?.capacity ?? current.capacity),
            };
          } else if (command === "gallery_select") {
            const id = String(args?.remoteId ?? "");
            const selected = new Set((current.selected as string[]) ?? []);
            if (args?.selected) selected.add(id);
            else selected.delete(id);
            gallery = { ...current, selected: [...selected] };
          }
          return gallery;
        }
        return responsesByName[command];
      };

      const listen = async (
        event: string,
        handler: (event: { payload: unknown }) => void,
      ) => {
        const handlers = listeners.get(event) ?? [];
        handlers.push(handler);
        listeners.set(event, handlers);
        return () => {
          listeners.set(
            event,
            (listeners.get(event) ?? []).filter((entry) => entry !== handler),
          );
        };
      };

      const globals = window as unknown as Record<string, unknown>;
      globals.__TAURI__ = {
        core: { invoke, Channel },
        event: { listen },
      };
      globals.__invoked = calls;
      globals.__setResponse = (command: string, response: unknown) => {
        responsesByName[command] = response;
        if (command === "gallery_snapshot") {
          gallery = response as Record<string, unknown>;
        }
      };
      globals.__emit = (event: string, payload: unknown) => {
        for (const handler of listeners.get(event) ?? []) handler({ payload });
      };
    },
    { responses, errors: options.errors ?? [] },
  );

  const calls = () =>
    page.evaluate(
      () =>
        (window as unknown as { __invoked: MockInvocation[] }).__invoked,
    );

  return {
    calls,
    async callsOf(command) {
      return (await calls()).filter((call) => call.command === command);
    },
    async setResponse(command, response) {
      await page.evaluate(
        ({ command, response }) =>
          (
            window as unknown as {
              __setResponse: (command: string, response: unknown) => void;
            }
          ).__setResponse(command, response),
        { command, response },
      );
    },
    async emit(event, payload) {
      await page.evaluate(
        ({ event, payload }) =>
          (
            window as unknown as {
              __emit: (event: string, payload: unknown) => void;
            }
          ).__emit(event, payload),
        { event, payload },
      );
    },
  };
}
