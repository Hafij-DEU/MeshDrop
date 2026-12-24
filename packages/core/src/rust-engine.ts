// The engine in Rust (Phase 6 of CORE_RUST_PLAN.md) behind the same API as Engine in engine.ts:
// same methods, results, errors and events. Calls go to the meshdrop-core addon (Node-API) as JSON;
// slow ones run on the core's runtime and resolve later, quick ones answer at once.
//
// Sessions 1–2 cover the LAN engine (start/stop, peers, pairing, send/outbox/resume, devices, backups,
// folder sync) and the mesh (hub, invites, joins, relay and held routes, relay hubs, recovery).
// Session 3 adds guests, rooms, watch parties, links, LocalSend, reach and Bluetooth: requests from the
// core that only the app can answer (stream handlers, the Bluetooth radio, test seams) come back here
// through answerCore. Add-on transports are JavaScript modules: they run here, their files land in Rust.
import { EventEmitter } from 'node:events';
import { existsSync, mkdirSync, rmSync } from 'node:fs';
import { connect, type Socket } from 'node:net';
import { dirname, join } from 'node:path';
import { PassThrough, Writable, type Duplex, type Readable } from 'node:stream';
import QRCode from 'qrcode';
import {
  UnknownDeviceError,
  UnknownOutboxEntryError,
  type EngineDevice,
  type EngineEvent,
  type EngineOptions,
  type EnginePeer,
  type GuestState,
  type HubStatus,
  type LinkView,
  type RelayView,
  type OutboxItem,
  type SyncPartnerStatus,
} from './engine.ts';
import type { MeshServerOptions } from './api/handler.ts';
import type { AddonEvent, AddonTransport } from './addons.ts';
import type { BtPlatform, LinkMode, LinkPolicy } from './bt/links.ts';
import type { LsPeerInfo } from './localsend/discovery.ts';
import type { ReachConfig, ReachManager, ReachStatus } from './reach/manager.ts';
import type { DirectoryEntry, LanAddr } from './hub/server.ts';
import { loadOrCreateIdentity, type Identity } from './identity.ts';
import type { Invite } from './mesh/invite.ts';
import type { Member, SignedMembership } from './mesh/membership.ts';
import type { Relay } from './mesh/relays.ts';
import type { RoomPost } from './guest/room.ts';
import { WatchError } from './watch/rooms.ts';
import type { SyncConfig, SyncFolderConfig } from './sync/store.ts';
import type { SendItem, SendResult } from './transfer/send.ts';
import type { TrustedDevice } from './trust.ts';

interface Addon {
  call(req: string): string;
  callAsync(req: string, cb: (answer: string) => void): void;
  onEvent(cb: (ev: string) => void): void;
}

/** What engineCreate answers. */
interface Created {
  handle: number;
  home: string;
  inboxDir: string;
  alias: string;
  deviceType: string;
  backupDir: string;
  port: number;
}

interface Answer {
  ok: boolean;
  value?: unknown;
  error?: string;
  name?: string;
  data?: { query?: string; reason?: string; matches?: string[] };
}

/**
 * Where the addon is: MESHDROP_CORE_ADDON; in the installed app `resources/core/` (the app's
 * resourcesPath, or next to the `meshdrop` command's cli.cjs); else the desktop app's build output.
 */
export function coreAddonPath(): string {
  if (process.env.MESHDROP_CORE_ADDON) return process.env.MESHDROP_CORE_ADDON;
  const packaged: string[] = [];
  const res = (process as { resourcesPath?: string }).resourcesPath;
  if (res) packaged.push(join(res, 'core', 'meshdrop_core.node'));
  if (process.argv[1]?.endsWith('cli.cjs')) packaged.push(join(dirname(process.argv[1]), 'core', 'meshdrop_core.node'));
  const dev = import.meta.dirname ? join(import.meta.dirname, '../../../apps/desktop/build/core/meshdrop_core.node') : null;
  return packaged.find((p) => existsSync(p)) ?? dev ?? packaged[0] ?? 'meshdrop_core.node';
}

/** Whether the Rust core loads here (the addon is built for this platform and present). */
export function rustCoreAvailable(): boolean {
  try {
    core();
    return true;
  } catch {
    return false;
  }
}

/** One quick call of the core (its value, or its error thrown). */
export function coreCall<T>(op: string, args: Record<string, unknown>): T {
  return unwrap<T>(rawCall(op, args));
}

/** A call that takes time; without `handle` it belongs to no engine (Google Drive). */
export function coreAsync<T>(method: string, args: Record<string, unknown> = {}, handle?: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const call = nextCall++;
    const done = (a: Answer): void => {
      try {
        resolve(unwrap<T>(a));
      } catch (e) {
        reject(e);
      }
    };
    pending.set(call, done);
    core().callAsync(JSON.stringify({ call, handle, method, args }), (text) => {
      // empty: the answer came on the event stream; else it is the answer itself
      if (text && pending.delete(call)) done(JSON.parse(text) as Answer);
    });
  });
}

