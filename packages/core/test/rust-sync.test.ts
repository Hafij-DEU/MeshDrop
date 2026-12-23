// Phase 5 (CORE_RUST_PLAN.md): folder sync (sync/*) in Rust. The Rust receiver's sync routes answer a
// client exactly like the TypeScript ones, and real rounds run both ways between a TypeScript device
// and a Rust device: adds, edits, deletes into the Deleted folder, a conflict copy, a file larger than
// one slice, and ignored names. Skipped until the addon is built.
import { execFile } from 'node:child_process';
import { createPublicKey } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import type { Server } from 'node:https';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { createMeshServer, type ReceiverEvent } from '../src/api/server.ts';
import { loadOrCreateIdentity, type Identity } from '../src/identity.ts';
import { Inbox } from '../src/inbox.ts';
import { syncRound } from '../src/sync/client.ts';
import { ignored } from '../src/sync/ignore.ts';
import { syncRoutes } from '../src/sync/server.ts';
import { SyncStore } from '../src/sync/store.ts';
import { LanTransport } from '../src/transfer/transport.ts';
import { TrustStore } from '../src/trust.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

/** A blocking Rust call in a child process (its partner here must keep answering meanwhile). */
function rustChild<T>(op: string, args: Record<string, unknown>): Promise<T> {
  const script = `
    const m = { exports: {} };
    process.dlopen(m, ${JSON.stringify(ADDON)});
    process.stdout.write(m.exports.call(process.argv[1]));`;
  return new Promise((resolve, reject) => {
    execFile(process.execPath, ['-e', script, JSON.stringify({ op, ...args })], { maxBuffer: 1 << 24 }, (err, out) => {
      if (err) return reject(err);
      const r = JSON.parse(out) as { ok: boolean; value?: T; error?: string };
      if (!r.ok) return reject(new Error(r.error));
      resolve(r.value!);
    });
  });
}

const closers: (() => unknown)[] = [];
afterEach(async () => {
  for (const c of closers.splice(0).reverse()) await c();
});
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-rsync-'));
  closers.push(() => rmSync(d, { recursive: true, force: true }));
  return d;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

interface Dev {
  deviceId: string;
  pem: string;
  port: number;
  home: string;
  folder: string;
  events(): unknown[];
}

const pemOf = (spkiDerHex: string) => createPublicKey({ key: Buffer.from(spkiDerHex, 'hex'), format: 'der', type: 'spki' }).export({ type: 'spki', format: 'pem' }) as string;

