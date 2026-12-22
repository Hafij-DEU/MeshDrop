// Phase 4 (CORE_RUST_PLAN.md): the Rust hub. TypeScript devices link to it, relay files through it,
// send held files to offline devices, join over its ingress, are signed in by it and revoked by it;
// a Rust device behind it exchanges files with a TypeScript device. The hub runs on the addon's own
// runtime, so it serves devices in this process. Skipped until the addon is built.
import { execFile } from 'node:child_process';
import { createHash, createPublicKey, randomBytes, type KeyObject } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer as createNetServer } from 'node:net';
import { createServer as createHttpsServer } from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { createMeshHandler } from '../src/api/handler.ts';
import { HubClient } from '../src/hub/client.ts';
import { HubServer } from '../src/hub/server.ts';
import { loadOrCreateIdentity, type Identity } from '../src/identity.ts';
import { Inbox } from '../src/inbox.ts';
import { spkiSha256 } from '../src/mesh/canonical.ts';
import { InviteBook, inviteUri } from '../src/mesh/invite.ts';
import { completeJoin, joinViaHub, joinViaLan } from '../src/mesh/join.ts';
import { MembershipStore } from '../src/mesh/members.ts';
import { signList, type MembershipList, type SignedMembership } from '../src/mesh/membership.ts';
import { loadOrCreateRootKey } from '../src/mesh/rootkey.ts';
import { RelayTransport } from '../src/transfer/transport.ts';
import { sendTo } from '../src/transfer/send.ts';
import { serverTlsOptions } from '../src/tls.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

/** A blocking Rust call in a child process. */
function rustChild<T>(op: string, args: Record<string, unknown>): Promise<T> {
  const script = `const m={exports:{}};process.dlopen(m,${JSON.stringify(ADDON)});process.stdout.write(m.exports.call(process.argv[1]));`;
  return new Promise((resolve, reject) => {
    execFile(process.execPath, ['-e', script, JSON.stringify({ op, ...args })], (err, out) => {
      if (err) return reject(err);
      const r = JSON.parse(out) as { ok: boolean; value?: T; error?: string };
      if (!r.ok) reject(new Error(r.error));
      else resolve(r.value as T);
    });
  });
}

