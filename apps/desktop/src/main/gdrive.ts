// Google Drive parallel sync, boot-time auto-resume (100-200 GB files),
// live folder sync (fs.watch), MD5-verified local space offload, and Harbor Files WebDAV/rclone mount.
import { execFile, spawn, spawnSync, type ChildProcess } from 'node:child_process';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import {
  createReadStream,
  createWriteStream,
  appendFileSync,
  existsSync,
  mkdirSync,
  lstatSync,
  realpathSync,
  rmdirSync,
  type Stats,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  unlinkSync,
  watch,
  writeFileSync,
  type FSWatcher,
} from 'node:fs';
import { lstat, open as fsOpen, readFile, readdir, realpath, stat } from 'node:fs/promises';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { homedir } from 'node:os';
import { basename, dirname, extname, join, relative, sep } from 'node:path';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { finished } from 'node:stream/promises';
import { promisify } from 'node:util';
import { DriveQueue, type ChangeArgs } from './gdrive-queue.ts';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreAsync, coreCall } from '@meshdrop/core/src/rust-engine.ts';
import { MountedDriveConflict, startMountPasteServer, type MountedPaste, type MountedDriveAction } from './gdrive-mount-paste.ts';
import type { GDriveUploadProgress, GDriveRunningTransfers, GDriveUploadSelectionResult, GDriveFolderUploadView } from '../shared/api.ts';
import { summarizeDrive, type DriveLiveSummary } from '../shared/drive-summary.ts';
import { DEVICE_SHOW_ARGS, parseDevices } from './netman.ts';

const _localCreds = Object.values(
  import.meta.glob<{ LOCAL_GDRIVE_CLIENT_ID?: string; LOCAL_GDRIVE_CLIENT_SECRET?: string }>('./gdrive-defaults.local.ts', { eager: true }),
)[0];
const LOCAL_GDRIVE_CLIENT_ID = _localCreds?.LOCAL_GDRIVE_CLIENT_ID ?? '';
const LOCAL_GDRIVE_CLIENT_SECRET = _localCreds?.LOCAL_GDRIVE_CLIENT_SECRET ?? '';

const DRIVE_API = 'https://www.googleapis.com/drive/v3';
const DRIVE_UPLOAD_API = 'https://www.googleapis.com/upload/drive/v3';
const OAUTH_AUTH_URL = 'https://accounts.google.com/o/oauth2/v2/auth';
/** The whole Drive; with ".file" only what MeshDrop put there. */
const FULL_SCOPE = 'https://www.googleapis.com/auth/drive';
const OAUTH_TOKEN_URL = 'https://oauth2.googleapis.com/token';
const FOLDER_MIME = 'application/vnd.google-apps.folder';
const SMALL_THRESHOLD = 5 * 1024 * 1024; // 5 MB
const TRANSFER_RETRY_MS = 30_000;
const execAsync = promisify(execFile);

class TransferWait extends Error {}

export interface GDriveFile {
  id: string;
  name: string;
  mimeType: string;
  size: number;
  md5Checksum?: string;
  sha256Checksum?: string;
  modifiedTime?: string;
  isFolder: boolean;
}

export interface GDriveVerifyIssue {
  localPath: string;
  relPath: string;
  size: number;
  reason?: string;
}

export interface GDriveVerifyReport {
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
  missing: GDriveVerifyIssue[];
  mismatched: GDriveVerifyIssue[];
  safeToDelete: boolean;
}

export interface GDriveTransfer {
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
  uploadLane?: 'small';
  fileName: string;
  sessionUri?: string;
  totalBytes: number;
  doneBytes: number;
  deleteLocalAfter: boolean;
  deletedLocal?: boolean;
  mountedCut?: { signature: string; root?: string };
  verified?: 'sha256' | 'md5' | 'mismatch';
  verifiedHash?: string;
  status: 'active' | 'paused' | 'completed' | 'failed';
  speedBps: number;
  message: string;
  updatedAt: number;
  retryAt?: number;
  sourceMissing?: boolean;
  updateDriveFileId?: string;
}

/** As the core writes it (packages/core-rs/src/os.rs `signature`): Windows has no change time alike in both. */
function sourceSignature(info: Stats): string {
  if (process.platform === 'win32') return [info.ino, info.size, info.mtimeMs].join(':');
  return [info.dev, info.ino, info.size, info.mtimeMs, info.ctimeMs].join(':');
}

function pruneMountedCut(directory: string, root: string): void {
  while (directory === root || directory.startsWith(root + sep)) {
    try {
      if (realpathSync(directory) !== directory) return;
      rmdirSync(directory);
    } catch {
      return; // keep directories with remaining files, including later additions
    }
    directory = dirname(directory);
  }
}

function removeMountedCutSource(transfer: GDriveTransfer): boolean {
  const cut = transfer.mountedCut;
  if (!cut) return false;
  if (inCore) return coreCall<boolean>('drive', { method: 'driveCutRemove', args: { path: transfer.localPath, ...cut } });
  try {
    const info = lstatSync(transfer.localPath);
    if (!info.isFile() || sourceSignature(info) !== cut.signature
      || realpathSync(transfer.localPath) !== transfer.localPath) return false;
    unlinkSync(transfer.localPath);
  } catch {
    return false;
  }
  if (cut.root) pruneMountedCut(dirname(transfer.localPath), cut.root);
  return true;
}

function uploadLane(size: number): GDriveTransfer['uploadLane'] {
  return size < SMALL_THRESHOLD ? 'small' : undefined;
}

type UploadSource = Pick<GDriveTransfer, 'localPath' | 'driveId' | 'totalBytes' | 'deleteLocalAfter'>
  & Partial<Pick<GDriveTransfer, 'driveFolderName' | 'batchId' | 'batchName' | 'batchRootLocal' | 'batchRootDriveId' | 'batchExpectedFiles' | 'mountedCut' | 'fileName' | 'updateDriveFileId'>>;

export type GDriveLiveSyncMode = 'mirror' | 'update-keep-deleted' | 'keep-all-numbered';
export type GDriveDeleteProtectionLevel = 'strict' | 'normal' | 'relaxed';

export interface GDrivePendingDeleteWarning {
  count: number;
  totalTracked: number;
  reason: string;
  files: string[];
  detectedAt: number;
}

export interface GDriveLiveRule {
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
  synced?: Record<string, string>;
}

export interface GDriveSavedAccount {
  email: string;
  accessToken?: string;
  refreshToken?: string;
  expiresAt?: number;
  /** false: only the files MeshDrop put on the Drive. Not set: signed in before 0.13.4, with full access. */
  fullAccess?: boolean;
  /** The person's own Google keys this account signed in with; not set: the app's keys. A token works only with its keys. */
  keyId?: string;
  keySecret?: string;
  quotaUsageBytes?: number;
  quotaLimitBytes?: number;
}

export interface GDriveConfig {
  clientId: string;
  clientSecret: string;
  accessToken?: string;
  refreshToken?: string;
  expiresAt?: number;
  accountEmail?: string;
  fullAccess?: boolean;
  keyId?: string;
  keySecret?: string;
  /** The person's own Google keys, for the next sign-ins. */
  ownClientId?: string;
  ownClientSecret?: string;
  /** Requests for Full Drive access, by account. The developer answers them (apps/user-counter). */
  access?: Record<string, AccessRequest>;
  accounts?: GDriveSavedAccount[];
  quotaUsageBytes?: number;
  quotaLimitBytes?: number;
  smallConcurrency: number;
  largeConcurrency: number;
  chunkSizeMb: number;
  wifiOnly: boolean;
  mountPath: string;
  rcloneRemote: string;
  webdavPort: number;
}

interface AccessRequest {
  /** The secret this device asks for the answer with; empty: the account had full access before anyone had to ask. */
  token: string;
  state: 'waiting' | 'accepted' | 'declined';
  asked: number;
  /** With an accepted request: the Google client for full access. Not set: the app's own. */
  keyId?: string;
  keySecret?: string;
}

/** A person's own Google client, from their own Google Cloud project. */
interface OwnKeys {
  keyId: string;
  keySecret: string;
}

interface FolderUpload {
  batchId: string;
  localDir: string;
  destination: string;
  rootDriveId?: string;
  name: string;
  expected: number;
  deleteLocalAfter: boolean;
  retryAt: number;
  attempts?: number;
  error?: string;
  paused?: boolean;
}

/** What a Live Sync round in the core found since the last look. */
/** News of a job of the core; which of it there is depends on the job. */
interface SyncNews {
  checked: number;
  total: number;
  made: Record<string, string>;
  uploads: Array<{ rel: string; signature: string; path: string; parentId: string; fileName?: string; updateId?: string }>;
  synced: Record<string, string>;
  dropped: string[];
  end: null | { error?: string };
}

/** How a round of Live Sync ended. */
interface SyncEnd {
  message?: string;
  changed?: boolean;
  finished?: boolean;
  clearPending?: boolean;
  pendingDelete?: Omit<GDrivePendingDeleteWarning, 'detectedAt'>;
}

/** How a paste into the mounted Drive, or a change there, ended. */
interface MountEnd {
  conflict?: { name: string; canMerge: boolean };
}

/** A file pasted into the mounted Drive. */
interface PastedFile {
  path: string;
  size: number;
  parentId: string;
  label: string;
  fileName: string;
  /** For a Cut: what tells whether the file is still the same, and the pasted folder it is in. */
  signature?: string;
  root?: string | null;
  verified?: 'sha256' | 'md5';
  verifiedHash?: string;
}

interface Pasted {
  uploads: PastedFile[];
  /** On Drive already. */
  there: PastedFile[];
  emptyDirs: Array<{ path: string; root: string }>;
}

/** A folder here compared with the one on Drive. */
interface ComparedFolder {
  /** How many of its files were compared. */
  files: number;
  /** The folder on Drive, when it is there. */
  root?: string;
  conflicts: number;
  planned: Array<{ path: string; dir: string; size: number }>;
  there: Array<{ path: string; parentId: string; size: number; verified: 'sha256' | 'md5'; verifiedHash: string }>;
  /** The folders below it that are on Drive: path → id. */
  known: Map<string, string>;
}

interface PersistedState {
  config: GDriveConfig;
  transfers: GDriveTransfer[];
  liveRules: GDriveLiveRule[];
  folderUploads: FolderUpload[];
  cancelledFolderBatches: string[];
  totalFreedBytes: number;
}

export interface GDrivePublicState {
  authenticated: boolean;
  accountEmail?: string;
  /** Whether MeshDrop sees the active account's whole Drive, or only the files it put there. */
  fullAccess: boolean;
  accounts?: Array<{ email: string; active: boolean; fullAccess: boolean; ownKeys: boolean; quotaUsageBytes: number; quotaLimitBytes: number }>;
  /** The active account's request for Full Drive access. */
  access?: { state: AccessRequest['state']; asked: number };
  quotaUsageBytes: number;
  quotaLimitBytes: number;
  totalFreedBytes: number;
  config: {
    clientId: string;
    hasClientSecret: boolean;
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
  transfers: GDriveTransfer[];
  summary?: DriveLiveSummary;
  revision: number;
  running: GDriveRunningTransfers;
  folderUploads: GDriveFolderUploadView[];
  cancelledFolderBatches: string[];
  delta?: { removed: string[] };
  liveRules: Omit<GDriveLiveRule, 'synced'>[];
}

function defaultState(): PersistedState {
  return {
    config: {
      clientId: LOCAL_GDRIVE_CLIENT_ID,
      clientSecret: LOCAL_GDRIVE_CLIENT_SECRET,
      smallConcurrency: 8,
      largeConcurrency: 4,
      chunkSizeMb: 64,
      wifiOnly: true,
      mountPath: join(homedir(), 'GoogleDrive'),
      rcloneRemote: 'gdrive:',
      webdavPort: 47295,
    },
    transfers: [],
    liveRules: [],
    folderUploads: [],
    cancelledFolderBatches: [],
    totalFreedBytes: 0,
  };
}

function b64url(buf: Buffer): string {
  return buf.toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Whether the Rust core (core-rs/src/drive.rs) does the Drive work; set when a GDriveManager starts. */
let inCore = false;

/** A file's hex digest from the core; null without the core or when it could not read the file. */
async function rustDigest(filePath: string, md5: boolean): Promise<string | null> {
  if (!inCore) return null;
  return (await coreAsync<Record<string, string>>('driveHash', { paths: [filePath], md5 }))[filePath] ?? null;
}

/** How a transfer in the core stands (driveWait). */
interface DriveJob {
  version: number;
  done: number;
  total: number | null;
  session: string | null;
  speed: number;
  step: 'starting' | 'sending' | 'checking';
  algo: '' | 'sha256' | 'md5';
  end: DriveEnd | { ok: false; kind: 'network' | 'http' | 'file' | 'changed' | 'mismatch' | 'stopped' | 'bug'; error: string; code?: string | null } | null;
}
interface DriveEnd {
  ok: true;
  id: string;
  bytes: number;
  verified: 'sha256' | 'md5' | null;
  hash: string | null;
}

async function computeMd5(filePath: string): Promise<string> {
  const fromRust = await rustDigest(filePath, true);
  if (fromRust) return fromRust;
  return new Promise((resolve, reject) => {
    const hash = createHash('md5');
    const stream = createReadStream(filePath, { highWaterMark: 1024 * 1024 });
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('error', reject);
    stream.on('end', () => resolve(hash.digest('hex')));
  });
}

async function computeSha256(filePath: string): Promise<string> {
  const fromRust = await rustDigest(filePath, false);
  if (fromRust) return fromRust;
  return new Promise((resolve, reject) => {
    const hash = createHash('sha256');
    const stream = createReadStream(filePath, { highWaterMark: 1024 * 1024 });
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('error', reject);
    stream.on('end', () => resolve(hash.digest('hex')));
  });
}

function numberedDriveName(name: string, folder: boolean, taken: (name: string) => boolean): string {
  const extension = folder ? '' : extname(name);
  const stem = extension ? name.slice(0, -extension.length) : name;
  let numbered: string;
  let n = 2;
  do {
    numbered = `${stem} (${n++})${extension}`;
  } while (taken(numbered));
  return numbered;
}

function indexDriveFilesByName(files: readonly GDriveFile[]): Map<string, GDriveFile[]> {
  const index = new Map<string, GDriveFile[]>();
  for (const file of files) {
    const sameName = index.get(file.name);
    if (sameName) sameName.push(file);
    else index.set(file.name, [file]);
  }
  return index;
}

async function alreadyAvailableOnDrive(
  localPath: string,
  size: number,
  matches: readonly GDriveFile[],
): Promise<{ verified: 'sha256' | 'md5'; verifiedHash: string } | undefined> {
  const candidates = matches.filter((file) => !file.isFolder && file.size === size);
  if (candidates.some((file) => file.sha256Checksum)) {
    const sha256 = await computeSha256(localPath);
    if (candidates.some((file) => file.sha256Checksum?.toLowerCase() === sha256)) {
      return { verified: 'sha256', verifiedHash: sha256 };
    }
  }
  if (!candidates.some((file) => !file.sha256Checksum && file.md5Checksum)) return undefined;
  const md5 = await computeMd5(localPath);
  if (candidates.some((file) => !file.sha256Checksum && file.md5Checksum?.toLowerCase() === md5)) {
    return { verified: 'md5', verifiedHash: md5 };
  }
}

async function walkFiles(dir: string, unreadable?: () => void): Promise<string[]> {
  const out: string[] = [];
  const stack = [dir];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    let entries;
    try {
      entries = await readdir(cur, { withFileTypes: true });
    } catch {
      unreadable?.();
      continue;
    }
    for (const e of entries) {
      if (e.name.startsWith('.') || e.name.endsWith('.part')) continue;
      const full = join(cur, e.name);
      if (e.isDirectory()) stack.push(full);
      else if (e.isFile()) out.push(full);
    }
  }
  return out;
}

function xmlEscape(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
}

/** Errors worth retrying later: no network, DNS, resets, timeouts, Google 429/5xx, or a source disk not mounted yet. */
function isTransient(err: unknown): boolean {
  if (err instanceof TypeError) return true; // fetch failed
  const m = err instanceof Error ? `${err.message} ${String((err as { cause?: unknown }).cause ?? '')}` : String(err);
  return /fetch failed|ENOTFOUND|EAI_AGAIN|ECONN|ETIMEDOUT|ENETUNREACH|EHOSTUNREACH|socket|network|Local file missing|Failed to refresh|retries exhausted|\((429|5\d\d)\)/i.test(m);
}

function storageUnavailable(err: unknown): boolean {
  const code = (err as NodeJS.ErrnoException | null)?.code;
  return code === 'ENOENT' || code === 'ENOTDIR' || code === 'ENODEV' || code === 'ENXIO'
    || code === 'ESTALE' || code === 'EIO';
}

/** Makes a change of the saved queue to a record here: null removes a field. */
function patchTransfer(t: GDriveTransfer, patch: Record<string, unknown>): void {
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete (t as unknown as Record<string, unknown>)[k];
    else (t as unknown as Record<string, unknown>)[k] = v;
  }
}

export class GDriveManager {
  private readonly statePath: string;
  private state: PersistedState;
  private server: Server | null = null;
  private stopMountPaste?: () => void;
  private pendingPkce: { verifier: string; state: string; redirectUri: string; full: boolean; email?: string; own?: OwnKeys } | null = null;
  /** The sign-in the app is waiting for: settled by the OAuth callback, a newer sign-in or the timeout. */
  private signInWait: { resolve: (s: GDrivePublicState) => void; reject: (e: Error) => void } | null = null;
  /** The sign-in in progress: another click reopens its page instead of starting over. */
  private signInPending: { url: string; done: Promise<GDrivePublicState> } | null = null;
  private yieldedIds = new Set<string>();
  private runningIds = new Set<string>();
  private cancelledBatches = new Set<string>();
  private pausedBatches = new Set<string>();
  private readonly preparingFolders = new Map<string, string>();
  private watchers = new Map<string, FSWatcher>();
  private debounceTimers = new Map<string, NodeJS.Timeout>();
  private liveSyncing = new Set<string>();
  private rcloneProc: ChildProcess | null = null;
  private periodicTimer: NodeJS.Timeout | null = null;
  private startupTask: NodeJS.Immediate | null = null;
  private pumpTask: NodeJS.Immediate | null = null;
  private retryTimer: NodeJS.Timeout | null = null;
  private folderRetryTimer?: NodeJS.Timeout;
  /** The core's clock (core-rs/src/drive_clock.rs): it watches the Live Sync folders and says what is due. */
  private clock?: Promise<number>;
  private meteredCheck?: { expiresAt: number; result: Promise<boolean> };
  private stopped = false;
  private readonly store: DriveQueue;
  private readonly transfersById = new Map<string, GDriveTransfer>();
  private cachedRclone?: boolean;
  private cachedSummary?: { revision: number; summary: ReturnType<typeof summarizeDrive> };
  private revision = 0;
  private resetRevision = 0;
  private readonly changedSince = new Map<string, number>();

  private readonly liveSyncNotice?: (folder: string, message: string) => void;
  private readonly rustHelperPath?: string;

  constructor(homeDir: string, liveSyncNotice?: (folder: string, message: string) => void, rustHelperPath?: string) {
    this.liveSyncNotice = liveSyncNotice;
    this.rustHelperPath = rustHelperPath;
    // Tests give no helper path and fake `fetch`, which the core does not use.
    inCore = rustHelperPath !== undefined && engineKind() === 'rust';
    this.statePath = join(homeDir, 'gdrive-state.json');
    this.store = new DriveQueue(join(homeDir, 'gdrive-queue.sqlite3'));
    const stored = this.store.load<PersistedState>();
    const storedScheduling = new Map(stored?.transfers.map((t) => [t.id, { retryAt: t.retryAt, lane: t.uploadLane, batch: t.batchId }]));
    this.state = this.load(stored);
    for (const t of this.state.transfers) this.transfersById.set(t.id, t);
    if (!stored) this.store.write(this.state.transfers, [], this.metadata());
    else this.store.write(this.state.transfers.filter((t) => {
      const previous = storedScheduling.get(t.id);
      return t.retryAt !== previous?.retryAt || t.uploadLane !== previous?.lane || t.batchId !== previous?.batch;
    }), []);
  }