/** A TypeScript device serving sync routes; it trusts `peers`. */
async function tsDevice(peers: { deviceId: string; pem: string }[]): Promise<Dev & { id: Identity; trust: TrustStore }> {
  const home = tmp();
  const id = await loadOrCreateIdentity(home);
  const trust = new TrustStore(join(home, 'trust.json'));
  for (const p of peers) trust.add({ deviceId: p.deviceId, alias: 'peer', publicKeyPem: p.pem, addedAt: 1 });
  const events: unknown[] = [];
  const server: Server = createMeshServer({
    id, trust, inbox: new Inbox(join(home, 'inbox')), onEvent: (_e: ReceiverEvent) => {},
    sync: syncRoutes({ store: new SyncStore(home), onPoke: (peer, folder) => events.push({ type: 'sync-poke', peer, folder: folder ?? null }) }),
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
  closers.push(() => {
    server.closeAllConnections();
    return new Promise((r) => server.close(r));
  });
  return {
    id, trust, deviceId: id.deviceId, pem: id.publicKey.export({ type: 'spki', format: 'pem' }) as string, port: (server.address() as { port: number }).port, home,
    folder: join(home, 'Synced'), events: () => events.splice(0),
  };
}

/** A Rust device (identity, receiver with sync routes); it trusts `peers`. */
function rustDevice(peers: { deviceId: string; pem: string }[]): Dev & { dir: string } {
  const home = tmp();
  const rs = rust<{ deviceId: string; spkiDerHex: string }>('identity', { dir: home });
  const trustFile = join(home, 'trust.json');
  for (const p of peers) rust('trustAdd', { file: trustFile, device: { deviceId: p.deviceId, alias: 'peer', publicKeyPem: p.pem, addedAt: 1 } });
  const port = rust<number>('receiverServe', { dir: home, inbox: join(home, 'inbox'), trustFile, syncHome: home });
  return {
    dir: home, deviceId: rs.deviceId, pem: pemOf(rs.spkiDerHex), port, home, folder: join(home, 'Synced'),
    events: () => rust<{ type: string }[]>('receiverEvents', { port }).filter((e) => e.type === 'sync-poke'),
  };
}

function setConfig(d: Dev, rustSide: boolean, folders: { name: string; folder: string; partners: string[] }[]) {
  if (rustSide) rust('syncSetConfig', { home: d.home, folders });
  else new SyncStore(d.home).setConfig({ folders });
}

/** Every file under `root` (relative path to content), the Deleted folder included, work areas not. */
function tree(root: string): Record<string, string> {
  const out: Record<string, string> = {};
  const walk = (d: string) => {
    if (!existsSync(d)) return;
    for (const n of readdirSync(d, { withFileTypes: true })) {
      if (n.name.startsWith('.meshdrop-')) continue;
      const p = join(d, n.name);
      if (n.isDirectory()) walk(p);
      else {
        const b = readFileSync(p);
        out[relative(root, p).replaceAll('\\', '/')] = b.length > 64 ? `${b.length} bytes` : b.toString('utf8');
      }
    }
  };
  walk(root);
  return Object.fromEntries(Object.entries(out).sort());
}

/** Fills a folder with the same files (and mtimes) as every other call. */
function fill(folder: string) {
  mkdirSync(join(folder, 'docs', 'deep'), { recursive: true });
  mkdirSync(join(folder, '.meshdrop-partial'), { recursive: true });
  mkdirSync(join(folder, 'Deleted'), { recursive: true });
  const files: [string, string | Buffer][] = [
    ['docs/deep/a.txt', 'one'], ['top.txt', 'top'], ['empty.txt', ''], ['Grüße.txt', 'unicode'], ['skip.part', 'temp'],
    ['.meshdrop-partial/x', 'work'], ['Deleted/old.txt', 'old'], ['Thumbs.db', 'x'], ['big.bin', Buffer.alloc(9 * 1024 * 1024 + 3, 5)],
  ];
  for (const [rel, data] of files) {
    writeFileSync(join(folder, rel), data);
    utimesSync(join(folder, rel), 1_700_000_000, 1_700_000_000 + rel.length);
  }
}

describe.skipIf(!have)('Rust folder sync (Phase 5)', () => {
  it('the Rust sync routes answer like the TypeScript ones', async () => {
    // a client device C, trusted by both servers and ticked as a partner in both configs
    const cHome = tmp();
    const c = await loadOrCreateIdentity(cHome);
    const cPeer = { deviceId: c.deviceId, pem: c.publicKey.export({ type: 'spki', format: 'pem' }) as string };
    const stranger = await loadOrCreateIdentity(tmp());
    const sPeer = { deviceId: stranger.deviceId, pem: stranger.publicKey.export({ type: 'spki', format: 'pem' }) as string };
    const T = await tsDevice([cPeer, sPeer]);
    const R = rustDevice([cPeer, sPeer]);
    const answers: unknown[][] = [];
    for (const [dev, isRust] of [[T, false], [R, true]] as const) {
      fill(dev.folder);
      mkdirSync(join(dev.home, 'Other'), { recursive: true });
      setConfig(dev, isRust, [
        { name: 'Other', folder: join(dev.home, 'Other'), partners: [sPeer.deviceId] },
        { name: 'Shared', folder: dev.folder, partners: [c.deviceId] },
      ]);
      const as = (who: Identity) => new LanTransport(who, { deviceId: dev.deviceId, host: '127.0.0.1', port: dev.port });
      const out: unknown[] = [];
      const ask = async (label: string, method: string, path: string, who = c) => {
        const r = await as(who).request(method, `/mesh/v1/sync/${path}`, undefined, {}, { timeoutMs: 10_000 });
        let body: unknown = r.body.length > 64 ? `${r.body.length} bytes` : r.body.toString('utf8');
        if (r.json !== undefined && r.json !== null) {
          body = r.json;
          const files = (r.json as { files?: { rel: string }[] }).files;
          if (files) files.sort((a, b) => (a.rel < b.rel ? -1 : 1)); // directory order is the file system's
        }
        out.push({ label, status: r.status, json: r.json !== undefined, body });
      };
      const idx = async () => (await as(c).request('GET', '/mesh/v1/sync/index?f=Shared', undefined, {}, { timeoutMs: 10_000 })).json as { files: { rel: string; hash: string }[] };
      const hashOf = async (rel: string) => (await idx()).files.find((f) => f.rel === rel)!.hash;
      await ask('index', 'GET', 'index?f=Shared');
      await ask('index, 0.3.0 partner (no f)', 'GET', 'index');
      await ask('index of a folder not shared with us', 'GET', 'index?f=Other');
      await ask('index of no folder', 'GET', 'index?f=Nope');
      await ask('index, stranger without a folder of its own', 'GET', 'index?f=Shared', stranger);
      const h = await hashOf('top.txt');
      await ask('file', 'GET', `file?f=Shared&rel=top.txt&hash=${h}`);
      await ask('file slice', 'GET', `file?f=Shared&rel=top.txt&hash=${h}&offset=1&len=1`);
      await ask('file past the end', 'GET', `file?f=Shared&rel=top.txt&hash=${h}&offset=10`);
      await ask('file unicode name', 'GET', `file?f=Shared&rel=${encodeURIComponent('Grüße.txt')}&hash=${await hashOf('Grüße.txt')}`);
      const bh = await hashOf('big.bin');
      await ask('big second slice', 'GET', `file?f=Shared&rel=big.bin&hash=${bh}&offset=${4 * 1024 * 1024}`);
      await ask('big last bytes', 'GET', `file?f=Shared&rel=big.bin&hash=${bh}&offset=${9 * 1024 * 1024}&len=10`);
      await ask('file with a stale hash', 'GET', `file?f=Shared&rel=top.txt&hash=${'0'.repeat(64)}`);
      await ask('file missing', 'GET', `file?f=Shared&rel=nope.txt&hash=${h}`);
      await ask('file ignored', 'GET', `file?f=Shared&rel=skip.part&hash=${h}`);
      await ask('file in Deleted', 'GET', `file?f=Shared&rel=Deleted/old.txt&hash=${h}`);
      await ask('file traversal', 'GET', `file?f=Shared&rel=../trust.json&hash=${h}`);
      await ask('file empty rel', 'GET', `file?f=Shared&rel=&hash=${h}`);
      await ask('file len too big', 'GET', `file?f=Shared&rel=top.txt&hash=${h}&len=${4 * 1024 * 1024 + 1}`);
      await ask('file len zero', 'GET', `file?f=Shared&rel=top.txt&hash=${h}&len=0`);
      await ask('file offset negative', 'GET', `file?f=Shared&rel=top.txt&hash=${h}&offset=-1`);
      await ask('file offset not a number', 'GET', `file?f=Shared&rel=top.txt&hash=${h}&offset=x`);
      await ask('file of a folder', 'GET', `file?f=Shared&rel=docs&hash=${h}`);
      await ask('poke', 'POST', 'poke?f=Shared');
      await ask('poke without f', 'POST', 'poke');
      await ask('unknown route', 'GET', 'other?f=Shared');
      await ask('wrong method', 'POST', 'index?f=Shared');
      await sleep(50);
      out.push({ label: 'pokes', value: dev.events().map((e) => ({ ...(e as object), peer: (e as { peer: string }).peer === c.deviceId ? 'C' : 'other' })) });
      answers.push(out);
    }
    expect(answers[1]).toEqual(answers[0]);
    expect(JSON.stringify(answers[0])).toContain('"label":"big second slice","status":200');
  }, 60_000);

  it('rounds run both ways between a TypeScript device and a Rust device', async () => {
    const T = await tsDevice([]);
    const R = rustDevice([{ deviceId: T.deviceId, pem: T.pem }]);
    T.trust.add({ deviceId: R.deviceId, alias: 'Rust', publicKeyPem: R.pem, addedAt: 1 });
    setConfig(T, false, [{ name: 'Shared', folder: T.folder, partners: [R.deviceId] }]);
    setConfig(R, true, [{ name: 'Shared', folder: R.folder, partners: [T.deviceId] }]);
    mkdirSync(T.folder, { recursive: true });
    mkdirSync(R.folder, { recursive: true });
    const tsRound = () =>
      syncRound({ folder: T.folder, name: 'Shared', store: new SyncStore(T.home), transport: new LanTransport(T.id, { deviceId: R.deviceId, host: '127.0.0.1', port: R.port }), self: T.deviceId, partner: R.deviceId, partnerAlias: 'Rusty' });
    const rustRound = () => rustChild<{ pulled: number; deleted: number; conflicts: number; errors: unknown[] }>('syncRound', { dir: R.dir, home: R.home, folder: R.folder, name: 'Shared', partner: T.deviceId, partnerAlias: 'Typed', host: '127.0.0.1', port: T.port });

    // T has files: R pulls them (a file over one slice, ignored names stay behind)
    fill(T.folder);
    expect(await rustRound()).toEqual({ pulled: 5, deleted: 0, conflicts: 0, errors: [] });
    const want = { 'Grüße.txt': 'unicode', 'big.bin': `${9 * 1024 * 1024 + 3} bytes`, 'docs/deep/a.txt': 'one', 'empty.txt': '', 'top.txt': 'top' };
    expect(tree(R.folder)).toEqual(want);
    expect(statSync(join(R.folder, 'top.txt')).mtimeMs).toBe(statSync(join(T.folder, 'top.txt')).mtimeMs);
    expect(await tsRound()).toEqual({ pulled: 0, deleted: 0, conflicts: 0, errors: [] }); // T learns R agrees

    // R edits, deletes and adds: T takes them, keeping what it replaces or loses in Deleted
    writeFileSync(join(R.folder, 'docs/deep/a.txt'), 'two');
    rmSync(join(R.folder, 'top.txt'));
    writeFileSync(join(R.folder, 'new.txt'), 'new');
    expect(await tsRound()).toEqual({ pulled: 2, deleted: 1, conflicts: 0, errors: [] });
    expect(tree(T.folder)).toMatchObject({ 'docs/deep/a.txt': 'two', 'new.txt': 'new', 'Deleted/docs/deep/a.txt': 'one', 'Deleted/top.txt': 'top' });
    expect(existsSync(join(T.folder, 'top.txt'))).toBe(false);
    expect(await rustRound()).toEqual({ pulled: 0, deleted: 0, conflicts: 0, errors: [] });

    // T changes things: R takes them the same way
    writeFileSync(join(T.folder, 'new.txt'), 'newer');
    rmSync(join(T.folder, 'empty.txt'));
    expect(await rustRound()).toEqual({ pulled: 1, deleted: 1, conflicts: 0, errors: [] });
    expect(tree(R.folder)).toMatchObject({ 'new.txt': 'newer', 'Deleted/new.txt': 'new', 'Deleted/empty.txt': '' });
    await tsRound();

    // both change one file: the newer wins, the loser keeps its own as a conflict copy
    writeFileSync(join(T.folder, 'c.txt'), 'base');
    await rustRound();
    await tsRound();
    writeFileSync(join(T.folder, 'c.txt'), 'from T');
    utimesSync(join(T.folder, 'c.txt'), 1_800_000_000, 1_800_000_000);
    writeFileSync(join(R.folder, 'c.txt'), 'from R');
    utimesSync(join(R.folder, 'c.txt'), 1_800_000_100, 1_800_000_100);
    expect(await tsRound()).toMatchObject({ pulled: 1, conflicts: 1 }); // T loses: R's is newer
    expect(await rustRound()).toMatchObject({ pulled: 1, conflicts: 0 }); // R wins, keeps its own, and gets T's conflict copy
    const copies = (root: string) => Object.keys(tree(root)).filter((k) => k.startsWith('c (conflict from '));
    expect(copies(T.folder)).toHaveLength(1);
    expect(copies(T.folder)[0]).toMatch(/^c \(conflict from Rusty \d{4}-\d{2}-\d{2} \d{2}-\d{2}\)\.txt$/);
    expect(readFileSync(join(T.folder, 'c.txt'), 'utf8')).toBe('from R');
    expect(readFileSync(join(R.folder, 'c.txt'), 'utf8')).toBe('from R');

    // the same conflict the other way: R loses and names its copy after T
    writeFileSync(join(T.folder, 'd.txt'), 'base');
    await rustRound();
    await tsRound();
    writeFileSync(join(T.folder, 'd.txt'), 'T wins');
    utimesSync(join(T.folder, 'd.txt'), 1_800_000_200, 1_800_000_200);
    writeFileSync(join(R.folder, 'd.txt'), 'R loses');
    utimesSync(join(R.folder, 'd.txt'), 1_800_000_100, 1_800_000_100);
    expect(await rustRound()).toMatchObject({ pulled: 1, conflicts: 1 });
    expect(Object.keys(tree(R.folder)).filter((k) => k.startsWith('d (conflict from Typed '))).toHaveLength(1);
    expect(readFileSync(join(R.folder, 'd.txt'), 'utf8')).toBe('T wins');

    // the stores agree: both engines read each other's base files the same way
    const tsBase = new SyncStore(T.home).base('Shared', R.deviceId);
    expect([...tsBase.keys()].sort()).toEqual(Object.keys(tree(T.folder)).filter((k) => !ignored(k)).sort());
  }, 120_000);
});
