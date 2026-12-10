import { test, expect } from "@playwright/test";

const catalog = JSON.stringify({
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

const settings = {
  languageSetting: 0,
  directIpMode: false,
  enableIpDirect: false,
  ipDirectOnly: false,
  videoEncodeFormat: 1,
  directStartBitrateBps: 2500000,
  relayStartBitrateBps: 1500000,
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
  pauseVideoWhenMinimized: false,
  useRemoteCursor: false,
  clipboardSync: false,
  fileTransferSavePath: "",
  swapMacosCtrlCmd: false,
  swapMacosCtrlCmdAvailable: true,
};

const session = {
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
};

const gallery = {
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

test("connect view renders and screenshots", async ({ page }, testInfo) => {
  await page.addInitScript(
    ({ catalog, settings, session, gallery }) => {
      const responses: Record<string, unknown> = {
        localization_catalog: catalog,
        settings,
        save_settings: undefined,
        identity: { device_id: "123456789" },
        local_identity: {
          deviceId: "123456789",
          selfHostedId: "self",
          registered: true,
        },
        build_info: {
          version: "1.7.9",
          cacrremoteRevision: "abc123",
          cacrremoteState: "clean",
          minirtcRevision: "def456",
          minirtcState: "clean",
        },
        session_snapshot: session,
        host_snapshot: {
          running: false,
          signal: "idle",
          peerId: "",
          controllers: [],
          displays: 0,
          error: "",
        },
        announcements: {
          items: [],
          total: 0,
          unread: 0,
          loaded: true,
          loading: false,
          failed: false,
          readSaveFailed: false,
          deleteFailed: false,
          version: 1,
        },
        file_transfers: [],
        session_file_progress: { name: "", percent: 0, sending: false, status: "idle" },
        gallery_snapshot: gallery,
        update_state: { state: "idle", progress: 0, error: "" },
        trusted_devices: [],
        recent_connections: [],
        wheel_sensitivity: 100,
        open_url: true,
        diagnostic_file_name: "diagnostics.zip",
        "plugin:dialog|open": null,
        "plugin:dialog|save": null,
      };
      class Channel {
        onmessage: ((payload: unknown) => void) | null = null;
      }
      const w = window as unknown as { __TAURI__?: unknown };
      w.__TAURI__ = {
        core: {
          invoke: async (command: string, args?: Record<string, unknown>) => {
            const value = responses[command];
            if (command === "gallery_capacity") {
              return { ...gallery, capacity: Number(args?.capacity ?? gallery.capacity) };
            }
            if (command === "gallery_page") {
              return { ...gallery, page: Number(args?.page ?? 0) };
            }
            return typeof value === "function" ? value(args) : value;
          },
          Channel,
        },
        event: {
          listen: async () => () => undefined,
        },
      };
    },
    { catalog, settings, session, gallery },
  );

  await page.emulateMedia({ reducedMotion: "reduce" });
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(String(error)));
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");
  await expect(page.locator("#signal-host")).toHaveText("signal.example");
  await expect(page.locator("#host-status")).toHaveText("未连接");
  await page.addStyleTag({
    content: "*,*::before,*::after{animation:none!important;transition:none!important}",
  });
  await page.screenshot({
    path: testInfo.outputPath("connect-view.png"),
    fullPage: true,
    animations: "disabled",
  });

  await page.getByRole("button", { name: "设置" }).click();
  await expect(page.locator("#settings-form")).toBeVisible();
  await page.getByRole("button", { name: "设备墙" }).click();
  await expect(page.locator("#view-gallery")).toBeVisible();
  await page.getByRole("button", { name: "关于" }).click();
  await expect(page.locator("#view-about")).toBeVisible();
  expect(pageErrors).toEqual([]);
});