let addon: Addon | null = null;
const live = new Map<number, RustEngine>();
/** Calls in flight: their answers come on the event stream, after the events they caused. */
const pending = new Map<number, (a: Answer) => void>();
let nextCall = 1;
/** Progress callbacks of sends the core reports on (`source: 'progress'` events, not passed on). */
const progress = new Map<number, (sent: number, total: number) => void>();
/** KVM lanes running in the core, by id: their screen-info and dead callbacks. */
const lanes = new Map<number, { info?: (i: Record<string, unknown>) => void; dead(pending: unknown[]): void }>();
/** Shared keyboard and mouse running in the core (packages/core-rs/src/kvm.rs), by number: who hears its news. */
const sharing = new Map<number, (news: Record<string, unknown>) => void>();
let nextProgress = 1;

/** Hears what shared keyboard and mouse `id` says, until the returned function is called. */
export function onCoreKvm(id: number, hear: (news: Record<string, unknown>) => void): () => void {
  sharing.set(id, hear);
  return () => void sharing.delete(id);
}

function core(): Addon {
  if (addon) return addon;
  const path = coreAddonPath();
  if (!existsSync(path)) throw new Error(`Reefora Drop core not found at ${path}`);
  const m = { exports: {} as Addon };
  process.dlopen(m, path);
  addon = m.exports;
  addon.onEvent((text) => {
    const m = JSON.parse(text) as { handle: number; event: EngineEvent } | { call: number; answer: Answer } | { handle: number; request: CoreRequest };
    if ('call' in m) {
      const done = pending.get(m.call);
      pending.delete(m.call);
      done?.(m.answer);
    } else if ('request' in m) {
      const e = live.get(m.handle);
      if (e) void e.answerCore(m.request);
      else rawCall('engineReply', { id: m.request.id, error: 'engine gone' });
    } else if ('kvm' in m) {
      const news = m as unknown as Record<string, unknown>;
      sharing.get(news.kvm as number)?.(news);
    } else if ('lane' in m) {
      const l = m as unknown as { lane: number; info?: Record<string, unknown>; dead?: boolean; pending?: unknown[] };
      const h = lanes.get(l.lane);
      if (l.info) h?.info?.(l.info);
      else if (l.dead) {
        lanes.delete(l.lane);
        h?.dead(l.pending ?? []);
      }
    } else if ((m.event as { source: string }).source === 'progress') {
      const p = m.event as unknown as { id: number; sent: number; total: number };
      progress.get(p.id)?.(p.sent, p.total);
    } else live.get(m.handle)?.emit('event', m.event);
  });
  return addon;
}

function unwrap<T>(a: Answer): T {
  if (a.ok) return a.value as T;
  if (a.name === 'UnknownDeviceError') {
    throw new UnknownDeviceError(a.data?.query ?? '', (a.data?.reason ?? 'unknown') as 'invalid' | 'unknown' | 'ambiguous', a.data?.matches ?? []);
  }
  if (a.name === 'WatchError') {
    const d = a.data as { status?: number; code?: string } | undefined;
    throw new WatchError(d?.status ?? 500, d?.code ?? a.error ?? 'internal');
  }
  if (a.name === 'UnknownOutboxEntryError') {
    const matches = (a.error ?? '').match(/\(([^)]*)\)$/)?.[1]?.split(', ') ?? [];
    throw new UnknownOutboxEntryError(a.data?.query ?? '', (a.data?.reason ?? 'unknown') as 'unknown' | 'ambiguous', matches);
  }
  const e = new Error(a.error);
  if (a.name === 'FsError') Object.assign(e, { name: a.name, data: a.data }); // {status, code}
  throw e;
}

/** A request from the core to the app (see core-rs/src/jsbridge.rs). */
interface CoreRequest {
  id: number;
  op: string;
  bridgePort: number;
  [k: string]: unknown;
}

/** A loopback pipe to the core: connects, sends the token line, and is the byte stream after it. */
function pipe(port: number, token: string): Socket {
  const sock = connect({ host: '127.0.0.1', port, allowHalfOpen: true });
  sock.setNoDelay(true);
  sock.write(`${token}\n`);
  return sock;
}

/**
 * A live stream's request body, as the core sends it on the pipe: frames of a u32 length and the
 * bytes, an empty frame at the end. The pipe itself stays open until the answer is done.
 */
function unframe(sock: Socket, req: PassThrough): void {
  let buf: Buffer = Buffer.alloc(0);
  let ended = false;
  sock.on('data', (c: Buffer) => {
    if (ended) return;
    buf = buf.length ? Buffer.concat([buf, c]) : c;
    while (buf.length >= 4) {
      const n = buf.readUInt32BE(0);
      if (n === 0) {
        ended = true;
        req.end();
        return;
      }
      if (buf.length < 4 + n) break;
      req.write(buf.subarray(4, 4 + n));
      buf = buf.subarray(4 + n);
    }
  });
  // the core closed the pipe before the body's end: the caller went away
  sock.on('close', () => ended || req.destroy());
}

/** Joins a radio connection to its pipe into the core; either end closing closes both. */
function splice(conn: Duplex, sock: Socket): void {
  conn.pipe(sock);
  sock.pipe(conn);
  const end = () => {
    conn.destroy();
    sock.destroy();
  };
  conn.on('error', end);
  sock.on('error', end);
  conn.on('close', end);
  sock.on('close', end);
}

type StreamHandler = NonNullable<MeshServerOptions['stream']>;
type StreamArgs = Parameters<StreamHandler>[0];

/**
 * The response side of a live stream the core hands to the app: a head line {status, headers}, then
 * the body, over the pipe. Shaped like the ServerResponse methods stream handlers use.
 */
