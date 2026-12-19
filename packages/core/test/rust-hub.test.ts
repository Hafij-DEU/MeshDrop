// Phase 4 (CORE_RUST_PLAN.md): a Rust device behind a TypeScript hub. It links and authenticates,
// takes pushed membership lists, receives a file a TypeScript device relays to it, sends one back
// through the hub (live and held), joins a mesh through the hub, and stops when revoked. The Rust hub
// link runs on the addon's own runtime, so these calls do not block this process. Skipped until the
// addon is built.
import { execFile } from 'node:child_process';
import { createHash, createPublicKey, randomBytes, type KeyObject } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer as createHttpsServer } from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { createMeshHandler } from '../src/api/handler.ts';
import { HubClient } from '../src/hub/client.ts';
import { HeldStore } from '../src/hub/held.ts';
import { HubServer } from '../src/hub/server.ts';
import { loadOrCreateIdentity, type Identity } from '../src/identity.ts';
import { Inbox } from '../src/inbox.ts';
import { spkiSha256 } from '../src/mesh/canonical.ts';
import { InviteBook, inviteUri } from '../src/mesh/invite.ts';
import { MembershipStore } from '../src/mesh/members.ts';
import { signList, type MembershipList, type SignedMembership } from '../src/mesh/membership.ts';
import { loadOrCreateRootKey } from '../src/mesh/rootkey.ts';
import { serverTlsOptions } from '../src/tls.ts';
import { RelayTransport } from '../src/transfer/transport.ts';
import { sendTo } from '../src/transfer/send.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

/** A blocking Rust call in a child process, for calls to a server living in this process. */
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
  const d = mkdtempSync(join(tmpdir(), 'md-rhub-'));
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

let H: Identity;
let B: Identity;
let C: Identity;
let aDir: string;
let A: Identity;
beforeAll(async () => {
  aDir = mkdtempSync(join(tmpdir(), 'md-rhub-a-'));
  [H, B, C, A] = (await Promise.all([tmp(), tmp(), tmp(), aDir].map((d) => loadOrCreateIdentity(d)))) as [Identity, Identity, Identity, Identity];
  tmps.length = 0; // identities live for the whole file
});

const spkiPem = (id: Identity) => id.publicKey.export({ type: 'spki', format: 'pem' }) as string;
const member = (id: Identity, alias: string, role: 'hub' | 'member' = 'member') =>
  ({ deviceId: id.deviceId, alias, publicKeyPem: spkiPem(id), role, addedAt: 1 });
const pointHex = (id: Identity) => {
  const j = id.publicKey.export({ format: 'jwk' }) as { x: string; y: string };
  return Buffer.concat([Buffer.from([4]), Buffer.from(j.x, 'base64url'), Buffer.from(j.y, 'base64url')]).toString('hex');
};

interface Mesh { anchor: KeyObject; v1: SignedMembership; rootKey: KeyObject; hubHome: string; held: HeldStore }
async function makeMesh(withA = true): Promise<Mesh> {
  const rootKey = await loadOrCreateRootKey(tmp());
  const anchor = createPublicKey(rootKey);
  const list: MembershipList = {
    v: 1, mesh: spkiSha256(anchor), version: 1, issuedAt: 1,
    hub: { deviceId: H.deviceId, urls: [] },
    members: [member(H, 'hub', 'hub'), ...(withA ? [member(A, 'rust')] : []), member(B, 'b')],
    revoked: [],
  };
  const hubHome = tmp();
  return { anchor, v1: signList(list, rootKey), rootKey, hubHome, held: new HeldStore(join(hubHome, 'held')) };
}

interface Hub { hub: HubServer; port: number; members: MembershipStore; ingress?: number }
async function startHub(m: Mesh, ingress = false): Promise<Hub> {
  const members = (await MembershipStore.load(m.hubHome)) ?? (await MembershipStore.init(m.hubHome, m.anchor, m.v1));
  const hub = new HubServer({ id: H, home: m.hubHome, rootKey: m.rootKey, members, held: m.held, invites: new InviteBook() });
  const https = createHttpsServer(serverTlsOptions(H));
  hub.attach(https);
  await new Promise<void>((r) => https.listen(0, '127.0.0.1', () => r()));
  const r: Hub = { hub, port: (https.address() as { port: number }).port, members };
  if (ingress) r.ingress = await hub.listenIngress(0);
  closers.push(async () => {
    await hub.close();
    https.closeAllConnections();
    await new Promise<void>((res) => https.close(() => res()));
  });
  return r;
}

interface TsDev { client: HubClient; members: MembershipStore; root: string }
async function tsDevice(m: Mesh, who: Identity, hubPort: number): Promise<TsDev> {
  const members = await MembershipStore.init(tmp(), m.anchor, m.v1);
  const root = tmp();
  const h = createMeshHandler({ id: who, trust: members, inbox: new Inbox(root), onEvent: () => {} });
  const client = new HubClient({ id: who, members, handler: (r) => h.handle(r), lanAddrs: () => [], hubLan: () => ({ host: '127.0.0.1', port: hubPort }), backoffMs: [50, 50] });
  closers.push(() => client.stop());
  client.start();
  return { client, members, root };
}

interface Status { state: string; linked: string | null; directory: { deviceId: string; online?: boolean }[]; events: { type: string; [k: string]: unknown }[] }
interface RustDev { handle: number; home: string; inbox: string; events: Status['events']; status(): Status }
async function rustDevice(m: Mesh, hubPort: number): Promise<RustDev> {
  const home = tmp();
  await MembershipStore.init(home, m.anchor, m.v1);
  const inbox = tmp();
  const handle = rust<number>('hubDevice', { dir: aDir, home, inbox, hubPort });
  const d: RustDev = {
    handle, home, inbox, events: [],
    status() {
      const s = rust<Status>('hubStatus', { handle });
      d.events.push(...s.events);
      return s;
    },
  };
  closers.push(() => rust('hubStop', { handle }));
  return d;
}

