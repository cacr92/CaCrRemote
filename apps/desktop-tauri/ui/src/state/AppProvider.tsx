import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { i18n, languageIndexFromSetting } from "../lib/i18n";
import { createTauriApi } from "../lib/tauri";
import type { TauriApi, TauriChannel } from "../lib/tauri";
import { fileStateLabel, remoteDropPoint, toArrayBuffer } from "../lib/format";
import { isValidLanPassword, normalizeLanPassword, parseConnectionLink, parseLanPort } from "../lib/lan";
import { diagnosticsErrorMessage, describeUpdate, updateStateView } from "../lib/update";
import type {
  AnnouncementItem,
  AnnouncementSelection,
  AnnouncementSnapshot,
  BuildInfo,
  FileBrowserEntry,
  FileBrowserReply,
  FileOperationSnapshot,
  FilePushSnapshot,
  FileTransferDto,
  GallerySnapshot,
  HostSnapshot,
  IdentityDto,
  LanStatus,
  LocalIdentity,
  RecentConnection,
  SessionSnapshot,
  SettingsDto,
  TrustedDeviceDto,
  UpdateCheckDto,
  UpdateStateDto,
} from "../lib/types";
import { AppContext } from "./AppContext";
import type { AppContextValue, FileBrowserState, GalleryDialog, ToastState } from "./AppContext";

function useSyncedRefInternal<T>(value: T) {
  const ref = useRef(value);
  useEffect(() => {
    ref.current = value;
  }, [value]);
  return ref;
}

