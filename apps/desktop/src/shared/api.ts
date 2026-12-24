import type { DriveLiveSummary } from './drive-summary.ts';
// The contract between the UI (renderer) and the app (main). The renderer imports only types from
// here and talks only to window.meshdrop, so the same UI can run elsewhere (the Android WebView).

export type Reach = 'lan' | 'bt' | 'hub' | 'offline';

export interface DeviceView {
  deviceId: string;
  alias: string;
  role: 'hub' | 'member' | 'paired' | 'nearby' | 'localsend' | 'addon';
  /** addon: the add-on transport's name ("Quick Share"). */
  transport?: string;
  trusted: boolean;
  reach: Reach;
  deviceType?: string;
  /** Nearby devices: their address, for one-click pairing. */
  host?: string;
  port?: number;
  self: false;
}

export interface SendItemInput {
  kind: 'file' | 'dir' | 'text';
  /** A local path, or a content:// URI on Android. */
  path?: string;
  /** Display name when `path` is not readable (a content URI). */
  name?: string;
  text?: string;
}

export interface QrShareFileView {
  name: string;
  size: number;
  done?: boolean;
  /** Where a received file landed, for qrShareOpen. */
  located?: string;
}

export interface QrShareStatus {
  enabled: boolean;
  mode: 'idle' | 'send' | 'receive';
  phase: 'idle' | 'joining' | 'connecting' | 'waiting' | 'transferring' | 'ready' | 'done' | 'error';
  text: string;
  peer: string;
  /** The receive code as an SVG picture (it holds the hotspot password, so never as text). */
  qrSvg: string | null;
  done: number;
  total: number;
  files: QrShareFileView[];
  log: string[];
}

export interface TransferView {
  /** `${deviceId}:${sessionId || startedAt}` */
  key: string;
  direction: 'out' | 'in';
  deviceId: string;
  alias: string;
  files: number;
  bytes: number;
  sent: number;
  /** waiting: the device was away; the send goes out when it is seen again. */
  status: 'preparing' | 'sending' | 'receiving' | 'done' | 'held' | 'waiting' | 'failed' | 'cancelled';
  /** Smoothed speed while it moves (absent until measured). */
  bytesPerSec?: number;
  error?: string;
  startedAt: number;
  /** M11 read receipt: when the receiver first opened what was sent. */
  openedAt?: number;
}

export interface ReceivedRecord {
  at: number;
  /** Kept on top and kept by Clear history. */
  pinned?: boolean;
  from: string;
  alias: string;
  files: string[];
  text?: string;
  clipboard?: boolean;
  /** M11: the session (for read receipts). */
  sessionId?: string;
  /** M11 burn after reading: the files go a few minutes after the first open (or after 7 days). */
  burn?: boolean;
  /** When the files will be deleted (set at the first open). */
  burnAt?: number;
  /** The files were deleted (burn after reading). */
  burned?: boolean;
  /** The files were deleted by the smart inbox clean-up. */
  cleaned?: boolean;
  openedAt?: number;
}

/** M11: options of one send. */
export interface SendOptions {
  /** Burn after reading on the receiver. */
  burn?: boolean;
  /** Print on the receiver (a PC that allows it). */
  print?: boolean;
  /** Time capsule: send at this time (ms) instead of now; the app keeps it until then. */
  at?: number;
}

/** M11: a send waiting for its time (time capsule). */
export interface ScheduledView {
  id: string;
  at: number;
  targets: string[];
  aliases: string[];
  names: string[];
  burn?: boolean;
  print?: boolean;
}

/** M14: how a device is reached. */
export type LinkMode = 'auto' | 'wifi' | 'bt';

export interface Settings {
  alias: string;
  inbox: string;
  port: number;
  discovery: boolean;
  autostart: boolean;
  startHidden: boolean;
  closeToTray: boolean;
  clipboardReceive: boolean;
  /** Copying text sends it to the online trusted devices (they put it on their clipboard). */
  clipboardSync: boolean;
  notifications: boolean;
  /** How long a guest link works, in minutes (5..1440). */
  guestMinutes: number;
  /** Devices allowed to control this device (pointer, keyboard, PC actions); empty: none (M10). */
  remoteFrom: string[];
  /** Desktop: the phone camera used as this PC's webcam (absent on phones). */
  webcam?: WebcamSettings;
  /** Desktop: the phone microphone used as this PC's microphone (absent on phones). */
  phoneMic?: PhoneMicSettings;
  /** Linux: publish Android playback controls to the desktop media widget. */
  phoneMusic?: boolean;
  /** Shared keyboard and mouse: this PC's mouse, touchpad and keyboard drive phones past its screen edges. */
  kvm: KvmSettings;
  /** Links sent from your own devices with "Open on device" open in the browser. */
  openLinks: boolean;
  /** Your paired devices may open this device's files (Home on a PC, internal storage on a phone). */
  shareFiles: boolean;
  /** Show notifications forwarded from your phones. */
  phoneNotifications: boolean;
  /** Linux: per phone app (`PhoneAppsView` key) the browser, by .desktop id, that a click on its notification opens; none: the installed app, else the default browser. */
  phoneBrowsers?: Record<string, string>;
  /** M11: print files your devices send with "Print". */
  printFromDevices: boolean;
  /** M11 smart inbox: received files go in Images, Videos, Audio, Documents, Archives or Other. */
  sortInbox: boolean;
  /** M11 read receipts: tell the sender when you open what it sent. */
  sendReceipts: boolean;
  /** Tell the developer's counter once a day that this device uses the app (no name, no permanent number). */
  countDevice: boolean;
  /** M11 smart inbox clean-up: received files older than this many days are deleted (0: never). */
  cleanupDays: number;
  /** M14 No Wi-Fi: Bluetooth links to trusted devices when there is no shared network (default on). */
  bluetooth: boolean;
  /** M14: every device over Bluetooth, even on the same network. */
  allBluetooth: boolean;
  /** M14 per device: Auto (network, else Bluetooth), Wi-Fi only, or Bluetooth only; missing: Auto. */
  deviceLinks: Record<string, LinkMode>;
  /** M14: on a phone's hotspot MeshDrop joined, never use the phone's mobile data (no default route, no DNS). */
  tetherNoData: boolean;
  /** Desktop: Opus bitrate in kbit/s (16, 24 or 32) for this PC's sound over Bluetooth. */
  btSoundKbps: number;
  /** Wi-Fi PC-to-phone audio transport: 'classic' (TCP + Opus), 'udp-opus' (UDP + 20ms Opus), 'adpcm' (384 kbps 0ms), or 'ultra' (SonoBus-style 5ms UDP Opus). */
  audioTransport?: 'classic' | 'udp-opus' | 'adpcm' | 'ultra' | 'pcm';
  /** Tag UDP audio packets with DSCP EF (46 / Wi-Fi WMM Voice priority) so routers & Wi-Fi cards prioritize audio. */
  audioQos?: boolean;
  /** Android: the Rust engine (the desktop's) runs instead of the Java one. */
  rustEngine?: boolean;
  /** Android: the devices this phone forwards its notifications to. */
  notifyTo?: string[];
}

