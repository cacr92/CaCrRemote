// DTOs mirroring the `#[tauri::command]` payloads in src-tauri.

export interface SettingsDto {
  languageSetting: number;
  directIpMode: boolean;
  enableIpDirect: boolean;
  ipDirectOnly: boolean;
  videoEncodeFormat: number;
  directStartBitrateBps: number;
  relayStartBitrateBps: number;
  forceRelay: boolean;
  desktopRealtimeRateControl: boolean;
  proxyMode: number;
  proxyUrl: string;
  proxyUsername: string;
  proxyCredential: string;
  signalServerHost: string;
  signalServerPort: number;
  selfHosted: boolean;
  autostart: boolean;
  daemon: boolean;
  privacyScreen: boolean;
  privacyLocalUnlock: boolean;
  privacyMode: number;
  lockOnDisconnect: boolean;
  trustedDevicesOnly: boolean;
  saveRemotePreviews: boolean;
  autoVirtualDisplay: boolean;
  pauseVideoWhenMinimized: boolean;
  useRemoteCursor: boolean;
  clipboardSync: boolean;
  muteLocalAudio: boolean;
  muteLocalAudioAvailable: boolean;
  fileTransferSavePath: string;
  swapMacosCtrlCmd: boolean;
  swapMacosCtrlCmdAvailable: boolean;
  macosImmersiveFullscreen: boolean;
  macosImmersiveFullscreenAvailable: boolean;
}

export interface LocalEntry {
  name: string;
  path: string;
  directory: boolean;
  size: number;
}

export interface LocalListing {
  path: string;
  parent: string;
  entries: LocalEntry[];
}

export interface PermissionStatus {
  accessibility: boolean;
  screenRecording: boolean;
  migrationRunning: boolean;
  migrationFailed: boolean;
}

export interface DisplaySnapshot {
  index: number;
  name: string;
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export interface ResolutionModeSnapshot {
  width: number;
  height: number;
}

export interface DisplayResolutionSnapshot {
  supported: boolean;
  pending: boolean;
  failed: boolean;
  modes: ResolutionModeSnapshot[];
  current: ResolutionModeSnapshot;
  selected: number;
}

export interface VideoSettingsSnapshot {
  supported: boolean;
  pending: boolean;
  failed: boolean;
  saveFailed: boolean;
  quality: number;
  frameRate: number;
  preference: number;
  frameRates: number[];
}

export interface PrivacySnapshot {
  received: boolean;
  active: boolean;
  enabled: boolean;
  off: boolean;
  unsupported: boolean;
  canToggle: boolean;
  canLock: boolean;
  unlockNotice: boolean;
}

export interface SessionSnapshot {
  signal: string;
  peerId: string;
  connection: string;
  remoteId: string;
  localEndpoint: string;
  remoteEndpoint: string;
  inboundBitrate: number;
  outboundBitrate: number;
  rttMs: number;
  srtp: boolean;
  displays: DisplaySnapshot[];
  display: number;
  displayResolution: DisplayResolutionSnapshot;
  videoSettings: VideoSettingsSnapshot;
  privacy: PrivacySnapshot;
  swapModifier: boolean;
  hostPlatform: string;
  textInput: boolean;
  microphone: MicrophoneSnapshot;
}

export interface MicrophoneSnapshot {
  supported: boolean;
  /** `off`, `ready`, `busy` or `unavailable`. */
  state: string;
  pending: boolean;
  active: boolean;
  /** `local_error` or `connection_error` after a failed share. */
  error: string;
}

export interface FilePushSnapshot {
  name: string;
  percent: number;
  sending: boolean;
  status: string;
}

export interface FileTransferDto {
  id: number;
  remote: string;
  name: string;
  total: number;
  received: number;
  status: string;
}

export interface HostSnapshot {
  running: boolean;
  signal: string;
  peerId: string;
  controllers: string[];
  displays: number;
  error: string;
  managed?: boolean;
}

export interface LanAddress {
  address: string;
  port: number;
}

export interface LanStatus {
  enabled: boolean;
  listening: boolean;
  error: string;
  identity: string;
  password: string;
  passwordPending: boolean;
  port: number;
  listenAll: boolean;
  accepting: boolean;
  addresses: LanAddress[];
  controllers: string[];
}

export interface AnnouncementItem {
  id: number;
  revision: number;
  title?: string;
  body?: string;
  updated_at?: number;
  read?: boolean;
}

export interface AnnouncementSnapshot {
  items: AnnouncementItem[];
  total: number;
  unread: number;
  loaded: boolean;
  loading: boolean;
  failed: boolean;
  readSaveFailed: boolean;
  deleteFailed: boolean;
  version: number;
}

export interface TrustedDeviceDto {
  publicKey: string;
  name: string;
  deviceId: string;
  fingerprint: string;
}

export interface RecentConnection {
  remoteId: string;
  hostName: string;
  platform: string;
  connectedAt: number;
  preview: string | null;
  online: boolean | null;
  kind: string;
  controllerId: string;
}

export interface GalleryMember {
  id: string;
  group: string;
  hostName: string;
  platform: string;
  connectedAt: number;
  preview: string | null;
  online: boolean | null;
  endpoint?: string | null;
}

export interface GallerySnapshot {
  members: GalleryMember[];
  groups: string[];
  wallIds: string[];
  selected: string[];
  page: number;
  capacity: number;
  streamResolution: number;
  streamFrameRate: number;
  streamBandwidthMbps: number;
}

export interface LocalIdentity {
  deviceId: string;
  selfHostedId: string;
  registered: boolean;
}

export interface IdentityDto {
  device_id?: string;
}

export interface BuildInfo {
  version: string;
  cacrremoteRevision: string;
  cacrremoteState: string;
  minirtcRevision: string;
  minirtcState: string;
}

export interface UpdateCheckDto {
  status: string;
  currentVersion: string;
  version: string;
  releaseName: string;
  releaseNotes: string;
  releaseDate: string;
  downloadUrl: string;
  envelope: string;
}

export interface UpdateStateDto {
  state: string;
  progress: number;
  error: string;
}

export interface FileBrowserEntry {
  name: string;
  path?: string;
  directory: boolean;
  size: number;
  modified: string;
}

export interface FileBrowserReply {
  request_id?: number;
  state?: string;
  ok?: boolean;
  error?: string;
  path?: string;
  parent?: string;
  entries?: FileBrowserEntry[];
  next_offset?: number | null;
}

export interface FileOperationFile {
  name: string;
  direction: string;
  bytes: number;
  total: number;
  state: string;
}

export interface FileOperationSnapshot {
  state: string;
  files?: FileOperationFile[];
}

export type AnnouncementSelection = { id: number; revision: number } | null;