  private load(stored?: PersistedState): PersistedState {
    const def = defaultState();
    try {
      if (stored || existsSync(this.statePath)) {
        const parsed = stored ?? JSON.parse(readFileSync(this.statePath, 'utf8')) as Partial<PersistedState>;
        const mergedCfg = { ...def.config, ...(parsed.config ?? {}) };
        if (!mergedCfg.clientId) mergedCfg.clientId = LOCAL_GDRIVE_CLIENT_ID;
        if (!mergedCfg.clientSecret) mergedCfg.clientSecret = LOCAL_GDRIVE_CLIENT_SECRET;
        const liveRules: GDriveLiveRule[] = Array.isArray(parsed.liveRules) ? parsed.liveRules : [];
        const normalizeBatch = (t: GDriveTransfer): GDriveTransfer => {
          if (t.direction === 'upload' && t.status !== 'completed') t.uploadLane = uploadLane(t.totalBytes);
          // Persist the wait across restarts and cap it if the system clock moved backwards.
          if (t.status === 'active' && Number.isFinite(t.retryAt)) {
            t.retryAt = Math.min(t.retryAt!, Date.now() + TRANSFER_RETRY_MS);
          } else {
            delete t.retryAt;
          }
          // Only re-group legacy or per-file transfers (where batchId was missing or equal to transfer id)
          if (t.batchId && t.batchId !== t.id) return t;
          const lp = t.localPath || '';
          const matchedRule = liveRules.find((r) => lp === r.localPath || lp.startsWith(`${r.localPath}/`) || lp.startsWith(`${r.localPath}\\`));
          if (matchedRule) {
            return {
              ...t,
              batchId: `live:${matchedRule.id}`,
              batchName: `Live Sync: ${basename(matchedRule.localPath) || matchedRule.driveFolderName}`,
            };
          }
          const dfn = (t.driveFolderName || '').trim();
          const segs = dfn.split(/\s*\/\s*/).filter(Boolean);
          if (segs.length >= 3) {
            const rootSegs = segs.slice(0, 3);
            return {
              ...t,
              batchId: `legacy:${rootSegs.join('/')}`,
              batchName: rootSegs[rootSegs.length - 1] ?? 'Previous uploads',
            };
          }
          if (segs.length === 2) {
            return {
              ...t,
              batchId: `legacy:${segs.join('/')}`,
              batchName: segs[1] ?? 'Previous uploads',
            };
          }
          const parent = dirname(lp);
          if (parent && parent !== '.' && parent !== '/') {
            return {
              ...t,
              batchId: `legacy-dir:${parent}`,
              batchName: basename(parent) || 'Previous uploads',
            };
          }
          return {
            ...t,
            batchId: 'legacy:default',
            batchName: 'Previous uploads',
          };
        };
        return {
          config: mergedCfg,
          transfers: Array.isArray(parsed.transfers) ? parsed.transfers.map(normalizeBatch) : [],
          liveRules,
          folderUploads: Array.isArray(parsed.folderUploads) ? parsed.folderUploads : [],
          cancelledFolderBatches: Array.isArray(parsed.cancelledFolderBatches) ? parsed.cancelledFolderBatches : [],
          totalFreedBytes: typeof parsed.totalFreedBytes === 'number' ? parsed.totalFreedBytes : 0,
        };
      }
    } catch {
      // fall through
    }
    return def;
  }

  private metadata(): Omit<PersistedState, 'transfers'> {
    const { config, liveRules, folderUploads, cancelledFolderBatches, totalFreedBytes } = this.state;
    return { config, liveRules, folderUploads, cancelledFolderBatches, totalFreedBytes };
  }

  private save(): void {
    this.store.write([], [], this.metadata());
  }

  private saveTransfers(changed: readonly GDriveTransfer[], options?: { metadata?: boolean }): void {
    const existing = changed.filter((t) => this.transfersById.has(t.id));
    this.store.write(existing, [], options?.metadata ? this.metadata() : undefined);
    if (existing.length) this.trackChanges(existing);
  }

  private addTransfers(transfers: GDriveTransfer[]): void {
    this.store.write(transfers, []);
    if (transfers.length) this.trackChanges(transfers);
    if (transfers.length === 1) this.state.transfers.unshift(transfers[0]!);
    else this.state.transfers = transfers.concat(this.state.transfers);
    for (const t of transfers) this.transfersById.set(t.id, t);
  }

  /** One change of the saved queue, made to the records here as well: what it did. */
  private changeQueue(args: ChangeArgs): { changed: number; removed: number } {
    const r = this.store.change(args);
    const changed = new Set<GDriveTransfer>();
    for (const { ids, patch } of r.changes) {
      for (const id of ids) {
        const t = this.transfersById.get(id);
        if (!t) continue;
        patchTransfer(t, patch);
        changed.add(t);
      }
    }
    const removed = r.removed.flatMap((id) => this.transfersById.get(id) ?? []);
    for (const t of removed) this.transfersById.delete(t.id);
    if (removed.length) this.state.transfers = this.state.transfers.filter((t) => this.transfersById.has(t.id));
    const front = args.what === 'priority' && (args.priority ?? 0) > 0;
    if (front) {
      for (const t of changed) this.yieldedIds.delete(t.id);
      const inBatch = (t: GDriveTransfer) => t.batchId === args.batch;
      this.state.transfers = [...this.state.transfers.filter(inBatch), ...this.state.transfers.filter((t) => !inBatch(t))];
    }
    for (const id of r.yield) this.yieldedIds.add(id);
    if (changed.size || removed.length || args.meta !== undefined) this.trackChanges([...changed, ...removed], front && changed.size > 0);
    return { changed: changed.size, removed: removed.length };
  }

  private trackChanges(transfers: readonly GDriveTransfer[], reset = false): void {
    const revision = ++this.revision;
    if (reset || this.changedSince.size + transfers.length > 16_384) {
      this.changedSince.clear();
      this.resetRevision = revision;
      return;
    }
    for (const { id } of transfers) this.changedSince.set(id, revision);
  }

  private isAuthenticated(): boolean {
    return Boolean(this.state.config.accessToken || this.state.config.refreshToken);
  }

  private hasRclone(refresh = false): boolean {
    if (!refresh && this.cachedRclone !== undefined) return this.cachedRclone;
    const res = spawnSync(process.platform === 'win32' ? 'where' : 'which', ['rclone'], { stdio: 'ignore' });
    return this.cachedRclone = res.status === 0;
  }

  public getPublicState(mode?: 'summary' | number): GDrivePublicState {
    const c = this.state.config;
    const delta = typeof mode === 'number' && mode >= this.resetRevision && mode <= this.revision;
    let transfers: GDriveTransfer[] = [];
    const removed: string[] = [];
    if (delta) {
      for (const [id, revision] of this.changedSince) {
        if (revision <= mode) continue;
        const transfer = this.transfersById.get(id);
        if (transfer) transfers.push(transfer);
        else removed.push(id);
      }
      transfers.reverse();
    } else if (mode !== 'summary') {
      // Never serialize 100k+ historical completed rows over Electron IPC (blocks main-process event loop & audio streams).
      // Keep 100% of active/queued/paused/failed transfers and the 500 most recent completed transfers for the UI.
      const active = this.state.transfers.filter((t) => t.status !== 'completed');
      const completed = this.state.transfers.filter((t) => t.status === 'completed').slice(0, 500);
      transfers = active.concat(completed);
    }
    const savedAccounts = (c.accounts ?? []).filter((a) => Boolean(a.email));
    if (c.accountEmail && this.isAuthenticated() && !savedAccounts.some((a) => a.email === c.accountEmail)) {
      savedAccounts.unshift({
        email: c.accountEmail,
        accessToken: c.accessToken,
        refreshToken: c.refreshToken,
        expiresAt: c.expiresAt,
        fullAccess: c.fullAccess,
        keyId: c.keyId,
        keySecret: c.keySecret,
        quotaUsageBytes: c.quotaUsageBytes,
        quotaLimitBytes: c.quotaLimitBytes,
      });
    }
    const asked = c.accountEmail ? c.access?.[c.accountEmail] : undefined;
    const view: GDrivePublicState = {
      authenticated: this.isAuthenticated(),
      accountEmail: c.accountEmail,
      fullAccess: c.fullAccess !== false,
      access: asked && { state: asked.state, asked: asked.asked },
      accounts: savedAccounts.map((a) => ({
        email: a.email,
        active: a.email === c.accountEmail,
        fullAccess: a.fullAccess !== false,
        ownKeys: Boolean(a.keyId) && !Object.values(c.access ?? {}).some((x) => x.keyId === a.keyId),
        quotaUsageBytes: a.quotaUsageBytes ?? 0,
        quotaLimitBytes: a.quotaLimitBytes ?? 0,
      })),
      quotaUsageBytes: c.quotaUsageBytes ?? 0,
      quotaLimitBytes: c.quotaLimitBytes ?? 0,
      totalFreedBytes: this.state.totalFreedBytes,
      config: {
        clientId: c.clientId,
        hasClientSecret: Boolean(c.clientSecret),
        ownClientId: c.ownClientId,
        smallConcurrency: c.smallConcurrency,
        largeConcurrency: c.largeConcurrency,
        chunkSizeMb: c.chunkSizeMb,
        wifiOnly: c.wifiOnly !== false,
        mountPath: c.mountPath,
        rcloneRemote: c.rcloneRemote,
        webdavUrl: `dav://127.0.0.1:${c.webdavPort}/webdav/`,
      },
      mount: {
        rcloneInstalled: this.hasRclone(),
        mounted: Boolean(this.rcloneProc && this.rcloneProc.exitCode === null),
        mountPath: c.mountPath,
      },
      transfers,
      revision: this.revision,
      running: this.getRunningTransfers(),
      folderUploads: this.state.folderUploads.map(({ batchId, name, expected, error, paused, retryAt }) => ({
        batchId, name, expected, error, paused, retryAt,
      })),
      cancelledFolderBatches: [...this.state.cancelledFolderBatches],
      ...(delta ? { delta: { removed } } : {}),
      liveRules: this.state.liveRules.map(({ synced: _s, ...rest }) => rest),
    };
    if (mode === 'summary') {
      if (this.cachedSummary && this.cachedSummary.revision === this.revision) {
        view.summary = this.cachedSummary.summary;
      } else {
        const summary = summarizeDrive({ ...view, transfers: this.state.transfers });
        this.cachedSummary = { revision: this.revision, summary };
        view.summary = summary;
      }
    }
    return view;
  }

  public async start(): Promise<void> {
    if (this.periodicTimer || this.clock) return;
    this.stopped = false;
    this.startLocalHttpServer();
    try {
      writeFileSync(join(dirname(this.statePath), 'gdrive-dav-url'), `dav://127.0.0.1:${this.state.config.webdavPort}/webdav/\n`, { mode: 0o600 });
    } catch {
      /* ignore */
    }

    this.startupTask = setImmediate(() => {
      void this.restoreQueue().catch((error: unknown) => console.error('Could not restore the Google Drive queue:', error));
    });

    if (inCore) {
      void this.runClock().catch((error: unknown) => console.error('The Google Drive clock stopped:', error));
      return;
    }
    this.periodicTimer = setInterval(() => {
      if (!this.isAuthenticated()) return;
      this.pumpQueue();
      this.scheduleFolderRetries();
      for (const rule of this.state.liveRules) {
        if (rule.enabled) {
          void this.attachWatcher(rule);
          void this.runLiveSync(rule.id).catch(() => {});
        }
      }
    }, 120_000);
  }

  private async runClock(): Promise<void> {
    const clock = this.clock = coreAsync<number>('driveClockStart', {});
    const id = await clock;
    while (this.clock === clock) {
      const due = await coreAsync<{ stopped?: boolean; sync: string[]; folder: string | null; queue: boolean }>('driveClockWait', { id });
      if (due.stopped || this.clock !== clock) return;
      if (!this.isAuthenticated()) continue;
      if (due.queue) this.pumpQueue();
      const plan = this.state.folderUploads.find((item) => item.batchId === due.folder);
      if (plan) void this.prepareSavedFolder(plan).catch((error: unknown) => console.error('Could not prepare Drive folder:', error));
      for (const rule of due.sync) void this.runLiveSync(rule).catch(() => {});
      if (due.queue) this.setClock();
    }
  }

  /** Tells the clock which folders to watch and which folder uploads wait. */
  private setClock(): void {
    const ready = this.isAuthenticated();
    const preparing = new Set(this.preparingFolders.values());
    const args = {
      rules: ready ? this.state.liveRules.filter((rule) => rule.enabled).map((rule) => ({ id: rule.id, path: rule.localPath })) : [],
      retries: ready ? this.state.folderUploads.filter((plan) => !plan.paused && !plan.error && !preparing.has(plan.batchId)).map(({ batchId, retryAt }) => ({ batchId, retryAt })) : [],
    };
    void this.clock?.then((id) => coreAsync('driveClockSet', { id, ...args })).catch((error: unknown) => {
      if (!this.stopped) console.error('Google Drive clock:', error);
    });
  }

  private async restoreQueue(): Promise<void> {
    this.startupTask = null;
    if (!this.isAuthenticated()) return;
    const roots = new Map<string, Promise<boolean>>();
    for (const t of this.state.transfers) {
      if (t.direction !== 'upload' || t.status !== 'active' || !t.batchRootLocal || roots.has(t.batchRootLocal)) continue;
      roots.set(t.batchRootLocal, stat(t.batchRootLocal).then(() => false, (err: NodeJS.ErrnoException) =>
        err.code === 'ENOENT' || err.code === 'ENOTDIR'));
    }
    const missingRoots = new Set<string>();
    for (const [root, missing] of roots) if (await missing) missingRoots.add(root);
    if (this.stopped || !this.isAuthenticated()) return;
    this.changeQueue({ what: 'restore', missing: [...missingRoots] });
    void this.refreshAbout().catch(() => {});
    this.pumpQueue();
    this.scheduleFolderRetries();
    for (const rule of this.state.liveRules) {
      if (rule.enabled) {
        void this.attachWatcher(rule);
        void this.runLiveSync(rule.id).catch(() => {});
      }
    }
  }

  public stop(): void {
    this.stopped = true;
    this.stopMountPaste?.();
    this.stopMountPaste = undefined;
    if (this.periodicTimer) clearInterval(this.periodicTimer);
    void this.clock?.then((id) => coreAsync('driveClockStop', { id })).catch(() => {});
    this.clock = undefined;
    if (this.startupTask) clearImmediate(this.startupTask);
    if (this.pumpTask) clearImmediate(this.pumpTask);
    if (this.retryTimer) clearTimeout(this.retryTimer);
    if (this.folderRetryTimer) clearTimeout(this.folderRetryTimer);
    this.periodicTimer = null;
    this.startupTask = null;
    this.pumpTask = null;
    this.retryTimer = null;
    for (const w of this.watchers.values()) w.close();
    this.watchers.clear();
    for (const t of this.debounceTimers.values()) clearTimeout(t);
    this.debounceTimers.clear();
    if (this.server) {
      this.server.close();
      this.server = null;
    }
    try {
      unlinkSync(join(dirname(this.statePath), 'gdrive-dav-url'));
    } catch {
      /* ignore */
    }
    this.stopMount();
  }

  public saveConfig(patch: {
    clientId?: string;
    clientSecret?: string;
    smallConcurrency?: number;
    largeConcurrency?: number;
    chunkSizeMb?: number;
    wifiOnly?: boolean;
    mountPath?: string;
    rcloneRemote?: string;
  }, mode?: 'summary'): GDrivePublicState {
    const current = this.state.config;
    const c = { ...current };
    if (patch.clientId !== undefined) c.clientId = patch.clientId.trim();
    if (patch.clientSecret !== undefined && patch.clientSecret.trim() !== '') {
      c.clientSecret = patch.clientSecret.trim();
    }
    if (patch.smallConcurrency !== undefined && Number.isFinite(patch.smallConcurrency)) c.smallConcurrency = Math.max(1, Math.min(16, Math.round(patch.smallConcurrency)));
    if (patch.largeConcurrency !== undefined && Number.isFinite(patch.largeConcurrency)) c.largeConcurrency = Math.max(1, Math.min(8, Math.round(patch.largeConcurrency)));
    if (patch.chunkSizeMb !== undefined && Number.isFinite(patch.chunkSizeMb)) c.chunkSizeMb = Math.max(4, Math.min(64, Math.round(patch.chunkSizeMb)));
    if (patch.wifiOnly !== undefined) c.wifiOnly = patch.wifiOnly;
    if (patch.mountPath !== undefined && patch.mountPath.trim()) c.mountPath = patch.mountPath.trim();
    if (patch.rcloneRemote !== undefined && patch.rcloneRemote.trim()) c.rcloneRemote = patch.rcloneRemote.trim();
    this.store.write([], [], { ...this.metadata(), config: c });
    const slotsChanged = current.smallConcurrency !== c.smallConcurrency || current.largeConcurrency !== c.largeConcurrency;
    Object.assign(current, c);
    if (slotsChanged && (this.periodicTimer || this.clock) && this.isAuthenticated()) this.pumpQueue();
    return this.getPublicState(mode);
  }

  private ownKeys(): OwnKeys | undefined {
    const { ownClientId: keyId, ownClientSecret: keySecret } = this.state.config;
    return keyId && keySecret ? { keyId, keySecret } : undefined;
  }

  /**
   * The keys for a sign-in that are not the app's: the person's own, or with `full` those of an accepted request.
   * Full access needs one of these, or an account that has it already.
   */
  private keysFor(full: boolean, email?: string): OwnKeys | undefined {
    const c = this.state.config;
    const own = this.ownKeys();
    if (own || !full) return own;
    const request = email ? c.access?.[email] : undefined;
    const has = email && (c.accountEmail === email ? c : c.accounts?.find((a) => a.email === email));
    const from = request?.state === 'accepted' ? request : has && has.fullAccess !== false && has.refreshToken ? has : undefined;
    if (!from) throw new Error('Ask for Full Drive access first, or use your own Google keys.');
    return from.keyId && from.keySecret ? { keyId: from.keyId, keySecret: from.keySecret } : undefined;
  }

  /** Asks the developer for Full Drive access for the active account. */
  public async requestAccess(note: string): Promise<GDrivePublicState> {
    const email = this.state.config.accountEmail;
    if (!email) throw new Error('Sign in with Google Drive first.');
    const { token } = await coreAsync<{ token: string }>('driveAskAccess', { email, note });
    this.state.config.access = { ...this.state.config.access, [email]: { token, state: 'waiting', asked: Date.now() } };
    this.save();
    return this.getPublicState();
  }

  /** Looks whether the developer has answered the account's request. */
  public async checkAccess(email = this.state.config.accountEmail): Promise<GDrivePublicState> {
    const request = email ? this.state.config.access?.[email] : undefined;
    if (!email || !request?.token) return this.getPublicState();
    const r = await coreAsync<{ state: string; clientId?: string; clientSecret?: string }>('driveAccessState', { token: request.token });
    const access = { ...this.state.config.access };
    if (r.state === 'waiting' || r.state === 'accepted' || r.state === 'declined') access[email] = { token: request.token, asked: request.asked, state: r.state, keyId: r.clientId, keySecret: r.clientSecret };
    else delete access[email]; // deleted by the developer: the person can ask again
    this.state.config.access = access;
    this.save();
    return this.getPublicState();
  }