/** The phone apps whose notifications open something on this PC (`installed`: the PC app of that name), and the web browsers. */
export interface PhoneAppsView { apps: { key: string; name: string; installed?: string }[]; browsers: { id: string; name: string }[] }

export interface GuestFileView { name: string; size: number; type?: string; thumb?: string }

/** The LAN guest session (the desktop and Android apps). */
export interface GuestView {
  active: boolean;
  /** False when the guest server could not start (its port is taken, or this window is client-only). */
  available: boolean;
  url?: string;
  qrSvg?: string;
  expiresAt?: number;
  /** A browser has opened the link. */
  claimed?: boolean;
  shared: { id: string; name: string; size: number }[];
  /** Sends waiting for the owner's answer (`via: 'link'`: from an internet link). */
  offers: { id: string; files: GuestFileView[]; text?: string; via?: 'link' | 'localsend' | 'addon'; alias?: string; transport?: string; pin?: string }[];
}

/** Folder sync (LAN only): the folder, and the devices it is synced with. */
export interface SyncPartnerView {
  deviceId: string;
  alias?: string;
  present: boolean;
  syncing: boolean;
  last?: { at: number; pulled: number; deleted: number; conflicts: number; errors: number; error?: string };
}

/** Folder sync (LAN only): each synced folder, matched with the partners' folders by name. */
export interface SyncView {
  folders: { name: string; folder: string; partners: SyncPartnerView[] }[];
  /** A path for "Use the suggested folder" ('' on Android, where the folder is always picked). */
  suggested: string;
}

/** An internet guest link (hub PC only). */
export interface LinkView {
  id: string;
  label: string;
  createdAt: number;
  expiresAt: number;
  files: number;
  bytes: number;
  downloads: number;
  maxDownloads?: number;
  hasPassword: boolean;
  allowUploads: boolean;
  autoAccept?: boolean;
  url?: string;
}

export type ReachMode = 'off' | 'tailscale' | 'cloudflare' | 'port-forward';

/** How the hub PC is reached from the internet (hub only). */
export interface ReachView {
  mode: ReachMode;
  state: 'off' | 'starting' | 'on' | 'error' | 'missing' | 'logged-out';
  url?: string;
  host?: string;
  error?: string;
  fix?: string;
  certExpiresAt?: number;
  tokenSet: boolean;
  mapped?: 'upnp' | 'natpmp' | 'manual';
  listenPort?: number;
  config: { cloudflareHost?: string; duckdnsDomain?: string; mapping?: 'auto' | 'manual' };
  detection: { wanIp?: string; publicIp?: string; upnp: boolean; natpmp: boolean; cgnat: boolean; suggestion: 'tunnel' | 'port-forward'; reason: string } | null;
}

export interface ReachInput {
  mode: ReachMode;
  cloudflareHost?: string;
  duckdnsDomain?: string;
  duckdnsToken?: string;
  mapping?: 'auto' | 'manual';
}

export interface LinkCreateInput {
  files: string[];
  text?: string;
  days: number;
  password?: string;
  maxDownloads?: number;
  allowUploads: boolean;
  /** With allowUploads: their sends land without asking. */
  autoAccept?: boolean;
}