class PipeResponse extends Writable {
  statusCode = 200;
  headersSent = false;
  readonly #sock: Socket;
  readonly #headers: Record<string, string> = {};
  constructor(sock: Socket) {
    super();
    this.#sock = sock;
    sock.on('close', () => this.destroy());
    sock.on('error', () => this.destroy());
    // the core ends its side only when the caller hung up (or after this answer ended)
    sock.on('end', () => this.destroy());
  }
  setHeader(name: string, value: string | number): this {
    this.#headers[name.toLowerCase()] = String(value);
    return this;
  }
  writeHead(status: number, headers: Record<string, string | number> = {}): this {
    this.statusCode = status;
    for (const [k, v] of Object.entries(headers)) this.setHeader(k, v);
    return this;
  }
  flushHeaders(): void {
    if (this.headersSent) return;
    this.headersSent = true;
    this.#sock.write(`${JSON.stringify({ status: this.statusCode, headers: this.#headers })}\n`);
  }
  override _write(chunk: Buffer, _enc: BufferEncoding, cb: (e?: Error | null) => void): void {
    this.flushHeaders();
    this.#sock.write(chunk, (e) => cb(e ?? null));
  }
  override _final(cb: (e?: Error | null) => void): void {
    this.flushHeaders();
    this.#sock.end(() => cb());
  }
  override _destroy(e: Error | null, cb: (e: Error | null) => void): void {
    this.#sock.destroy();
    cb(e);
  }
}

function rawCall(op: string, args: Record<string, unknown>): Answer {
  return JSON.parse(core().call(JSON.stringify({ op, ...args }))) as Answer;
}

export class RustEngine extends EventEmitter {
  readonly identity: Identity;
  readonly home: string;
  readonly inboxDir: string;
  readonly alias: string;
  readonly deviceType: 'desktop' | 'mobile' | 'headless';
  /** The manually paired devices (trust.json), read through the core. */
  readonly trust: {
    list(): TrustedDevice[];
    get(deviceId: string): TrustedDevice | undefined;
    isTrusted(deviceId: string): boolean;
    add(d: TrustedDevice): void;
    remove(deviceId: string): void;
  };
  readonly #handle: number;
  readonly #backupDir: string;
  #port: number;
  #lanAddrs: (() => LanAddr[]) | null = null;
  #appHandler: ((peer: string, msg: unknown) => Promise<{ status: number; body: unknown }>) | null = null;
  #fsShare: ((peer: string) => { on: boolean; roots: 'home' | { name: string; dir: string }[] }) | null = null;
  #streamHandler: StreamHandler | null = null;
  /** The options create() got (the radio, add-ons and seams live here). */
  private opts: EngineOptions = {};
  #addons: AddonTransport[] = [];
  #quietTimer: NodeJS.Timeout | null = null;
  /** Holds the process open while a serving engine runs (see start). */
  #keepAlive: NodeJS.Timeout | null = null;

  private constructor(identity: Identity, v: Created) {
    super();
    this.identity = identity;
    this.#handle = v.handle;
    this.home = v.home;
    this.inboxDir = v.inboxDir;
    this.alias = v.alias;
    this.deviceType = v.deviceType as RustEngine['deviceType'];
    this.#backupDir = v.backupDir;
    this.#port = v.port;
    this.trust = {
      list: () => this.#sync<TrustedDevice[]>('trustList'),
      get: (deviceId) => this.#sync<TrustedDevice | null>('trustGet', { deviceId }) ?? undefined,
      isTrusted: (deviceId) => this.#sync<TrustedDevice | null>('trustGet', { deviceId }) !== null,
      add: (device) => this.#sync<null>('trustAdd', { device }),
      remove: (deviceId) => this.#sync<null>('trustRemove', { deviceId }),
    };
    live.set(v.handle, this);
  }

  /** Loads (or creates) the identity under opts.home. Opens no sockets: call start(). */
  static async create(opts: EngineOptions = {}): Promise<RustEngine> {
    const o: Record<string, unknown> = { ...opts };
    // a function (re-read on each use): the core gets its list on start and before it hands out an address
    delete o.lanAddrs;
    // objects only the app can run: the core asks for them through answerCore
    delete o.addons;
    if (opts.bt) {
      const { platform: _platform, ...bt } = opts.bt;
      o.bt = bt;
    }
    if (opts.reach) {
      const { runner, spawner: _spawner, ...reach } = opts.reach;
      o.reach = { ...reach, ...(runner ? { jsRunner: true } : {}) };
    }
    const r = rawCall('engineCreate', { opts: o });
    if (!r.ok) throw new Error(r.error);
    const v = r.value as Created;
    const e = new RustEngine(await loadOrCreateIdentity(v.home), v);
    e.#lanAddrs = opts.lanAddrs ?? null;
    e.opts = opts;
    return e;
  }

  #pushLan(): void {
    if (this.#lanAddrs) this.#sync('setLanAddrs', { addrs: this.#lanAddrs() });
  }