function file(bytes: number): { path: string; data: Buffer } {
  const data = randomBytes(bytes);
  const path = join(tmp(), 'relayed.bin');
  writeFileSync(path, data);
  return { path, data };
}

describe.skipIf(!have)('Rust device behind a TypeScript hub', () => {
  it('links, shows online in the directory, and applies a pushed membership list', async () => {
    const m = await makeMesh();
    const h = await startHub(m);
    const a = await rustDevice(m, h.port);
    await until(() => a.status().state === 'online');
    expect(a.status().linked).toBe(H.deviceId);
    expect(h.hub.online()).toContain(A.deviceId);
    await h.hub.addMember({ deviceId: C.deviceId, alias: 'c', publicKeyPem: spkiPem(C) });
    await until(() => a.status() && a.events.some((e) => e.type === 'membership'));
    expect((await MembershipStore.load(a.home))!.list().version).toBe(2);
    expect((await MembershipStore.load(a.home))!.isTrusted(C.deviceId)).toBe(true);
  });

  it('receives a file a TypeScript device relays to it through the hub', async () => {
    const m = await makeMesh();
    const h = await startHub(m);
    const a = await rustDevice(m, h.port);
    const b = await tsDevice(m, B, h.port);
    await until(() => a.status().state === 'online' && b.client.state === 'online');
    const pubOf = (id: string) => {
      const t = b.members.get(id);
      return t ? createPublicKey(t.publicKeyPem) : undefined;
    };
    const f = file(3 * 1024 * 1024 + 11);
    const r = await sendTo(B, { deviceId: A.deviceId, publicKey: A.publicKey }, [{ kind: 'file', srcPath: f.path }], {
      retryDelaysMs: [10, 10], transport: () => new RelayTransport(B, b.client, A.deviceId, pubOf, 'relay'),
    });
    expect(r.status).toBe('done');
    expect(sha(readFileSync(join(a.inbox, 'relayed.bin')))).toBe(sha(f.data));
  });

  it('sends a file through the hub to a TypeScript device', async () => {
    const m = await makeMesh();
    const h = await startHub(m);
    const a = await rustDevice(m, h.port);
    const b = await tsDevice(m, B, h.port);
    await until(() => a.status().state === 'online' && b.client.state === 'online');
    const f = file(2 * 1024 * 1024 + 5);
    rust('hubSendStart', { handle: a.handle, dir: aDir, deviceId: B.deviceId, point: pointHex(B), items: [{ srcPath: f.path }] });
    await until(() => a.status() && a.events.some((e) => e.type === 'send'), 20_000);
    const sent = a.events.find((e) => e.type === 'send') as unknown as { result: { status: string } };
    expect(sent.result.status).toBe('done');
    expect(sha(readFileSync(join(b.root, 'relayed.bin')))).toBe(sha(f.data));
  });

  it('a held send to an offline device is delivered when it comes online', async () => {
    const m = await makeMesh();
    const h = await startHub(m);
    const a = await rustDevice(m, h.port);
    await until(() => a.status().state === 'online');
    const f = file(1024 * 1024 + 3);
    rust('hubSendStart', { handle: a.handle, dir: aDir, deviceId: B.deviceId, point: pointHex(B), items: [{ srcPath: f.path }], holdBytes: f.data.length + 4096 * 4 });
    await until(() => a.status() && a.events.some((e) => e.type === 'send'), 20_000);
    expect((a.events.find((e) => e.type === 'send') as unknown as { result: { status: string } }).result.status).toBe('held');
    const b = await tsDevice(m, B, h.port);
    await until(() => readdirSync(b.root).includes('relayed.bin'), 15_000);
    expect(sha(readFileSync(join(b.root, 'relayed.bin')))).toBe(sha(f.data));
  });

  it('stops for good when the hub revokes it', async () => {
    const m = await makeMesh();
    const h = await startHub(m);
    const a = await rustDevice(m, h.port);
    await until(() => a.status().state === 'online');
    await h.hub.revoke(A.deviceId);
    await until(() => a.status().state === 'revoked');
    expect((await MembershipStore.load(a.home))!.isRevoked(A.deviceId)).toBe(true);
    await sleep(300);
    expect(a.status().state).toBe('revoked');
    expect(h.hub.online()).not.toContain(A.deviceId);
  });

  it('joins a mesh through the hub with an invite a TypeScript member registered', async () => {
    const m = await makeMesh(false);
    const h = await startHub(m, true);
    const url = `ws://127.0.0.1:${h.ingress}/mesh/v1/hub`;
    await h.hub.setUrls([url]);
    const b = await tsDevice(m, B, h.port);
    await until(() => b.client.state === 'online' && b.members.list().hub.urls.length === 1);
    const invites = new InviteBook();
    const invite = invites.create(B.deviceId, spkiSha256(m.anchor), [], [url]);
    expect(b.client.registerInvite(invite)).toBe(true);
    await sleep(100);
    const home = tmp();
    await rustChild('joinViaHub', { dir: aDir, uri: inviteUri(invite), alias: 'rust', home });
    expect((await MembershipStore.load(home))!.isTrusted(A.deviceId)).toBe(true);
    expect(h.members.isTrusted(A.deviceId)).toBe(true);
    // a second device: the invite is used up
    await expect(rustChild('joinViaHub', { dir: tmp(), uri: inviteUri(invite), alias: 'rust 2', home: tmp() })).rejects.toThrow(/join refused: used/);
  });
});