export interface AppState {
  /** addrs: this device's LAN IPv4 addresses (what another device types to add it). */
  self: { deviceId: string; alias: string; port: number; addrs?: string[] };
  mode: 'serving' | 'client-only';
  hub: {
    role: 'hub' | 'member' | 'provisional' | 'none'; online: boolean; version: number; members: number; urls: string[]; ingressPort: number;
    /** The link is on the main hub, or on a relay hub while the main one is away. */
    linkedTo?: 'main' | 'relay' | null;
    /** This device runs a relay hub. */
    relayHub?: boolean;
  };
  /** Relay hubs of the mesh (M9): devices fail over to them while the main hub is off. */
  relays?: { deviceId: string; alias: string; urls: string[] }[];
  devices: DeviceView[];
  transfers: TransferView[];
  /** waiting: sends on its own when the device is seen; else it stopped on `error`. */
  outbox: { sessionId: string; deviceId: string; alias?: string; files: number; bytes: number; waiting: boolean; error?: string }[];
  received: ReceivedRecord[];
  settings: Settings;
  /** Offers are accepted right now (false: paused, client-only, or the port could not be bound). */
  receiving: boolean;
  /** Why this device is not receiving although it should (shown as a banner). */
  error?: string;
  /** Which shell runs the UI (absent = desktop). */
  platform?: 'desktop' | 'android';
  /** Android: the "Keep MeshDrop alive" checklist for this phone's ROM. */
  keepAlive?: { batteryUnrestricted: boolean; rom: 'miui' | 'hios' | 'stock'; steps: { id: string; label: string; done?: boolean }[] };
  /** Files shared into MeshDrop (Android share menu, Files → Send with MeshDrop), waiting for takeSharedItems(). */
  sharedPending?: number;
  /** Android: paired devices can open this phone's files now (the user gave MeshDrop file access). */
  fsAllowed?: boolean;
  /** Android: the meshdrop://join link the app was opened with (pre-fills the join box until a join is tried). */
  joinLink?: string;
  /** Mesh members (for the Mesh page). */
  members: { deviceId: string; alias: string; role: 'hub' | 'member'; self: boolean }[];
  /** Photo backup (Android): new camera photos and videos go to a PC on the same Wi-Fi. */
  backup?: { target: string; permission: boolean; running: boolean; count: number; lastAt?: number; error?: string };
  /** Folder sync (absent where the platform has none yet). */
  sync?: SyncView;
  /** LAN guests (absent where the platform has no guest server). */
  guest?: GuestView;
  /** Internet guest links (present on the hub PC). */
  links?: LinkView[];
  /** Internet access of the hub PC. */
  reach?: ReachView;
  /** M10: notifications forwarded from phones (newest first). */
  phoneNotes?: PhoneNote[];
  /** M10: battery, storage and signal of reachable devices, by device id. */
  deviceStatus?: Record<string, DeviceStatus>;
  /** M10: this device is ringing (Find my device), until stopped. */
  ringing?: boolean;
  /** M10: why remote input does not work on this PC (absent: it does, or nobody tried yet). */
  inputError?: string;
  /** Shared keyboard and mouse (Linux PC): the capture's state (absent: not on this platform). */
  kvm?: KvmView;
  /** Android: notification access is granted (needed to forward notifications). */
  notifyAccess?: boolean;
  /** Android: SMS / Phone permissions, so paired PCs show Messages and Phone calls without USB debugging. */
  smsAccess?: boolean;
  callAccess?: boolean;
  /** Android: what a PC's mouse and keyboard need here (Accessibility service, overlay), and who drives it now. */
  kvmPhone?: { a11y: boolean; overlay: boolean; drivenBy?: string; /** switched on in Settings, but Android stopped it */ a11yStopped?: boolean };
  /** M10b: live streams (PC sound to a phone; a phone's camera or microphone used here; sound between devices). */
  streams?: {
    id: string;
    kind: StreamKind;
    peer: string;
    alias?: string;
    /** camera: which of the phone's cameras (absent: an older phone did not say) */
    camera?: 'front' | 'back';
    /** camera: its look here (settings.webcam) */
    look?: CameraLook;
    /** live measured bitrate in kbit/s for audio/sound streams */
    kbps?: number;
  }[];
  /** Desktop: why the Phone webcam / Phone microphone switch is on but nothing runs (a message to show). */
  feedError?: { webcam?: string; phoneMic?: string };
  /** M14: this PC searches for Bluetooth devices while a stream goes over the Bluetooth link, which breaks it up. */
  btScanning?: boolean;
  /** M13 handoff: the PC's browser extension is connected, and the page it last saw. */
  handoff?: { extension: boolean; page?: { title: string; url: string } };
  /** M12 watch parties this device hosts (or, on a phone, made on a PC). */
  watch?: { code: string; name: string; people?: number; playing?: string; links: string[]; hostToken?: string }[];
  /** M11 room mode: the shared drop board (desktop). */
  room?: { active: boolean; url?: string; qrSvg?: string; title?: string; expiresAt?: number; posts: { id: string; name: string; size: number; by: string; at: number; image: boolean }[] };
  /** M11: sends waiting for their time. */
  scheduled?: ScheduledView[];
  /** M10b Android: what this phone streams now. */
  casting?: { audioFrom?: string; cameraTo?: string; cameraBack?: boolean; micTo?: string; soundTo?: string; /** Android: the PC this phone's sound plays on as Bluetooth audio (A2DP). */ a2dpTo?: string };
  /** M14 No Wi-Fi hotspots (absent where this device cannot host or join one). */
  noWifi?: NoWifiView;
}

/** M14: the hotspot this device hosts or joined, one offered by a Bluetooth-linked device, the tether guard. */
export interface NoWifiView {
  hotspot?: { role: 'host' | 'joined'; ssid: string; psk?: string; qrSvg?: string };
  /** A device shared its hotspot over Bluetooth (joined on its own when this device's Wi-Fi was free). */
  offer?: { from: string; alias?: string; ssid: string; psk: string; hosts: string[]; joining?: boolean; error?: string };
  /** Desktop: the joined phone hotspot, when it carries no internet for this PC right now (tetherNoData). */
  guarded?: string[];
}

/**
 * A live stream on this PC: 'audio' this PC's sound played on a phone (the phone pulls it), 'camera' /
 * 'mic' a phone's camera or microphone used here, 'sound' another device's sound out of these
 * speakers, 'sound-out' this PC's sound sent to another device.
 */
/** bt-audio: a phone plays its sound here as Bluetooth audio (A2DP), like earbuds. */
export type StreamKind = 'audio' | 'camera' | 'mic' | 'sound' | 'sound-out' | 'bt-audio';

/** How a phone's camera shows on this PC: in the app's preview and in the camera other apps pick. */
export interface CameraLook {
  mirror: boolean;
  /** clockwise, in degrees */
  rotate: 0 | 90 | 180 | 270;
}

/**
 * Desktop "Phone webcam": while `on`, this PC keeps the chosen phone's camera running here (it asks the
 * phone, and asks again when the phone comes back). Off stops it.
 */
export interface WebcamSettings extends CameraLook {
  on: boolean;
  /** the phone; absent: none picked yet */
  deviceId?: string;
  camera: 'front' | 'back';
}

/** Desktop "Phone microphone": while `on`, this PC keeps the chosen phone's microphone running here. */
export interface PhoneMicSettings {
  on: boolean;
  deviceId?: string;
}

/** A notification forwarded from a phone (M10). */
export interface PhoneNote {
  from: string;
  fromAlias?: string;
  key: string;
  app: string;
  title: string;
  text: string;
  time: number;
  /** It has a reply action (messages, SMS): the PC can answer it. */
  replyable: boolean;
}

/** Battery, storage and signal a device reports (M10). */
export interface DeviceStatus {
  at: number;
  battery?: { level: number; charging: boolean };
  storage?: { free: number; total: number };
  signal?: { level: number; type?: string };
}

/** Pointer, keyboard and laser events the Remote page sends to a PC (M10 "input"). */
export type RemoteEvent =
  | { t: 'move'; dx: number; dy: number }
  | { t: 'button'; b: 'left' | 'right' | 'middle'; down: boolean }
  | { t: 'click'; b: 'left' | 'right' | 'middle' }
  | { t: 'scroll'; dx: number; dy: number }
  | { t: 'text'; s: string }
  | { t: 'key'; k: string; mods?: string[] }
  | { t: 'laser'; x: number; y: number; on: boolean };

export interface DeskLaunchOpts {
  serial: string;
  /** app: its own window (Standalone); group: inside the phone's App Group window. */
  mode: 'desktop' | 'mirror' | 'app' | 'group';
  pkg?: string;
  /** Display name of the phone associated with the window. */
  deviceLabel?: string;
  /** The app's name, for the window title and the taskbar. */
  label?: string;
  resolution?: string;
  /** Window size preset for standalone app launches (e.g. '480x960', '1280x800', '1920x1080'). */
  appSize?: string;
  fps?: number;
  bitrate?: number;
  audio?: boolean;
  turnScreenOff?: boolean;
  stayAwake?: boolean;
  /** Keep the app open on the phone's screen when its Android Desk window closes. */
  keepAppOnClose?: boolean;
  /** Video codec for scrcpy ('auto' picks h265 over Wi-Fi and h264 over USB). */
  videoCodec?: 'auto' | 'h264' | 'h265';
  /** Virtual display quality ('auto' uses 720p for video apps like YouTube and full size for other apps). */
  displayQuality?: 'auto' | '720p' | '1080p';
}