const tmps: string[] = [];
const closers: (() => Promise<void> | void)[] = [];
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-rhubs-'));
  tmps.push(d);
  return d;
};
afterEach(async () => {
  for (const c of closers.splice(0).reverse()) await c();
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until(cond: () => boolean, ms = 8000): Promise<void> {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error('condition not met in time');
    await sleep(25);
  }
}
const sha = (b: Buffer) => createHash('sha256').update(b).digest('hex');

let hDir: string;
let rDir: string;
let H: Identity;
let A: Identity;
let B: Identity;
let C: Identity;
let R: Identity;
beforeAll(async () => {
  hDir = mkdtempSync(join(tmpdir(), 'md-rhubs-h-'));
  rDir = mkdtempSync(join(tmpdir(), 'md-rhubs-r-'));
  [H, A, B, C, R] = (await Promise.all([hDir, tmp(), tmp(), tmp(), rDir].map((d) => loadOrCreateIdentity(d)))) as [Identity, Identity, Identity, Identity, Identity];
  tmps.length = 0; // identities live for the whole file
});

const spkiPem = (id: Identity) => id.publicKey.export({ type: 'spki', format: 'pem' }) as string;
const member = (id: Identity, alias: string, role: 'hub' | 'member' = 'member') =>
  ({ deviceId: id.deviceId, alias, publicKeyPem: spkiPem(id), role, addedAt: 1 });
const pointHex = (id: Identity) => {
  const j = id.publicKey.export({ format: 'jwk' }) as { x: string; y: string };
  return Buffer.concat([Buffer.from([4]), Buffer.from(j.x, 'base64url'), Buffer.from(j.y, 'base64url')]).toString('hex');
};

interface Mesh { anchor: KeyObject; v1: SignedMembership; rootKey: KeyObject; rootHome: string }
async function makeMesh(): Promise<Mesh> {
  const rootHome = tmp();
  const rootKey = await loadOrCreateRootKey(rootHome);
  const anchor = createPublicKey(rootKey);
  const list: MembershipList = {
    v: 1, mesh: spkiSha256(anchor), version: 1, issuedAt: 1,
    hub: { deviceId: H.deviceId, urls: [] },
    members: [member(H, 'hub', 'hub'), member(A, 'a'), member(B, 'b'), member(R, 'rust')],
    revoked: [],
  };
  return { anchor, v1: signList(list, rootKey), rootKey, rootHome };
}

interface RHub { handle: number; port: number; ingress: number | null; home: string; call<T>(call: string, args?: Record<string, unknown>): T }
async function rustHub(m: Mesh, opts: { ingress?: boolean } = {}): Promise<RHub> {
  const home = tmp();
  await MembershipStore.init(home, m.anchor, m.v1);
  const r = rust<{ handle: number; port: number; ingress: number | null }>('hubServe', {
    dir: hDir, home, rootHome: m.rootHome, held: join(home, 'held'), ingress: opts.ingress === true,
  });
  const hub: RHub = { ...r, home, call: (call, args = {}) => rust('hubServerCall', { handle: r.handle, call, ...args }) };
  closers.push(() => { hub.call('close'); });
  return hub;
}

interface TsDev { client: HubClient; members: MembershipStore; root: string }
async function tsDevice(m: Mesh, who: Identity, hubPort: number, start = true): Promise<TsDev> {
  const members = await MembershipStore.init(tmp(), m.anchor, m.v1);
  const root = tmp();
  const h = createMeshHandler({ id: who, trust: members, inbox: new Inbox(root), onEvent: () => {} });
  const client = new HubClient({ id: who, members, handler: (r) => h.handle(r), lanAddrs: () => [{ host: '10.0.0.9', port: 53318 }], hubLan: () => ({ host: '127.0.0.1', port: hubPort }), backoffMs: [50, 50] });
  closers.push(() => client.stop());
  if (start) client.start();
  return { client, members, root };
}

const pubOf = (d: TsDev) => (id: string) => {
  const t = d.members.get(id);
  return t ? createPublicKey(t.publicKeyPem) : undefined;
};

function file(bytes: number, name = 'relayed.bin'): { path: string; data: Buffer } {
  const data = randomBytes(bytes);
  const path = join(tmp(), name);
  writeFileSync(path, data);
  return { path, data };
}

describe.skipIf(!have)('Rust hub', () => {
  it('authenticates TypeScript devices, keeps the directory and pushes signed list changes', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const a = await tsDevice(m, A, hub.port);
    await until(() => a.client.state === 'online');
    expect(hub.call<string[]>('online')).toEqual([A.deviceId]);
    const dir = hub.call<{ deviceId: string; online: boolean; lanAddrs: unknown[] }[]>('directory');
    expect(dir.find((d) => d.deviceId === A.deviceId)).toMatchObject({ online: true, lanAddrs: [{ host: '10.0.0.9', port: 53318 }] });
    expect(dir.find((d) => d.deviceId === H.deviceId)?.online).toBe(true);
    const updates: SignedMembership[] = [];
    a.client.on('membership', (s: SignedMembership) => updates.push(s));
    hub.call('addMember', { deviceId: C.deviceId, alias: 'c', publicKeyPem: spkiPem(C) });
    await until(() => updates.length === 1);
    expect(a.members.list().version).toBe(2);
    expect(a.members.isTrusted(C.deviceId)).toBe(true);
    // the hub's own copy is the same signed list
    expect((await MembershipStore.load(hub.home))!.current()).toEqual(a.members.current());
  });

  it('turns away a device that is not a member', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const members = await MembershipStore.init(tmp(), m.anchor, m.v1);
    const client = new HubClient({ id: C, members, handler: async () => ({ status: 404, headers: {}, body: Buffer.alloc(0) }), lanAddrs: () => [], hubLan: () => ({ host: '127.0.0.1', port: hub.port }), backoffMs: [50, 50] });
    closers.push(() => client.stop());
    client.start();
    // the hub answers with its signed list, which does not list the device: proof enough to stop
    await until(() => client.state === 'revoked');
    expect(hub.call<string[]>('online')).toEqual([]);
  });

  it('relays a file between two TypeScript devices', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const a = await tsDevice(m, A, hub.port);
    const b = await tsDevice(m, B, hub.port);
    await until(() => a.client.state === 'online' && b.client.state === 'online');
    const f = file(3 * 1024 * 1024 + 9);
    const r = await sendTo(A, { deviceId: B.deviceId, publicKey: B.publicKey }, [{ kind: 'file', srcPath: f.path }], {
      retryDelaysMs: [10, 10], transport: () => new RelayTransport(A, a.client, B.deviceId, pubOf(a), 'relay'),
    });
    expect(r.status).toBe('done');
    expect(sha(readFileSync(join(b.root, 'relayed.bin')))).toBe(sha(f.data));
  });

  it('holds a file for an offline device, delivers it when it links, and tells the sender', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const a = await tsDevice(m, A, hub.port);
    await until(() => a.client.state === 'online');
    const notices: { sessionId: string }[] = [];
    a.client.on('held-delivered', (n: { sessionId: string }) => notices.push(n));
    const f = file(2 * 1024 * 1024 + 1);
    const r = await sendTo(A, { deviceId: B.deviceId, publicKey: B.publicKey }, [{ kind: 'file', srcPath: f.path }], {
      retryDelaysMs: [10, 10], transport: () => new RelayTransport(A, a.client, B.deviceId, pubOf(a), 'held', f.data.length + 4096 * 8),
    });
    expect(r.status).toBe('held');
    expect(readdirSync(join(hub.home, 'held', B.deviceId))).toHaveLength(1);
    const b = await tsDevice(m, B, hub.port);
    await until(() => readdirSync(b.root).includes('relayed.bin'), 15_000);
    expect(sha(readFileSync(join(b.root, 'relayed.bin')))).toBe(sha(f.data));
    await until(() => notices.length === 1);
    expect(readdirSync(join(hub.home, 'held', B.deviceId))).toHaveLength(0);
  });

  it('a Rust device behind the Rust hub exchanges files with a TypeScript device', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const rHome = tmp();
    await MembershipStore.init(rHome, m.anchor, m.v1);
    const inbox = tmp();
    const handle = rust<number>('hubDevice', { dir: rDir, home: rHome, inbox, hubPort: hub.port });
    closers.push(() => rust('hubStop', { handle }));
    const events: { type: string; result?: { status: string } }[] = [];
    const status = () => {
      const s = rust<{ state: string; events: typeof events }>('hubStatus', { handle });
      events.push(...s.events);
      return s;
    };
    const b = await tsDevice(m, B, hub.port);
    await until(() => status().state === 'online' && b.client.state === 'online');
    // TypeScript to Rust
    const f1 = file(1024 * 1024 + 7, 'to-rust.bin');
    const r1 = await sendTo(B, { deviceId: R.deviceId, publicKey: R.publicKey }, [{ kind: 'file', srcPath: f1.path }], {
      retryDelaysMs: [10, 10], transport: () => new RelayTransport(B, b.client, R.deviceId, pubOf(b), 'relay'),
    });
    expect(r1.status).toBe('done');
    expect(sha(readFileSync(join(inbox, 'to-rust.bin')))).toBe(sha(f1.data));
    // Rust to TypeScript
    const f2 = file(1024 * 1024 + 3, 'from-rust.bin');
    rust('hubSendStart', { handle, dir: rDir, deviceId: B.deviceId, point: pointHex(B), items: [{ srcPath: f2.path }] });
    await until(() => status() && events.some((e) => e.type === 'send'), 20_000);
    expect(events.find((e) => e.type === 'send')?.result?.status).toBe('done');
    expect(sha(readFileSync(join(b.root, 'from-rust.bin')))).toBe(sha(f2.data));
  });

  it('revokes a device: it is told with the signed list and stays out', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const a = await tsDevice(m, A, hub.port);
    const b = await tsDevice(m, B, hub.port);
    await until(() => a.client.state === 'online' && b.client.state === 'online');
    hub.call('revoke', { deviceId: A.deviceId });
    await until(() => a.client.state === 'revoked');
    await until(() => b.members.isRevoked(A.deviceId));
    expect(hub.call<string[]>('online')).toEqual([B.deviceId]);
    expect(() => hub.call('addMember', { deviceId: A.deviceId, alias: 'a', publicKeyPem: spkiPem(A) })).toThrow(/revoked/);
  });

  it('signs in a device a member admitted on the LAN (requestJoin)', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const a = await tsDevice(m, A, hub.port);
    await until(() => a.client.state === 'online');
    const s = await a.client.requestJoin({ deviceId: C.deviceId, alias: 'c', publicKeyPem: spkiPem(C), cert: C.certDer.toString('base64') });
    expect(s.list.members.some((x) => x.deviceId === C.deviceId)).toBe(true);
    expect(a.members.isTrusted(C.deviceId)).toBe(true);
    // a certificate that does not match the id is refused
    await expect(a.client.requestJoin({ deviceId: C.deviceId, alias: 'c', publicKeyPem: spkiPem(C), cert: B.certDer.toString('base64') })).rejects.toThrow(/bad-request/);
  });

  it('a device joins over the ingress with an invite a member registered; the invite is then used', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m, { ingress: true });
    const url = `ws://127.0.0.1:${hub.ingress}/mesh/v1/hub`;
    const a = await tsDevice(m, A, hub.port);
    await until(() => a.client.state === 'online');
    hub.call('setUrls', { urls: [url] });
    await until(() => a.members.list().hub.urls.length === 1);
    let used = 0;
    a.client.on('invite-used', () => used++);
    const invite = new InviteBook().create(A.deviceId, spkiSha256(m.anchor), [], [url]);
    expect(a.client.registerInvite(invite)).toBe(true);
    await sleep(100);
    const nHome = tmp();
    expect(await joinViaHub(C, inviteUri(invite), 'laptop', nHome)).toBe('member');
    expect((await MembershipStore.load(nHome))!.isTrusted(C.deviceId)).toBe(true);
    await until(() => used === 1);
    // a Rust device with the same invite: used up
    await expect(rustChild('joinViaHub', { dir: tmp(), uri: inviteUri(invite), alias: 'rust 2', home: tmp() })).rejects.toThrow(/join refused: used/);
  });
});