const AUDIO_RATE = 48000;
const delay = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export function AppProvider({ api: apiProp, children }: { api?: TauriApi; children: ReactNode }) {
  const api = useMemo(() => apiProp ?? createTauriApi(), [apiProp]);

  const [languageTick, setLanguageTick] = useState(0);
  const bumpLanguage = useCallback(() => setLanguageTick((value) => value + 1), []);

  const [toast, setToast] = useState<ToastState>({ message: "", error: false, visible: false });
  const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const showToast = useCallback((message: string, isError = false) => {
    setToast({ message, error: isError, visible: true });
    if (toastTimerRef.current !== null) clearTimeout(toastTimerRef.current);
    toastTimerRef.current = setTimeout(() => {
      setToast((current) => ({ ...current, visible: false }));
    }, 2600);
  }, []);

  const sessionWindow = useMemo(
    () => new URLSearchParams(window.location.search).has("sessionWindow"),
    [],
  );
  const [view, setView] = useState("connect");
  const [ready, setReady] = useState(false);
  const [settings, setSettings] = useState<SettingsDto | null>(null);
  const [languageSelection, setLanguageSelection] = useState(10);
  const [saveStatus, setSaveStatus] = useState("");
  const [deviceId, setDeviceId] = useState("—");
  const [buildInfo, setBuildInfo] = useState<BuildInfo | null>(null);
  const settingsRef = useSyncedRefInternal(settings);
  const deviceIdRef = useSyncedRefInternal(deviceId);

  const [remoteId, setRemoteIdState] = useState("");
  const remoteIdRef = useRef("");
  const setRemoteId = useCallback((value: string) => {
    remoteIdRef.current = value;
    setRemoteIdState(value);
  }, []);
  const [idPassword, setIdPassword] = useState("");
  const idPasswordRef = useSyncedRefInternal(idPassword);
  const [idRemember, setIdRemember] = useState(false);
  const idRememberRef = useSyncedRefInternal(idRemember);

  const [session, setSession] = useState<SessionSnapshot | null>(null);
  const [connectBusy, setConnectBusy] = useState(false);
  const [controlEnabled, setControlEnabled] = useState(false);
  const [audioEnabled, setAudioEnabled] = useState(false);
  const [groupControl, setGroupControlState] = useState(false);
  const [wheelSensitivity, setWheelSensitivity] = useState(100);
  const [fileProgress, setFileProgress] = useState<FilePushSnapshot | null>(null);
  const controlRef = useSyncedRefInternal(controlEnabled);
  const audioRef = useSyncedRefInternal(audioEnabled);
  const sessionRef = useSyncedRefInternal(session);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const frameChannelRef = useRef<TauriChannel | null>(null);
  const audioChannelRef = useRef<TauriChannel | null>(null);
  const audioContextRef = useRef<AudioContext | null>(null);
  const audioTimeRef = useRef(0);
  const wheelLoadedRef = useRef(false);

  const [host, setHost] = useState<HostSnapshot | null>(null);
  // A service-managed host lives in another process; poll its status file.
  useEffect(() => {
    if (!host?.managed) return;
    const timer = setInterval(() => {
      void api
        .invoke<HostSnapshot>("host_snapshot")
        .then(setHost)
        .catch(() => undefined);
    }, 2000);
    return () => clearInterval(timer);
  }, [api, host?.managed]);
  const [lanAddress, setLanAddress] = useState("");
  const [lanPort, setLanPort] = useState("");
  const [lanPassword, setLanPassword] = useState("");
  const [lanRemember, setLanRemember] = useState(false);
  const [lanLink, setLanLink] = useState("");
  const [lan, setLan] = useState<LanStatus | null>(null);
  const [lanError, setLanError] = useState<string | null>(null);


  const [transfers, setTransfers] = useState<FileTransferDto[]>([]);
  const [announcements, setAnnouncements] = useState<AnnouncementSnapshot | null>(null);
  const [announcementSelection, setAnnouncementSelection] =
    useState<AnnouncementSelection>(null);
  const announcementSelectionRef = useSyncedRefInternal(announcementSelection);

  const [trustedDevices, setTrustedDevices] = useState<TrustedDeviceDto[] | null>(null);
  const [trustedError, setTrustedError] = useState<string | null>(null);
  const [recentConnections, setRecentConnections] = useState<RecentConnection[] | null>(null);
  const [recentError, setRecentError] = useState<string | null>(null);

  const [gallery, setGallery] = useState<GallerySnapshot | null>(null);
  const [galleryLivePreviews, setGalleryLivePreviews] = useState<Record<string, string>>({});
  const galleryRef = useSyncedRefInternal(gallery);
  const [galleryGroup, setGalleryGroupState] = useState("*");
  const galleryGroupRef = useSyncedRefInternal(galleryGroup);
  const [galleryDialog, setGalleryDialog] = useState<GalleryDialog>(null);
  const [galleryEditingDevice, setGalleryEditingDevice] = useState("");
  const [galleryEditingAssigned, setGalleryEditingAssigned] = useState<string[]>([]);
  const galleryEditingRef = useSyncedRefInternal(galleryEditingDevice);
  const gallerySequenceRef = useRef(0);
  const galleryAppliedRef = useRef(0);
  const galleryCapacitySyncingRef = useRef(false);
  const galleryCredentialsRef = useRef(new Map<string, string>());

  const [fileBrowser, setFileBrowser] = useState<FileBrowserState>({
    open: false,
    path: "",
    parent: "",
    entries: [],
    status: null,
    operationFiles: [],
    operationActive: false,
  });
  const fileBrowserRef = useSyncedRefInternal(fileBrowser);
  const fileBrowserGenerationRef = useRef(0);
  const fileBrowserListIdRef = useRef<number | null>(null);
  const fileOperationRef = useRef<string | null>(null);

  const [updateStatus, setUpdateStatus] = useState("");
  const [updateState, setUpdateState] = useState<UpdateStateDto | null>(null);
  const [updateInstallHidden, setUpdateInstallHidden] = useState(true);
  const [updateDownloadHidden, setUpdateDownloadHidden] = useState(true);
  const [updateCancelHidden, setUpdateCancelHidden] = useState(true);
  const updateEnvelopeRef = useRef("");
  const updateUrlRef = useRef("");
  const updatePollRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const listenersRef = useRef<Array<() => void>>([]);
  const disposedRef = useRef(false);
  // Filled in after their definitions; session stop needs both.
  const loadRecentConnectionsRef = useRef<() => Promise<void>>(async () => undefined);
  const loadGalleryRef = useRef<() => Promise<void>>(async () => undefined);

  // ---- settings -----------------------------------------------------------

  const saveSettings = useCallback(
    async (next: SettingsDto, successMessage?: string): Promise<boolean> => {
      try {
        await api.invoke("save_settings", { settings: next });
        setSettings(next);
        setSaveStatus(successMessage || i18n.t("已保存并生效。"));
        if (successMessage) showToast(successMessage);
        return true;
      } catch (error) {
        const message = i18n.t("保存设置失败，原设置保持不变。请检查日志。");
        setSaveStatus(message + " " + String(error));
        showToast(message, true);
        return false;
      }
    },
    [api, showToast],
  );

  const changeLanguage = useCallback(
    async (setting: number) => {
      setLanguageSelection(setting);
      const index = languageIndexFromSetting(setting);
      if (index < 0) i18n.followSystem();
      else i18n.setLanguage(index);
      bumpLanguage();
      const current = settingsRef.current;
      if (!current) return;
      await saveSettings({ ...current, languageSetting: setting });
    },
    [bumpLanguage, saveSettings, settingsRef],
  );

  // ---- session ------------------------------------------------------------

  const applyFileProgress = useCallback((progress: FilePushSnapshot | null) => {
    if (!progress || !progress.name || progress.status === "idle") {
      setFileProgress(null);
    } else {
      setFileProgress(progress);
    }
  }, []);

  const cancelListing = useCallback(async () => {
    const requestId = fileBrowserListIdRef.current;
    fileBrowserListIdRef.current = null;
    if (requestId === null) return;
    try {
      await api.invoke("session_file_browser", {
        request: { operation: "list_cancel", request_id: requestId },
      });
    } catch {
      // The listing is already gone.
    }
  }, [api]);

  const closeFileBrowser = useCallback(() => {
    fileBrowserGenerationRef.current += 1;
    void cancelListing();
    setFileBrowser((current) => ({
      ...current,
      open: false,
      path: "",
      parent: "",
      entries: [],
      status: null,
    }));
  }, [cancelListing]);

  const applySessionSnapshot = useCallback(
    (snapshot: SessionSnapshot | null) => {
      if (!snapshot) return;
      setSession(snapshot);
      if (snapshot.signal !== "connected") {
        wheelLoadedRef.current = false;
      } else if (!wheelLoadedRef.current) {
        wheelLoadedRef.current = true;
        api
          .invoke<number>("wheel_sensitivity")
          .then((value) => setWheelSensitivity(value))
          .catch(() => {
            wheelLoadedRef.current = false;
          });
      }
      if (snapshot.signal !== "connected" && fileBrowserRef.current.open) {
        closeFileBrowser();
      }
    },
    [api, closeFileBrowser, fileBrowserRef],
  );

  const playPcm = useCallback((buffer: ArrayBuffer) => {
    const samples = new Int16Array(buffer);
    if (!samples.length) return;
    if (typeof AudioContext === "undefined") return;
    if (!audioContextRef.current || audioContextRef.current.state === "closed") {
      audioContextRef.current = new AudioContext({ sampleRate: AUDIO_RATE });
      audioTimeRef.current = 0;
    }
    const context = audioContextRef.current;
    if (context.state === "suspended") void context.resume();
    const audioBuffer = context.createBuffer(1, samples.length, AUDIO_RATE);
    const channel = audioBuffer.getChannelData(0);
    for (let index = 0; index < samples.length; index += 1) {
      channel[index] = samples[index] / 32768;
    }
    const source = context.createBufferSource();
    source.buffer = audioBuffer;
    source.connect(context.destination);
    const now = context.currentTime;
    if (audioTimeRef.current < now + 0.02 || audioTimeRef.current > now + 0.5) {
      audioTimeRef.current = now + 0.05;
    }
    source.start(audioTimeRef.current);
    audioTimeRef.current += audioBuffer.duration;
  }, []);

  const subscribeFrames = useCallback(async () => {
    const channel = api.createChannel((payload) => {
      const canvas = canvasRef.current;
      if (!canvas) return;
      const buffer = toArrayBuffer(payload);
      if (!buffer || buffer.byteLength < 8) return;
      const view = new DataView(buffer);
      const width = view.getUint32(0, true);
      const height = view.getUint32(4, true);
      if (!width || !height) return;
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
      const pixels = new Uint8ClampedArray(buffer, 8);
      const context = canvas.getContext("2d");
      if (context) context.putImageData(new ImageData(pixels, width, height), 0, 0);
    });
    if (!channel) return;
    frameChannelRef.current = channel;
    await api.invoke("subscribe_frames", { channel });
  }, [api]);

  const subscribeAudio = useCallback(async () => {
    const channel = api.createChannel((payload) => {
      const buffer = toArrayBuffer(payload);
      if (buffer) playPcm(buffer);
    });
    if (!channel) return;
    audioChannelRef.current = channel;
    await api.invoke("subscribe_audio", { channel });
  }, [api, playPcm]);

  const connectSession = useCallback(async () => {
    const id = remoteIdRef.current.trim();
    if (!id) {
      showToast(i18n.t("设备 ID"), true);
      return;
    }
    const credential = idPasswordRef.current.trim();
    setConnectBusy(true);
    try {
      await subscribeFrames();
      await subscribeAudio();
      applySessionSnapshot(
        await api.invoke<SessionSnapshot>("start_session", {
          remoteId: credential ? `${id}@${credential}` : id,
          remember: idRememberRef.current,
        }),
      );
      await api.invoke("session_set_control", { enabled: controlRef.current });
      await api.invoke("session_set_audio", { enabled: audioRef.current });
      canvasRef.current?.focus();
    } catch (error) {
      showToast(String(error), true);
    } finally {
      setConnectBusy(false);
    }
  }, [api, applySessionSnapshot, audioRef, controlRef, showToast, subscribeAudio, subscribeFrames]);

  // A session window connects to the device the wall opened it for.
  const pendingConnectedRef = useRef(false);
  useEffect(() => {
    if (!sessionWindow || !ready || pendingConnectedRef.current) return;
    pendingConnectedRef.current = true;
    void (async () => {
      try {
        await subscribeFrames();
        await subscribeAudio();
        const snapshot = await api.invoke<SessionSnapshot | null>("session_connect_pending");
        if (snapshot) applySessionSnapshot(snapshot);
      } catch (error) {
        showToast(String(error), true);
      }
    })();
  }, [api, applySessionSnapshot, ready, sessionWindow, showToast, subscribeAudio, subscribeFrames]);

  const stopSession = useCallback(async () => {
    try {
      await api.invoke("session_set_control", { enabled: false });
      await api.invoke("session_set_audio", { enabled: false });
      await api.invoke("stop_session");
      frameChannelRef.current = null;
      audioTimeRef.current = 0;
      if (audioContextRef.current) void audioContextRef.current.suspend();
      await loadRecentConnectionsRef.current();
      await loadGalleryRef.current();
      const context = canvasRef.current?.getContext("2d");
      if (context) context.clearRect(0, 0, 100000, 100000);
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, showToast]);

  const setControl = useCallback(
    (enabled: boolean) => {
      setControlEnabled(enabled);
      if (enabled) canvasRef.current?.focus();
      api.invoke("session_set_control", { enabled }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  const setAudio = useCallback(
    (enabled: boolean) => {
      setAudioEnabled(enabled);
      api.invoke("session_set_audio", { enabled }).catch((error) => {
        showToast(String(error), true);
      });
      if (enabled && audioContextRef.current) void audioContextRef.current.resume();
    },
    [api, showToast],
  );

  const setGroupControl = useCallback(
    (enabled: boolean) => {
      setGroupControlState(enabled);
      api.invoke<boolean>("session_set_group_control", { enabled }).then(setGroupControlState).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  useEffect(() => {
    if (session?.signal !== "connected") {
      setGroupControlState(false);
      return;
    }
    api
      .invoke<boolean>("session_group_control")
      .then(setGroupControlState)
      .catch(() => undefined);
  }, [api, session?.signal]);

  const setMicrophone = useCallback(
    (enabled: boolean) => {
      api
        .invoke<SessionSnapshot>("session_set_microphone", { enabled })
        .then(applySessionSnapshot)
        .catch((error) => {
          showToast(String(error), true);
        });
    },
    [api, applySessionSnapshot, showToast],
  );

  const saveWheelSensitivity = useCallback(
    async (percent: number): Promise<boolean> => {
      try {
        await api.invoke("save_wheel_sensitivity", { percent });
        setWheelSensitivity(percent);
        return true;
      } catch (error) {
        showToast(String(error), true);
        return false;
      }
    },
    [api, showToast],
  );

  const selectDisplay = useCallback(
    (index: number) => {
      api.invoke("session_select_display", { index }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  const changeResolution = useCallback(
    (index: number) => {
      const snapshot = sessionRef.current;
      const modes = snapshot?.displayResolution?.modes ?? [];
      const mode = modes[index];
      if (!mode || !snapshot) return;
      api
        .invoke("session_resolution", {
          display: snapshot.display,
          width: mode.width,
          height: mode.height,
        })
        .catch((error) => showToast(String(error), true));
    },
    [api, sessionRef, showToast],
  );

  const changeVideoSettings = useCallback(
    (quality: number, frameRate: number, preference: number) => {
      api.invoke("session_video_settings", { quality, frameRate, preference }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  const togglePrivacy = useCallback(
    (relock: boolean) => {
      api.invoke("session_toggle_privacy", { relock }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  const dismissPrivacyUnlock = useCallback(() => {
    api.invoke("session_dismiss_privacy_unlock").catch(() => undefined);
  }, [api]);

  // ---- host ---------------------------------------------------------------

  const startHost = useCallback(async () => {
    try {
      setHost(await api.invoke<HostSnapshot>("start_host", { fps: 60 }));
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, showToast]);

  const stopHost = useCallback(async () => {
    try {
      await api.invoke("stop_host");
      setHost(await api.invoke<HostSnapshot>("host_snapshot"));
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, showToast]);

  // ---- LAN / IP direct ----------------------------------------------------

  const lanStatus = useCallback(async () => {
    try {
      setLan(await api.invoke<LanStatus>("lan_status"));
      setLanError(null);
    } catch (error) {
      setLanError(String(error));
    }
  }, [api]);

  const lanUpdate = useCallback(
    async (
      port: number,
      listenAll: boolean,
      accepting: boolean,
      password: string | null,
    ): Promise<boolean> => {
      try {
        setLan(
          await api.invoke<LanStatus>("lan_update", {
            port,
            listenAll,
            accepting,
            password,
          }),
        );
        setLanError(null);
        return true;
      } catch (error) {
        setLanError(String(error));
        showToast(String(error), true);
        return false;
      }
    },
    [api, showToast],
  );

  const lanNewpassword = useCallback(async () => {
    try {
      setLan(await api.invoke<LanStatus>("lan_new_password"));
      setLanError(null);
      // The password may take a moment to become active; poll until it is ready.
      for (let attempt = 0; attempt < 20; attempt += 1) {
        const snapshot = await api.invoke<LanStatus>("lan_status");
        setLan(snapshot);
        if (!snapshot.passwordPending) return;
        await delay(500);
      }
    } catch (error) {
      setLanError(String(error));
      showToast(String(error), true);
    }
  }, [api, showToast]);

  const connectLan = useCallback(async () => {
    // A link (cacr://host:port?p=...) bundles all three fields; it wins when set.
    const link = lanLink.trim();
    const target = link ? parseConnectionLink(link) : null;
    if (link && !target) {
      showToast(i18n.t("连接链接无效，请检查后重试。"), true);
      return;
    }
    const address = target ? target.address : lanAddress.trim();
    if (!address) {
      showToast(i18n.t("填写主机名或 IPv4 地址，不含协议和路径"), true);
      return;
    }
    const port = target ? target.port : parseLanPort(lanPort);
    if (port === null) {
      showToast(i18n.t("请输入 1–65535 之间的整数端口。"), true);
      return;
    }
    const password = target ? target.password : normalizeLanPassword(lanPassword);
    // An empty field reuses the password the backend saved for this endpoint.
    if (!target && password && !isValidLanPassword(password)) {
      showToast(i18n.t("密码必须为 6 位英文字母或数字。"), true);
      return;
    }
    setConnectBusy(true);
    try {
      await subscribeFrames();
      await subscribeAudio();
      applySessionSnapshot(
        await api.invoke<SessionSnapshot>("connect_lan", {
          address,
          port,
          password,
          remember: lanRemember,
        }),
      );
      await api.invoke("session_set_control", { enabled: controlRef.current });
      await api.invoke("session_set_audio", { enabled: audioRef.current });
      canvasRef.current?.focus();
    } catch (error) {
      showToast(String(error), true);
    } finally {
      setConnectBusy(false);
    }
  }, [
    api,
    applySessionSnapshot,
    audioRef,
    controlRef,
    lanAddress,
    lanPassword,
    lanPort,
    lanLink,
    lanRemember,
    showToast,
    subscribeAudio,
    subscribeFrames,
  ]);

  const selectLanRecent = useCallback((address: string, port: number) => {
    setLanAddress(address);
    setLanPort(String(port));
  }, []);

  // ---- announcements ------------------------------------------------------

  const updateSelection = useCallback((selection: AnnouncementSelection) => {
    announcementSelectionRef.current = selection;
    setAnnouncementSelection(selection);
  }, [announcementSelectionRef]);

  const applyAnnouncements = useCallback(
    (snapshot: AnnouncementSnapshot | null) => {
      if (!snapshot) return;
      setAnnouncements(snapshot);
      const selection = announcementSelectionRef.current;
      if (
        selection &&
        !(snapshot.items || []).some(
          (item) => item.id === selection.id && item.revision === selection.revision,
        )
      ) {
        updateSelection(null);
      }
    },
    [announcementSelectionRef, updateSelection],
  );

  const selectAnnouncement = useCallback(
    (item: AnnouncementItem) => {
      const current = announcementSelectionRef.current;
      const same =
        current !== null && current.id === item.id && current.revision === item.revision;
      updateSelection(same ? null : { id: item.id, revision: item.revision });
      if (!same && !item.read) {
        api
          .invoke<AnnouncementSnapshot>("announcement_read", {
            id: item.id,
            revision: item.revision,
          })
          .then(applyAnnouncements)
          .catch((error) => showToast(String(error), true));
      }
    },
    [announcementSelectionRef, api, applyAnnouncements, showToast, updateSelection],
  );

  const dismissAnnouncement = useCallback(
    (item: AnnouncementItem) => {
      if (!window.confirm(i18n.t("删除这条公告？"))) return;
      const current = announcementSelectionRef.current;
      if (current && current.id === item.id) updateSelection(null);
      api
        .invoke<AnnouncementSnapshot>("announcement_dismiss", {
          id: item.id,
          revision: item.revision,
        })
        .then(applyAnnouncements)
        .catch(() => showToast(i18n.t("无法删除这条公告，请重试。"), true));
    },
    [announcementSelectionRef, api, applyAnnouncements, showToast, updateSelection],
  );

  const refreshAnnouncements = useCallback(
    async (command: string) => {
      try {
        applyAnnouncements(await api.invoke<AnnouncementSnapshot>(command));
      } catch (error) {
        showToast(String(error), true);
      }
    },
    [api, applyAnnouncements, showToast],
  );

  // ---- trusted devices and recent connections ----------------------------

  const loadTrustedDevices = useCallback(async () => {
    try {
      const devices = await api.invoke<TrustedDeviceDto[]>("trusted_devices");
      setTrustedDevices(devices);
      setTrustedError(null);
    } catch (error) {
      setTrustedDevices([]);
      setTrustedError(String(error));
    }
  }, [api]);

  const removeTrustedDevice = useCallback(
    async (publicKey: string) => {
      if (!window.confirm(i18n.t("移除信任") + "?")) return;
      try {
        await api.invoke("remove_trusted_device", { publicKey });
        await loadTrustedDevices();
      } catch (error) {
        showToast(i18n.t("操作失败") + " " + String(error), true);
      }
    },
    [api, loadTrustedDevices, showToast],
  );

  const loadRecentConnections = useCallback(async () => {
    try {
      setRecentConnections(await api.invoke<RecentConnection[]>("recent_connections"));
      setRecentError(null);
    } catch (error) {
      setRecentConnections([]);
      setRecentError(String(error));
    }
  }, [api]);

  const connectRecent = useCallback(
    (id: string) => {
      setRemoteId(id);
      void connectSession();
    },
    [connectSession, setRemoteId],
  );

  const removeRecent = useCallback(
    async (id: string) => {
      if (!window.confirm(i18n.t("删除") + "?")) return;
      try {
        await api.invoke("remove_recent_connection", { remoteId: id });
        await loadRecentConnections();
      } catch (error) {
        showToast(i18n.t("操作失败") + " " + String(error), true);
      }
    },
    [api, loadRecentConnections, showToast],
  );

  // ---- gallery ------------------------------------------------------------

  const galleryInvoke = useCallback(
    async (command: string, args?: Record<string, unknown>): Promise<GallerySnapshot> => {
      const sequence = ++gallerySequenceRef.current;
      const snapshot = await api.invoke<GallerySnapshot>(command, args);
      if (sequence > galleryAppliedRef.current) {
        galleryAppliedRef.current = sequence;
        setGallery(snapshot);
      }
      return snapshot;
    },
    [api],
  );

  const loadGallery = useCallback(async () => {
    try {
      await galleryInvoke("gallery_snapshot");
    } catch (error) {
      showToast(String(error), true);
    }
  }, [galleryInvoke, showToast]);

  const setGalleryGroup = useCallback(
    (group: string) => {
      galleryGroupRef.current = group;
      setGalleryGroupState(group);
    },
    [galleryGroupRef],
  );

  const gallerySelect = useCallback(
    (id: string, selected: boolean) => {
      galleryInvoke("gallery_select", { remoteId: id, selected }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [galleryInvoke, showToast],
  );

  const gallerySwap = useCallback(
    (source: string, target: string, visibleIds: string[]) => {
      if (!source || source === target) return;
      galleryInvoke("gallery_swap", { source, target, visibleIds }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [galleryInvoke, showToast],
  );

  const syncGalleryCapacity = useCallback(
    (capacity: number, count: number) => {
      if (!galleryRef.current || galleryCapacitySyncingRef.current) return;
      if (capacity === galleryRef.current.capacity) return;
      galleryCapacitySyncingRef.current = true;
      galleryInvoke("gallery_capacity", { capacity, count })
        .catch((error) => showToast(String(error), true))
        .finally(() => {
          galleryCapacitySyncingRef.current = false;
        });
    },
    [galleryInvoke, galleryRef, showToast],
  );

  const galleryChangePage = useCallback(
    async (delta: number): Promise<void> => {
      const current = galleryRef.current;
      if (!current) return;
      try {
        await galleryInvoke("gallery_page", {
          page: Math.max(0, current.page + delta),
        });
      } catch (error) {
        showToast(String(error), true);
      }
    },
    [galleryInvoke, galleryRef, showToast],
  );

  const gallerySelectAll = useCallback(
    (visibleIds: string[], allSelected: boolean) => {
      galleryInvoke("gallery_select_all", {
        remoteIds: visibleIds,
        selected: !allSelected,
      }).catch((error) => showToast(String(error), true));
    },
    [galleryInvoke, showToast],
  );

  const galleryStreamChanged = useCallback(
    (resolution: number, frameRate: number, bandwidth: number) => {
      galleryInvoke("gallery_stream", { resolution, frameRate, bandwidth })
        .then(() => api.invoke("apply_wall_previews"))
        .catch((error) => {
          showToast(String(error), true);
        });
    },
    [api, galleryInvoke, showToast],
  );

  // Live frames from wall sessions; ordinary connections are not polled.
  useEffect(() => {
    if (sessionWindow || view !== "gallery" || !gallery?.members.length) return;
    let disposed = false;
    const poll = () => {
      api
        .invoke<Record<string, string>>("gallery_previews")
        .then((previews) => {
          if (!disposed) setGalleryLivePreviews(previews || {});
        })
        .catch(() => undefined);
    };
    poll();
    const timer = setInterval(poll, 2000);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  }, [api, gallery?.members.length, sessionWindow, view]);

  const removeGalleryDevice = useCallback(
    (id: string, inGroup: boolean) => {
      if (!window.confirm(i18n.t(inGroup ? "从当前分组移除此设备？" : "删除") + "?")) return;
      const command = inGroup ? "gallery_remove" : "gallery_forget";
      const args = inGroup ? { remoteId: id, group: galleryGroupRef.current } : { remoteId: id };
      galleryInvoke(command, args).catch((error) => {
        showToast(String(error), true);
      });
    },
    [galleryGroupRef, galleryInvoke, showToast],
  );

  const openSessionWindowFor = useCallback(
    (id: string) => {
      const member = galleryRef.current?.members.find((entry) => entry.id === id);
      api
        .invoke<string>("open_session_window", {
          remoteId: id,
          credential: galleryCredentialsRef.current.get(id) ?? "",
          endpoint: member?.endpoint ?? null,
        })
        .catch((error) => {
          showToast(String(error), true);
        });
    },
    [api, galleryRef, showToast],
  );

  const connectGalleryDevice = useCallback(
    (id: string) => openSessionWindowFor(id),
    [openSessionWindowFor],
  );

  const connectGalleryDevices = useCallback(
    (ids: string[]) => ids.forEach(openSessionWindowFor),
    [openSessionWindowFor],
  );

  const closeGalleryDevices = useCallback(
    (ids: string[]) => {
      api.invoke<number>("sessions_close", { remoteIds: ids }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  const setAllAudio = useCallback(
    (enabled: boolean) => {
      api.invoke<number>("sessions_set_audio", { enabled }).catch((error) => {
        showToast(String(error), true);
      });
    },
    [api, showToast],
  );

  const distributeFiles = useCallback(async () => {
    try {
      const selected = await api.invoke<string | string[] | null>("plugin:dialog|open", {
        options: { directory: false, multiple: true, title: i18n.t("选择要分发的文件") },
      });
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
      if (!paths.length) return;
      const queued = await api.invoke<number>("sessions_queue_files", { paths });
      showToast(
        queued ? `${i18n.t("分发文件")}: ${queued}` : i18n.t("没有已连接的会话"),
        !queued,
      );
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, showToast]);

  const openGalleryAdd = useCallback(async () => {
    await loadRecentConnections();
    setGalleryDialog("add");
  }, [loadRecentConnections]);

  const confirmGalleryAdd = useCallback(
    async (raw: string, credential: string, group: string, picked: string[]): Promise<boolean> => {
      if (!raw && !picked.length) {
        showToast(i18n.t("设备 ID"), true);
        return false;
      }
      try {
        if (raw) {
          const id = /^\d{9}$/.test(raw)
            ? raw
            : await api.invoke<string>("gallery_register_endpoint", { endpoint: raw });
          await galleryInvoke("gallery_add", { remoteId: id, group });
          if (credential) galleryCredentialsRef.current.set(id, credential);
        }
        if (picked.length) {
          await galleryInvoke("gallery_add_many", { remoteIds: picked, group });
        }
        return true;
      } catch (error) {
        showToast(String(error), true);
        return false;
      }
    },
    [api, galleryInvoke, showToast],
  );

  const openGalleryGroup = useCallback((id: string, assigned: string[]) => {
    setGalleryEditingDevice(id);
    setGalleryEditingAssigned(assigned);
    setGalleryDialog("group");
  }, []);

  const saveGalleryGroup = useCallback(
    async (names: string[]): Promise<boolean> => {
      const id = galleryEditingRef.current;
      if (!id) return false;
      try {
        await galleryInvoke("gallery_set_groups", {
          remoteId: id,
          groups: names,
          extraReserved: [],
        });
        return true;
      } catch (error) {
        showToast(String(error), true);
        return false;
      }
    },
    [galleryEditingRef, galleryInvoke, showToast],
  );

  const openGalleryRename = useCallback(() => {
    const group = galleryGroupRef.current;
    if (group === "*" || group === "") return;
    setGalleryDialog("rename");
  }, [galleryGroupRef]);

  const saveGalleryRename = useCallback(
    async (name: string): Promise<boolean> => {
      const group = galleryGroupRef.current;
      if (group === "*" || group === "") return false;
      try {
        await galleryInvoke("gallery_rename_group", {
          oldName: group,
          newName: name,
          extraReserved: [],
        });
        setGalleryGroup(name);
        return true;
      } catch (error) {
        showToast(String(error), true);
        return false;
      }
    },
    [galleryGroupRef, galleryInvoke, setGalleryGroup, showToast],
  );

  const deleteGalleryGroup = useCallback(() => {
    const group = galleryGroupRef.current;
    if (group === "*" || group === "") return;
    if (!window.confirm(i18n.t("删除分组") + " " + group + "?")) return;
    setGalleryGroup("*");
    galleryInvoke("gallery_delete_group", { name: group }).catch((error) => {
      showToast(String(error), true);
    });
  }, [galleryGroupRef, galleryInvoke, setGalleryGroup, showToast]);

  const closeGalleryDialog = useCallback(() => setGalleryDialog(null), []);

  // ---- remote file browser ------------------------------------------------

  const renderOperation = useCallback((snapshot: FileOperationSnapshot) => {
    const files = Array.isArray(snapshot.files) ? snapshot.files : [];
    setFileBrowser((current) => ({
      ...current,
      status: [fileStateLabel(snapshot.state, i18n.t), String(files.length)]
        .filter(Boolean)
        .join(" · "),
      operationFiles: files,
      operationActive: fileOperationRef.current !== null,
    }));
  }, []);

  const pollOperation = useCallback(
    async (operationId: string) => {
      try {
        while (fileOperationRef.current === operationId) {
          const snapshot = await api.invoke<FileOperationSnapshot>("session_file_browser", {
            request: { operation: "status", operation_id: operationId },
          });
          if (["completed", "failed", "cancelled"].includes(snapshot.state)) {
            if (fileOperationRef.current === operationId) fileOperationRef.current = null;
            renderOperation(snapshot);
            return;
          }
          renderOperation(snapshot);
          await delay(300);
        }
      } catch (error) {
        fileOperationRef.current = null;
        setFileBrowser((current) => ({ ...current, operationActive: false }));
        showToast(String(error), true);
      }
    },
    [api, renderOperation, showToast],
  );

  const startFileOperation = useCallback(
    async (operation: string, paths: string[], destination: string) => {
      const operationId = Date.now().toString(36) + Math.random().toString(36).slice(2);
      try {
        await api.invoke("session_file_browser", {
          request: { operation, operation_id: operationId, paths, destination },
        });
      } catch (error) {
        showToast(String(error), true);
        return;
      }
      fileOperationRef.current = operationId;
      setFileBrowser((current) => ({ ...current, operationActive: true }));
      await pollOperation(operationId);
    },
    [api, pollOperation, showToast],
  );

  const readListing = useCallback(
    (path: string) => {
      void (async () => {
        const generation = ++fileBrowserGenerationRef.current;
        await cancelListing();
        try {
          const started = await api.invoke<FileBrowserReply>("session_file_browser", {
            request: { operation: "list", path },
          });
          if (generation !== fileBrowserGenerationRef.current) return;
          fileBrowserListIdRef.current = started.request_id ?? null;
          let reply: FileBrowserReply | null = null;
          for (let attempt = 0; attempt < 50; attempt += 1) {
            await delay(100);
            if (generation !== fileBrowserGenerationRef.current) return;
            const current = await api.invoke<FileBrowserReply>("session_file_browser", {
              request: { operation: "list_result", request_id: started.request_id },
            });
            if (current.state === "pending") continue;
            reply = current;
            break;
          }
          if (!reply) throw new Error("FILE_REQUEST_TIMEOUT");
          fileBrowserListIdRef.current = null;
          if (reply.ok !== true) throw new Error(reply.error || "directory_unavailable");
          let entries: FileBrowserEntry[] = Array.isArray(reply.entries) ? reply.entries : [];
          while (reply.next_offset !== null && reply.next_offset !== undefined) {
            reply = await api.invoke<FileBrowserReply>("session_file_browser", {
              request: {
                operation: "list_result",
                request_id: started.request_id,
                offset: reply.next_offset,
              },
            });
            entries = entries.concat(Array.isArray(reply.entries) ? reply.entries : []);
          }
          setFileBrowser((current) => ({
            ...current,
            path: reply?.path || "",
            parent: reply?.parent || "",
            entries,
            status: null,
          }));
        } catch (error) {
          setFileBrowser((current) => ({ ...current, status: String(error) }));
        }
      })();
    },
    [api, cancelListing],
  );

  const openFileBrowser = useCallback(() => {
    setFileBrowser((current) => ({
      ...current,
      open: true,
      operationFiles: fileOperationRef.current === null ? [] : current.operationFiles,
    }));
    readListing("");
  }, [readListing]);

  const downloadEntry = useCallback(
    async (path: string) => {
      try {
        const destination = await api.invoke<string | null>("plugin:dialog|open", {
          options: { directory: true, multiple: false, title: i18n.t("选择保存目录") },
        });
        if (typeof destination !== "string" || !destination) return;
        await startFileOperation("download", [path], destination);
      } catch (error) {
        showToast(String(error), true);
      }
    },
    [api, showToast, startFileOperation],
  );

  const uploadFiles = useCallback(async () => {
    const path = fileBrowserRef.current.path;
    if (!path || path === "@roots") return;
    try {
      const selected = await api.invoke<string | string[] | null>("plugin:dialog|open", {
        options: { directory: false, multiple: true, title: i18n.t("选择要上传的文件") },
      });
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
      if (!paths.length) return;
      await startFileOperation("upload", paths, path);
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, fileBrowserRef, showToast, startFileOperation]);

  const cancelFileOperation = useCallback(async () => {
    const operationId = fileOperationRef.current;
    if (!operationId) return;
    fileOperationRef.current = null;
    setFileBrowser((current) => ({ ...current, operationActive: false }));
    try {
      renderOperation(
        await api.invoke<FileOperationSnapshot>("session_file_browser", {
          request: { operation: "cancel", operation_id: operationId },
        }),
      );
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, renderOperation, showToast]);

  // ---- update and diagnostics --------------------------------------------

  const stopUpdatePoll = useCallback(() => {
    if (updatePollRef.current !== null) {
      clearInterval(updatePollRef.current);
      updatePollRef.current = null;
    }
  }, []);

  const applyUpdateState = useCallback(
    (state: UpdateStateDto) => {
      setUpdateState(state);
      const viewState = updateStateView(state, i18n.t);
      if (viewState.text !== null) setUpdateStatus(viewState.text);
      setUpdateCancelHidden(viewState.cancelHidden);
      if (viewState.stopPolling) stopUpdatePoll();
    },
    [stopUpdatePoll],
  );

  const startUpdatePoll = useCallback(() => {
    stopUpdatePoll();
    updatePollRef.current = setInterval(() => {
      api
        .invoke<UpdateStateDto>("update_state")
        .then(applyUpdateState)
        .catch(() => stopUpdatePoll());
    }, 500);
  }, [api, applyUpdateState, stopUpdatePoll]);

  const checkUpdate = useCallback(async () => {
    setUpdateStatus(i18n.t("正在检查更新…"));
    setUpdateInstallHidden(true);
    setUpdateDownloadHidden(true);
    try {
      const result = await api.invoke<UpdateCheckDto>("update_check");
      const described = describeUpdate(result, i18n.t);
      setUpdateStatus(described.text);
      updateEnvelopeRef.current = described.envelope;
      updateUrlRef.current = described.url;
      setUpdateInstallHidden(described.installHidden);
      setUpdateDownloadHidden(described.downloadHidden);
    } catch (error) {
      setUpdateStatus(String(error));
    }
  }, [api]);

  const installUpdate = useCallback(async () => {
    if (!updateEnvelopeRef.current) return;
    try {
      const started = await api.invoke<boolean>("update_start", {
        envelope: updateEnvelopeRef.current,
      });
      if (!started) {
        showToast(i18n.t("此安装不支持应用内更新，请从发布页下载。"), true);
        return;
      }
      setUpdateInstallHidden(true);
      applyUpdateState(await api.invoke<UpdateStateDto>("update_state"));
      startUpdatePoll();
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, applyUpdateState, showToast, startUpdatePoll]);

  const cancelUpdate = useCallback(async () => {
    try {
      await api.invoke("update_cancel");
      const state = await api.invoke<UpdateStateDto>("update_state");
      applyUpdateState(state);
      if (state.state === "idle") setUpdateStatus(i18n.t("更新已取消"));
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, applyUpdateState, showToast]);

  const openUpdateDownload = useCallback(() => {
    if (!updateUrlRef.current) return;
    void api.invoke("open_url", { url: updateUrlRef.current });
  }, [api]);

  const exportDiagnostics = useCallback(async () => {
    try {
      const defaultPath = await api.invoke<string>("diagnostic_file_name");
      const destination = await api.invoke<string | null>("plugin:dialog|save", {
        options: { defaultPath },
      });
      if (!destination) return;
      try {
        await api.invoke("export_diagnostics", { destination });
        showToast(i18n.t("诊断日志已导出，请将 ZIP 附到 GitHub Issue。"));
      } catch (error) {
        showToast(diagnosticsErrorMessage(String(error), i18n.t), true);
      }
    } catch (error) {
      showToast(String(error), true);
    }
  }, [api, showToast]);

  const openUrl = useCallback(
    (url: string) => {
      api.invoke("open_url", { url }).catch(() => undefined);
    },
    [api],
  );

  const copyDeviceId = useCallback(async () => {
    try {
      await navigator.clipboard.writeText(deviceIdRef.current);
      showToast(i18n.t("已复制到剪贴板"));
    } catch (error) {
      showToast(String(error), true);
    }
  }, [deviceIdRef, showToast]);

  // ---- bootstrap ----------------------------------------------------------

  loadRecentConnectionsRef.current = loadRecentConnections;
  loadGalleryRef.current = loadGallery;

  const sendDroppedFiles = useCallback(
    (payload: unknown) => {
      const drop = (payload ?? {}) as {
        paths?: string[];
        position?: { x: number; y: number };
      };
      const paths = Array.isArray(drop.paths) ? drop.paths : [];
      const current = sessionRef.current;
      if (!paths.length || !current || current.signal !== "connected") return;
      const queueFiles = () => {
        api
          .invoke<number>("session_files", { paths })
          .then((queued) => {
            if (!queued) showToast(i18n.t("未连接"), true);
          })
          .catch((error) => showToast(String(error), true));
      };
      if (drop.position) {
        const scale = window.devicePixelRatio || 1;
        const clientX = drop.position.x / scale;
        const clientY = drop.position.y / scale;
        const canvas = canvasRef.current;
        if (!canvas || document.elementFromPoint(clientX, clientY) !== canvas) return;
        // Only the macOS host resolves a Finder window at the drop point.
        const display =
          current.hostPlatform === "macos"
            ? current.displays.find((entry) => entry.index === current.display)
            : undefined;
        const point = display
          ? remoteDropPoint(clientX, clientY, canvas.getBoundingClientRect(), display)
          : null;
        if (point) {
          const operationId = Date.now().toString(36) + Math.random().toString(36).slice(2);
          void (async () => {
            try {
              await api.invoke("session_file_browser", {
                request: {
                  operation: "copy_to_point",
                  operation_id: operationId,
                  paths,
                  x: point.x,
                  y: point.y,
                },
              });
            } catch {
              // Older hosts can only deliver to their default destination.
              queueFiles();
              return;
            }
            fileOperationRef.current = operationId;
            setFileBrowser((state) => ({ ...state, operationActive: true }));
            await pollOperation(operationId);
          })();
          return;
        }
      }
      queueFiles();
    },
    [api, pollOperation, sessionRef, showToast],
  );

  const selectView = useCallback(
    (name: string) => {
      setView(name);
      if (name === "gallery") void loadGallery();
    },
    [loadGallery],
  );

  useEffect(() => {
    disposedRef.current = false;
    const pending: Array<() => void> = [];
    const listen = async <T,>(event: string, handler: (payload: T) => void) => {
      const unlisten = await api.listen<T>(event, (message) => handler(message.payload));
      if (disposedRef.current) unlisten();
      else pending.push(unlisten);
    };
    listenersRef.current = pending;

    void (async () => {
      if (!api.available) {
        showToast("Tauri API unavailable", true);
        setReady(true);
        return;
      }
      try {
        const catalog = await api.invoke<string>("localization_catalog");
        i18n.load(catalog);
        i18n.followSystem();
        bumpLanguage();

        const [
          loadedSettings,
          identity,
          localIdentity,
          info,
          snapshot,
          hostSnapshot,
          announcementsSnapshot,
          transfersSnapshot,
          fileProgressSnapshot,
          gallerySnapshot,
        ] = await Promise.all([
          api.invoke<SettingsDto>("settings"),
          api.invoke<IdentityDto | null>("identity"),
          api.invoke<LocalIdentity>("local_identity"),
          api.invoke<BuildInfo>("build_info"),
          api.invoke<SessionSnapshot>("session_snapshot"),
          api.invoke<HostSnapshot>("host_snapshot"),
          api.invoke<AnnouncementSnapshot>("announcements"),
          api.invoke<FileTransferDto[]>("file_transfers"),
          api.invoke<FilePushSnapshot>("session_file_progress"),
          api.invoke<GallerySnapshot>("gallery_snapshot"),
        ]);
        if (disposedRef.current) return;

        setSettings(loadedSettings);
        setLanguageSelection(loadedSettings.languageSetting);
        const languageIndex = languageIndexFromSetting(loadedSettings.languageSetting);
        if (languageIndex >= 0) i18n.setLanguage(languageIndex);
        else i18n.followSystem();
        bumpLanguage();
        setDeviceId(
          localIdentity && localIdentity.registered
            ? localIdentity.deviceId
            : identity && identity.device_id
              ? identity.device_id
              : "—",
        );
        applySessionSnapshot(snapshot);
        applyFileProgress(fileProgressSnapshot);
        setHost(hostSnapshot);
        applyAnnouncements(announcementsSnapshot);
        setTransfers(transfersSnapshot || []);
        galleryAppliedRef.current = ++gallerySequenceRef.current;
        setGallery(gallerySnapshot);
        setBuildInfo(info);

        api
          .invoke<UpdateStateDto>("update_state")
          .then(applyUpdateState)
          .catch(() => undefined);

        if (!disposedRef.current) {
          await listen<SessionSnapshot>("session", applySessionSnapshot);
          await listen<HostSnapshot>("host", setHost);
          await listen<AnnouncementSnapshot>("announcements", applyAnnouncements);
          await listen("presence", () => {
            void loadRecentConnectionsRef.current();
            void loadGalleryRef.current();
          });
          await listen<FileTransferDto[]>("file-transfer", (files) =>
            setTransfers(files || []),
          );
          await listen<FilePushSnapshot>("file-send", applyFileProgress);
          await listen("open-settings", () => selectView("settings"));
          await listen("settings-changed", async () => {
            try {
              const reloaded = await api.invoke<SettingsDto>("settings");
              setSettings(reloaded);
              setLanguageSelection(reloaded.languageSetting);
            } catch (error) {
              showToast(String(error), true);
            }
          });
          await listen("tauri://drag-drop", sendDroppedFiles);
          await listen<string>("host-warning", (message) =>
            showToast(i18n.t(message), true),
          );
        }
        await loadTrustedDevices();
        await loadRecentConnections();
        setReady(true);
      } catch (error) {
        if (!disposedRef.current) {
          showToast(String(error), true);
          setReady(true);
        }
      }
    })();

    return () => {
      disposedRef.current = true;
      for (const unlisten of listenersRef.current) {
        try {
          unlisten();
        } catch {
          // The core may already be gone during teardown.
        }
      }
      listenersRef.current = [];
      if (frameChannelRef.current) frameChannelRef.current.onmessage = null;
      if (audioChannelRef.current) audioChannelRef.current.onmessage = null;
      const context = audioContextRef.current;
      if (context && typeof context.close === "function") {
        void context.close().catch(() => undefined);
      }
      audioContextRef.current = null;
      stopUpdatePoll();
      if (toastTimerRef.current !== null) clearTimeout(toastTimerRef.current);
    };
  }, [
    api,
    applyAnnouncements,
    applyFileProgress,
    applySessionSnapshot,
    applyUpdateState,
    bumpLanguage,
    loadRecentConnections,
    loadTrustedDevices,
    selectView,
    sendDroppedFiles,
    showToast,
    stopUpdatePoll,
  ]);

  const value: AppContextValue = {
    api,
    t: i18n.t,
    languageTick,
    languageSelection,
    changeLanguage,
    view,
    selectView,
    ready,
    settings,
    saveStatus,
    saveSettings,
    deviceId,
    copyDeviceId,
    buildInfo,
    remoteId,
    setRemoteId,
    idPassword,
    setIdPassword,
    idRemember,
    setIdRemember,
    session,
    sessionWindow,
    connectBusy,
    controlEnabled,
    audioEnabled,
    wheelSensitivity,
    fileProgress,
    canvasRef,
    connectSession,
    stopSession,
    setControl,
    setAudio,
    groupControl,
    setGroupControl,
    setMicrophone,
    saveWheelSensitivity,
    selectDisplay,
    changeResolution,
    changeVideoSettings,
    togglePrivacy,
    dismissPrivacyUnlock,
    host,
    startHost,
    stopHost,
    lanAddress,
    setLanAddress,
    lanPort,
    setLanPort,
    lanPassword,
    setLanPassword,
    lanRemember,
    setLanRemember,
    lanLink,
    setLanLink,
    selectLanRecent,
    connectLan,
    lan,
    lanError,
    lanStatus,
    lanUpdate,
    lanNewpassword,
    transfers,
    announcements,
    announcementSelection,
    selectAnnouncement,
    dismissAnnouncement,
    refreshAnnouncements,
    trustedDevices,
    trustedError,
    loadTrustedDevices,
    removeTrustedDevice,
    recentConnections,
    recentError,
    loadRecentConnections,
    connectRecent,
    removeRecent,
    gallery,
    galleryGroup,
    setGalleryGroup,
    galleryDialog,
    galleryEditingDevice,
    galleryEditingAssigned,
    closeGalleryDialog,
    loadGallery,
    gallerySelect,
    gallerySwap,
    syncGalleryCapacity,
    galleryChangePage,
    gallerySelectAll,
    galleryStreamChanged,
    galleryLivePreviews,
    removeGalleryDevice,
    connectGalleryDevice,
    connectGalleryDevices,
    closeGalleryDevices,
    setAllAudio,
    distributeFiles,
    openGalleryAdd,
    confirmGalleryAdd,
    openGalleryGroup,
    saveGalleryGroup,
    openGalleryRename,
    saveGalleryRename,
    deleteGalleryGroup,
    fileBrowser,
    openFileBrowser,
    closeFileBrowser,
    readListing,
    downloadEntry,
    uploadFiles,
    transferFiles: startFileOperation,
    cancelFileOperation,
    updateStatus,
    updateState,
    updateInstallHidden,
    updateDownloadHidden,
    updateCancelHidden,
    checkUpdate,
    installUpdate,
    cancelUpdate,
    openUpdateDownload,
    exportDiagnostics,
    toast,
    showToast,
    openUrl,
  };

  return <AppContext.Provider value={value}>{children}</AppContext.Provider>;
}