export interface ExtendoOpts {
  mode?: 'extend' | 'mirror';
  monitor?: string;
  fps?: number;
  bitrate?: number;
  scale?: number;
  usb?: boolean;
  wifi?: boolean;
}

export type SecondScreenDecision = 'allow-once' | 'always-allow' | 'deny';

export interface SecondScreenStatus {
  running: boolean;
  code?: string;
  pairing?: { id: string; name: string; address: string };
  connected?: string;
  error?: string;
}

export interface SecondScreenHost {
  name: string;
  host: string;
  port: number;
}

/** One Android Desk window on this PC (a scrcpy window). */
export interface DeskWindowView {
  id: number;
  serial: string;
  kind: 'desktop' | 'mirror' | 'app' | 'group';
  label: string;
  pkg?: string;
  /** This window has the phone's sound (only the first one of a phone can). */
  audio?: boolean;
  /** The virtual display it shows (desktop, app and group windows). */
  displayId?: number;
  /** App windows: portrait (taller than wide) or landscape. */
  orient?: 'portrait' | 'landscape';
  /** App Group: the apps open in it, and the one in front. */
  apps?: string[];
  active?: string;
}

/** A phone's quick settings as read over adb (absent: could not be read). */
export interface PhoneQuickState {
  wifi?: boolean;
  bluetooth?: boolean;
  dnd?: boolean;
  ringer?: 'normal' | 'vibrate' | 'silent';
  /** Screen brightness, 0–255 on most phones (some use a bigger range). */
  brightness?: number;
  autoBrightness?: boolean;
  /** A SIM is in and ready: the phone can call and send SMS. */
  sim?: boolean;
}

export interface EngineStatusView {
  androidDesk: boolean;
  deskCount: number;
  windows?: DeskWindowView[];
  extendo: boolean;
  secondScreen: SecondScreenStatus;
}

export interface GDriveFileView {
  id: string;
  name: string;
  mimeType: string;
  size: number;
  md5Checksum?: string;
  modifiedTime?: string;
  isFolder: boolean;
}

export interface GDriveVerifyIssueView {
  localPath: string;
  relPath: string;
  size: number;
  reason?: string;
}

export interface GDriveVerifyReportView {
  localDir: string;
  driveFolderId: string;
  driveFolderName: string;
  checkedAt: number;
  totalLocalFiles: number;
  totalLocalBytes: number;
  verifiedFiles: number;
  verifiedBytes: number;
  extraRemoteFiles: number;
  algorithm: 'SHA-256' | 'MD5';
  missing: GDriveVerifyIssueView[];
  mismatched: GDriveVerifyIssueView[];
  safeToDelete: boolean;
}

export interface GDriveTransferView {
  id: string;
  batchId: string;
  batchName: string;
  priority?: number;
  direction: 'upload' | 'download';
  localPath: string;
  driveId: string;
  driveFolderName?: string;
  batchRootLocal?: string;
  batchRootDriveId?: string;
  batchExpectedFiles?: number;
  fileName: string;
  totalBytes: number;
  doneBytes: number;
  deleteLocalAfter: boolean;
  deletedLocal?: boolean;
  verified?: 'sha256' | 'md5' | 'mismatch';
  verifiedHash?: string;
  status: 'active' | 'paused' | 'completed' | 'failed';
  sourceMissing?: boolean;
  speedBps: number;
  message: string;
  updatedAt: number;
}

export type GDriveLiveSyncMode = 'mirror' | 'update-keep-deleted' | 'keep-all-numbered';
export type GDriveDeleteProtectionLevel = 'strict' | 'normal' | 'relaxed';

export interface GDrivePendingDeleteWarning {
  count: number;
  totalTracked: number;
  reason: string;
  files: string[];
  detectedAt: number;
}

export interface GDriveLiveRuleView {
  id: string;
  localPath: string;
  driveFolderId: string;
  driveFolderName: string;
  deleteLocalAfter: boolean;
  syncMode?: GDriveLiveSyncMode;
  deleteProtection?: GDriveDeleteProtectionLevel;
  enabled: boolean;
  lastSyncAt?: number;
  lastStatus?: string;
  pendingDelete?: GDrivePendingDeleteWarning;
}

export type GDriveUploadProgress =
  | { phase: 'scanning' | 'review' | 'queuing' }
  | { phase: 'comparing'; checked: number; total: number };

export interface GDriveUploadEvent {
  id: string;
  label: string;
  progress: GDriveUploadProgress | null;
}

export interface GDriveUploadSelectionResult {
  batchId: string;
  queued: number;
  alreadyAvailable: number;
  alreadyQueued: number;
}

export interface GDriveRunningTransfers {
  smallUploads: number;
  largeUploads: number;
  downloads: number;
}

export interface GDriveFolderUploadView {
  batchId: string;
  name: string;
  expected: number;
  error?: string;
  paused?: boolean;
  retryAt: number;
}

export interface GDriveAccountView {
  email: string;
  active: boolean;
  fullAccess: boolean;
  /** Signed in with the person's own Google keys instead of the app's. */
  ownKeys: boolean;
  quotaUsageBytes: number;
  quotaLimitBytes: number;
}

export interface GDriveAccessView {
  state: 'waiting' | 'accepted' | 'declined';
  asked: number;
}

export interface GDriveStateView {
  authenticated: boolean;
  accountEmail?: string;
  /** false: MeshDrop sees only the files it put on this account's Drive. */
  fullAccess: boolean;
  accounts?: GDriveAccountView[];
  /** The active account's request for Full Drive access; the developer answers it. */
  access?: GDriveAccessView;
  quotaUsageBytes: number;
  quotaLimitBytes: number;
  totalFreedBytes: number;
  config: {
    clientId: string;
    hasClientSecret: boolean;
    /** The person's own Google client ID, once they saved one; the secret never leaves the main process. */
    ownClientId?: string;
    smallConcurrency: number;
    largeConcurrency: number;
    chunkSizeMb: number;
    wifiOnly: boolean;
    mountPath: string;
    rcloneRemote: string;
    webdavUrl: string;
  };
  mount: {
    rcloneInstalled: boolean;
    mounted: boolean;
    mountPath: string;
  };
  transfers: GDriveTransferView[];
  revision?: number;
  running?: GDriveRunningTransfers;
  folderUploads?: GDriveFolderUploadView[];
  cancelledFolderBatches?: string[];
  delta?: { removed: string[] };
  summary?: DriveLiveSummary;
  liveRules: GDriveLiveRuleView[];
}