/** A Rust member device (receiver + join routes) that also links to the hub at `hubPort`. */
async function rustMember(m: Mesh, hubPort: number): Promise<number> {
  const home = tmp();
  await MembershipStore.init(home, m.anchor, m.v1);
  return rust<number>('meshServe', { dir: rDir, home, inbox: tmp(), alias: 'Rust member', hubPort });
}

describe.skipIf(!have)('Rust inviter forwards a LAN join to its hub', () => {
  it('signs the newcomer in at once while the hub link is online (Rust hub)', async () => {
    const m = await makeMesh();
    const hub = await rustHub(m);
    const port = await rustMember(m, hub.port);
    await until(() => hub.call<string[]>('online').includes(R.deviceId));
    const uri = rust<string>('inviteCreate', { port, mesh: m.v1.list.mesh });
    const home = tmp();
    expect(await joinViaLan(C, uri, 'c', home)).toBe('member');
    expect((await MembershipStore.load(home))!.isTrusted(C.deviceId)).toBe(true);
    expect((await MembershipStore.load(hub.home))!.isTrusted(C.deviceId)).toBe(true);
  });

  it('admits provisionally while the hub is away, then signs in on the next link (TypeScript hub)', async () => {
    const m = await makeMesh();
    const free = createNetServer();
    await new Promise<void>((r) => free.listen(0, '127.0.0.1', () => r()));
    const hubPort = (free.address() as { port: number }).port;
    await new Promise<void>((r) => free.close(() => r()));
    const port = await rustMember(m, hubPort);
    const uri = rust<string>('inviteCreate', { port, mesh: m.v1.list.mesh });
    const home = tmp();
    expect(await joinViaLan(C, uri, 'c', home)).toBe('provisional');
    // now the hub comes up on the port the member keeps trying
    const hubHome = tmp();
    const members = await MembershipStore.init(hubHome, m.anchor, m.v1);
    const hub = new HubServer({ id: H, home: hubHome, rootKey: m.rootKey, members });
    const https = createHttpsServer(serverTlsOptions(H));
    hub.attach(https);
    await new Promise<void>((r) => https.listen(hubPort, '127.0.0.1', () => r()));
    closers.push(async () => {
      await hub.close();
      https.closeAllConnections();
      await new Promise<void>((r) => https.close(() => r()));
    });
    await until(() => members.isTrusted(C.deviceId), 10_000);
    const store = await completeJoin(C, home);
    expect(store.isTrusted(C.deviceId)).toBe(true);
  });
});