  /**
   * Saves the person's own Google keys for the next sign-ins, or forgets them (empty). Accounts already signed in
   * keep the keys they signed in with.
   */
  public setOwnKeys(clientId: string, clientSecret: string): GDrivePublicState {
    const id = clientId.trim();
    const secret = clientSecret.trim();
    if (id || secret) {
      if (!/^[\w-]+\.apps\.googleusercontent\.com$/.test(id)) throw new Error('This is not a Google client ID. It ends with .apps.googleusercontent.com.');
      if (!secret || /\s/.test(secret)) throw new Error('Paste the client secret that belongs to this client ID.');
    }
    this.state.config.ownClientId = id || undefined;
    this.state.config.ownClientSecret = secret || undefined;
    this.save();
    return this.getPublicState();
  }

  /**
   * Google's sign-in page. It asks for the files MeshDrop puts on the Drive only, or with `full` for the whole Drive,
   * where Google shows a warning and counts the people until it has verified MeshDrop. `email` picks the account.
   */
  public startAuthUrl(full = false, email?: string): string {
    const c = this.state.config;
    const own = this.keysFor(full, email);
    const clientId = own?.keyId ?? c.clientId.trim();
    if (!clientId) {
      throw new Error('Google OAuth Client ID is not configured.');
    }
    const redirect = `http://127.0.0.1:${c.webdavPort}/oauth/callback`;
    if (inCore) {
      const page = coreCall<{ url: string; verifier: string; state: string }>('drive', {
        method: 'driveSignIn', args: { clientId, redirectUri: redirect, prompt: email ? 'consent' : 'consent select_account', full, email },
      });
      this.pendingPkce = { verifier: page.verifier, state: page.state, redirectUri: redirect, full, email, own };
      return page.url;
    }
    const verifier = b64url(randomBytes(32));
    const state = b64url(randomBytes(16));
    const challenge = b64url(createHash('sha256').update(verifier).digest());
    const redirectUri = redirect;
    this.pendingPkce = { verifier, state, redirectUri, full, email, own };

    const u = new URL(OAUTH_AUTH_URL);
    u.searchParams.set('client_id', clientId);
    u.searchParams.set('redirect_uri', redirectUri);
    u.searchParams.set('response_type', 'code');
    u.searchParams.set('scope', full ? FULL_SCOPE : `${FULL_SCOPE}.file`);
    u.searchParams.set('access_type', 'offline');
    // select_account: lets the person pick (or add) another Google account instead of reusing the signed-in one
    u.searchParams.set('prompt', email ? 'consent' : 'consent select_account');
    if (email) u.searchParams.set('login_hint', email);
    u.searchParams.set('state', state);
    u.searchParams.set('code_challenge', challenge);
    u.searchParams.set('code_challenge_method', 'S256');
    return u.toString();
  }

  /**
   * Opens Google's sign-in in the browser (`open`) and resolves with the new state once the browser
   * comes back to the local callback and the code is exchanged. Rejects when the person cancels, the
   * exchange fails, a newer sign-in starts, or after `timeoutMs`.
   */
  public async signIn(open: (url: string) => Promise<void>, timeoutMs = 5 * 60_000, { full = Boolean(this.ownKeys()), email }: { full?: boolean; email?: string } = {}): Promise<GDrivePublicState> {
    // the newest answer, and its keys; offline: the one from before
    if (full && email && !this.ownKeys() && this.state.config.access?.[email]) await this.checkAccess(email).catch(() => {});
    const keys = this.keysFor(full, email);
    const pending = this.signInPending;
    if (pending && this.pendingPkce && (this.pendingPkce.full !== full || this.pendingPkce.email !== email || this.pendingPkce.own?.keyId !== keys?.keyId || this.pendingPkce.own?.keySecret !== keys?.keySecret)) {
      this.finishSignIn(new Error('Another Google sign-in was started.'));
    } else if (pending && this.pendingPkce) {
      // Clicked again while the browser page is still open: show the same page again, so either tab finishes it.
      this.signInLog('sign-in clicked again: reopening the same Google page');
      await open(pending.url);
      return pending.done;
    }
    const url = this.startAuthUrl(full, email);
    this.signInLog(`sign-in started; callback http://127.0.0.1:${this.state.config.webdavPort}/oauth/callback`);
    const done = new Promise<GDrivePublicState>((resolve, reject) => {
      this.signInWait = { resolve, reject };
    });
    done.catch(() => {}); // settled before it is awaited: not an unhandled rejection
    const mine = { url, done };
    this.signInPending = mine;
    const timer = setTimeout(() => this.finishSignIn(new Error('Google sign-in timed out. Try again.')), timeoutMs);
    void done.then(() => {}, () => {}).finally(() => {
      clearTimeout(timer);
      if (this.signInPending === mine) this.signInPending = null;
    });
    try {
      await open(url);
      this.signInLog('browser opened');
    } catch (e) {
      this.finishSignIn(new Error(`Could not open the browser: ${e instanceof Error ? e.message : String(e)}`));
    }
    return done;
  }

  /** One line per sign-in step in gdrive-signin.log (no tokens, codes or secrets), to see where a sign-in stops. */
  private signInLog(step: string): void {
    try {
      appendFileSync(join(dirname(this.statePath), 'gdrive-signin.log'), `${new Date().toISOString()} ${step}\n`, { mode: 0o600 });
    } catch {
      /* logging must never break sign-in */
    }
  }

  private finishSignIn(result: GDrivePublicState | Error): void {
    this.signInLog(result instanceof Error ? `sign-in failed: ${result.message}` : `signed in as ${result.accountEmail ?? '?'}`);
    const w = this.signInWait;
    this.signInWait = null;
    if (!w) return;
    if (result instanceof Error) w.reject(result);
    else w.resolve(result);
  }

  /** Signs out of every account. */
  public logout(): GDrivePublicState {
    if (this.changeAccount('signOut')) return this.getPublicState();
    this.syncActiveAccountToList();
    for (const a of this.state.config.accounts ?? []) this.revokeToken(a.refreshToken ?? a.accessToken);
    this.state.config.accounts = [];
    this.state.config.accessToken = undefined;
    this.state.config.refreshToken = undefined;
    this.state.config.expiresAt = undefined;
    this.state.config.accountEmail = undefined;
    this.state.config.fullAccess = undefined;
    this.state.config.keyId = undefined;
    this.state.config.keySecret = undefined;
    this.save();
    return this.getPublicState();
  }

  /** One change of the accounts in the core; false without it. */
  private changeAccount(change: 'keep' | 'switch' | 'remove' | 'signOut', email?: string): boolean {
    if (!inCore) return false;
    const c = this.state.config;
    const r = coreCall<{ config: GDriveConfig; revoke: string[] }>('drive', { method: 'driveAccount', args: { change, email, config: c } });
    // the object stays: a sign-in or a refresh that is under way holds it
    for (const k of Object.keys(c) as (keyof GDriveConfig)[]) if (!(k in r.config)) delete c[k];
    Object.assign(c, r.config);
    for (const token of r.revoke) void coreAsync('driveRevoke', { token }).catch(() => {});
    if (change !== 'keep') this.save();
    return true;
  }