export type PhoneMediaAction = 'Play' | 'Pause' | 'PlayPause' | 'Previous' | 'Next' | 'Stop';

export interface PhoneMediaView {
  device: string;
  title: string;
  artist: string;
  status: 'Playing' | 'Paused';
  canPrevious: boolean;
  canNext: boolean;
  canToggle: boolean;
}

export interface DesktopApi {
  phoneLoginStatus?(): Promise<{ paired: boolean; available: boolean; keyring: boolean; autoSelect: boolean }>;
  phoneLoginAutoSelectSet?(enabled: boolean): Promise<void>;
  phoneKeyringSet?(enabled: boolean): Promise<void>;
  phoneKeyringConfigure?(): Promise<void>;
  phoneKeyringForget?(): Promise<void>;
  phoneLoginCreate?(): Promise<{ qrSvg: string; expiresAt: number }>;
  phoneLoginPair?(code: string): Promise<void>;
  phoneLoginForget?(): Promise<void>;
  setTitleBarColors?(color: string, symbolColor: string): Promise<void>;
  systemAccentColor?(): Promise<{ name: string; light: string; dark: string; c1: string; c2: string; c3: string } | null>;
  installTimestamp?(): Promise<number | null>;
  phoneMediaState?(): Promise<PhoneMediaView | null>;
  phoneMediaViews?(): Promise<(PhoneMediaView & { serial: string })[]>;
  phoneMediaControl?(action: PhoneMediaAction, serial?: string): Promise<void>;
  getState(): Promise<AppState>;
  systemTheme?(): 'light' | 'dark' | undefined;
  onState(cb: (s: AppState) => void): () => void;
  /** M10: an app message (remote input, ring, status, reply, open-url) to a paired device: its answer. */
  appSend(deviceId: string, msg: Record<string, unknown>): Promise<{ status: number; body: unknown }>;
  /** M10: stops this device's own ringing. */
  ringStop(): Promise<void>;
  /** Keyboard and mouse: pair with a phone's wireless debugging (its "ip:port" and 6-digit code). */
  kvmPair(hostPort: string, code: string): Promise<void>;
  /** Start QR pairing for Android wireless debugging (generates QR SVG and polls adb mDNS). */
  kvmQrStart?(): Promise<void>;
  /** Cancel an in-progress wireless debugging QR pairing session. */
  kvmQrStop?(): Promise<void>;
  /** Keyboard and mouse: look again for phones adb can see. */
  kvmAdbRefresh(): Promise<void>;
  requestDebuggingFeature?(feature: 'desk' | 'mirror' | 'keyboard'): Promise<void>;
  /** Keyboard and mouse: bring the pointer back to this PC now. */
  kvmRelease(): Promise<void>;
  /** Keyboard and mouse: let this user read the mice and keyboards directly (asks for the password), or undo it. */
  kvmDirect(on: boolean): Promise<void>;
  /** Keyboard and mouse: the next keys pressed together on the PC become the switch shortcut. */
  kvmRecordHotkey(): Promise<void>;
  /** M10b: ends a live stream (desktop: by id from state.streams; Android: 'audio' | 'camera' | 'mic'). */
  streamStop(id: string): Promise<void>;
  /** M10b: 'audio' plays a PC's sound here (Android); 'camera' / 'mic' send this phone's to a PC; 'sound' sends this device's sound to another device. */
  streamStart?(deviceId: string, kind: 'audio' | 'camera' | 'mic' | 'sound', camera?: 'front' | 'back'): Promise<void>;
  /**
   * Desktop: turns a phone's camera, microphone or sound for this PC on or off from here (no tap on the
   * phone when it may come to the front; else it shows a notification to tap). Once on it shows in
   * state.streams with kind `kind` and peer `deviceId`. Rejects with a message to show when the phone does
   * not allow this PC on its Remote page, or its MeshDrop is too old to be asked.
   */
  streamAsk?(deviceId: string, kind: 'camera' | 'mic' | 'sound', on: boolean, camera?: 'front' | 'back'): Promise<void>;
  /**
   * M14: hosts a hotspot and offers it to Bluetooth-linked devices. When the Wi-Fi is on a network it
   * fails with "wifi-busy:<network>" unless `leaveNetwork` (the UI asks first).
   */
  hotspotStart?(leaveNetwork?: boolean): Promise<void>;
  /** M14: joins a hotspot (from an offer or typed in); `hosts` (ip:port) are tried as devices on it. "wifi-busy:<network>" as for hotspotStart. */
  hotspotJoin?(ssid: string, psk: string, hosts?: string[], leaveNetwork?: boolean): Promise<void>;
  /** M14: ends the hotspot this device hosts or leaves the joined one; drops an open offer. */
  hotspotStop?(): Promise<void>;
  /** M10: forgets one forwarded phone notification (or all with no key). */
  noteDismiss(key?: string): Promise<void>;
  pickFiles(): Promise<string[]>;
  pickFolder(): Promise<string | null>;
  pickSavePath(defaultName: string): Promise<string | null>;
  pickOpenPath(): Promise<string | null>;
  pathForFile(file: File): string;
  send(targets: string[] | 'all', items: SendItemInput[], opts?: SendOptions): Promise<void>;
  /**
   * PC: sets up every phone plugged in with USB debugging (keep-alive settings and permissions, through
   * adb). Absent on Android.
   */
  setupPhones?(): Promise<{ serial: string; model: string; status: 'done' | 'unauthorized' | 'not-installed' | 'offline' | 'failed'; steps: { label: string; ok: boolean }[]; hint?: string }[]>;
  /** PC (Linux): lists installed apps on an ADB-connected phone. */
  deskApps?(serial: string): Promise<{ pkg: string; label: string; system?: boolean }[]>;
  /** PC (Linux): app icons as data URLs (cached; missing ones fetched from the phone unless fetch is false). */
  deskIcons?(serial: string, pkgs: string[], fetch?: boolean): Promise<Record<string, string>>;
  /** PC (Linux): launches a phone desktop, mirror, or single app window via built-in scrcpy; returns the window id. */
  deskLaunch?(opts: DeskLaunchOpts): Promise<number>;
  /** PC (Linux): opens an app in the phone's App Group window (starts the group when there is none). */
  deskGroupOpen?(opts: DeskLaunchOpts & { pkg: string }): Promise<number>;
  /** PC (Linux): closes one app of an App Group window. */
  deskGroupClose?(id: number, pkg: string): Promise<void>;
  deskThemeSync?(serial: string, enabled?: boolean): Promise<boolean>;
  /** PC (Linux): closes one Android Desk window. */
  deskClose?(id: number): Promise<void>;
  /** Turns an app window portrait or landscape (the app moves to a new window, keeping its state); the new window's id. */
  deskOrient?(id: number, orient: 'portrait' | 'landscape'): Promise<number>;
  /** PC (Linux): stops all active Android Desk & Mirroring sessions. */
  deskStopAll?(): Promise<void>;
  /** PC (Linux): sends an Android keyevent (Home/Back/Recents/Power) via ADB. */
  deskKey?(serial: string, keycode: number, displayId?: number): Promise<void>;
  /** PC (Linux): recent call log from an ADB-connected phone. */
  phoneCalls?(serial: string): Promise<{ number: string; name?: string; date: number; type: number; duration: number }[]>;
  /** PC (Linux): dials a number on an ADB-connected phone. */
  phoneDial?(serial: string, number: string): Promise<void>;
  /** PC (Linux): recent SMS messages from an ADB-connected phone. */
  phoneSms?(serial: string): Promise<{ address: string; body: string; date: number; type: number }[]>;
  /** PC (Linux): opens/pre-fills an SMS on an ADB-connected phone. */
  phoneSendSms?(serial: string, address: string, body: string): Promise<void>;
  /** PC (Linux): triggers a quick phone setting over ADB (Wi-Fi, Bluetooth, DND, ringer, brightness, volume). */
  phoneQuickSetting?(serial: string, action: string): Promise<void>;
  /** PC (Linux): the phone's quick settings now (Wi-Fi, Bluetooth, Do Not Disturb, ringer, brightness). */
  phoneQuickState?(serial: string): Promise<PhoneQuickState>;
  /** PC (Linux): lists monitors available for Second screen. */
  extendoMonitors?(): Promise<string[]>;
  /** PC (Linux): starts the built-in Second screen server. */
  extendoStart?(opts?: ExtendoOpts): Promise<void>;
  /** PC (Linux): stops the built-in Second screen server. */
  extendoStop?(): Promise<void>;
  /** PC (Linux): switches display mode or disconnects the tablet. */
  extendoAction?(action: 'toggle-mode' | 'disconnect'): Promise<void>;
  secondScreenPair?(id: string, decision: SecondScreenDecision): Promise<void>;
  /** Android: discovers PCs running MeshDrop Second screen on Wi-Fi. */
  secondScreenDiscover?(): Promise<SecondScreenHost[]>;
  /** Android: opens the built-in Second screen receiver. */
  secondScreenConnect?(host: string, port: number | null, name: string): Promise<boolean>;
  /** PC (Linux): status of built-in Android Desk & Mirroring and Second screen. */
  engineStatus?(): Promise<EngineStatusView>;
  /** M11 phone as scanner (Android): a photo of a page, as a one-page PDF to send (null: cancelled). */
  scanDocument?(): Promise<SendItemInput | null>;
  /** M13 handoff. PC: send the browser's current page to a phone. Phone: open the PC's current page here. */
  handoffSend?(deviceId: string): Promise<void>;
  handoffPull?(): Promise<string | null>;
  /** PC: puts the browser extension in a folder your browser can load (returns the folder). */
  handoffExtension?(): Promise<string>;
  /** M12 watch party: host a room (here, or on a PC from a phone); returns its code and links. */
  /** `qrSvgs[i]` is the QR code of `links[i]`; `qrSvg` is the first one (older phones send only that). */
  watchCreate?(name: string): Promise<{ code: string; links: string[]; hostToken: string; qrSvg: string; qrSvgs?: string[] }>;
  /** The link to open for a code (this device's rooms, the hub, PCs on this network); null: not found. */
  watchResolve?(code: string): Promise<string | null>;
  /** Opens the player: a window on the PC, the browser on a phone. */
  watchOpen?(url: string): Promise<void>;
  watchEnd?(code: string): Promise<void>;
  /** PC: plays a video file from this PC in the room (no upload). */
  watchPlayLocal?(code: string, path: string): Promise<void>;
  /** M11 room mode. */
  roomStart?(minutes: number, title: string): Promise<void>;
  roomEnd?(): Promise<void>;
  roomPost?(paths: string[]): Promise<void>;
  roomSave?(id: string): Promise<string>;
  /** M11: cancels a scheduled send. */
  scheduleCancel(id: string): Promise<void>;
  /** M11 voice notes: saves recorded bytes (base64) as a file to send; returns its path. */
  saveBlob(name: string, base64: string): Promise<string>;
  sendClipboard(targets: string[] | 'all'): Promise<void>;
  resumeOutbox(): Promise<void>;
  removeOutbox(sessionId: string): Promise<void>;
  /** Looks at the device at host:port without trusting it; `code` is the pairing code both screens show. */
  pairProbe(host: string, port: number): Promise<{ deviceId: string; alias: string; code: string }>;
  /** `expectDeviceId`: the device whose pairing code the user checked; another one answering is refused. */
  addByAddress(host: string, port: number, alias: string, expectDeviceId?: string): Promise<void>;
  scanSubnet(): Promise<number>;
  hubInit(urls: string[]): Promise<void>;
  setHubUrls(urls: string[]): Promise<void>;
  /** Main hub: the members that run a relay hub, with their public wss:// addresses. */
  relaysSet(relays: { deviceId: string; urls: string[] }[]): Promise<void>;
  /** `group`: one QR any of your devices can scan (up to 20, 15 min); default single use (5 min). */
  createInvite(group?: boolean): Promise<{ uri: string; qrSvg: string; expiresAt: number }>;
  join(uri: string): Promise<'member' | 'provisional' | 'paired'>;
  revoke(deviceId: string): Promise<void>;
  exportRecovery(path: string, passphrase: string): Promise<void>;
  importRecovery(path: string, passphrase: string): Promise<void>;
  setSettings(patch: Partial<Settings>): Promise<Settings>;
  /** Linux: what the `phoneBrowsers` setting can choose from. */
  phoneApps?(): Promise<PhoneAppsView>;
  /** Hands the interface language's table (English → translation) to the native side: tray, notifications. */
  setLang(table: Record<string, string>): Promise<void>;
  guestStart(): Promise<{ url: string; qrSvg: string; expiresAt: number }>;
  /**
   * The Connection page's one QR: `url` is the guest page with this PC's one-time pair link after '#'
   * (a browser uses the page; its "Open in the app" button pairs the MeshDrop app). `appUri`/`appQrSvg`:
   * the pair link alone, for the app's own scanner. Desktop only (absent on phones).
   */
  connectStart?(): Promise<{ url: string; appUri: string; qrSvg: string; appQrSvg: string; expiresAt: number }>;
  connectEnd?(): Promise<void>;
  /** Adds a paired device to this PC's mesh (it joins by itself). */
  meshAdd?(deviceId: string): Promise<void>;
  /**
   * Device files: one request to a paired device's shared folders. op 'roots' → {roots:[{name,path}]},
   * 'list' {path} → {path, entries:[{name,dir,size,mtime}]}, 'mkdir'/'delete' {path}, 'rename' {path,to}.
   */
  fsCall?(deviceId: string, msg: { op: 'roots' | 'list' | 'mkdir' | 'delete' | 'rename'; path?: string; to?: string }): Promise<Record<string, unknown>>;
  /** Device files: copies a paired device's file into the inbox; its local path (open it with openFile). */
  fsGet?(deviceId: string, path: string): Promise<string>;
  /** Device files: copies picked files (pickFiles) into a folder of a paired device. */
  fsPut?(deviceId: string, dir: string, paths: string[]): Promise<void>;
  /** Device files (phone): opens the system screen that lets MeshDrop open this phone's files. */
  fsPermission?(): Promise<void>;
  /** Device files: opens a paired device's folders (all devices without an id) in Harbor Files or the file manager. */
  fsOpenApp?(deviceId?: string): Promise<'harbor' | 'files' | 'old' | 'none'>;
  /** Device files: the private local WebDAV address of a paired device's folders (for any file manager). */
  fsDavUrl?(deviceId?: string): Promise<string>;
  guestEnd(): Promise<void>;
  guestShare(paths: string[]): Promise<void>;
  guestUnshare(id: string): Promise<void>;
  guestAccept(id: string): Promise<void>;
  guestReject(id: string): Promise<void>;
  linkCreate(input: LinkCreateInput): Promise<{ id: string; url: string; qrSvg: string; expiresAt: number }>;
  linkRevoke(id: string): Promise<void>;
  reachDetect(): Promise<void>;
  reachSet(input: ReachInput): Promise<void>;
  /** Adds or changes a synced folder; `previousName` renames that one. */
  syncPut(name: string, folder: string, partners: string[], previousName?: string): Promise<void>;
  syncRemove(name: string): Promise<void>;
  /** A round now for one folder, or (no name) all of them. */
  syncNow(name?: string): Promise<void>;
  /** Android: photo backup to `target` ('' = off); `includeExisting`: also the photos already on the phone. */
  backupSet?(target: string, includeExisting: boolean): Promise<void>;
  backupPermission?(): Promise<void>;
  /** Desktop: shows the sync folder in the file manager. */
  openSyncFolder?(name: string): Promise<void>;
  openInbox(): Promise<void>;
  reveal(path: string): Promise<void>;
  /** Unpairs a manually paired device (it shows as nearby again: Pair re-pairs it). */
  unpair(deviceId: string): Promise<void>;
  /** Pins (or unpins) the received record `at` from `from`: it stays on top and Clear history keeps it. */
  receivedPin(at: number, from: string, pinned: boolean): Promise<void>;
  /** Removes the received record `at` from `from`, and with `files` its received files too. */
  receivedDelete(at: number, from: string, files: boolean): Promise<void>;
  /** Clear history: drops every unpinned record (the received files stay in the inbox). */
  receivedClear(): Promise<void>;
  /** Opens a received file in its default app (Android: the same as reveal). */
  openFile(path: string): Promise<void>;
  /** A preview (data: URL) of a received image or video, or null. */
  thumb(path: string): Promise<string | null>;
  registerClipboardShortcut(binding: string): Promise<void>;
  openConfigFolder(): Promise<void>;
  /** Android: the system picker, returning items with display names (content URIs are not readable paths). */
  pickItems?(kind: 'file' | 'dir'): Promise<SendItemInput[]>;
  /** Android: the categorised "Choose what to send" screen (Recent, Videos, Photos, Audio, Apps, APK files, Files). */
  chooseItems?(): Promise<SendItemInput[]>;
  /** Android: scans a QR code with the camera; its text, or null when cancelled. */
  scanQr?(): Promise<string | null>;
  /** Android: the items shared into MeshDrop (Share → MeshDrop), once. */
  takeSharedItems?(): Promise<SendItemInput[]>;
  /** Android: runs one step of the keep-alive checklist (opens the right system screen). */
  keepAliveAction?(id: string): Promise<void>;
  /** Share to Xiaomi add-on (Android): state of the running send or receive. Absent on desktop. */
  qrShareStatus?(): Promise<QrShareStatus>;
  /** Turns the Share to Xiaomi add-on on or off (off also stops what runs). */
  qrShareSetEnabled?(on: boolean): Promise<QrShareStatus>;
  /** Sends files to the phone whose Xiaomi receive code was scanned. */
  qrShareSend?(code: string, items: SendItemInput[]): Promise<QrShareStatus>;
  /** Hosts a hotspot and shows a code a Xiaomi phone scans to send here. */
  qrShareReceive?(): Promise<QrShareStatus>;
  qrShareStop?(): Promise<QrShareStatus>;
  /** Opens a received file (its `located` path) in another app. */
  qrShareOpen?(located: string): Promise<void>;
  /** Google Drive sync, reboot-safe resumable transfers, live sync & Harbor Files mount. */
  gdriveState?(mode?: 'summary' | number): Promise<GDriveStateView>;
  gdriveSaveConfig?(patch: {
    clientId?: string;
    clientSecret?: string;
    smallConcurrency?: number;
    largeConcurrency?: number;
    chunkSizeMb?: number;
    wifiOnly?: boolean;
    mountPath?: string;
    rcloneRemote?: string;
  }, mode?: 'summary'): Promise<GDriveStateView>;
  /** Opens Google sign-in in the browser; resolves with the new state once it has finished. */
  /** Signs in for the files MeshDrop puts on the Drive, or with `full` for the whole Drive; `email`: this account, changing what it allows. */
  /** Without `full`: the whole Drive with the person's own keys, else only the app's files. */
  gdriveAuthStart?(full?: boolean, email?: string): Promise<GDriveStateView>;
  /** Saves the person's own Google keys for the next sign-ins; two empty texts forget them. */
  gdriveSetOwnKeys?(clientId: string, clientSecret: string): Promise<GDriveStateView>;
  gdriveRequestAccess?(note: string): Promise<GDriveStateView>;
  gdriveCheckAccess?(): Promise<GDriveStateView>;
  gdriveLogout?(): Promise<GDriveStateView>;
  gdriveRefreshAbout?(): Promise<GDriveStateView>;
  gdriveList?(parentId: string, search?: string, foldersOnly?: boolean): Promise<GDriveFileView[]>;
  gdriveCreateFolder?(name: string, parentId: string): Promise<string>;
  gdriveTrash?(fileId: string): Promise<void>;
  onGDriveUpload?(callback: (event: GDriveUploadEvent) => void): () => void;
  gdriveUploadFolder?(localDir: string, driveParentId: string, deleteLocalAfter: boolean, driveFolderName?: string): Promise<{ queued: number; batchId: string; deferred?: boolean }>;
  gdriveUploadRemaining?(batchId: string, name: string): Promise<{ queued: number; batchId: string; deferred?: boolean }>;
  gdriveUploadFiles?(paths: string[], driveParentId: string, deleteLocalAfter: boolean, driveFolderName?: string): Promise<GDriveUploadSelectionResult>;
  gdriveDownloadFile?(driveFileId: string, fileName: string, totalBytes: number, destDir?: string): Promise<GDriveTransferView>;
  gdriveDownloadFolder?(driveFolderId: string, driveFolderName: string, destParentDir?: string): Promise<{ queued: number; batchId: string }>;
  gdrivePause?(id: string): Promise<GDriveStateView>;
  gdriveResume?(id: string): Promise<GDriveStateView>;
  gdriveRemoveTransfer?(id: string): Promise<GDriveStateView>;
  gdrivePauseBatch?(batchId: string): Promise<GDriveStateView>;
  gdriveResumeBatch?(batchId: string): Promise<GDriveStateView>;
  gdriveCancelBatch?(batchId: string): Promise<GDriveStateView>;
  gdriveCheckUploadSources?(batchIds: string[]): Promise<Record<string, string>>;
  gdriveRemoveUploadBatch?(batchId: string, name: string): Promise<GDriveStateView | null>;
  gdriveSetBatchPriority?(batchId: string, priority: number): Promise<GDriveStateView>;
  gdriveVerifyFolder?(localDir: string, driveFolderId: string, driveFolderName?: string): Promise<GDriveVerifyReportView>;
  gdriveUploadMissing?(localDir: string, driveFolderId: string, driveFolderName: string, relPaths: string[]): Promise<{ queued: number; batchId: string }>;
  gdrivePauseAll?(): Promise<GDriveStateView>;
  gdriveResumeAll?(): Promise<GDriveStateView>;
  gdriveCancelAll?(): Promise<GDriveStateView>;
  gdriveClearCompleted?(direction?: 'upload' | 'download', batchId?: string): Promise<GDriveStateView>;
  gdriveLiveAdd?(localPath: string, driveFolderId: string, driveFolderName: string, deleteLocalAfter: boolean, syncMode?: GDriveLiveSyncMode, deleteProtection?: GDriveDeleteProtectionLevel): Promise<GDriveStateView>;
  gdriveLiveConfirmDelete?(id: string, confirmTrash: boolean): Promise<GDriveStateView>;
  gdriveLiveRelink?(id: string, newLocalPath: string): Promise<GDriveStateView>;
  gdriveLiveSetProtection?(id: string, level: GDriveDeleteProtectionLevel): Promise<GDriveStateView>;
  gdriveSwitchAccount?(email: string): Promise<GDriveStateView>;
  gdriveRemoveAccount?(email: string): Promise<GDriveStateView>;
  gdriveLiveRemove?(id: string): Promise<GDriveStateView>;
  gdriveLiveSyncNow?(id: string): Promise<GDriveStateView>;
  gdriveMountStart?(): Promise<GDriveStateView>;
  gdriveMountStop?(): Promise<GDriveStateView>;
}