  /** Answers a request from the core (an app message, a live stream). Internal. */
  async answerCore(q: CoreRequest): Promise<void> {
    const reply = (v: { value?: unknown; error?: string }) => rawCall('engineReply', { id: q.id, ...v });
    try {
      if (q.op === 'flush') return void reply({ value: null });
      if (q.op === 'reachRun') {
        const run = this.opts.reach?.runner;
        if (!run) throw new Error('no runner');
        return void reply({ value: await run(q.cmd as string, q.args as string[], q.timeoutMs !== undefined ? { timeoutMs: q.timeoutMs as number } : {}) });
      }
      if (q.op.startsWith('bt')) return void reply({ value: await this.#radio(q) });
      if (q.op === 'app') {
        if (!this.#appHandler) return void reply({ value: { status: 404, body: { error: 'not-found' } } });
        return void reply({ value: await this.#appHandler(q.peer as string, q.msg) });
      }
      if (q.op === 'fsRoots') return void reply({ value: this.#fsShare?.(q.peer as string) ?? { on: false, roots: null } });
      if (q.op === 'stream') {
        const h = this.#streamHandler;
        if (!h) return void reply({ value: false });
        const sock = pipe(q.bridgePort, q.token as string);
        const req = new PassThrough() as PassThrough & { headers: Record<string, string>; method: string; url: string; socket: Socket; complete: boolean };
        req.headers = q.headers as Record<string, string>;
        // like IncomingMessage: true once the whole body came (an Opus upload's tail then still decodes)
        req.complete = false;
        req.once('end', () => (req.complete = true));
        req.method = q.method as string;
        req.url = `/mesh/v1/stream/${q.path as string}${q.query ? `?${q.query as string}` : ''}`;
        // the mesh connection's other end, not the pipe's: a Bluetooth stream's backlog is found by the port, and
        // PC sound in UDP packets (UDP, ADPCM, Ultra) goes to the address
        Object.defineProperty(sock, 'remotePort', { value: (q.remotePort as number | null) ?? undefined });
        Object.defineProperty(sock, 'remoteAddress', { value: (q.remoteAddress as string | null) ?? undefined });
        req.socket = sock;
        unframe(sock, req);
        const res = new PipeResponse(sock);
        const s = { peer: q.peer as string, method: q.method as string, path: q.path as string, query: new URLSearchParams(q.query as string), req, res } as unknown as StreamArgs;
        let handled = false;
        try {
          handled = h(s);
        } finally {
          if (!handled) sock.destroy();
          reply({ value: handled });
        }
        return;
      }
      reply({ error: `unknown request ${q.op}` });
    } catch (e) {
      reply({ error: e instanceof Error ? e.message : String(e) });
    }
  }

  #async<T>(method: string, args: Record<string, unknown> = {}): Promise<T> {
    return coreAsync<T>(method, args, this.#handle);
  }

  #sync<T>(method: string, args: Record<string, unknown> = {}): T {
    return unwrap<T>(unwrap<Answer>(rawCall('engineSync', { handle: this.#handle, method, args })));
  }

  /** Mesh port: the bound port once started, else the configured one. */
  get port(): number {
    return this.#port;
  }

  get backupDir(): string {
    return this.#backupDir;
  }

  async start(): Promise<void> {
    this.#pushLan();
    this.#port = await this.#async<number>('start');
    this.#pushLan();
    if (this.opts.serve !== false) {
      // The core's sockets live outside Node's event loop: a serving engine keeps the process
      // alive the way the TypeScript engine's listening server does, until stop().
      this.#keepAlive ??= setInterval(() => {}, 1 << 30);
      await this.#startAddons();
    }
  }

  async stop(): Promise<void> {
    await this.#async('stop');
    await this.#stopAddons();
    if (this.#keepAlive) clearInterval(this.#keepAlive);
    this.#keepAlive = null;
  }

  /** Stops the engine and frees it in the core; the object cannot be used after this. */
  async dispose(): Promise<void> {
    await this.#async('dispose');
    live.delete(this.#handle);
  }

  peers(): EnginePeer[] {
    return this.#sync('peers');
  }

  resolveDeviceId(query: string): string {
    return this.#sync('resolveDeviceId', { query });
  }

  send(deviceIds: string[] | 'all', items: SendItem[], opts: { tag?: string; backup?: boolean; clipboardFiles?: boolean; burn?: boolean; print?: boolean } = {}): Promise<SendResult[]> {
    return this.#async('send', { ids: deviceIds, items, ...opts });
  }

  sendClipboard(deviceIds: string[] | 'all', text: string, opts: { tag?: string } = {}): Promise<SendResult[]> {
    return this.send(deviceIds, [{ kind: 'text', text, clipboard: true }], opts);
  }

  async sendClipboardFiles(deviceIds: string[] | 'all', paths: string[], opts: { tag?: string } = {}): Promise<SendResult[]> {
    if (paths.length === 0) throw new Error('nothing copied');
    return this.send(deviceIds, paths.map((p) => ({ kind: 'file' as const, srcPath: p })), { ...opts, clipboardFiles: true });
  }

  resumePending(): Promise<SendResult[]> {
    return this.#async('resumePending');
  }

  async listOutbox(): Promise<OutboxItem[]> {
    return this.#async('listOutbox');
  }

  removeOutbox(sessionId: string): Promise<{ removed: OutboxItem; cancelled: boolean }> {
    return this.#async('removeOutbox', { sessionId });
  }

  pairProbe(host: string, port: number): Promise<{ deviceId: string; alias: string; code: string }> {
    return this.#async('pairProbe', { host, port });
  }

  pairingCode(deviceId: string): string {
    return this.#sync('pairingCode', { deviceId });
  }

  pairManual(host: string, port: number, alias: string, expectDeviceId?: string): Promise<TrustedDevice> {
    return this.#async('pairManual', { host, port, alias, ...(expectDeviceId ? { expect: expectDeviceId } : {}) });
  }

  createPairLink(): { uri: string; expiresAt: number } {
    this.#pushLan();
    return this.#sync('createPairLink');
  }

  endPairLink(): void {
    this.#sync('endPairLink');
  }

  pairByLink(uri: string): Promise<TrustedDevice> {
    return this.#async('pairByLink', { uri });
  }

  devices(): EngineDevice[] {
    const out = this.#sync<EngineDevice[]>('devices');
    const ids = new Set(out.map((d) => d.deviceId));
    for (const t of this.#addons) {
      for (const p of t.peers()) {
        const id = `${t.id}:${p.id}`;
        if (!ids.has(id)) out.push({ deviceId: id, alias: p.alias, role: 'addon', transport: t.label, trusted: false, reach: 'lan', deviceType: p.deviceType ?? 'mobile', lastSeen: p.lastSeen } as EngineDevice);
      }
    }
    return out;
  }

  addNearby(host: string, port?: number): Promise<void> {
    return this.#async('addNearby', { host, ...(port !== undefined ? { port } : {}) });
  }

  unpair(query: string): Promise<void> {
    return this.#async('unpair', { query });
  }

  forgetPeer(deviceId: string): void {
    this.#sync('forgetPeer', { deviceId });
  }

  scanSubnet(opts: { subnets?: string[]; ports?: number[]; timeoutMs?: number; concurrency?: number } = {}): Promise<number> {
    return this.#async('scanSubnet', opts);
  }

  get receiving(): boolean {
    return this.#sync('receiving');
  }

  setReceiving(on: boolean): void {
    this.#sync('setReceiving', { on });
  }

  syncConfig(): SyncConfig {
    return this.#sync('syncConfig');
  }

  syncPut(c: { name?: string; folder: string; partners: string[] }, previousName?: string): SyncFolderConfig {
    return this.#sync('syncPut', { ...c, ...(previousName !== undefined ? { previous: previousName } : {}) });
  }

  syncRemove(name: string): void {
    this.#sync('syncRemove', { name });
  }

  syncStatus(): { folders: { name: string; folder: string; partners: SyncPartnerStatus[] }[] } {
    return this.#sync('syncStatus');
  }

  syncNow(name?: string): Promise<void> {
    return this.#async('syncNow', name !== undefined ? { name } : {});
  }

  // ---- the mesh ----------------------------------------------------------------------------------

  /** Makes this device the hub of a new mesh. Call before start(). */
  hubInit(urls: string[]): Promise<SignedMembership> {
    return this.#async('hubInit', { urls });
  }

  setHubUrls(urls: string[]): Promise<SignedMembership> {
    return this.#async('setHubUrls', { urls });
  }

  /** The hub's loopback ingress port (for tunnels), 0 if this is not a running hub. */
  get hubIngressPort(): number {
    return this.#sync('hubIngressPort');
  }

  hubDirectory(): DirectoryEntry[] {
    return this.#sync('hubDirectory');
  }

  createInvite(opts: { group?: boolean } = {}): { invite: Invite; uri: string } {
    this.#pushLan();
    return this.#sync('createInvite', { group: opts.group === true });
  }

  join(uri: string, alias?: string): Promise<'member' | 'provisional'> {
    return this.#async('join', { uri, ...(alias !== undefined ? { alias } : {}) });
  }

  members(): Member[] {
    return this.#sync('members');
  }

  revoke(prefix: string): Promise<SignedMembership> {
    return this.#async('revoke', { prefix });
  }

  relays(): RelayView[] {
    return this.#sync('relays');
  }

  relaysSet(relays: Relay[]): Promise<RelayView[]> {
    return this.#async('relaysSet', { relays });
  }

  resolveRelays(raw: unknown[]): Relay[] {
    return this.#sync('resolveRelays', { raw });
  }

  hubStatus(): HubStatus {
    return this.#sync('hubStatus');
  }

  exportRecovery(passphrase: string): string {
    return this.#sync('exportRecovery', { passphrase });
  }

  importRecovery(text: string, passphrase: string): Promise<SignedMembership> {
    return this.#async('importRecovery', { text, passphrase });
  }

  // ---- app messages and live streams (M10, M10b) ----------------------------------------------------

  setAppHandler(h: ((peer: string, msg: unknown) => Promise<{ status: number; body: unknown }>) | null): void {
    this.#appHandler = h;
    this.#sync('setAppHandler', { on: h !== null });
  }

  /**
   * Keeps this engine's transfers in the app's book (core-rs/src/book.rs): progress events stay in the
   * core, and `{source: 'rows'}` events say when to read the rows again.
   */
  bindBook(book: number): void {
    this.#sync('bindBook', { book });
  }

  /** Looks up the device names of the book's new rows. */
  nameBookRows(): void {
    this.#sync('nameBookRows');
  }

  /** The unfinished sends as the app shows them; the book's rows follow them. */
  bookOutbox(): Record<string, unknown>[] {
    return this.#sync('bookOutbox');
  }

  setStreamHandler(h: StreamHandler | null): void {
    this.#streamHandler = h;
    this.#sync('setStreamHandler', { on: h !== null });
  }

  appSend(deviceId: string, msg: Record<string, unknown>, timeoutMs = 10_000): Promise<{ status: number; body: unknown }> {
    return this.#async('appSend', { deviceId, msg, timeoutMs });
  }

  /** Pushes a live body to a paired device's stream handler (LAN only); resolves with the answer's status. */
  async streamPost(deviceId: string, path: string, contentType: string, body: Readable, signal?: AbortSignal): Promise<number> {
    const p = unwrap<{ token: string; port: number }>(rawCall('enginePipe', {}));
    const sock = pipe(p.port, p.token);
    sock.on('error', () => {});
    body.pipe(sock);
    const abort = () => sock.destroy();
    signal?.addEventListener('abort', abort, { once: true });
    try {
      return await this.#async<number>('streamPost', { deviceId, path, contentType, token: p.token });
    } finally {
      signal?.removeEventListener('abort', abort);
      body.unpipe(sock);
      sock.destroy();
    }
  }

  /** KVM: the device's LAN address for the UDP input lane, or null. */
  lanHost(deviceId: string): Promise<string | null> {
    return this.#async('lanHost', { deviceId });
  }

  // ---- LAN guests (M5a), rooms (M11), watch parties (M12), internet links (M5b) ------------------------

  /** `ttlMs` overrides `minutes` (tests and embedders; at least 100 ms). */
  async guestStart(opts: { minutes?: number; ttlMs?: number } = {}): Promise<{ url: string; qrSvg: string; expiresAt: number }> {
    this.#pushLan();
    const r = await this.#async<{ url: string; expiresAt: number }>('guestStart', opts);
    return { url: r.url, qrSvg: await QRCode.toString(r.url, { type: 'svg', margin: 1 }), expiresAt: r.expiresAt };
  }

  guestEnd(): Promise<void> {
    return this.#async('guestEnd');
  }

  guestShare(paths: string[]): Promise<{ id: string; name: string; size: number }[]> {
    return this.#async('guestShare', { paths });
  }

  guestUnshare(id: string): void {
    this.#sync('guestUnshare', { id });
  }

  guestAccept(id: string): Promise<void> {
    const t = this.#addons.find((a) => a.has(id));
    return t ? t.accept(id) : this.#async('guestAccept', { id });
  }

  guestReject(id: string): Promise<void> {
    const t = this.#addons.find((a) => a.has(id));
    return t ? t.reject(id) : this.#async('guestReject', { id });
  }

  guestState(): GuestState {
    const s = this.#sync<GuestState>('guestState');
    s.offers.push(...this.#addons.flatMap((t) => t.pending().map((o) => ({ ...o, via: 'addon' as const, transport: t.label }))));
    return s;
  }

  async roomStart(opts: { minutes?: number; title?: string } = {}): Promise<{ url: string; qrSvg: string; expiresAt: number }> {
    this.#pushLan();
    const r = await this.#async<{ url: string; expiresAt: number }>('roomStart', opts);
    return { url: r.url, qrSvg: await QRCode.toString(r.url, { type: 'svg', margin: 1 }), expiresAt: r.expiresAt };
  }

  roomEnd(): Promise<void> {
    return this.#async('roomEnd');
  }

  roomState(): { active: boolean; url?: string; title?: string; expiresAt?: number; posts: RoomPost[] } {
    return this.#sync('roomState');
  }

  roomPost(path: string): Promise<void> {
    return this.#async('roomPost', { path });
  }

  roomSave(id: string): Promise<string> {
    return this.#async('roomSave', { id });
  }

  watchCreate(name: string): { code: string; hostToken: string; links: string[] } {
    this.#pushLan();
    return this.#sync('watchCreate', { name });
  }

  watchList(): { code: string; name: string; people: number; playing?: string; links: string[] }[] {
    return this.#sync('watchList');
  }

  /** Where people open a room: the LAN address first, then the hub's internet address. */
  /**
   * Device files for other apps: starts the core's WebDAV bridge (once) on 127.0.0.1. Its device calls
   * go straight to the core's mesh link, not through JS. `dir` keeps the token and fsdav-url.
   */
  fsdavStart(o: { dir: string; port: number; window: number; read: number; write: number }): Promise<{ port: number; token: string; url: string }> {
    return this.#async('fsdavStart', o);
  }

  /**
   * Device files: the core answers paired devices' `{kind:'fs'}` messages itself and asks `h` only what is
   * shared ('home': the home folder and the mounted drives). Null: they go to the app handler again.
   */
  setFsShare(h: ((peer: string) => { on: boolean; roots: 'home' | { name: string; dir: string }[] }) | null): void {
    this.#fsShare = h;
    this.#sync('setFsShare', { on: h !== null });
  }

  /** Copies a paired device's file to `dest`; an FsError {status, code} when it says no. */
  async fsDownload(deviceId: string, path: string, dest: string): Promise<void> {
    await this.#async('fsDownload', { deviceId, path, dest });
  }

  /** Copies a local file into a folder of a paired device under a free name; the path it got there. */
  fsUpload(deviceId: string, srcPath: string, dir: string): Promise<string> {
    return this.#async('fsUpload', { deviceId, items: [{ kind: 'file', srcPath }], dir });
  }

  /** Stops the WebDAV bridge. */
  async fsdavStop(): Promise<void> {
    await this.#async('fsdavStop');
  }

  /**
   * Opens a shared keyboard and mouse (KVM) lane to a phone in the core: encrypted UDP with resends,
   * pings and a dead timer (packages/core-rs/src/kvm_lane.rs). Same shape as kvm/lane.ts LaneDrive.
   */
  async openLane(o: { host: string; port: number; key: Buffer; onInfo?: (i: { w: number; h: number; [k: string]: unknown }) => void; onDead?: () => void }): Promise<CoreLane> {
    const id = await this.#async<number>('laneOpen', { host: o.host, port: o.port, key: o.key.toString('base64') });
    const lane = new CoreLane(id, (method, args) => this.#sync(method, args));
    lanes.set(id, {
      info: (i) => {
        lane.alive = true;
        o.onInfo?.(i as { w: number; h: number });
      },
      dead: (left) => {
        lane.markDead(left);
        o.onDead?.();
      },
    });
    return lane;
  }

  watchLinks(code: string): string[] {
    return this.watchList().find((w) => w.code === code)?.links ?? [];
  }

  watchEnd(code: string): Promise<void> {
    return this.#async('watchEnd', { code });
  }

  watchPlayLocal(code: string, path: string): Promise<void> {
    return this.#async('watchPlayLocal', { code, path });
  }

  async linkCreate(c: { files: string[]; text?: string; days?: number; hours?: number; password?: string; maxDownloads?: number; allowUploads?: boolean; autoAccept?: boolean }): Promise<{ id: string; url: string; qrSvg: string; expiresAt: number }> {
    const r = await this.#async<{ id: string; url: string; expiresAt: number }>('linkCreate', c);
    return { ...r, qrSvg: await QRCode.toString(r.url, { type: 'svg', margin: 1 }) };
  }

  linkList(): Promise<LinkView[]> {
    return this.#async('linkList');
  }

  linkRevoke(id: string): Promise<void> {
    return this.#async('linkRevoke', { id });
  }

  // ---- LocalSend v2 interop (M6) ------------------------------------------------------------------

  /** The LocalSend HTTPS port (0: off, or its port was taken). */
  get lsPort(): number {
    return this.#sync('lsPort');
  }

  lsSelf(): { alias: string; fingerprint: string; port: number } & Record<string, unknown> {
    return this.#sync('lsSelf');
  }

  /** LocalSend apps seen on the LAN. */
  localsendPeers(): LsPeerInfo[] {
    return this.#sync('localsendPeers');
  }

  /** Sends files and/or a message to a LocalSend app on the LAN (it asks its user first). */
  async localsendSend(fingerprint: string, items: { paths: string[]; text?: string }, onProgress?: (sent: number, total: number) => void): Promise<void> {
    const id = onProgress ? nextProgress++ : undefined;
    if (id !== undefined) progress.set(id, onProgress!);
    try {
      await this.#async('localsendSend', { fingerprint, paths: items.paths, ...(items.text !== undefined ? { text: items.text } : {}), ...(id !== undefined ? { progress: id } : {}) });
    } finally {
      if (id !== undefined) progress.delete(id);
    }
  }

  // ---- add-on transports ---------------------------------------------------------------------------

  /** Starts each add-on transport; one that fails to start is left out of this run. */
  async #startAddons(): Promise<void> {
    for (const t of this.opts.addons ?? []) {
      if (!/^[a-z0-9-]{1,32}$/.test(t.id) || this.#addons.some((o) => o.id === t.id)) continue;
      const partialDir = join(this.home, 'addon-partial', t.id);
      try {
        rmSync(partialDir, { recursive: true, force: true });
        mkdirSync(partialDir, { recursive: true });
        await t.start({
          alias: this.alias, deviceType: this.deviceType, partialDir,
          land: async (part, name) => this.#sync<string>('addonLand', { part, name }),
          accepting: () => this.receiving,
          emit: (e) => this.#onAddon(t, e),
          log: () => {},
        });
        this.#addons.push(t);
      } catch {
        /* this add-on is off for this run */
      }
    }
  }

  async #stopAddons(): Promise<void> {
    const live = this.#addons;
    this.#addons = [];
    await Promise.all(live.map((t) => t.stop().catch(() => {})));
  }

  #onAddon(t: AddonTransport, e: AddonEvent): void {
    const ev = (x: Record<string, unknown>) => this.emit('event', x as unknown as EngineEvent);
    if (e.type === 'peers') ev({ source: 'addon', type: 'peers', transport: t.id });
    else if (e.type === 'offer') {
      ev({ source: 'guest', type: 'offer', id: e.id, files: e.files, via: 'addon', transport: t.label, alias: e.alias, ...(e.text !== undefined ? { text: e.text } : {}), ...(e.pin ? { pin: e.pin } : {}) });
    } else if (e.type === 'received') {
      ev({ source: 'guest', type: 'received', id: e.id, files: e.files, via: 'addon', transport: t.label, alias: e.alias, ...(e.text !== undefined ? { text: e.text } : {}) });
    } else ev({ source: 'guest', type: 'rejected', id: e.id });
  }

  /** Sends files and/or a message to an add-on transport's peer (`deviceId` = `${transport}:${peer}`). */
  async addonSend(deviceId: string, items: { paths: string[]; text?: string }, onProgress?: (sent: number, total: number) => void): Promise<void> {
    const i = deviceId.indexOf(':');
    const t = this.#addons.find((o) => o.id === deviceId.slice(0, i));
    if (!t || i < 0) throw new Error('that add-on is not running');
    await t.send(deviceId.slice(i + 1), items, onProgress);
  }

  // ---- internet reach (M5c) -----------------------------------------------------------------------

  /** Hub only: how this hub is reached from the internet. */
  reachStatus(): (ReachStatus & { detection: ReturnType<ReachManager['lastDetection']> }) | null {
    return this.#sync('reachStatus');
  }

  reachConfig(): ReachConfig {
    return this.#sync('reachConfig');
  }

  reachDetect(): Promise<ReturnType<ReachManager['lastDetection']>> {
    return this.#async('reachDetect');
  }

  reachSet(cfg: ReachConfig, secrets: { duckdnsToken?: string } = {}): Promise<ReachStatus> {
    return this.#async('reachSet', { cfg, ...(secrets.duckdnsToken !== undefined ? { duckdnsToken: secrets.duckdnsToken } : {}) });
  }

  // ---- Bluetooth links (M14) ----------------------------------------------------------------------

  /** The core's requests to the radio: paired devices, dials, accepting, stopping. */
  async #radio(q: CoreRequest): Promise<unknown> {
    const p: BtPlatform | undefined = this.opts.bt?.platform;
    if (!p) throw new Error('no Bluetooth');
    switch (q.op) {
      case 'btBonded':
        return await p.bonded();
      case 'btDial':
        splice(await p.dial(q.address as string), pipe(q.bridgePort, q.token as string));
        return null;
      case 'btListen': {
        await p.listen((conn, address) => {
          try {
            const r = this.#sync<{ token: string; port: number }>('btIncoming', { address });
            splice(conn, pipe(r.port, r.token));
          } catch {
            conn.destroy();
          }
        });
        p.onConnected?.((address) => {
          try {
            this.#sync('btConnected', { address });
          } catch {
            /* the engine stopped */
          }
        });
        if (p.quiet && !this.#quietTimer) {
          let last = false;
          this.#quietTimer = setInterval(() => {
            const now = !!p.quiet?.();
            if (now === last) return;
            last = now;
            try {
              this.#sync('btQuiet', { on: now });
            } catch {
              /* the engine stopped */
            }
          }, 500);
          this.#quietTimer.unref();
        }
        return null;
      }
      case 'btStop':
        if (this.#quietTimer) clearInterval(this.#quietTimer);
        this.#quietTimer = null;
        p.stop();
        return null;
      default:
        throw new Error(`unknown request ${q.op}`);
    }
  }

  /** The link policy (No Wi-Fi settings): Bluetooth on/off, everything over Bluetooth, per-device mode. */
  setLinkPolicy(p: LinkPolicy): void {
    this.#sync('setLinkPolicy', { policy: p });
  }

  linkPolicy(): LinkPolicy {
    return this.#sync('linkPolicy');
  }

  /** How `deviceId` may be reached: 'wifi' whenever this engine has no Bluetooth. */
  linkMode(deviceId: string): LinkMode {
    return this.#sync('linkMode', { deviceId });
  }

  /** Whether the device is reached over Bluetooth right now (live sound picks Opus then). */
  viaBluetooth(deviceId: string): Promise<boolean> {
    return this.#async('viaBluetooth', { deviceId });
  }

  /** Bytes of a stream to `deviceId` over Bluetooth the device has not taken yet (see Engine.btBacklog). */
  btBacklog(deviceId: string, port: number | undefined): number | undefined {
    if (port === undefined) return undefined;
    return this.#sync<number | null>('btBacklog', { deviceId, port }) ?? undefined;
  }

  /** The device that last linked from a Bluetooth address, if any. */
  btDevice(address: string): string | undefined {
    return this.#sync<string | null>('btDevice', { address }) ?? undefined;
  }

  /** The Bluetooth address a device last linked from, if any. */
  btAddress(deviceId: string): string | undefined {
    return this.#sync<string | null>('btAddress', { deviceId }) ?? undefined;
  }

  /** Devices with a Bluetooth link up now. */
  btLinked(): string[] {
    return this.#sync('btLinked');
  }

  /** Whether Bluetooth links run (a platform was given and it started). */
  btAvailable(): boolean {
    return this.#sync('btAvailable');
  }
}

/** A KVM lane running in the core (RustEngine.openLane). */
export class CoreLane {
  alive = false;
  #left: unknown[] | null = null;
  readonly #id: number;
  readonly #call: (method: string, args: Record<string, unknown>) => unknown;

  constructor(id: number, call: (method: string, args: Record<string, unknown>) => unknown) {
    this.#id = id;
    this.#call = call;
  }

  /** The pointer is at (x, y) in the phone's pixels. */
  move(x: number, y: number): void {
    if (!this.#left) this.#call('laneMove', { id: this.#id, x, y });
  }

  /** Queues an event: sent now and again until acknowledged. */
  event(e: unknown): void {
    if (!this.#left) this.#call('laneEvent', { id: this.#id, e });
  }

  /** Events not acknowledged yet. */
  pending<T = unknown>(): T[] {
    return (this.#left ?? (this.#call('lanePending', { id: this.#id }) as unknown[])) as T[];
  }

  markDead(left: unknown[]): void {
    this.#left = left;
  }

  close(): void {
    if (this.#left) return;
    this.#left = [];
    lanes.delete(this.#id);
    this.#call('laneClose', { id: this.#id });
  }
}
