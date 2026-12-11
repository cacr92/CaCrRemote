import { createContext, useContext } from "react";
import type { RefObject } from "react";
import type { TauriApi } from "../lib/tauri";
import type { Translator } from "../lib/format";
import type {
  AnnouncementItem,
  AnnouncementSelection,
  AnnouncementSnapshot,
  BuildInfo,
  FileBrowserEntry,
  FileOperationFile,
  FilePushSnapshot,
  FileTransferDto,
  GallerySnapshot,
  HostSnapshot,
  LanStatus,
  RecentConnection,
  SessionSnapshot,
  SettingsDto,
  TrustedDeviceDto,
  UpdateStateDto,
} from "../lib/types";

export interface ToastState {
  message: string;
  error: boolean;
  visible: boolean;
}

export interface FileBrowserState {
  open: boolean;
  path: string;
  parent: string;
  entries: FileBrowserEntry[];
  status: string | null;
  operationFiles: FileOperationFile[];
  operationActive: boolean;
}

export type GalleryDialog = "add" | "group" | "rename" | null;

export interface AppContextValue {
  api: TauriApi;
  t: Translator;
  languageTick: number;
  languageSelection: number;
  changeLanguage(setting: number): Promise<void>;

  view: string;
  selectView(name: string): void;

  ready: boolean;
  settings: SettingsDto | null;
  saveStatus: string;
  saveSettings(next: SettingsDto, successMessage?: string): Promise<boolean>;
  deviceId: string;
  copyDeviceId(): Promise<void>;
  buildInfo: BuildInfo | null;

  remoteId: string;
  setRemoteId(value: string): void;
  idPassword: string;
  setIdPassword(value: string): void;
  idRemember: boolean;
  setIdRemember(value: boolean): void;
  session: SessionSnapshot | null;
  sessionWindow: boolean;
  connectBusy: boolean;
  controlEnabled: boolean;
  audioEnabled: boolean;
  wheelSensitivity: number;
  fileProgress: FilePushSnapshot | null;
  canvasRef: RefObject<HTMLCanvasElement | null>;
  connectSession(): Promise<void>;
  stopSession(): Promise<void>;
  setControl(enabled: boolean): void;
  setAudio(enabled: boolean): void;
  groupControl: boolean;
  setGroupControl(enabled: boolean): void;
  setMicrophone(enabled: boolean): void;
  saveWheelSensitivity(percent: number): Promise<boolean>;
  selectDisplay(index: number): void;
  changeResolution(index: number): void;
  changeVideoSettings(quality: number, frameRate: number, preference: number): void;
  togglePrivacy(relock: boolean): void;
  dismissPrivacyUnlock(): void;

  host: HostSnapshot | null;
  startHost(): Promise<void>;
  stopHost(): Promise<void>;

  connectionMode: "id" | "lan";
  setConnectionMode(mode: "id" | "lan"): void;
  lanAddress: string;
  setLanAddress(value: string): void;
  lanPort: string;
  setLanPort(value: string): void;
  lanPassword: string;
  setLanPassword(value: string): void;
  lanRemember: boolean;
  setLanRemember(value: boolean): void;
  selectLanRecent(address: string, port: number): void;
  connectLan(): Promise<void>;
  lan: LanStatus | null;
  lanError: string | null;
  lanStatus(): Promise<void>;
  lanUpdate(
    port: number,
    listenAll: boolean,
    accepting: boolean,
    password: string | null,
  ): Promise<boolean>;
  lanNewpassword(): Promise<void>;

  transfers: FileTransferDto[];
  announcements: AnnouncementSnapshot | null;
  announcementSelection: AnnouncementSelection;
  selectAnnouncement(item: AnnouncementItem): void;
  dismissAnnouncement(item: AnnouncementItem): void;
  refreshAnnouncements(command: string): Promise<void>;

  trustedDevices: TrustedDeviceDto[] | null;
  trustedError: string | null;
  loadTrustedDevices(): Promise<void>;
  removeTrustedDevice(publicKey: string): Promise<void>;

  recentConnections: RecentConnection[] | null;
  recentError: string | null;
  loadRecentConnections(): Promise<void>;
  connectRecent(remoteId: string): void;
  removeRecent(remoteId: string): Promise<void>;

  gallery: GallerySnapshot | null;
  galleryGroup: string;
  setGalleryGroup(group: string): void;
  galleryDialog: GalleryDialog;
  galleryEditingDevice: string;
  galleryEditingAssigned: string[];
  closeGalleryDialog(): void;
  loadGallery(): Promise<void>;
  gallerySelect(id: string, selected: boolean): void;
  gallerySwap(source: string, target: string, visibleIds: string[]): void;
  syncGalleryCapacity(capacity: number, count: number): void;
  galleryChangePage(delta: number): Promise<void>;
  gallerySelectAll(visibleIds: string[], allSelected: boolean): void;
  galleryStreamChanged(resolution: number, frameRate: number, bandwidth: number): void;
  galleryLivePreviews: Record<string, string>;
  removeGalleryDevice(id: string, inGroup: boolean): void;
  connectGalleryDevice(id: string): void;
  connectGalleryDevices(ids: string[]): void;
  closeGalleryDevices(ids: string[]): void;
  setAllAudio(enabled: boolean): void;
  distributeFiles(): Promise<void>;
  openGalleryAdd(): void;
  confirmGalleryAdd(
    raw: string,
    credential: string,
    group: string,
    picked: string[],
  ): Promise<boolean>;
  openGalleryGroup(id: string, assigned: string[]): void;
  saveGalleryGroup(names: string[]): Promise<boolean>;
  openGalleryRename(): void;
  saveGalleryRename(name: string): Promise<boolean>;
  deleteGalleryGroup(): void;

  fileBrowser: FileBrowserState;
  openFileBrowser(): void;
  closeFileBrowser(): void;
  readListing(path: string): void;
  downloadEntry(path: string): void;
  uploadFiles(): void;
  transferFiles(operation: "upload" | "download", paths: string[], destination: string): Promise<void>;
  cancelFileOperation(): void;

  updateStatus: string;
  updateState: UpdateStateDto | null;
  updateInstallHidden: boolean;
  updateDownloadHidden: boolean;
  updateCancelHidden: boolean;
  checkUpdate(): Promise<void>;
  installUpdate(): Promise<void>;
  cancelUpdate(): Promise<void>;
  openUpdateDownload(): void;
  exportDiagnostics(): Promise<void>;

  toast: ToastState;
  showToast(message: string, isError?: boolean): void;
  openUrl(url: string): void;
}

export const AppContext = createContext<AppContextValue | null>(null);

export function useApp(): AppContextValue {
  const value = useContext(AppContext);
  if (!value) throw new Error("useApp must be used inside AppProvider");
  return value;
}