declare global {
  interface Window {
    meshdrop: DesktopApi;
  }
}

export type KvmSide = 'left' | 'right' | 'top' | 'bottom' | 'off';

/** One phone the PC's mouse and keyboard can move to. */
export interface KvmTarget {
  deviceId: string;
  /** The PC screen edge the phone sits past. */
  side: KvmSide;
  /** "a11y": the phone's Accessibility service (Normal); "adb": wireless debugging (a real mouse). */
  mode: 'a11y' | 'adb';
  /** adb serial to use (USB or ip:port); empty: found by the phone's address. */
  serial?: string;
}

export type KvmAccel = 'off' | 'low' | 'medium' | 'high';

export interface KvmSettings {
  on: boolean;
  targets: KvmTarget[];
  /** Pointer speed on the phone (0.25..8; 1 = one PC pixel is one dp on the phone). */
  speed: number;
  /** How much faster quick moves go on the phone, like the desktop's pointer acceleration (missing = 'medium'). */
  accel?: KvmAccel;
  /** Pushing past a screen edge goes to a phone without the shortcut first (default no). */
  edges?: boolean;
  /**
   * The switch shortcut: Super+Z (default), Ctrl+Shift or both Shift keys, pressed and let go alone;
   * Ctrl twice quickly; or one recorded on the PC, `combo:` + 2-3 keys joined by + (ctrl, shift,
   * alt, super or an evdev key code), e.g. combo:alt+45.
   */
  hotkey?: 'superz' | 'ctrlshift' | 'shifts' | 'ctrl2' | `combo:${string}`;
  /** Wireless debugging: right click is Back ("back") or a real right click ("click"). */
  rightClick: 'back' | 'click';
}

export interface KvmView {
  /** The helper reads the mouse and keyboard. */
  running: boolean;
  error?: string;
  /** The phone the mouse and keyboard drive now. */
  driving?: string;
  /** Phones adb sees (wireless debugging or USB). */
  adb: { serial: string; state: string; model?: string }[];
  /** This user may read the mouse and keyboard (false: "Set up once" is needed). */
  direct?: boolean;
  /** "Set up once" was done (its rule is in place). */
  directRule?: boolean;
  /** The shortcut was pressed: the next push past a phone's edge goes there. */
  armed?: boolean;
  /** Wireless debugging QR pairing session state (active while user is pairing by QR). */
  qrPair?: { state: 'waiting' | 'paired' | 'error'; svg?: string; message?: string };
}