  /** New tokens from Google, for a sign-in's code or a refresh token; `own`: the keys it belongs to, if not the app's. */
  private async requestToken(args: { code: string; verifier: string; redirectUri: string } | { refreshToken: string }, own?: Partial<OwnKeys>): Promise<{ accessToken: string; refreshToken?: string; expiresIn: number; fullAccess?: boolean }> {
    const c = this.state.config;
    const { clientId, clientSecret } = own?.keyId ? { clientId: own.keyId, clientSecret: own.keySecret ?? '' } : c;
    if (inCore) {
      const r = await coreAsync<{ accessToken: string; refreshToken: string | null; expiresIn: number; fullAccess: boolean | null }>('driveToken', { clientId, clientSecret, ...args });
      return { ...r, refreshToken: r.refreshToken ?? undefined, fullAccess: r.fullAccess ?? undefined };
    }
    const body = new URLSearchParams({
      client_id: clientId.trim(),
      ...('code' in args
        ? { code: args.code, code_verifier: args.verifier, grant_type: 'authorization_code', redirect_uri: args.redirectUri }
        : { refresh_token: args.refreshToken, grant_type: 'refresh_token' }),
    });
    if (clientSecret.trim()) body.set('client_secret', clientSecret.trim());
    const resp = await fetch(OAUTH_TOKEN_URL, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
      body,
    });
    const tok = (await resp.json()) as { access_token?: string; refresh_token?: string; expires_in?: number; scope?: string; error_description?: string };
    if (!resp.ok || !tok.access_token) {
      throw new Error(tok.error_description || ('code' in args ? `Token exchange failed (${resp.status})` : 'Failed to refresh Google token'));
    }
    return { accessToken: tok.access_token, refreshToken: tok.refresh_token, expiresIn: tok.expires_in ?? 3500, fullAccess: tok.scope?.split(' ').includes(FULL_SCOPE) };
  }

  private async exchangeCode(code: string, state: string): Promise<string> {
    if (!this.pendingPkce || this.pendingPkce.state !== state) {
      throw new Error('OAuth state mismatch or expired');
    }
    const pkce = this.pendingPkce;
    this.pendingPkce = null;
    const c = this.state.config;
    // Keep the account that was active: a new sign-in replaces it as the active one, not in the list.
    this.syncActiveAccountToList();
    const previous = { email: c.accountEmail, refreshToken: c.refreshToken, keyId: c.keyId, keySecret: c.keySecret };
    const before = [...(c.accounts ?? [])];
    const had = pkce.email && !pkce.full && !pkce.own ? before.find((a) => a.email === pkce.email && a.fullAccess !== false && !a.keyId) : undefined;
    // turned off by somebody who has it: they can turn it on again without asking
    if (had && !c.access?.[had.email]) c.access = { ...c.access, [had.email]: { token: '', state: 'accepted', asked: Date.now() } };
    const tok = await this.requestToken({ code, verifier: pkce.verifier, redirectUri: pkce.redirectUri }, pkce.own);
    c.accessToken = tok.accessToken;
    // Never let another account's refresh token stand in for this one.
    c.refreshToken = tok.refreshToken;
    c.expiresAt = Date.now() + (tok.expiresIn - 60) * 1000;
    c.accountEmail = undefined;
    c.fullAccess = tok.fullAccess ?? pkce.full;
    c.keyId = pkce.own?.keyId;
    c.keySecret = pkce.own?.keySecret;
    this.save();
    await this.refreshAbout();
    // "Add" with an account that is here already with full access: it keeps that. Only the switch takes it away.
    const old = pkce.full || pkce.email || pkce.own ? undefined : before.find((a) => a.email === c.accountEmail && a.fullAccess !== false && a.refreshToken);
    if (old) {
      const still = await this.requestToken({ refreshToken: old.refreshToken! }, old).catch(() => null); // expired: the new sign-in stays
      if (still) {
        c.accessToken = still.accessToken;
        c.refreshToken = old.refreshToken;
        c.expiresAt = Date.now() + (still.expiresIn - 60) * 1000;
        c.fullAccess = true;
        c.keyId = old.keyId;
        c.keySecret = old.keySecret;
        this.syncActiveAccountToList();
        this.save();
      }
    }
    if (!c.refreshToken && previous.refreshToken && c.accountEmail === previous.email) {
      // the same account again, and Google sent no new refresh token: the old one still works
      c.refreshToken = previous.refreshToken;
      c.keyId = previous.keyId;
      c.keySecret = previous.keySecret;
      this.syncActiveAccountToList();
      this.save();
    }
    for (const rule of this.state.liveRules) {
      if (rule.enabled) {
        void this.attachWatcher(rule);
        void this.runLiveSync(rule.id).catch(() => {});
      }
    }
    return c.accountEmail ?? 'Google Drive';
  }

  private async getAccessToken(): Promise<string> {
    const c = this.state.config;
    if (c.accessToken && c.expiresAt && c.expiresAt > Date.now()) return c.accessToken;
    if (!c.refreshToken) throw new Error('Not connected to Google Drive');
    const tok = await this.requestToken({ refreshToken: c.refreshToken }, c);
    c.accessToken = tok.accessToken;
    c.expiresAt = Date.now() + (tok.expiresIn - 60) * 1000;
    this.save();
    return tok.accessToken;
  }

  public async refreshAbout(): Promise<GDrivePublicState> {
    const token = await this.getAccessToken();
    const c = this.state.config;
    if (inCore) {
      const r = await coreAsync<{ email: string | null; usage: number; limit: number }>('driveAbout', { token });
      c.accountEmail = r.email ?? undefined;
      c.quotaUsageBytes = r.usage;
      c.quotaLimitBytes = r.limit;
    } else {
      const r = await fetch(`${DRIVE_API}/about?fields=user(emailAddress),storageQuota`, {
        headers: { Authorization: `Bearer ${token}` },
      });
      if (!r.ok) throw new Error(`Drive about failed (${r.status})`);
      const j = (await r.json()) as {
        user?: { emailAddress?: string };
        storageQuota?: { usage?: string; limit?: string };
      };
      c.accountEmail = j.user?.emailAddress;
      c.quotaUsageBytes = Number(j.storageQuota?.usage ?? 0);
      c.quotaLimitBytes = Number(j.storageQuota?.limit ?? 0);
    }
    this.syncActiveAccountToList();
    this.save();
    return this.getPublicState();
  }

  private syncActiveAccountToList(): void {
    if (this.changeAccount('keep')) return;
    const c = this.state.config;
    if (!c.accountEmail) return;
    c.accounts ??= [];
    const entry: GDriveSavedAccount = {
      email: c.accountEmail,
      accessToken: c.accessToken,
      refreshToken: c.refreshToken,
      expiresAt: c.expiresAt,
      fullAccess: c.fullAccess,
      keyId: c.keyId,
      keySecret: c.keySecret,
      quotaUsageBytes: c.quotaUsageBytes,
      quotaLimitBytes: c.quotaLimitBytes,
    };
    const idx = c.accounts.findIndex((a) => a.email === c.accountEmail);
    if (idx >= 0) c.accounts[idx] = entry;
    else c.accounts.push(entry);
  }

  public switchAccount(email: string): GDrivePublicState {
    if (this.changeAccount('switch', email)) return this.getPublicState();
    const c = this.state.config;
    this.syncActiveAccountToList();
    const target = (c.accounts ?? []).find((a) => a.email === email);
    if (!target) throw new Error(`Account "${email}" not found.`);
    c.accountEmail = target.email;
    c.accessToken = target.accessToken;
    c.refreshToken = target.refreshToken;
    c.expiresAt = target.expiresAt;
    c.fullAccess = target.fullAccess;
    c.keyId = target.keyId;
    c.keySecret = target.keySecret;
    c.quotaUsageBytes = target.quotaUsageBytes;
    c.quotaLimitBytes = target.quotaLimitBytes;
    this.save();
    return this.getPublicState();
  }

  /** Tells Google to drop a token (best effort: the account is signed out here either way). */
  private revokeToken(token: string | undefined): void {
    if (!token) return;
    void fetch(`https://oauth2.googleapis.com/revoke?token=${encodeURIComponent(token)}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    }).catch(() => {});
  }

  /** Signs out of one account: forgets its tokens (revoked at Google) and switches to the next one, if any. */
  public removeAccount(email: string): GDrivePublicState {
    if (this.changeAccount('remove', email)) return this.getPublicState();
    const c = this.state.config;
    this.syncActiveAccountToList();
    const gone = (c.accounts ?? []).find((a) => a.email === email);
    this.revokeToken(gone?.refreshToken ?? gone?.accessToken);
    c.accounts = (c.accounts ?? []).filter((a) => a.email !== email);
    if (c.accountEmail === email) {
      const next = c.accounts[0];
      if (next) {
        c.accountEmail = next.email;
        c.accessToken = next.accessToken;
        c.refreshToken = next.refreshToken;
        c.expiresAt = next.expiresAt;
        c.fullAccess = next.fullAccess;
        c.keyId = next.keyId;
        c.keySecret = next.keySecret;
        c.quotaUsageBytes = next.quotaUsageBytes;
        c.quotaLimitBytes = next.quotaLimitBytes;
      } else {
        delete c.accountEmail;
        delete c.accessToken;
        delete c.refreshToken;
        delete c.expiresAt;
        delete c.fullAccess;
        delete c.keyId;
        delete c.keySecret;
        c.quotaUsageBytes = 0;
        c.quotaLimitBytes = 0;
      }
    }
    this.save();
    return this.getPublicState();
  }

  public async listFiles(parentId = 'root', search?: string, foldersOnly = false): Promise<GDriveFile[]> {
    const token = await this.getAccessToken();
    if (inCore) return coreAsync<GDriveFile[]>('driveList', { token, parentId, search, foldersOnly, natural: true });
    const q = search?.trim()
      ? `trashed = false and name contains '${search.trim().replace(/'/g, "\\'")}'`
      : `'${parentId}' in parents and trashed = false`;

    const out: GDriveFile[] = [];
    let pageToken: string | undefined;
    do {
      const u = new URL(`${DRIVE_API}/files`);
      u.searchParams.set('q', foldersOnly ? `${q} and mimeType = '${FOLDER_MIME}'` : q);
      u.searchParams.set('pageSize', '200');
      u.searchParams.set('orderBy', 'folder,name_natural');
      u.searchParams.set('fields', 'nextPageToken,files(id,name,mimeType,size,md5Checksum,sha256Checksum,modifiedTime)');
      if (pageToken) u.searchParams.set('pageToken', pageToken);

      const r = await fetch(u, { headers: { Authorization: `Bearer ${token}` } });
      if (!r.ok) {
        const errJ = (await r.json().catch(() => ({}))) as { error?: { message?: string } };
        throw new Error(errJ.error?.message || `Drive list failed (${r.status})`);
      }
      const j = (await r.json()) as { nextPageToken?: string; files?: Array<Record<string, string>> };
      for (const f of j.files ?? []) {
        out.push({
          id: f.id ?? '',
          name: f.name ?? '',
          mimeType: f.mimeType ?? '',
          size: Number(f.size ?? 0),
          md5Checksum: f.md5Checksum,
          sha256Checksum: f.sha256Checksum,
          modifiedTime: f.modifiedTime,
          isFolder: f.mimeType === FOLDER_MIME,
        });
      }
      pageToken = j.nextPageToken;
    } while (pageToken);

    return out;
  }

  public async findOrCreateFolder(name: string, parentId = 'root'): Promise<string> {
    const token = await this.getAccessToken();
    if (inCore) return (await coreAsync<{ id: string }>('driveFolder', { token, name, parentId, find: true })).id;
    const escaped = name.replace(/'/g, "\\'");
    const u = new URL(`${DRIVE_API}/files`);
    u.searchParams.set(
      'q',
      `mimeType = '${FOLDER_MIME}' and name = '${escaped}' and '${parentId}' in parents and trashed = false`,
    );
    u.searchParams.set('fields', 'files(id)');
    u.searchParams.set('pageSize', '1');
    const existing = await fetch(u, { headers: { Authorization: `Bearer ${token}` } });
    if (existing.ok) {
      const ej = (await existing.json()) as { files?: Array<{ id: string }> };
      if (ej.files?.[0]?.id) return ej.files[0].id;
    }

    const created = await fetch(`${DRIVE_API}/files?fields=id`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ name, mimeType: FOLDER_MIME, parents: [parentId] }),
    });
    if (!created.ok) {
      const errJ = (await created.json().catch(() => ({}))) as { error?: { message?: string } };
      throw new Error(errJ.error?.message || `Create folder failed (${created.status})`);
    }
    const cj = (await created.json()) as { id: string };
    return cj.id;
  }

  public async trashFile(fileId: string): Promise<void> {
    const token = await this.getAccessToken();
    const r = await fetch(`${DRIVE_API}/files/${encodeURIComponent(fileId)}`, {
      method: 'PATCH',
      headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({ trashed: true }),
    });
    if (!r.ok) throw new Error(`Trash failed (${r.status})`);
  }

  public queueFileUpload(
    localPath: string,
    driveParentId: string,
    deleteLocalAfter: boolean,
    driveFolderName = 'My Drive',
    batchId?: string,
    batchName?: string,
    batchRootLocal?: string,
    batchRootDriveId?: string,
    batchExpectedFiles?: number,
    options?: { fileName?: string; updateDriveFileId?: string },
  ): GDriveTransfer {
    const t = this.newFileUpload({
      localPath, driveId: driveParentId, totalBytes: statSync(localPath).size, deleteLocalAfter, driveFolderName,
      batchId, batchName, batchRootLocal, batchRootDriveId, batchExpectedFiles,
      fileName: options?.fileName, updateDriveFileId: options?.updateDriveFileId,
    });
    this.addTransfers([t]);
    this.pumpQueue();
    return t;
  }

  private newFileUpload(source: UploadSource): GDriveTransfer {
    const id = randomUUID();
    const fileName = source.fileName ?? basename(source.localPath);
    return {
      ...source,
      id,
      batchId: source.batchId || id,
      batchName: source.batchName || fileName,
      direction: 'upload',
      uploadLane: uploadLane(source.totalBytes),
      fileName,
      doneBytes: 0,
      status: 'active',
      speedBps: 0,
      message: 'Queued for persistent upload (survives PC reboots)',
      updatedAt: Date.now(),
    };
  }

  public queueFileDownload(
    driveFileId: string,
    fileName: string,
    totalBytes: number,
    destDir: string,
    driveFolderName = 'My Drive',
    batchId?: string,
    batchName?: string,
  ): GDriveTransfer {
    mkdirSync(destDir, { recursive: true });
    const id = randomUUID();
    const t: GDriveTransfer = {
      id,
      batchId: batchId || id,
      batchName: batchName || fileName,
      direction: 'download',
      localPath: join(destDir, fileName),
      driveId: driveFileId,
      driveFolderName,
      fileName,
      totalBytes,
      doneBytes: 0,
      deleteLocalAfter: false,
      status: 'active',
      speedBps: 0,
      message: 'Queued for fast resumable download (survives PC reboots)',
      updatedAt: Date.now(),
    };
    this.addTransfers([t]);
    this.pumpQueue();
    return t;
  }

  /**
   * Fast parallel folder download (reboot-safe via .part + HTTP Range):
   * recursively walks the Drive folder, recreates subfolder hierarchy locally,
   * and queues every file under one dedicated download batch tab.
   */
  public async downloadFolder(
    driveFolderId: string,
    driveFolderName: string,
    destParentDir: string,
  ): Promise<{ queued: number; batchId: string }> {
    const batchId = randomUUID();
    const batchName = driveFolderName || 'Google Drive Folder';
    const rootLocal = join(destParentDir, batchName);
    mkdirSync(rootLocal, { recursive: true });

    let queued = 0;
    const walkRemote = async (folderId: string, localDir: string, remoteLabel: string) => {
      const children = await this.listFiles(folderId);
      for (const item of children) {
        if (item.isFolder) {
          const subLocal = join(localDir, item.name);
          mkdirSync(subLocal, { recursive: true });
          await walkRemote(item.id, subLocal, `${remoteLabel} / ${item.name}`);
        } else {
          this.queueFileDownload(item.id, item.name, item.size, localDir, remoteLabel, batchId, batchName);
          queued += 1;
        }
      }
    };

    await walkRemote(driveFolderId, rootLocal, batchName);
    if (queued === 0) throw new Error(`Folder "${batchName}" has no files to download`);
    return { queued, batchId };
  }

  private async resolveMountedDrivePath(segments: string[]): Promise<GDriveFile[]> {
    const chain: GDriveFile[] = [{ id: 'root', name: 'My Drive', size: 0, mimeType: FOLDER_MIME, isFolder: true }];
    for (const segment of segments) {
      const parent = chain.at(-1)!;
      if (!parent.isFolder) throw new Error(`“${parent.name}” is not a Drive folder.`);
      const matches = (await this.listFiles(parent.id)).filter((item) => item.name === segment);
      if (matches.length !== 1) throw new Error(`Drive item “${segment}” is missing or ambiguous.`);
      chain.push(matches[0]!);
    }
    return chain;
  }

  public async manageMountedDrive(action: MountedDriveAction): Promise<string> {
    if (action.port !== this.state.config.webdavPort) throw new Error('This Drive mount belongs to a different Reefora Drop session.');
    if (!this.isAuthenticated()) throw new Error('Connect Google Drive in Reefora Drop first.');
    if (inCore) return (await this.mountJob<{ message: string }>('driveMountManage', { ...action })).message;
    const sources = 'sources' in action
      ? await Promise.all(action.sources.map((path) => this.resolveMountedDrivePath(path)))
      : [];
    const ids = new Set(sources.map((chain) => chain.at(-1)!.id));
    if (ids.size !== sources.length || sources.some((chain) => chain.slice(0, -1).some((item) => ids.has(item.id)))) {
      throw new Error('Select each item once without also selecting its parent folder.');
    }
    if (action.operation === 'trash') {
      for (const path of sources) await this.trashFile(path.at(-1)!.id);
      return 'Moved to Google Drive Trash.';
    }

    const destination = await this.resolveMountedDrivePath(action.destination);
    const target = destination.at(-1)!;
    if (!target.isFolder) throw new Error('Choose a Google Drive folder.');
    const existing = indexDriveFilesByName(await this.listFiles(target.id));
    if (action.operation === 'new-folder') {
      if (existing.has(action.name)) throw new Error(`“${action.name}” already exists here.`);
      await this.findOrCreateFolder(action.name, target.id);
      return 'Folder created on Google Drive.';
    }
    if (destination.some((item) => ids.has(item.id))) throw new Error('Choose a destination outside the selected folders.');

    const plan = [];
    const names = new Set(existing.keys());
    for (const path of sources) {
      const item = path.at(-1)!;
      const parent = path.at(-2)!;
      if (action.cut && parent.id === target.id) continue;
      const candidates = existing.get(item.name) ?? [];
      const match = candidates.length === 1 ? candidates[0] : undefined;
      const canMerge = item.isFolder && match?.isFolder === true && match.id !== item.id;
      const collision = names.has(item.name);
      if (collision && !action.conflict) throw new MountedDriveConflict(item.name, canMerge);
      const merge = collision && action.conflict === 'merge' && canMerge ? match : undefined;
      const name = collision && !merge ? numberedDriveName(item.name, item.isFolder, (n) => names.has(n)) : item.name;
      names.add(name);
      plan.push({ item, parent: parent.id, name, merge });
    }
    if (!plan.length) return 'Already in this Google Drive folder.';
    const token = await this.getAccessToken();
    const headers = { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' };
    let rootId: string | undefined;
    const canonical = async (id: string): Promise<string> => {
      if (id !== 'root') return id;
      if (rootId) return rootId;
      const response = await fetch(`${DRIVE_API}/files/root?fields=id`, { headers });
      if (!response.ok) throw new Error(`Could not identify My Drive (${response.status}).`);
      rootId = (await response.json() as { id: string }).id;
      return rootId;
    };
    const transfer = async (item: GDriveFile, parent: string, destination: string, name: string, merge?: GDriveFile): Promise<void> => {
      if (item.isFolder && (merge || !action.cut)) {
        const children = await this.listFiles(item.id);
        const folder = merge?.id ?? await this.findOrCreateFolder(name, destination);
        const targets = merge ? indexDriveFilesByName(await this.listFiles(folder)) : new Map<string, GDriveFile[]>();
        const names = new Set(targets.keys());
        for (const child of children) {
          const candidates = targets.get(child.name) ?? [];
          const match = candidates.length === 1 ? candidates[0] : undefined;
          const childMerge = child.isFolder && match?.isFolder ? match : undefined;
          const childName = names.has(child.name) && !childMerge
            ? numberedDriveName(child.name, child.isFolder, (n) => names.has(n)) : child.name;
          await transfer(child, item.id, folder, childName, childMerge);
          names.add(childName);
        }
        if (action.cut && !(await this.listFiles(item.id)).length) await this.trashFile(item.id);
        return;
      }
      const id = encodeURIComponent(item.id);
      let response: Response;
      if (action.cut) {
        const url = new URL(`${DRIVE_API}/files/${id}`);
        url.searchParams.set('addParents', await canonical(destination));
        url.searchParams.set('removeParents', await canonical(parent));
        url.searchParams.set('fields', 'id');
        response = await fetch(url, { method: 'PATCH', headers, body: JSON.stringify({ name }) });
      } else {
        response = await fetch(`${DRIVE_API}/files/${id}/copy?fields=id`, {
          method: 'POST', headers, body: JSON.stringify({ name, parents: [await canonical(destination)] }),
        });
      }
      if (!response.ok) throw new Error(`Could not ${action.cut ? 'move' : 'copy'} “${name}” on Drive (${response.status}).`);
    };
    for (const { item, parent, name, merge } of plan) await transfer(item, parent, target.id, name, merge);
    return action.cut ? 'Moved on Google Drive.' : 'Copied on Google Drive.';
  }

  /** A single Harbor paste into MeshDrop's own WebDAV mount. */
  public async uploadMountedPaste({ port, destination, paths, cut, conflict }: MountedPaste): Promise<string> {
    if (port !== this.state.config.webdavPort) throw new Error('This Drive mount belongs to a different Reefora Drop session.');
    if (!this.isAuthenticated()) throw new Error('Connect Google Drive in Reefora Drop first.');

    const queued = this.state.transfers
      .filter((t) => t.direction === 'upload' && (t.status === 'active' || t.status === 'paused'))
      .map((t): [string, string] => [t.driveId, t.fileName]);
    const pasted = inCore
      ? await this.mountJob<Pasted>('driveMountPaste', { destination, paths, cut, conflict, active: queued })
      : await this.comparePaste({ destination, paths, cut, conflict }, queued);
    if (this.stopped) throw new Error('Reefora Drop quit before the paste was queued.');

    const batchId = randomUUID();
    const batchName = paths.length === 1 ? basename(paths[0]!) : `${paths.length} items from Reefora Files`;
    const upload = (f: PastedFile) => this.newFileUpload({
      localPath: f.path, totalBytes: f.size, driveId: f.parentId, driveFolderName: f.label,
      batchId, batchName, fileName: f.fileName, deleteLocalAfter: cut,
      mountedCut: f.signature === undefined ? undefined : { signature: f.signature, root: f.root ?? undefined },
    });
    const uploads = pasted.uploads.map(upload);
    const matches = pasted.there.map((f): GDriveTransfer => ({
      ...upload(f), verified: f.verified, verifiedHash: f.verifiedHash, status: 'completed', doneBytes: f.size, message: 'Already available on Google Drive',
    }));
    this.addTransfers(uploads.concat(cut ? matches : []));
    if (cut) {
      for (const transfer of matches) {
        if (removeMountedCutSource(transfer)) {
          transfer.deletedLocal = true;
          this.state.totalFreedBytes += transfer.totalBytes;
          transfer.message += ' · Source moved';
        } else {
          transfer.message += ' · Source kept';
        }
      }
      this.saveTransfers(matches, { metadata: matches.some((item) => item.deletedLocal) });
      if (inCore) coreCall('drive', { method: 'driveCutPrune', args: { dirs: pasted.emptyDirs } });
      else for (const dir of pasted.emptyDirs) pruneMountedCut(dir.path, dir.root);
    }
    this.pumpQueue();
    if (uploads.length) return `Queued ${uploads.length.toLocaleString()} file(s) in Reefora Drop.`;
    return matches.length ? 'Already available on Google Drive.' : 'Folder created on Google Drive.';
  }

  /** Runs a job of the mounted Drive (core-rs/src/drive_mount.rs). */
  private async mountJob<End>(method: string, args: Record<string, unknown>): Promise<End> {
    const end = await this.coreJob<End & MountEnd>(method, args, () => this.stopped);
    if (!end) throw new Error('Reefora Drop quit before the paste was queued.');
    if (end.conflict) throw new MountedDriveConflict(end.conflict.name, end.conflict.canMerge);
    return end;
  }

  private async comparePaste({ destination, paths, cut, conflict }: Omit<MountedPaste, 'port'>, queued: Array<[string, string]>): Promise<Pasted> {
    const uploads: PastedFile[] = [];
    const there: PastedFile[] = [];
    const emptyDirs: Array<{ path: string; root: string }> = [];
    const listings = new Map<string, Map<string, GDriveFile[]>>();
    const listing = async (parent: string) => {
      let list = listings.get(parent);
      if (!list) {
        list = indexDriveFilesByName(await this.listFiles(parent));
        listings.set(parent, list);
      }
      return list;
    };
    const folder = async (parent: string, name: string, create: boolean) => {
      const children = await listing(parent);
      const entries = children.get(name) ?? [];
      if (entries.length === 1 && entries[0]?.isFolder) return entries[0].id;
      if (entries.length || !create) throw new Error(`Drive folder “${name}” is missing or ambiguous.`);
      const id = await this.findOrCreateFolder(name, parent);
      children.set(name, [{ id, name, size: 0, mimeType: FOLDER_MIME, isFolder: true }]);
      return id;
    };

    let parent = 'root';
    for (const segment of destination) parent = await folder(parent, segment, false);
    const active = new Set(queued.map((q) => JSON.stringify(q)));
    const roots = new Set<string>();
    const rootListings = await listing(parent);
    const taken = (dir: string, names: Map<string, GDriveFile[]>, name: string) =>
      names.has(name) || active.has(JSON.stringify([dir, name]));
    const label = ['My Drive', ...destination].join(' / ');
    const inputs = [];
    for (const input of paths) {
      const path = join(await realpath(dirname(input)), basename(input));
      const name = basename(path);
      if (path === '/' || roots.has(name)) throw new Error('Choose source items with distinct names.');
      if (process.env.XDG_RUNTIME_DIR && path.startsWith(join(process.env.XDG_RUNTIME_DIR, 'gvfs') + sep)) {
        throw new Error('Choose a local source for this upload.');
      }
      roots.add(name);
      inputs.push({ path, name, info: await lstat(path) });
    }
    for (const root of inputs) {
      const { path, info } = root;
      const name = root.name;
      const candidates = rootListings.get(name) ?? [];
      if (candidates.length > 0) {
        const canMerge = info.isDirectory() && candidates.length === 1 && candidates[0]?.isFolder === true;
        const matchingFile = info.isFile() && await alreadyAvailableOnDrive(path, info.size, candidates);
        if (!matchingFile && !conflict) throw new MountedDriveConflict(name, canMerge);
        if (!matchingFile && (conflict === 'numbered' || !canMerge)) {
          root.name = numberedDriveName(name, info.isDirectory(), (n) => roots.has(n) || taken(parent, rootListings, n));
          roots.add(root.name);
        }
      }
    }
    for (const root of inputs) {
      const cutRoot = root.info.isDirectory() ? root.path : undefined;
      const stack = [{ ...root, parent, label }];
      while (stack.length) {
        if (this.stopped) throw new Error('Reefora Drop quit before the paste was queued.');
        const { path, parent, label, info, name } = stack.pop()!;
        if (info.isDirectory()) {
          const id = await folder(parent, name, true);
          const targets = await listing(id);
          const entries = await readdir(path);
          if (!entries.length && cut && cutRoot) emptyDirs.push({ path, root: cutRoot });
          for (const entry of entries) {
            const child = join(path, entry);
            const childInfo = await lstat(child);
            const candidates = targets.get(entry) ?? [];
            const childName = childInfo.isDirectory() && candidates.length
              && !(candidates.length === 1 && candidates[0]?.isFolder)
              ? numberedDriveName(entry, true, (n) => entries.includes(n) || taken(id, targets, n)) : entry;
            stack.push({ path: child, name: childName, parent: id, label: `${label} / ${name}`, info: childInfo });
          }
          continue;
        }
        if (!info.isFile()) throw new Error(`“${name}” is a link or special file and cannot be uploaded.`);
        const children = await listing(parent);
        const candidates = children.get(name) ?? [];
        const match = await alreadyAvailableOnDrive(path, info.size, candidates);
        let fileName = name;
        if (candidates.length && !match) {
          if (!conflict) throw new MountedDriveConflict(name, false);
          fileName = numberedDriveName(name, false, (n) => taken(parent, children, n)
            || stack.some((entry) => entry.parent === parent && entry.name === n));
        }
        const key = JSON.stringify([parent, fileName]);
        if (active.has(key)) throw new Error(`An upload for “${fileName}” is already queued in that destination.`);
        active.add(key);
        const file: PastedFile = { path, size: info.size, parentId: parent, label, fileName };
        if (cut) Object.assign(file, { signature: sourceSignature(info), root: cutRoot });
        if (match) there.push({ ...file, ...match });
        else uploads.push(file);
      }
    }

    return { uploads, there, emptyDirs };
  }

  public async uploadSelectedFiles(
    paths: string[],
    driveParentId: string,
    deleteLocalAfter: boolean,
    driveFolderName: string,
    onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<GDriveUploadSelectionResult> {
    const files = [...new Set(paths)];
    const batchId = randomUUID();
    const batchName = files.length === 1 ? basename(files[0]!) : `${files.length} files`;
    if (!files.length) return { batchId, queued: 0, alreadyAvailable: 0, alreadyQueued: 0 };

    onProgress?.({ phase: 'comparing', checked: 0, total: files.length });
    const compared = inCore
      ? await this.coreJob<{ planned: Array<{ path: string; size: number }>; there: number }>('driveFilesPlan', { paths: files, parentId: driveParentId }, () => this.stopped,
        (n) => { if (!n.end) onProgress?.({ phase: 'comparing', checked: n.checked, total: files.length }); })
      : await this.compareFiles(files, driveParentId, onProgress);
    if (!compared) return { batchId, queued: 0, alreadyAvailable: 0, alreadyQueued: 0 };
    const planned = compared.planned.map(({ path, size }) => this.newFileUpload({
      localPath: path, driveId: driveParentId, totalBytes: size,
      deleteLocalAfter, driveFolderName, batchId, batchName,
    }));

    const pending = new Set(this.state.transfers
      .filter((t) => t.direction === 'upload' && t.driveId === driveParentId && (t.status === 'active' || t.status === 'paused'))
      .map((t) => t.localPath));
    const queued = planned.filter((t) => !pending.has(t.localPath));
    if (queued.length) {
      onProgress?.({ phase: 'queuing' });
      this.addTransfers(queued.reverse());
      this.pumpQueue();
    }
    return { batchId, queued: queued.length, alreadyAvailable: compared.there, alreadyQueued: planned.length - queued.length };
  }

  private async compareFiles(
    files: string[], driveParentId: string, onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<{ planned: Array<{ path: string; size: number }>; there: number }> {
    const byName = indexDriveFilesByName(await this.listFiles(driveParentId));
    const planned: Array<{ path: string; size: number }> = [];
    let there = 0;
    let nextProgressAt = Date.now() + 500;
    for (const [checked, path] of files.entries()) {
      if (onProgress && Date.now() >= nextProgressAt) {
        onProgress({ phase: 'comparing', checked, total: files.length });
        nextProgressAt = Date.now() + 500;
      }
      const source = await stat(path);
      if (!source.isFile()) throw new Error(`"${basename(path)}" is not a file.`);
      if (await alreadyAvailableOnDrive(path, source.size, byName.get(basename(path)) ?? [])) there++;
      else planned.push({ path, size: source.size });
    }
    return { planned, there };
  }

  public async requireUploadSource(batchId: string): Promise<void> {
    const path = this.state.folderUploads.find((item) => item.batchId === batchId)?.localDir
      ?? this.state.transfers.find((item) => item.batchId === batchId && item.direction === 'upload' && item.batchRootLocal)?.batchRootLocal;
    if (!path) throw new Error('Reefora Drop no longer has a source folder for this upload.');
    await this.requireLocalUploadFolder(path);
  }

  private async requireLocalUploadFolder(path: string): Promise<void> {
    const missing = () => new Error(`The original folder is missing or unavailable: ${path}. Restore it to this location to resume, or remove the upload.`);
    let source;
    try {
      source = await stat(path);
    } catch (error) {
      if (storageUnavailable(error)) throw missing();
      throw error;
    }
    if (!source.isDirectory()) throw missing();
  }

  public async uploadRemaining(
    batchId: string,
    onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<{ queued: number; batchId: string; deferred?: boolean }> {
    let plan = this.state.folderUploads.find((item) => item.batchId === batchId);
    if (!plan) {
      const records = this.state.transfers.filter((t) => t.batchId === batchId && t.direction === 'upload');
      const source = records.find((t) => t.batchRootLocal && t.batchRootDriveId && t.batchExpectedFiles);
      if (!source?.batchRootLocal || !source.batchRootDriveId || !source.batchExpectedFiles) {
        throw new Error('This upload has no saved source folder and Drive destination.');
      }
      plan = {
        batchId, localDir: source.batchRootLocal, destination: source.batchRootDriveId,
        rootDriveId: source.batchRootDriveId, name: source.batchName,
        expected: source.batchExpectedFiles, deleteLocalAfter: false, retryAt: Date.now(),
      };
      this.state.folderUploads.push(plan);
    }
    this.state.cancelledFolderBatches = this.state.cancelledFolderBatches.filter((id) => id !== batchId);
    plan.paused = false;
    plan.error = undefined;
    plan.retryAt = Date.now();
    this.save();
    return this.prepareSavedFolder(plan, onProgress);
  }

  private async prepareSavedFolder(plan: FolderUpload, progress?: (progress: GDriveUploadProgress) => void): Promise<{ queued: number; batchId: string; deferred?: boolean }> {
    if (!this.state.folderUploads.includes(plan)) return { queued: 0, batchId: plan.batchId };
    if ([...this.preparingFolders.values()].includes(plan.batchId)) return { queued: 0, batchId: plan.batchId, deferred: true };
    const recorded = new Set(this.state.transfers.filter((t) => t.batchId === plan.batchId).map((t) => t.localPath));
    try {
      return await this.uploadFolder(plan.localDir, plan.destination, plan.deleteLocalAfter, plan.name,
        async () => true, progress, { batchId: plan.batchId, expected: plan.expected, completedPaths: recorded, rootDriveId: plan.rootDriveId });
    } catch (error) {
      if (plan.error) throw error;
      return { queued: 0, batchId: plan.batchId, deferred: true };
    }
  }

  private finishFolderUpload(batchId: string): void {
    const position = this.state.folderUploads.findIndex((plan) => plan.batchId === batchId);
    if (position < 0) return;
    this.state.folderUploads.splice(position, 1);
    this.save();
  }

  private scheduleFolderRetries(): void {
    if (inCore) return this.setClock();
    if (this.folderRetryTimer) clearTimeout(this.folderRetryTimer);
    this.folderRetryTimer = undefined;
    if (this.stopped || !this.isAuthenticated() || !this.periodicTimer) return;
    const plan = this.state.folderUploads.filter((item) =>
      !item.paused && !item.error && ![...this.preparingFolders.values()].includes(item.batchId),
    ).sort((a, b) => a.retryAt - b.retryAt)[0];
    if (!plan) return;
    this.folderRetryTimer = setTimeout(() => {
      void this.prepareSavedFolder(plan).catch((error: unknown) => console.error('Could not prepare Drive folder:', error));
    }, Math.max(1, plan.retryAt - Date.now())).unref();
  }

  /** What of a folder is on Drive already and what is to be uploaded. Only reads Drive. */
  private async compareInCore(
    a: { localDir: string; parentId: string; root?: string; skip: ReadonlySet<string>; queued: Array<[string, string]> },
    stop: () => boolean, onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<ComparedFolder | undefined> {
    type End = Omit<ComparedFolder, 'root' | 'known'> & { found: number; root: string | null; known: Record<string, string> };
    const end = await this.coreJob<End>('driveFolderPlan', {
      localPath: a.localDir, parentId: a.parentId, rootId: a.root, skip: [...a.skip], queued: a.queued,
    }, stop, (n) => { if (!n.end && n.total) onProgress?.({ phase: 'comparing', checked: n.checked, total: n.total }); });
    if (!end) return undefined;
    if (!end.found) throw new Error('Folder has no files to upload');
    return { ...end, root: end.root ?? undefined, known: new Map(Object.entries(end.known)) };
  }

  private async compareFolder(
    a: { localDir: string; parentId: string; root?: string; skip: ReadonlySet<string>; queued: Array<[string, string]> },
    stop: () => boolean, onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<ComparedFolder | undefined> {
    const { localDir } = a;
    const localFiles = await walkFiles(localDir);
    if (stop()) return undefined;
    if (!localFiles.length) throw new Error('Folder has no files to upload');
    const files = localFiles.filter((file) => !a.skip.has(file));
    const out: ComparedFolder = { files: files.length, root: a.root, conflicts: 0, planned: [], there: [], known: new Map() };
    if (!files.length) return out;
    onProgress?.({ phase: 'comparing', checked: 0, total: files.length });
    if (!out.root) {
      const baseName = basename(localDir);
      const candidates = (await this.listFiles(a.parentId)).filter((file) => file.name === baseName);
      if (candidates.length > 1 || (candidates.length === 1 && !candidates[0]?.isFolder)) {
        throw new Error(`Choose a different Drive destination. "${baseName}" already exists there and does not identify one folder.`);
      }
      out.root = candidates[0]?.id;
    }

    const matchedFolders = new Map<string, string | null>([['', out.root ?? null]]);
    const listings = new Map<string, Map<string, GDriveFile[]>>();
    const listByName = async (id: string) => {
      const cached = listings.get(id);
      if (cached) return cached;
      const byName = indexDriveFilesByName(await this.listFiles(id));
      listings.set(id, byName);
      return byName;
    };
    const conflictingDirs = new Set<string>();
    const findDirectory = async (dir: string): Promise<string | null> => {
      if (matchedFolders.has(dir)) return matchedFolders.get(dir)!;
      const containingDir = dirname(dir) === '.' ? '' : dirname(dir);
      const parentId = await findDirectory(containingDir);
      const items = parentId ? (await listByName(parentId)).get(basename(dir)) ?? [] : [];
      if (conflictingDirs.has(containingDir) || (items.length && (items.length > 1 || !items[0]?.isFolder))) {
        conflictingDirs.add(dir);
      }
      const id = items.length === 1 && items[0]?.isFolder ? items[0].id : null;
      matchedFolders.set(dir, id);
      return id;
    };

    const queued = new Set(a.queued.map((q) => JSON.stringify(q)));
    let nextProgressAt = Date.now() + 500;
    for (const [checked, path] of files.entries()) {
      if (stop()) return undefined;
      if (onProgress && Date.now() >= nextProgressAt) {
        onProgress({ phase: 'comparing', checked, total: files.length });
        nextProgressAt = Date.now() + 500;
      }
      const dir = relative(localDir, dirname(path));
      const parentId = await findDirectory(dir);
      const local = await stat(path).catch((error: unknown) => {
        if ((error as NodeJS.ErrnoException)?.code === 'ENOENT') return undefined;
        throw error;
      });
      if (!local?.isFile() || conflictingDirs.has(dir) || (parentId && queued.has(JSON.stringify([path, parentId])))) {
        out.conflicts++;
        continue;
      }
      const candidates = parentId ? (await listByName(parentId)).get(basename(path)) ?? [] : [];
      if (!parentId || !candidates.length) {
        out.planned.push({ path, dir, size: local.size });
        continue;
      }
      const match = await alreadyAvailableOnDrive(path, local.size, candidates);
      if (match) out.there.push({ path, parentId, size: local.size, ...match });
      else out.conflicts++;
    }
    for (const [dir, id] of matchedFolders) if (id) out.known.set(dir, id);
    return out;
  }

  /** Finds or makes folders below `root`, and `root` itself (`name` in `parentId`) when it is not known.
      `made` hears of them as they come, first of the root (''). */
  private async makeFolders(
    a: { root?: string; name?: string; parentId?: string; known?: ReadonlyMap<string, string>; dirs: string[] },
    stop: () => boolean, made: (folders: Array<[dir: string, id: string]>) => void | Promise<void>,
  ): Promise<void> {
    const dirs = [...new Set(a.dirs)];
    if (inCore) {
      await this.coreJob('driveFolderMake', { rootId: a.root, name: a.name, parentId: a.parentId, known: Object.fromEntries(a.known ?? []), dirs },
        stop, (n) => made(Object.entries(n.made)));
      return;
    }
    const root = a.root ?? await this.findOrCreateFolder(a.name!, a.parentId!);
    if (stop()) return;
    await made([['', root]]);
    const known = new Map(a.known);
    for (const dir of dirs) {
      let [id, at] = [root, ''];
      for (const part of dir.split(sep === '/' ? sep : /[\\/]/).filter(Boolean)) {
        if (stop()) return;
        at = join(at, part);
        id = known.get(at) ?? await this.findOrCreateFolder(part, id);
        known.set(at, id);
      }
      await made([[dir, id]]);
    }
  }

  public async uploadFolder(
    localDir: string,
    driveParentId: string,
    deleteLocalAfter: boolean,
    driveFolderName: string,
    confirm: (plan: { folder: string; files: number; queued: number; alreadyOnDrive: number; conflicts: number; examples: string[] }) => Promise<boolean>,
    onProgress?: (progress: GDriveUploadProgress) => void,
    remaining?: { batchId: string; expected: number; completedPaths: ReadonlySet<string>; rootDriveId?: string },
  ): Promise<{ queued: number; batchId: string; deferred?: boolean }> {
    const key = JSON.stringify([localDir, driveParentId]);
    if (this.preparingFolders.has(key)) throw new Error('Reefora Drop is already checking this folder for upload.');
    const batchId = remaining?.batchId ?? randomUUID();
    this.preparingFolders.set(key, batchId);
    let saved = this.state.folderUploads.find((item) => item.batchId === batchId);
    try {
      if (saved && await this.isOnMeteredOrCellular()) throw new TransferWait('Waiting for unmetered Wi-Fi');
      onProgress?.({ phase: 'scanning' });
      await this.requireLocalUploadFolder(localDir);
      const baseName = basename(localDir);
      const gone = () => this.stopped || this.cancelledBatches.has(batchId);
      const compare = {
        localDir, parentId: driveParentId, root: remaining?.rootDriveId, skip: remaining?.completedPaths ?? new Set<string>(),
        queued: this.state.transfers
          .filter((t) => t.direction === 'upload' && t.status !== 'completed' && t.status !== 'failed')
          .map((t): [string, string] => [t.localPath, t.driveId]),
      };
      const compared = await (inCore ? this.compareInCore(compare, gone, onProgress) : this.compareFolder(compare, gone, onProgress));
      if (!compared || gone()) return { queued: 0, batchId };
      const { files, planned, conflicts } = compared;
      if (!files) {
        this.finishFolderUpload(batchId);
        return { queued: 0, batchId };
      }
      let root = compared.root;
      const verifiedExisting = !remaining ? [] : compared.there.map((t): GDriveTransfer => ({
        ...this.newFileUpload({
          localPath: t.path, driveId: t.parentId, totalBytes: t.size, deleteLocalAfter: false,
          driveFolderName, batchId, batchName: baseName, batchRootLocal: localDir,
          batchRootDriveId: root, batchExpectedFiles: remaining.expected,
        }),
        verified: t.verified, verifiedHash: t.verifiedHash, status: 'completed', doneBytes: t.size, message: 'Already available on Google Drive',
      }));
      onProgress?.({ phase: 'comparing', checked: files, total: files });
      onProgress?.({ phase: 'review' });
      if (!(await confirm({ folder: baseName, files, queued: planned.length, alreadyOnDrive: compared.there.length, conflicts, examples: planned.slice(0, 3).map(({ path }) => relative(localDir, path)) }))) {
        return { queued: 0, batchId };
      }
      if (this.stopped || this.cancelledBatches.has(batchId)) return { queued: 0, batchId };
      if (verifiedExisting.length) this.addTransfers(verifiedExisting);
      if (!planned.length) {
        this.finishFolderUpload(batchId);
        return { queued: 0, batchId };
      }

      const batchExpectedFiles = remaining?.expected ?? planned.length;
      if (!saved) {
        saved = {
          batchId, localDir, destination: driveParentId, rootDriveId: root, name: driveFolderName,
          expected: batchExpectedFiles, deleteLocalAfter, retryAt: Date.now(),
        };
        this.state.folderUploads.push(saved);
        this.save();
      }
      onProgress?.({ phase: 'queuing' });
      const plan = saved;
      const chunk: GDriveTransfer[] = [];
      let queued = 0;
      const flush = () => {
        if (!chunk.length || this.stopped || this.cancelledBatches.has(batchId)) return;
        if (this.pausedBatches.has(batchId)) {
          for (const t of chunk) {
            t.status = 'paused';
            t.message = 'Batch paused — select Resume to continue.';
          }
        }
        const transfers = chunk.splice(0).reverse();
        this.addTransfers(transfers);
        queued += transfers.length;
        this.pumpQueue();
      };
      const folders = new Map(compared.known);
      let next = 0;
      const halted = () => gone() || plan.paused === true;
      await this.makeFolders({
        root, name: baseName, parentId: driveParentId, known: compared.known, dirs: planned.map((p) => p.dir).filter((dir) => dir && !compared.known.has(dir)),
      }, halted, async (made) => {
        for (const [dir, id] of made) folders.set(dir, id);
        root = folders.get('');
        if (plan.rootDriveId !== root) {
          plan.rootDriveId = root;
          this.save();
        }
        // in order, as far as their folders are there
        for (; next < planned.length && !halted(); next++) {
          const { path, dir, size } = planned[next]!;
          const parent = folders.get(dir);
          if (parent === undefined) break;
          chunk.push(this.newFileUpload({
            localPath: path, driveId: parent, totalBytes: size, deleteLocalAfter,
            driveFolderName: [driveFolderName, baseName, dir].filter(Boolean).join(' / '), batchId, batchName: baseName, batchRootLocal: localDir,
            batchRootDriveId: root, batchExpectedFiles,
          }));
          if (chunk.length === 128) {
            flush();
            await new Promise<void>((resolve) => setImmediate(resolve));
          }
        }
        flush();
      });
      if (!this.stopped && !this.cancelledBatches.has(batchId) && !saved.paused) this.finishFolderUpload(batchId);
      return { queued, batchId };
    } catch (error) {
      if (this.cancelledBatches.has(batchId)) return { queued: 0, batchId };
      if (!saved || !this.state.folderUploads.includes(saved)) throw error;
      const reason = error instanceof Error ? error.message : String(error);
      const next = this.store.folderAfter({ attempts: saved.attempts ?? 0, message: reason, wait: error instanceof TransferWait, network: isTransient(error) });
      Object.assign(saved, next);
      this.save();
      if (next.error === undefined) return { queued: 0, batchId, deferred: true };
      throw error;
    } finally {
      this.preparingFolders.delete(key);
      this.cancelledBatches.delete(batchId);
      this.scheduleFolderRetries();
    }
  }

  private async uploadSmallMultipart(localPath: string, parentId: string, fileName: string, updateDriveFileId?: string): Promise<{ id: string; md5Checksum?: string; sha256Checksum?: string }> {
    const data = await readFile(localPath);
    const boundary = `meshdrop_${randomUUID().replace(/-/g, '')}`;
    const meta = JSON.stringify(updateDriveFileId ? { name: fileName } : { name: fileName, parents: [parentId] });
    const head = Buffer.from(
      `--${boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n${meta}\r\n--${boundary}\r\nContent-Type: application/octet-stream\r\n\r\n`,
    );
    const tail = Buffer.from(`\r\n--${boundary}--`);
    const body = Buffer.concat([head, data, tail]);

    const url = updateDriveFileId
      ? `${DRIVE_UPLOAD_API}/files/${encodeURIComponent(updateDriveFileId)}?uploadType=multipart&fields=id,md5Checksum,sha256Checksum`
      : `${DRIVE_UPLOAD_API}/files?uploadType=multipart&fields=id,md5Checksum,sha256Checksum`;
    const method = updateDriveFileId ? 'PATCH' : 'POST';

    for (let attempt = 1; attempt <= 5; attempt++) {
      const token = await this.getAccessToken();
      const r = await fetch(url, {
        method,
        headers: {
          Authorization: `Bearer ${token}`,
          'Content-Type': `multipart/related; boundary=${boundary}`,
        },
        body,
      });
      if (r.ok) return (await r.json()) as { id: string; md5Checksum?: string; sha256Checksum?: string };
      if ((r.status === 429 || r.status === 403 || r.status >= 500) && attempt < 5) {
        await new Promise((res) => setTimeout(res, 400 * (1 << attempt)));
        continue;
      }
      throw new Error(`Multipart upload failed (${r.status})`);
    }
    throw new Error('Multipart upload exhausted retries');
  }

  public pauseTransfer(id: string): GDrivePublicState {
    this.changeQueue({ what: 'pause', id });
    return this.getPublicState();
  }

  public resumeTransfer(id: string): GDrivePublicState {
    if (this.changeQueue({ what: 'resume', id }).changed) this.pumpQueue();
    return this.getPublicState();
  }

  public removeTransfer(id: string): GDrivePublicState {
    this.changeQueue({ what: 'remove', id });
    return this.getPublicState();
  }

  public cancelAllTransfers(): GDrivePublicState {
    this.state.folderUploads = [];
    this.changeQueue({ what: 'cancel', meta: this.metadata() });
    this.scheduleFolderRetries();
    for (const batchId of this.preparingFolders.values()) this.cancelledBatches.add(batchId);
    return this.getPublicState();
  }

  /** Remove completed transfer history entries (never touches files on disk or Drive). */
  public clearCompleted(direction?: 'upload' | 'download', batchId?: string): GDrivePublicState {
    this.changeQueue({ what: 'clear', direction: direction || undefined, batch: batchId || undefined });
    return this.getPublicState();
  }

  public pauseBatch(batchId: string): GDrivePublicState {
    const plan = this.state.folderUploads.find((item) => item.batchId === batchId);
    if (plan) {
      plan.paused = true;
      this.save();
      this.scheduleFolderRetries();
    }
    this.pausedBatches.add(batchId);
    this.changeQueue({ what: 'pause', batch: batchId });
    return this.getPublicState();
  }

  public resumeBatch(batchId: string): GDrivePublicState {
    const plan = this.state.folderUploads.find((item) => item.batchId === batchId);
    if (plan) {
      plan.paused = false;
      plan.error = undefined;
      plan.retryAt = Date.now();
      this.save();
      this.scheduleFolderRetries();
    }
    this.pausedBatches.delete(batchId);
    this.changeQueue({ what: 'resume', batch: batchId });
    this.pumpQueue();
    return this.getPublicState();
  }

  public cancelBatch(batchId: string): GDrivePublicState {
    if ([...this.preparingFolders.values()].includes(batchId)) this.cancelledBatches.add(batchId);
    this.pausedBatches.delete(batchId);
    this.state.folderUploads = this.state.folderUploads.filter((plan) => plan.batchId !== batchId);

    let completed = 0;
    let expected = 0;
    for (const t of this.state.transfers) {
      if (t.batchId === batchId && t.status === 'completed' && t.direction === 'upload') {
        completed++;
        expected = Math.max(expected, t.batchExpectedFiles ?? 0);
      }
    }
    if (completed < expected && !this.state.cancelledFolderBatches.includes(batchId)) {
      this.state.cancelledFolderBatches.push(batchId);
    }
    this.changeQueue({ what: 'cancel', batch: batchId, meta: this.metadata() });
    this.scheduleFolderRetries();
    return this.getPublicState();
  }

  public removeUploadBatch(batchId: string): GDrivePublicState {
    if ([...this.preparingFolders.values()].includes(batchId)) this.cancelledBatches.add(batchId);
    this.pausedBatches.delete(batchId);
    this.state.folderUploads = this.state.folderUploads.filter((plan) => plan.batchId !== batchId);
    this.state.cancelledFolderBatches = this.state.cancelledFolderBatches.filter((id) => id !== batchId);
    this.changeQueue({ what: 'forget', batch: batchId, meta: this.metadata() });
    this.scheduleFolderRetries();
    this.pumpQueue();
    return this.getPublicState();
  }

  /**
   * Set batch priority: 2 = High (upload/download first, preempts lower-priority batches after their current chunk),
   * 0 = Normal, -1 = Low (runs in background after normal/high batches).
   */
  public setBatchPriority(batchId: string, priority: number): GDrivePublicState {
    this.changeQueue({ what: 'priority', batch: batchId, priority, running: [...this.runningIds] });
    this.pumpQueue();
    return this.getPublicState();
  }

  public pauseAllTransfers(): GDrivePublicState {
    if (this.state.folderUploads.length) {
      for (const plan of this.state.folderUploads) plan.paused = true;
      this.save();
      this.scheduleFolderRetries();
    }
    for (const batchId of this.preparingFolders.values()) this.pausedBatches.add(batchId);
    this.changeQueue({ what: 'pause' });
    return this.getPublicState();
  }

  public resumeAllTransfers(): GDrivePublicState {
    if (this.state.folderUploads.length) {
      for (const plan of this.state.folderUploads) {
        plan.paused = false;
        plan.error = undefined;
        plan.retryAt = Date.now();
      }
      this.save();
      this.scheduleFolderRetries();
    }
    this.pausedBatches.clear();
    this.changeQueue({ what: 'resume' });
    this.pumpQueue();
    return this.getPublicState();
  }

  private pumpQueue(): void {
    if (this.stopped || this.pumpTask) return;
    this.pumpTask = setImmediate(() => {
      this.pumpTask = null;
      this.drainQueue();
    });
  }

  private canTransfer(t: GDriveTransfer): boolean {
    return !this.stopped && t.status === 'active' && this.transfersById.get(t.id) === t;
  }

  private getRunningTransfers(): GDriveRunningTransfers {
    const running = { smallUploads: 0, largeUploads: 0, downloads: 0 };
    for (const id of this.runningIds) {
      const transfer = this.transfersById.get(id);
      if (transfer?.direction === 'download') running.downloads++;
      else if (transfer?.uploadLane === 'small') running.smallUploads++;
      else running.largeUploads++;
    }
    return running;
  }

  private drainQueue(): void {
    // Independent concurrency pools for uploads vs downloads so active uploads never starve downloads (full-duplex).
    const { start, next } = this.store.pick({
      now: Date.now(),
      running: this.runningIds,
      large: Math.max(1, this.state.config.largeConcurrency || 4),
      small: Math.max(1, this.state.config.smallConcurrency),
    });
    for (const id of start) {
      const t = this.transfersById.get(id);
      if (!t || !this.canTransfer(t)) continue;
      this.yieldedIds.delete(id);
      this.kickTransfer(t);
    }

    // One timer for the whole queue. Finishing a different job cannot bypass a delayed retry.
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    if (next != null) {
      this.retryTimer = setTimeout(() => {
        this.retryTimer = null;
        this.pumpQueue();
      }, Math.max(1, next - Date.now()));
    }
  }

  /** A transfer that ended without being finished: it waits, fails, or stops until its source is back. */
  private settleEnded(t: GDriveTransfer, err?: unknown): void {
    const message = err instanceof Error ? err.message : String(err);
    const cause = err instanceof Error ? (err as { cause?: unknown }).cause : undefined;
    patchTransfer(t, this.store.after({
      direction: t.direction,
      message: t.message,
      error: err === undefined ? undefined : {
        message,
        code: (err as NodeJS.ErrnoException | null)?.code,
        wait: err instanceof TransferWait,
        // a failed fetch is a TypeError, and says why only in its cause
        network: err instanceof TypeError || (cause !== undefined && isTransient(cause)),
      },
    }));
    this.saveTransfers([t]);
  }

  private kickTransfer(t: GDriveTransfer): void {
    this.runningIds.add(t.id);
    delete t.retryAt;
    const run = t.direction === 'upload' ? this.runResumableUpload(t) : this.runResumableDownload(t);
    void run
      .then((outcome) => {
        // Even an unexpected return must never put an unfinished job into a tight loop.
        if (outcome !== 'yielded' && this.canTransfer(t)) this.settleEnded(t);
      })
      .catch((err: unknown) => {
        if (this.canTransfer(t)) this.settleEnded(t, err);
      })
      .catch((error: unknown) => console.error('Could not save the Google Drive queue:', error))
      .finally(() => {
        this.runningIds.delete(t.id);
        this.pumpQueue();
      });
  }

  private async isOnMeteredOrCellular(): Promise<boolean> {
    if (this.state.config.wifiOnly === false) return false;
    if (process.platform !== 'linux') return false;
    const now = Date.now();
    if (!this.meteredCheck || now >= this.meteredCheck.expiresAt) {
      const result = execAsync('nmcli', DEVICE_SHOW_ARGS, { timeout: 1500, env: { ...process.env, LC_ALL: 'C' } })
        .then(({ stdout }) => {
          const connected = parseDevices(stdout).filter((d) => d.state === 100
            && /^(wifi|ethernet|gsm|cdma|bluetooth|wimax)$/.test(d.type));
          return connected.length > 0 && !connected.some((d) =>
            (d.type === 'wifi' || d.type === 'ethernet') && !d.metered.startsWith('yes'));
        }, () => false);
      this.meteredCheck = { expiresAt: now + 2000, result };
    }
    return this.meteredCheck.result;
  }

  /**
   * Runs a transfer in the core and keeps its row and the saved queue up to date. Undefined when it was
   * paused or removed; an error it ends with is thrown as the TypeScript loops below throw it.
   */
  private async followInCore(t: GDriveTransfer, args: Record<string, unknown>): Promise<DriveEnd | 'yielded' | undefined> {
    const chunk = () => this.state.config.chunkSizeMb * 1024 * 1024;
    const id = await coreAsync<number>('driveStart', { ...args, direction: t.direction, token: await this.getAccessToken(), chunk: chunk() });
    let seen = 0;
    let running = true;
    let meteredAt = Date.now();
    try {
      while (true) {
        // a token that cannot be renewed now is not needed by an upload that has its session
        const token = await this.getAccessToken().catch(() => undefined);
        const s = await coreAsync<DriveJob>('driveWait', { id, seen, ms: 500, token, chunk: chunk() });
        running = s.end === null;
        if (!this.canTransfer(t)) return undefined;
        if (s.version > seen) {
          seen = s.version;
          t.sessionUri = s.session ?? undefined;
          t.doneBytes = s.done;
          if (s.total) t.totalBytes = s.total;
          t.speedBps = s.speed;
          if (s.step === 'checking') t.message = `Verifying ${s.algo === 'md5' ? 'MD5' : 'SHA-256'} checksum...`;
          else if (t.direction === 'download' && s.step === 'sending') t.message = 'Downloading (safe to pause or reboot PC)';
          t.updatedAt = Date.now();
          this.saveTransfers([t]);
        }
        if (s.end?.ok) return s.end;
        if (s.end) {
          if (s.end.kind === 'changed') throw new TransferWait(s.end.error);
          if (s.end.kind === 'mismatch') {
            t.verified = 'mismatch';
            if (t.direction === 'download') t.doneBytes = 0;
          }
          throw Object.assign(new Error(s.end.code ? `${s.end.code}: ${s.end.error}` : s.end.error), s.end.code ? { code: s.end.code } : {});
        }
        if (this.yieldedIds.delete(t.id)) {
          t.speedBps = 0;
          t.message = 'Waiting for higher-priority batch — auto-resumes next';
          t.updatedAt = Date.now();
          this.saveTransfers([t]);
          return 'yielded';
        }
        if (t.direction === 'upload' && Date.now() - meteredAt >= 5000) {
          meteredAt = Date.now();
          if (await this.isOnMeteredOrCellular()) throw new TransferWait('Waiting for unmetered Wi-Fi — retrying automatically');
        }
      }
    } finally {
      if (running) await coreAsync('driveStop', { id });
    }
  }

  private async runResumableUpload(t: GDriveTransfer): Promise<'yielded' | void> {
    if (await this.isOnMeteredOrCellular()) {
      throw new TransferWait('Waiting for unmetered Wi-Fi — retrying automatically');
    }
    if (!this.canTransfer(t)) return;
    const source = await stat(t.localPath);
    if (!source.isFile()) throw new Error('The upload source is not a file.');
    if (!this.canTransfer(t)) return;
    if (t.mountedCut && (sourceSignature(source) !== t.mountedCut.signature || await realpath(t.localPath) !== t.localPath)) {
      throw new Error('The Cut source changed after the paste. The original was kept.');
    }
    if (!this.canTransfer(t)) return;
    const totalSize = source.size;
    t.totalBytes = totalSize;
    const lane = uploadLane(totalSize);
    if (t.uploadLane !== lane) {
      t.uploadLane = lane;
      this.saveTransfers([t]);
      return 'yielded';
    }

    if (inCore) {
      t.message = t.sessionUri ? 'Uploading (resumed from last saved byte)' : 'Uploading';
      this.saveTransfers([t]);
      const end = await this.followInCore(t, { path: t.localPath, session: t.sessionUri, driveId: t.driveId, name: t.fileName, updateId: t.updateDriveFileId });
      if (typeof end !== 'object') return end;
      t.totalBytes = end.bytes;
      if (end.verified) {
        t.verified = end.verified;
        t.verifiedHash = end.hash!.toLowerCase();
      }
      this.settleUpload(t, end.verified !== null);
      return;
    }

    if (totalSize < SMALL_THRESHOLD) {
      const up = await this.uploadSmallMultipart(t.localPath, t.driveId, t.fileName, t.updateDriveFileId);
      t.doneBytes = totalSize;
      await this.finalizeUpload(t, up.sha256Checksum, up.md5Checksum);
      return;
    }

    let offset = 0;
    if (t.sessionUri) {
      try {
        const probe = await fetch(t.sessionUri, {
          method: 'PUT',
          headers: { 'Content-Length': '0', 'Content-Range': `bytes */${totalSize}` },
        });
        if (probe.status === 308) {
          await probe.body?.cancel().catch(() => {});
          const range = probe.headers.get('Range');
          if (range) {
            const end = Number(range.split('-')[1]);
            if (Number.isFinite(end)) offset = end + 1;
          }
        } else if (probe.ok) {
          const j = (await probe.json()) as { md5Checksum?: string; sha256Checksum?: string };
          t.doneBytes = totalSize;
          await this.finalizeUpload(t, j.sha256Checksum, j.md5Checksum);
          return;
        } else if (probe.status === 429 || probe.status >= 500) {
          await probe.body?.cancel().catch(() => {});
          throw new Error(`Upload status check failed (${probe.status})`);
        } else {
          t.sessionUri = undefined;
          offset = 0;
        }
      } catch (err) {
        // Keep the session: a network error (e.g. right after boot) must not restart the file from byte 0.
        throw err;
      }
    }

    if (!t.sessionUri) {
      const token = await this.getAccessToken();
      const url = t.updateDriveFileId
        ? `${DRIVE_UPLOAD_API}/files/${encodeURIComponent(t.updateDriveFileId)}?uploadType=resumable&fields=id,md5Checksum,sha256Checksum`
        : `${DRIVE_UPLOAD_API}/files?uploadType=resumable&fields=id,md5Checksum,sha256Checksum`;
      const init = await fetch(url, {
        method: t.updateDriveFileId ? 'PATCH' : 'POST',
        headers: {
          Authorization: `Bearer ${token}`,
          'Content-Type': 'application/json; charset=UTF-8',
          'X-Upload-Content-Type': 'application/octet-stream',
          'X-Upload-Content-Length': String(totalSize),
        },
        body: JSON.stringify(t.updateDriveFileId ? { name: t.fileName } : { name: t.fileName, parents: [t.driveId] }),
      });
      const loc = init.headers.get('Location');
      if (!init.ok || !loc) throw new Error(`Failed to start resumable session (${init.status})`);
      t.sessionUri = loc;
      t.doneBytes = 0;
      t.message = `Uploading in ${this.state.config.chunkSizeMb} MB chunks (safe to reboot PC)`;
      t.updatedAt = Date.now();
      this.saveTransfers([t]);
    }

    t.message = offset > 0 ? 'Uploading (resumed from last saved byte)' : 'Uploading';
    t.updatedAt = Date.now();
    this.saveTransfers([t]);
    const fh = await fsOpen(t.localPath, 'r');
    let buf: Buffer<ArrayBuffer> | undefined;
    const startTs = Date.now();
    const startOffset = offset;

    try {
      while (offset < totalSize) {
        if (!this.canTransfer(t)) return;
        if (this.yieldedIds.has(t.id)) {
          this.yieldedIds.delete(t.id);
          t.speedBps = 0;
          t.message = 'Waiting for higher-priority batch — auto-resumes next';
          t.updatedAt = Date.now();
          this.saveTransfers([t]);
          return 'yielded';
        }
        // Keep the current request intact and take configuration changes at the next chunk.
        const toRead = Math.min(this.state.config.chunkSizeMb * 1024 * 1024, totalSize - offset);
        if (buf?.length !== toRead) buf = Buffer.allocUnsafe(toRead);
        const { bytesRead } = await fh.read(buf, 0, toRead, offset);
        if (bytesRead <= 0) throw new TransferWait('Source file changed during upload — retrying automatically');

        const slice = buf.subarray(0, bytesRead);
        const rangeHeader = `bytes ${offset}-${offset + bytesRead - 1}/${totalSize}`;

        let doneChunk = false;
        for (let attempt = 1; attempt <= 6; attempt++) {
          if (!this.canTransfer(t)) return;
          if (await this.isOnMeteredOrCellular()) {
            throw new TransferWait('Waiting for unmetered Wi-Fi — retrying automatically');
          }
          if (!this.canTransfer(t)) return;
          try {
            const r = await fetch(t.sessionUri!, {
              method: 'PUT',
              headers: { 'Content-Length': String(bytesRead), 'Content-Range': rangeHeader },
              body: slice,
            });
            if (r.status === 308) {
              // Drain the empty 308 body, or undici keeps each response alive (MeshDrop grew to ~6 GB).
              await r.body?.cancel().catch(() => {});
              offset += bytesRead;
              t.doneBytes = offset;
              const elapsed = Math.max(0.2, (Date.now() - startTs) / 1000);
              t.speedBps = Math.round((offset - startOffset) / elapsed);
              t.updatedAt = Date.now();
              this.saveTransfers([t]);
              doneChunk = true;
              break;
            }
            if (r.ok) {
              const j = (await r.json()) as { md5Checksum?: string; sha256Checksum?: string };
              t.doneBytes = totalSize;
              await this.finalizeUpload(t, j.sha256Checksum, j.md5Checksum);
              return;
            }
            if ((r.status === 429 || r.status >= 500) && attempt < 6) {
              await new Promise((res) => setTimeout(res, 600 * (1 << attempt)));
              continue;
            }
            throw new Error(`Upload chunk failed (${r.status})`);
          } catch (err) {
            if (attempt < 6) {
              await new Promise((res) => setTimeout(res, 800 * attempt));
              continue;
            }
            throw err;
          }
        }
        if (!doneChunk) throw new Error('Chunk upload retries exhausted');
      }
    } finally {
      await fh.close();
    }
  }

  private async finalizeUpload(t: GDriveTransfer, remoteSha256?: string, remoteMd5?: string): Promise<void> {
    if (!this.canTransfer(t)) return;
    // Always verify uploaded file integrity with SHA-256 (or MD5 fallback), even when keeping local files.
    let verified = false;
    if (remoteSha256) {
      t.message = 'Verifying SHA-256 checksum...';
      this.saveTransfers([t]);
      const localHash = await computeSha256(t.localPath);
      if (!this.canTransfer(t)) return;
      if (localHash.toLowerCase() === remoteSha256.toLowerCase()) {
        t.verified = 'sha256';
        t.verifiedHash = remoteSha256.toLowerCase();
        verified = true;
      } else {
        t.verified = 'mismatch';
        t.status = 'failed';
        t.speedBps = 0;
        t.message = 'SHA-256 mismatch — upload did not match local file; kept local copy safe';
        t.updatedAt = Date.now();
        this.saveTransfers([t]);
        return;
      }
    } else if (remoteMd5) {
      t.message = 'Verifying MD5 checksum...';
      this.saveTransfers([t]);
      const localHash = await computeMd5(t.localPath);
      if (!this.canTransfer(t)) return;
      if (localHash.toLowerCase() === remoteMd5.toLowerCase()) {
        t.verified = 'md5';
        t.verifiedHash = remoteMd5.toLowerCase();
        verified = true;
      } else {
        t.verified = 'mismatch';
        t.status = 'failed';
        t.speedBps = 0;
        t.message = 'MD5 mismatch — upload did not match local file; kept local copy safe';
        t.updatedAt = Date.now();
        this.saveTransfers([t]);
        return;
      }
    }

    this.settleUpload(t, verified);
  }

  /** The file is on Drive: removes the local copy when asked to (only a verified one), and completes the row. */
  private settleUpload(t: GDriveTransfer, verified: boolean): void {
    if (!this.canTransfer(t)) return;
    const label = t.verified === 'sha256' ? 'SHA-256' : t.verified === 'md5' ? 'MD5' : '';
    if (t.mountedCut && (!verified || !removeMountedCutSource(t))) {
      t.message = verified
        ? 'Upload verified · Original kept because it changed or could not be safely removed'
        : 'Upload completed · Original kept because Drive did not provide a checksum';
    } else if (t.deleteLocalAfter && verified) {
      if (!t.mountedCut) unlinkSync(t.localPath);
      this.state.totalFreedBytes += t.totalBytes;
      t.deletedLocal = true;
      t.message = `✓ ${label} verified & deleted offline copy`;
    } else if (verified) {
      t.message = `Upload completed · ✓ ${label} verified (exact match)`;
    } else {
      t.message = 'Upload completed';
    }
    t.status = 'completed';
    t.speedBps = 0;
    t.updatedAt = Date.now();
    this.saveTransfers([t], { metadata: t.deletedLocal });
  }

  /**
   * Full zero-data-loss recursive integrity audit: compares every file in `localDir`
   * against `driveFolderId` by relative path, exact byte size, and SHA-256 (or MD5 fallback).
   */
  public async verifyFolder(localDir: string, driveFolderId: string, driveFolderName = 'Google Drive'): Promise<GDriveVerifyReport> {
    if (inCore) {
      const found = await this.coreJob<Omit<GDriveVerifyReport, 'localDir' | 'driveFolderId' | 'driveFolderName' | 'checkedAt'>>(
        'driveFolderVerify', { localPath: localDir, driveFolderId }, () => this.stopped);
      if (!found) throw new Error('Reefora Drop is closing.');
      return { localDir, driveFolderId, driveFolderName, checkedAt: Date.now(), ...found };
    }
    if (!existsSync(localDir)) throw new Error(`Local folder not found: ${localDir}`);
    let complete = true;
    const localFiles = await walkFiles(localDir, () => { complete = false; });

    // Walk remote folder recursively and index by normalized relative path
    const remoteMap = new Map<string, GDriveFile>();
    const walkRemote = async (folderId: string, prefix: string) => {
      const children = await this.listFiles(folderId);
      for (const item of children) {
        const rel = prefix ? `${prefix}/${item.name}` : item.name;
        if (item.isFolder) {
          await walkRemote(item.id, rel);
        } else {
          // If duplicate file names exist on Drive, prefer the newest or matching-size one
          const prev = remoteMap.get(rel);
          if (!prev || (item.modifiedTime && (!prev.modifiedTime || item.modifiedTime > prev.modifiedTime))) {
            remoteMap.set(rel, item);
          }
        }
      }
    };
    await walkRemote(driveFolderId, '');

    const missing: GDriveVerifyIssue[] = [];
    const mismatched: GDriveVerifyIssue[] = [];
    let totalLocalBytes = 0;
    let verifiedFiles = 0;
    let verifiedBytes = 0;
    let usedSha256 = false;
    const matchedRemoteKeys = new Set<string>();

    for (const fullPath of localFiles) {
      const relPath = relative(localDir, fullPath).split('\\').join('/');
      const size = statSync(fullPath).size;
      totalLocalBytes += size;
      const remote = remoteMap.get(relPath);
      if (!remote) {
        missing.push({ localPath: fullPath, relPath, size });
        continue;
      }
      matchedRemoteKeys.add(relPath);
      if (remote.size !== size) {
        mismatched.push({
          localPath: fullPath,
          relPath,
          size,
          reason: `Size mismatch (local ${size} B vs Drive ${remote.size} B)`,
        });
        continue;
      }
      if (remote.sha256Checksum) {
        usedSha256 = true;
        const localSha = await computeSha256(fullPath);
        if (localSha.toLowerCase() !== remote.sha256Checksum.toLowerCase()) {
          mismatched.push({ localPath: fullPath, relPath, size, reason: 'SHA-256 checksum mismatch' });
          continue;
        }
      } else if (remote.md5Checksum) {
        const localMd5 = await computeMd5(fullPath);
        if (localMd5.toLowerCase() !== remote.md5Checksum.toLowerCase()) {
          mismatched.push({ localPath: fullPath, relPath, size, reason: 'MD5 checksum mismatch' });
          continue;
        }
      }
      verifiedFiles += 1;
      verifiedBytes += size;
    }

    const extraRemoteFiles = Math.max(0, remoteMap.size - matchedRemoteKeys.size);
    const safeToDelete =
      complete && localFiles.length > 0 && missing.length === 0 && mismatched.length === 0 && verifiedFiles === localFiles.length;

    return {
      localDir,
      driveFolderId,
      driveFolderName,
      checkedAt: Date.now(),
      totalLocalFiles: localFiles.length,
      totalLocalBytes,
      verifiedFiles,
      verifiedBytes,
      extraRemoteFiles,
      algorithm: usedSha256 ? 'SHA-256' : 'MD5',
      missing,
      mismatched,
      safeToDelete,
    };
  }

  /** Re-upload only missing or mismatched files from a verification report under a high-priority batch. */
  public async uploadMissingFiles(
    localDir: string,
    driveFolderId: string,
    driveFolderName: string,
    relPaths: string[],
  ): Promise<{ queued: number; batchId: string }> {
    if (!relPaths.length) return { queued: 0, batchId: '' };
    const batchId = randomUUID();
    const batchName = `Fix missing: ${basename(localDir) || driveFolderName}`;
    const dirOf = (rel: string) => (dirname(rel) === '.' ? '' : dirname(rel));
    const here = relPaths.filter((rel) => existsSync(join(localDir, rel)));
    const folders = new Map<string, string>();
    await this.makeFolders({ root: driveFolderId, dirs: here.map(dirOf).filter(Boolean) }, () => this.stopped, (made) => {
      for (const [dir, id] of made) folders.set(dir, id);
    });

    let queued = 0;
    for (const rel of here) {
      const fullPath = join(localDir, rel);
      const relDir = dirOf(rel);
      const parentId = folders.get(relDir);
      if (parentId === undefined || !existsSync(fullPath)) continue;
      const destLabel = relDir ? `${driveFolderName} / ${relDir}` : driveFolderName;
      const t = this.queueFileUpload(fullPath, parentId, false, destLabel, batchId, batchName, localDir, driveFolderId);
      t.priority = 2;
      this.saveTransfers([t]);
      queued += 1;
    }
    this.save();
    this.pumpQueue();
    return { queued, batchId };
  }

  private async runResumableDownload(t: GDriveTransfer): Promise<'yielded' | void> {
    if (inCore) {
      const end = await this.followInCore(t, { path: t.localPath, driveId: t.driveId });
      if (typeof end !== 'object') return end;
      if (end.verified) {
        t.verified = end.verified;
        t.verifiedHash = end.hash!.toLowerCase();
      }
      this.settleDownload(t, end.bytes);
      return;
    }
    const partPath = `${t.localPath}.part`;
    let downloaded = await stat(partPath).then((part) => part.size, (error: NodeJS.ErrnoException) => {
      if (error.code === 'ENOENT') return 0;
      throw error;
    });
    const token = await this.getAccessToken();
    const headers: Record<string, string> = { Authorization: `Bearer ${token}` };
    if (downloaded > 0) headers.Range = `bytes=${downloaded}-`;

    const r = await fetch(`${DRIVE_API}/files/${encodeURIComponent(t.driveId)}?alt=media`, { headers });
    if (!r.ok || !r.body) throw new Error(`Download failed (${r.status})`);

    if (!t.totalBytes) {
      const cl = Number(r.headers.get('content-length') ?? 0);
      if (cl > 0) t.totalBytes = downloaded + cl;
    }

    const ws = createWriteStream(partPath, { flags: 'a' });
    const reader = r.body.getReader();
    const written = finished(ws);
    // Observe asynchronous disk failures even while waiting for a network read.
    void written.catch(() => { void reader.cancel().catch(() => {}); });
    const startTs = Date.now();
    const startBytes = downloaded;
    let sinceSave = 0;

    try {
      while (true) {
        if (!this.canTransfer(t)) {
          await reader.cancel();
          return;
        }
        if (this.yieldedIds.has(t.id)) {
          this.yieldedIds.delete(t.id);
          await reader.cancel();
          t.speedBps = 0;
          t.message = 'Waiting for higher-priority batch — auto-resumes next';
          t.updatedAt = Date.now();
          this.saveTransfers([t]);
          return 'yielded';
        }
        const { done, value } = await reader.read();
        if (done) break;
        if (value) {
          await new Promise<void>((resolve, reject) => {
            ws.write(value, (error) => error ? reject(error) : resolve());
          });
          downloaded += value.byteLength;
          sinceSave += value.byteLength;
          if (sinceSave >= 4 * 1024 * 1024) {
            sinceSave = 0;
            t.doneBytes = downloaded;
            const elapsed = Math.max(0.2, (Date.now() - startTs) / 1000);
            t.speedBps = Math.round((downloaded - startBytes) / elapsed);
            t.message = 'Downloading (safe to pause or reboot PC)';
            t.updatedAt = Date.now();
            this.saveTransfers([t]);
          }
        }
      }
    } finally {
      ws.end();
      await written;
    }

    if (!this.canTransfer(t)) return;
    // Verify downloaded file with SHA-256 (or MD5 fallback) before renaming .part -> final file
    try {
      const verifyTok = await this.getAccessToken();
      const metaRes = await fetch(
        `${DRIVE_API}/files/${encodeURIComponent(t.driveId)}?fields=sha256Checksum,md5Checksum`,
        { headers: { Authorization: `Bearer ${verifyTok}` } },
      );
      if (metaRes.ok) {
        const meta = (await metaRes.json()) as { sha256Checksum?: string; md5Checksum?: string };
        if (meta.sha256Checksum) {
          t.message = 'Verifying SHA-256 checksum...';
          this.saveTransfers([t]);
          const localSha = await computeSha256(partPath);
          if (localSha.toLowerCase() !== meta.sha256Checksum.toLowerCase()) {
            try { unlinkSync(partPath); } catch { /* ignore */ }
            t.verified = 'mismatch';
            t.doneBytes = 0;
            throw new Error('Download SHA-256 mismatch — corrupted partial file discarded; click Resume to retry');
          }
          t.verified = 'sha256';
          t.verifiedHash = meta.sha256Checksum.toLowerCase();
        } else if (meta.md5Checksum) {
          t.message = 'Verifying MD5 checksum...';
          this.saveTransfers([t]);
          const localMd5 = await computeMd5(partPath);
          if (localMd5.toLowerCase() !== meta.md5Checksum.toLowerCase()) {
            try { unlinkSync(partPath); } catch { /* ignore */ }
            t.verified = 'mismatch';
            t.doneBytes = 0;
            throw new Error('Download MD5 mismatch — corrupted partial file discarded; click Resume to retry');
          }
          t.verified = 'md5';
          t.verifiedHash = meta.md5Checksum.toLowerCase();
        }
      }
    } catch (err) {
      if (t.verified === 'mismatch') throw err;
      // Non-fatal metadata fetch hiccup: still allow saving downloaded file
    }

    renameSync(partPath, t.localPath);
    this.settleDownload(t, downloaded);
  }

  /** The file is in place: completes the row. */
  private settleDownload(t: GDriveTransfer, downloaded: number): void {
    t.doneBytes = downloaded;
    if (t.totalBytes < downloaded) t.totalBytes = downloaded;
    t.status = 'completed';
    t.speedBps = 0;
    const vLabel = t.verified === 'sha256' ? ' · ✓ SHA-256 verified' : t.verified === 'md5' ? ' · ✓ MD5 verified' : '';
    t.message = `Saved to ${t.localPath}${vLabel}`;
    t.updatedAt = Date.now();
    this.saveTransfers([t]);
  }

  public async addLiveRule(
    localPath: string,
    driveFolderId: string,
    driveFolderName: string,
    deleteLocalAfter: boolean,
    onProgress?: (progress: GDriveUploadProgress) => void,
    syncMode: GDriveLiveSyncMode = 'update-keep-deleted',
    deleteProtection: GDriveDeleteProtectionLevel = 'normal',
  ): Promise<GDrivePublicState> {
    const rule: GDriveLiveRule = {
      id: randomUUID(),
      localPath,
      driveFolderId,
      driveFolderName,
      deleteLocalAfter,
      syncMode,
      deleteProtection,
      enabled: true,
      lastStatus: 'Watching for live changes...',
      synced: {},
    };
    this.state.liveRules.unshift(rule);
    this.save();
    void this.attachWatcher(rule);
    return this.runLiveSync(rule.id, onProgress);
  }

  public removeLiveRule(id: string): GDrivePublicState {
    this.watchers.get(id)?.close();
    this.watchers.delete(id);
    const timer = this.debounceTimers.get(id);
    if (timer) clearTimeout(timer);
    this.debounceTimers.delete(id);
    this.state.liveRules = this.state.liveRules.filter((r) => r.id !== id);
    this.save();
    if (inCore) this.setClock();
    return this.getPublicState();
  }

  private async attachWatcher(rule: GDriveLiveRule): Promise<void> {
    if (inCore) return this.setClock();
    if (this.watchers.has(rule.id)) return;
    try {
      if (!(await stat(rule.localPath)).isDirectory()) return;
      if (this.stopped || this.watchers.has(rule.id) || !this.state.liveRules.includes(rule)) return;

      // Prefer native Rust `notify` (inotify) recursive watcher on Linux
      if (this.rustHelperPath && existsSync(this.rustHelperPath)) {
        const child = spawn(this.rustHelperPath, ['gdrive-watch', rule.localPath], { stdio: ['ignore', 'pipe', 'ignore'] });
        child.stdout.on('data', () => {
          if (this.stopped) return;
          void this.runLiveSync(rule.id).catch(() => {});
        });
        const handle = { close: () => { try { child.kill(); } catch {} } } as unknown as FSWatcher;
        child.on('exit', () => {
          if (this.watchers.get(rule.id) === handle) this.watchers.delete(rule.id);
        });
        this.watchers.set(rule.id, handle);
        return;
      }

      const w = watch(rule.localPath, { recursive: true }, () => {
        if (this.stopped) return;
        const existing = this.debounceTimers.get(rule.id);
        if (existing) clearTimeout(existing);
        this.debounceTimers.set(
          rule.id,
          setTimeout(() => {
            void this.runLiveSync(rule.id).catch(() => {});
          }, 2000),
        );
      });
      w.on('error', () => {
        w.close();
        if (this.watchers.get(rule.id) === w) this.watchers.delete(rule.id);
      });
      this.watchers.set(rule.id, w);
    } catch {
      // Periodic 2-min sync still covers filesystems without recursive fs.watch
    }
  }

  public async runLiveSync(
    ruleId: string,
    onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<GDrivePublicState> {
    if (this.stopped || this.liveSyncing.has(ruleId)) return this.getPublicState();
    const rule = this.state.liveRules.find((r) => r.id === ruleId);
    if (!rule) return this.getPublicState();

    this.liveSyncing.add(ruleId);
    rule.synced ??= {};
    const label = basename(rule.localPath) || rule.localPath;
    const previousStatus = rule.lastStatus;
    const report = (message: string, changed: boolean) => {
      rule.lastStatus = message;
      this.save();
      if (!onProgress && changed) this.liveSyncNotice?.(label, message);
    };
    let queued = 0;
    let alreadyAvailable = 0;
    let alreadyQueued = 0;
    onProgress?.({ phase: 'scanning' });

    try {
      if (await this.isOnMeteredOrCellular()) {
        if (previousStatus !== 'Waiting for unmetered Wi-Fi') {
          report('Waiting for unmetered Wi-Fi', true);
        }
        return this.getPublicState();
      }
      rule.lastStatus = 'Checking local files…';
      if (inCore) {
        await this.syncInCore(rule, label, report, onProgress);
        return this.getPublicState();
      }
      let localDirExists = false;
      try {
        localDirExists = (await stat(rule.localPath)).isDirectory();
      } catch {
        localDirExists = false;
      }
      if (!localDirExists) {
        const trackedFiles = Object.keys(rule.synced);
        if ((rule.syncMode ?? 'update-keep-deleted') === 'mirror' && trackedFiles.length > 0) {
          rule.pendingDelete = {
            count: trackedFiles.length,
            totalTracked: trackedFiles.length,
            reason: 'The local synced folder was deleted, moved, or unmounted.',
            files: trackedFiles,
            detectedAt: Date.now(),
          };
          report(`⚠️ Safety pause: local folder missing (${trackedFiles.length} files). Nothing deleted from Google Drive — confirm in Live Sync.`, true);
          return this.getPublicState();
        }
        throw new Error('Live Sync folder is unavailable.');
      }
      // Prefer the Rust helper (meshdrop-helper gdrive-scan) for parallel directory walking + stat;
      // fall back to Node walkFiles on Windows or if the helper binary is unavailable.
      let scanned: Array<{ path: string; rel: string; size: number; mtimeMs: number }> | null = null;
      if (this.rustHelperPath && existsSync(this.rustHelperPath)) {
        try {
          const { stdout } = await execAsync(this.rustHelperPath, ['gdrive-scan', rule.localPath], { maxBuffer: 64 * 1024 * 1024 });
          const parsed = JSON.parse(stdout);
          if (Array.isArray(parsed)) scanned = parsed;
        } catch {
          scanned = null;
        }
      }
      if (!scanned) {
        const rawFiles = await walkFiles(rule.localPath);
        scanned = [];
        for (const file of rawFiles) {
          const st = await stat(file);
          scanned.push({ path: file, rel: relative(rule.localPath, file), size: st.size, mtimeMs: st.mtimeMs });
        }
      }
      const dirCache = new Map<string, string>([['', rule.driveFolderId]]);

      const ensureDir = async (relDir: string): Promise<string> => {
        if (dirCache.has(relDir)) return dirCache.get(relDir)!;
        const parts = relDir.split(/[\\/]/).filter(Boolean);
        let curPath = '';
        let curId = rule.driveFolderId;
        for (const p of parts) {
          curPath = curPath ? `${curPath}/${p}` : p;
          if (dirCache.has(curPath)) curId = dirCache.get(curPath)!;
          else {
            curId = await this.findOrCreateFolder(p, curId);
            dirCache.set(curPath, curId);
          }
        }
        return curId;
      };

      const syncMode: GDriveLiveSyncMode = rule.syncMode ?? 'update-keep-deleted';
      const currentRels = new Set<string>();
      const nextNumberedName = (base: string, listing: Map<string, GDriveFile[]>): string => {
        const dot = base.lastIndexOf('.');
        const stem = dot > 0 ? base.slice(0, dot) : base;
        const ext = dot > 0 ? base.slice(dot) : '';
        let n = 2;
        while (listing.has(`${stem} (${n})${ext}`)) n++;
        return `${stem} (${n})${ext}`;
      };
      let trashed = 0;

      const listings = new Map<string, Map<string, GDriveFile[]>>();
      const pending = new Set(this.state.transfers
        .filter((t) => t.direction === 'upload' && (t.status === 'active' || t.status === 'paused'))
        .map((t) => JSON.stringify([t.driveId, t.localPath])));
      if (scanned.length) onProgress?.({ phase: 'comparing', checked: 0, total: scanned.length });
      let nextProgressAt = Date.now() + 500;
      for (const [checked, entry] of scanned.entries()) {
        if (this.stopped || !this.state.liveRules.includes(rule)) return this.getPublicState();
        if (onProgress && Date.now() >= nextProgressAt) {
          onProgress({ phase: 'comparing', checked, total: scanned.length });
          nextProgressAt = Date.now() + 500;
        }
        const file = entry.path;
        const rel = entry.rel;
        currentRels.add(rel);
        const signature = `${entry.size}:${Math.floor(entry.mtimeMs)}`;
        if (rule.synced[rel] === signature) continue;

        const parentId = await ensureDir(relative(rule.localPath, dirname(file)));
        const key = JSON.stringify([parentId, file]);
        if (pending.has(key)) {
          alreadyQueued++;
          continue;
        }
        let listing = listings.get(parentId);
        if (!listing) {
          listing = indexDriveFilesByName(await this.listFiles(parentId));
          listings.set(parentId, listing);
        }
        const base = basename(file);
        const sameName = (listing.get(base) ?? []).filter((f) => !f.isFolder);
        const alreadyOnDrive = await alreadyAvailableOnDrive(file, entry.size, sameName);
        if (this.stopped || !this.state.liveRules.includes(rule)) return this.getPublicState();
        if (alreadyOnDrive) {
          alreadyAvailable++;
        } else {
          let uploadOptions: { fileName?: string; updateDriveFileId?: string } | undefined;
          if (sameName.length > 0) {
            if (syncMode === 'keep-all-numbered') {
              const numbered = nextNumberedName(base, listing);
              uploadOptions = { fileName: numbered };
              listing.set(numbered, [{ id: 'pending', name: numbered, mimeType: 'application/octet-stream', size: entry.size, isFolder: false }]);
            } else {
              // mirror or update-keep-deleted: overwrite existing Drive file in-place
              uploadOptions = { fileName: base, updateDriveFileId: sameName[0]!.id };
            }
          }
          this.queueFileUpload(
            file, parentId, rule.deleteLocalAfter, rule.driveFolderName || 'My Drive',
            `live:${rule.id}`, `Live Sync: ${label}`, rule.localPath, rule.driveFolderId,
            undefined, uploadOptions,
          );
          pending.add(key);
          queued++;
        }
        rule.synced[rel] = signature;
      }

      // Handle locally deleted files (with mass-deletion protection in mirror mode)
      const trackedKeys = Object.keys(rule.synced);
      const deletedRels = trackedKeys.filter((rel) => !currentRels.has(rel));
      if (deletedRels.length > 0 && syncMode === 'mirror') {
        const trackedCount = trackedKeys.length;
        const level: GDriveDeleteProtectionLevel = rule.deleteProtection ?? 'normal';
        const isMassDelete =
          level === 'strict'
            ? deletedRels.length >= 3 || (deletedRels.length === trackedCount && trackedCount >= 2)
            : level === 'relaxed'
              ? (deletedRels.length === trackedCount && trackedCount >= 2)
                || deletedRels.length >= 50
                || (deletedRels.length >= 10 && deletedRels.length * 5 >= trackedCount * 4)
              : (deletedRels.length === trackedCount && trackedCount >= 2)
                || deletedRels.length >= 10
                || (deletedRels.length >= 3 && deletedRels.length * 2 >= trackedCount);
        if (isMassDelete) {
          rule.pendingDelete = {
            count: deletedRels.length,
            totalTracked: trackedCount,
            reason: deletedRels.length === trackedCount
              ? 'All tracked files in this folder were deleted or moved.'
              : `${deletedRels.length} of ${trackedCount} tracked files were deleted at once.`,
            files: deletedRels,
            detectedAt: Date.now(),
          };
          rule.lastSyncAt = Date.now();
          report(`⚠️ Safety pause: ${deletedRels.length} files deleted locally. Nothing deleted from Google Drive — confirm in Live Sync.`, true);
          return this.getPublicState();
        }
      }
      if (rule.pendingDelete && deletedRels.length === 0) {
        delete rule.pendingDelete;
      }
      for (const rel of deletedRels) {
        if (this.stopped || !this.state.liveRules.includes(rule)) return this.getPublicState();
        if (syncMode === 'mirror') {
          try {
            const relDir = dirname(rel) === '.' ? '' : dirname(rel);
            const parts = relDir.split(/[\\/]/).filter(Boolean);
            let curId: string | undefined = rule.driveFolderId;
            for (const p of parts) {
              if (!curId) break;
              let l = listings.get(curId);
              if (!l) {
                l = indexDriveFilesByName(await this.listFiles(curId));
                listings.set(curId, l);
              }
              curId = l.get(p)?.find((f) => f.isFolder)?.id;
            }
            if (curId) {
              let l = listings.get(curId);
              if (!l) {
                l = indexDriveFilesByName(await this.listFiles(curId));
                listings.set(curId, l);
              }
              const targets = (l.get(basename(rel)) ?? []).filter((f) => !f.isFolder);
              for (const target of targets) {
                await this.trashFile(target.id);
                trashed++;
              }
              if (targets.length) l.delete(basename(rel));
            }
          } catch {
            // Keep going if a single trash call fails
          }
        }
        delete rule.synced[rel];
      }

      rule.lastSyncAt = Date.now();
      const messages: string[] = [];
      if (alreadyAvailable) messages.push(`Already available on Google Drive: ${alreadyAvailable} ${alreadyAvailable === 1 ? 'file' : 'files'}.`);
      if (queued) messages.push(`Queued ${queued} ${queued === 1 ? 'file' : 'files'} for upload.`);
      if (trashed) messages.push(`Moved ${trashed} deleted ${trashed === 1 ? 'file' : 'files'} to Drive Trash.`);
      if (alreadyQueued) messages.push(`Already queued: ${alreadyQueued} ${alreadyQueued === 1 ? 'file' : 'files'}.`);
      report(messages.join(' ') || 'Up to date. No local changes.', queued > 0 || alreadyAvailable > 0 || trashed > 0);
    } catch (error) {
      if (!this.stopped && this.state.liveRules.includes(rule)) {
        const message = `Live Sync could not finish. ${error instanceof Error ? error.message : String(error)}`;
        report(message, previousStatus !== message);
      }
    } finally {
      this.liveSyncing.delete(ruleId);
    }
    return this.getPublicState();
  }

  /** One round in the core: queues the uploads it finds and keeps the rule's record of handled files. */
  private async syncInCore(
    rule: GDriveLiveRule, label: string, report: (message: string, changed: boolean) => void, onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<void> {
    const synced = rule.synced ??= {};
    const end = await this.coreJob<SyncEnd>('driveSyncStart', {
      localPath: rule.localPath,
      driveFolderId: rule.driveFolderId,
      mode: rule.syncMode ?? 'update-keep-deleted',
      protection: rule.deleteProtection ?? 'normal',
      synced,
      queued: this.state.transfers
        .filter((t) => t.direction === 'upload' && (t.status === 'active' || t.status === 'paused'))
        .map((t) => [t.driveId, t.localPath]),
    }, () => this.stopped || !this.state.liveRules.includes(rule), (s) => {
      for (const u of s.uploads) {
        try {
          this.queueFileUpload(
            u.path, u.parentId, rule.deleteLocalAfter, rule.driveFolderName || 'My Drive',
            `live:${rule.id}`, `Live Sync: ${label}`, rule.localPath, rule.driveFolderId,
            undefined, { fileName: u.fileName, updateDriveFileId: u.updateId },
          );
        } catch (e) {
          if ((e as NodeJS.ErrnoException).code === 'ENOENT') continue; // deleted meanwhile: the next round sees it
          throw e;
        }
        synced[u.rel] = u.signature;
      }
      Object.assign(synced, s.synced);
      for (const rel of s.dropped) delete synced[rel];
      if (!s.end && s.total) onProgress?.({ phase: 'comparing', checked: s.checked, total: s.total });
    });
    if (!end) return;
    if (end.pendingDelete) rule.pendingDelete = { ...end.pendingDelete, detectedAt: Date.now() };
    else if (end.clearPending) delete rule.pendingDelete;
    if (end.finished) rule.lastSyncAt = Date.now();
    report(end.message ?? '', end.changed ?? false);
  }

  /** Runs a job of the core (drive_sync.rs, drive_folder.rs): how it ended, or undefined when `stop` ended it. */
  private async coreJob<End>(
    method: string, args: Record<string, unknown>, stop: () => boolean, onNews?: (news: SyncNews) => void | Promise<void>,
  ): Promise<End | undefined> {
    const id = await coreAsync<number>(method, { ...args, token: await this.getAccessToken() });
    let running = true;
    try {
      while (true) {
        const token = await this.getAccessToken().catch(() => undefined);
        const news = await coreAsync<SyncNews>('driveSyncWait', { id, ms: 500, token });
        running = news.end === null;
        if (stop()) return undefined;
        await onNews?.(news);
        if (news.end?.error !== undefined) throw new Error(news.end.error);
        if (news.end) return news.end as End;
        if (stop()) return undefined;
      }
    } finally {
      if (running) await coreAsync('driveSyncStop', { id });
    }
  }

  public async resolveLiveDeleteWarning(ruleId: string, confirmTrash: boolean): Promise<GDrivePublicState> {
    const rule = this.state.liveRules.find((r) => r.id === ruleId);
    if (!rule || !rule.pendingDelete) return this.getPublicState();
    const pending = rule.pendingDelete;
    rule.synced ??= {};

    // Immediately clear pendingDelete & synced entries and persist so the UI popup
    // closes right away and cannot re-appear during the 4s poll while Drive API calls run.
    delete rule.pendingDelete;
    for (const rel of pending.files) {
      delete rule.synced[rel];
    }

    if (!confirmTrash) {
      rule.lastStatus = `Cancelled deletion: kept ${pending.count} ${pending.count === 1 ? 'file' : 'files'} safe on Google Drive.`;
      rule.lastSyncAt = Date.now();
      this.save();
      return this.getPublicState();
    }

    rule.lastStatus = `Moving ${pending.count} ${pending.count === 1 ? 'file' : 'files'} to Drive Trash…`;
    this.save();

    let trashed = 0;
    if (inCore) {
      trashed = (await coreAsync<{ trashed: number }>('driveTrashPaths', { token: await this.getAccessToken(), driveFolderId: rule.driveFolderId, rels: pending.files })).trashed;
    }
    const listings = new Map<string, Map<string, GDriveFile[]>>();
    const targetIds: string[] = [];

    for (const rel of inCore ? [] : pending.files) {
      try {
        const relDir = dirname(rel) === '.' ? '' : dirname(rel);
        const parts = relDir.split(/[\\/]/).filter(Boolean);
        let curId: string | undefined = rule.driveFolderId;
        for (const p of parts) {
          if (!curId) break;
          let l = listings.get(curId);
          if (!l) {
            l = indexDriveFilesByName(await this.listFiles(curId));
            listings.set(curId, l);
          }
          curId = l.get(p)?.find((f) => f.isFolder)?.id;
        }
        if (curId) {
          let l = listings.get(curId);
          if (!l) {
            l = indexDriveFilesByName(await this.listFiles(curId));
            listings.set(curId, l);
          }
          const targets = (l.get(basename(rel)) ?? []).filter((f) => !f.isFolder);
          for (const target of targets) {
            targetIds.push(target.id);
          }
          if (targets.length) l.delete(basename(rel));
        }
      } catch {
        // Continue resolving remaining confirmed files
      }
    }

    const BATCH = 10;
    for (let i = 0; i < targetIds.length; i += BATCH) {
      const slice = targetIds.slice(i, i + BATCH);
      const results = await Promise.allSettled(slice.map((id) => this.trashFile(id)));
      for (const r of results) {
        if (r.status === 'fulfilled') trashed++;
      }
    }

    rule.lastStatus = `Confirmed: moved ${trashed} ${trashed === 1 ? 'file' : 'files'} to Drive Trash.`;
    rule.lastSyncAt = Date.now();
    this.save();
    return this.getPublicState();
  }

  public async relinkLiveRule(
    ruleId: string,
    newLocalPath: string,
    onProgress?: (progress: GDriveUploadProgress) => void,
  ): Promise<GDrivePublicState> {
    const rule = this.state.liveRules.find((r) => r.id === ruleId);
    if (!rule) return this.getPublicState();
    if (!(await stat(newLocalPath)).isDirectory()) {
      throw new Error('Selected path is not a folder.');
    }
    this.watchers.get(rule.id)?.close();
    this.watchers.delete(rule.id);
    const timer = this.debounceTimers.get(rule.id);
    if (timer) clearTimeout(timer);
    this.debounceTimers.delete(rule.id);

    rule.localPath = newLocalPath;
    delete rule.pendingDelete;
    rule.lastStatus = 'Re-linked folder. Checking files…';
    this.save();
    void this.attachWatcher(rule);
    return this.runLiveSync(rule.id, onProgress);
  }

  public setLiveRuleProtection(ruleId: string, level: GDriveDeleteProtectionLevel): GDrivePublicState {
    const rule = this.state.liveRules.find((r) => r.id === ruleId);
    if (!rule) return this.getPublicState();
    rule.deleteProtection = level;
    this.save();
    return this.getPublicState();
  }

  public startMount(): GDrivePublicState {
    if (!this.hasRclone(true)) {
      throw new Error('rclone is not installed. Use the built-in WebDAV URL in Reefora Files, or install rclone first.');
    }
    if (this.rcloneProc && this.rcloneProc.exitCode === null) return this.getPublicState();
    const { rcloneRemote, mountPath } = this.state.config;
    mkdirSync(mountPath, { recursive: true });
    this.rcloneProc = spawn(
      'rclone',
      ['mount', rcloneRemote, mountPath, '--vfs-cache-mode', 'full', '--vfs-cache-max-size', '10G', '--dir-cache-time', '5m'],
      { stdio: 'ignore' },
    );
    return this.getPublicState();
  }

  public stopMount(): GDrivePublicState {
    if (process.platform === 'linux') {
      spawnSync('gio', ['mount', '-u', `dav://127.0.0.1:${this.state.config.webdavPort}/webdav/`], { stdio: 'ignore' });
      spawnSync('fusermount3', ['-uz', this.state.config.mountPath], { stdio: 'ignore' });
    }
    if (this.rcloneProc) {
      this.rcloneProc.kill();
      this.rcloneProc = null;
    }
    return this.getPublicState();
  }

  private startLocalHttpServer(): void {
    if (this.server) return;
    const srv = createServer((req, res) => {
      void this.handleHttp(req, res).catch((err) => {
        res.statusCode = 500;
        res.end(err instanceof Error ? err.message : String(err));
      });
    });
    srv.on('error', () => {
      /* ignore if port busy */
    });
    const port = this.state.config.webdavPort;
    srv.listen(port, '127.0.0.1', () => {
      if (this.stopped) return;
      try {
        this.stopMountPaste = startMountPasteServer(port, (input) => this.uploadMountedPaste(input),
          (action) => this.manageMountedDrive(action));
      } catch (error) {
        console.error('Could not open the mounted Drive paste socket:', error);
      }
    });
    this.server = srv;
  }

  private async handleHttp(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = new URL(req.url ?? '/', `http://127.0.0.1:${this.state.config.webdavPort}`);

    if (url.pathname === '/oauth/callback') {
      const err = url.searchParams.get('error');
      const code = url.searchParams.get('code');
      const state = url.searchParams.get('state');
      this.signInLog(`browser came back: ${err ? `error=${err}` : code ? 'code received' : 'no code'}, ${state && this.pendingPkce?.state === state ? 'current sign-in' : this.pendingPkce ? 'from an older sign-in page' : 'no sign-in waiting (the app restarted?)'}`);
      if (err || !code || !state) {
        if (state && this.pendingPkce?.state === state) {
          this.pendingPkce = null;
          this.finishSignIn(new Error(err === 'access_denied' ? 'Google sign-in was cancelled.' : `Google sign-in failed: ${err ?? 'no code'}`));
        }
        res.writeHead(400, { 'Content-Type': 'text/html' });
        res.end(`<h2>Sign-in cancelled</h2><p>${xmlEscape(err ?? 'Missing OAuth parameters')}</p>`);
        return;
      }
      const ours = this.pendingPkce?.state === state; // a stale tab must not end the current sign-in
      let email: string;
      try {
        email = await this.exchangeCode(code, state);
      } catch (e) {
        if (ours) this.finishSignIn(e instanceof Error ? e : new Error(String(e)));
        else this.signInLog(`ignored: ${e instanceof Error ? e.message : String(e)}`);
        throw e;
      }
      this.finishSignIn(this.getPublicState());
      res.writeHead(200, { 'Content-Type': 'text/html' });
      res.end(
        `<html><body style="font-family:sans-serif;background:#0b0f19;color:#f1f5f9;padding:40px"><h2>Google Drive Connected!</h2><p>Signed in as <b>${xmlEscape(email)}</b>. You can close this tab and return to Reefora Drop.</p></body></html>`,
      );
      return;
    }

    if (url.pathname === '/webdav' || url.pathname.startsWith('/webdav/')) {
      await this.handleWebdav(req, res, url.pathname.replace(/^\/webdav\/?/, ''));
      return;
    }

    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ ok: true, webdav: '/webdav/' }));
  }

  private async handleWebdav(req: IncomingMessage, res: ServerResponse, relRaw: string): Promise<void> {
    const method = req.method ?? 'GET';
    if (method === 'OPTIONS') {
      res.writeHead(200, { DAV: '1', Allow: 'OPTIONS, GET, HEAD, PROPFIND, MKCOL' });
      res.end();
      return;
    }

    if (inCore) {
      // the top folder answers without an account too
      const token = await this.getAccessToken().catch((error: unknown) => { if (relRaw) throw error; return 'none'; });
      const answer = await coreAsync<{ status: number; headers: Record<string, string>; body?: string; file?: { id: string; mimeType: string } }>(
        'driveDav', { token, method, path: relRaw, depth: req.headers.depth });
      if (answer.file) await this.sendDriveFile(req, res, answer.file);
      else res.writeHead(answer.status, answer.headers).end(answer.body);
      return;
    }

    const segments = relRaw.split('/').filter(Boolean).map((s) => decodeURIComponent(s));

    if (method === 'MKCOL') {
      if (segments.length === 0) {
        res.writeHead(405);
        res.end();
        return;
      }
      const newName = segments[segments.length - 1]!;
      const parentSegs = segments.slice(0, -1);
      let parentId = 'root';
      for (const seg of parentSegs) {
        const children = await this.listFiles(parentId);
        const found = children.find((c) => c.name === seg && c.isFolder);
        if (!found) {
          res.writeHead(409);
          res.end('Parent folder not found');
          return;
        }
        parentId = found.id;
      }
      await this.findOrCreateFolder(newName, parentId);
      res.writeHead(201);
      res.end();
      return;
    }
    let cur: GDriveFile = { id: 'root', name: 'My Drive', mimeType: FOLDER_MIME, size: 0, isFolder: true };
    for (const seg of segments) {
      const children = await this.listFiles(cur.id);
      const found = children.find((c) => c.name === seg);
      if (!found) {
        res.writeHead(404);
        res.end('Not found');
        return;
      }
      cur = found;
    }

    if (method === 'PROPFIND') {
      const depth = req.headers.depth ?? '1';
      const baseHref =
        segments.length === 0
          ? '/webdav/'
          : `/webdav/${segments.map((s) => encodeURIComponent(s)).join('/')}${cur.isFolder ? '/' : ''}`;

      const entryXml = (href: string, f: GDriveFile) =>
        `<D:response><D:href>${xmlEscape(href)}</D:href><D:propstat><D:prop><D:displayname>${xmlEscape(f.name)}</D:displayname>${
          f.isFolder
            ? '<D:resourcetype><D:collection/></D:resourcetype>'
            : `<D:resourcetype/><D:getcontentlength>${f.size}</D:getcontentlength><D:getcontenttype>${xmlEscape(f.mimeType)}</D:getcontenttype>`
        }</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>`;

      let body = entryXml(baseHref, cur);
      if (cur.isFolder && depth !== '0') {
        const children = await this.listFiles(cur.id);
        for (const ch of children) {
          body += entryXml(`${baseHref}${encodeURIComponent(ch.name)}${ch.isFolder ? '/' : ''}`, ch);
        }
      }
      res.writeHead(207, { 'Content-Type': 'application/xml; charset=utf-8' });
      res.end(`<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">${body}</D:multistatus>`);
      return;
    }

    if (method === 'HEAD' || method === 'GET') {
      if (cur.isFolder) {
        res.writeHead(200);
        res.end('MeshDrop Google Drive WebDAV');
        return;
      }
      if (method === 'HEAD') {
        res.writeHead(200, {
          'Content-Type': cur.mimeType || 'application/octet-stream',
          'Content-Length': String(cur.size),
          'Accept-Ranges': 'bytes',
        });
        res.end();
        return;
      }
      await this.sendDriveFile(req, res, cur);
      return;
    }

    res.writeHead(405);
    res.end('Method Not Allowed');
  }

  private async sendDriveFile(req: IncomingMessage, res: ServerResponse, file: { id: string; mimeType: string }): Promise<void> {
    const headers: Record<string, string> = { Authorization: `Bearer ${await this.getAccessToken()}` };
    if (typeof req.headers.range === 'string') headers.Range = req.headers.range;
    const upstream = await fetch(`${DRIVE_API}/files/${encodeURIComponent(file.id)}?alt=media`, { headers });
    const outHeaders: Record<string, string> = { 'Content-Type': file.mimeType || 'application/octet-stream', 'Accept-Ranges': 'bytes' };
    const length = upstream.headers.get('content-length');
    const range = upstream.headers.get('content-range');
    if (length) outHeaders['Content-Length'] = length;
    if (range) outHeaders['Content-Range'] = range;
    res.writeHead(upstream.status, outHeaders);
    if (!upstream.body) {
      res.end();
      return;
    }
    // as fast as the reader takes it; when either side breaks off, so does the other
    await pipeline(Readable.fromWeb(upstream.body as Parameters<typeof Readable.fromWeb>[0]), res).catch(() => res.destroy());
  }
}
