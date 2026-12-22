// Phase 5 (CORE_RUST_PLAN.md): the hub's internet ingress in Rust: internet links (links/store.ts,
// links/server.ts) and watch parties (watch/rooms.ts, watch/server.ts). The same scripted conversation
// runs against the TypeScript ingress and the Rust one; the transcripts (statuses, headers, bodies,
// decrypted link data, event streams, owner events and the files that land) must be equal once random
// ids are replaced by placeholders and clock values by their type. Skipped until the addon is built.
import { randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { GuestUploads, type GuestEvent } from '../src/guest/uploads.ts';
import { keyHash, LINK_CHUNK, OFFER_FILE, openChunk, openManifest, sealChunk, sealManifest, UPLOAD_BASE, uploadKey } from '../src/links/crypto.ts';
import { LINK_PAGE } from '../src/links/page.ts';
import { createLinkHandler } from '../src/links/server.ts';
import { LinkStore, type LinkCreate, type LinkImport } from '../src/links/store.ts';
import { WATCH_PAGE } from '../src/watch/page.ts';
import { WatchRooms } from '../src/watch/rooms.ts';
import { createWatchHandler } from '../src/watch/server.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

const closers: (() => unknown)[] = [];
afterEach(async () => {
  for (const c of closers.splice(0).reverse()) await c();
});
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-ringress-'));
  closers.push(() => rmSync(d, { recursive: true, force: true }));
  return d;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** One engine's ingress and the owner's side of it. */
interface Side {
  base: string;
  dir: string;
  create(c: LinkCreate): Promise<{ id: string; key: Buffer }>;
  revoke(id: string): Promise<void>;
  list(): Promise<unknown>;
  sessions(): number;
  importBegin(owner: string, x: LinkImport): Promise<string>;
  importPut(owner: string, id: string, i: number, offset: number, data: Buffer): Promise<string>;
  importDone(owner: string, id: string): Promise<string>;
  listOwned(owner: string): Promise<unknown>;
  revokeOwned(owner: string, id: string): Promise<string>;
  accept(id: string): Promise<void>;
  pending(): unknown[];
  events(): unknown[];
  room(name: string): { code: string; hostToken: string };
  view(code: string): unknown;
  end(code: string): Promise<void>;
}

const outcome = async (f: () => Promise<unknown>): Promise<string> => {
  try {
    return JSON.stringify((await f()) ?? null);
  } catch (e) {
    // TypeScript throws LinkError (status, code); Rust answers "<status> <code>"
    const x = e as { status?: number; code?: string; message: string };
    return x.status ? `${x.status} ${x.code}` : x.message;
  }
};

async function tsSide(): Promise<Side> {
  const d = tmp();
  const events: unknown[] = [];
  const store = new LinkStore(join(d, 'links'));
  const uploads = new GuestUploads(join(d, 'partial'), join(d, 'inbox'), (e: GuestEvent) => events.push(e));
  const rooms = new WatchRooms(join(d, 'watch'));
  const links = createLinkHandler({ store, uploads: () => uploads, page: LINK_PAGE });
  const watch = createWatchHandler({ rooms, page: WATCH_PAGE });
  const server: Server = createServer((req, res) => {
    if (!watch(req, res) && !links(req, res)) {
      res.writeHead(404);
      res.end();
    }
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
  closers.push(() => {
    server.closeAllConnections();
    return new Promise((r) => server.close(r));
  });
  closers.push(() => rooms.stop());
  return {
    base: `http://127.0.0.1:${(server.address() as { port: number }).port}`,
    dir: d,
    create: (c) => store.create(c),
    revoke: (id) => store.revoke(id),
    list: () => store.list(),
    sessions: () => store.sessionCount,
    importBegin: (o, x) => outcome(() => store.importBegin(o, x)),
    importPut: (o, id, i, off, data) => outcome(() => store.importPut(o, id, i, off, data)),
    importDone: (o, id) => outcome(() => store.importDone(o, id)),
    listOwned: (o) => store.listOwned(o),
    revokeOwned: (o, id) => outcome(() => store.revokeOwned(o, id)),
    accept: (id) => uploads.accept(id),
    pending: () => uploads.pending(),
    events: () => events.splice(0),
    room: (name) => {
      rooms.start();
      const r = rooms.create(name);
      return { code: r.code, hostToken: r.hostToken };
    },
    view: (code) => rooms.get(code)!.view(),
    end: (code) => rooms.end(code),
  };
}

async function rustSide(): Promise<Side> {
  const d = tmp();
  const { handle, port } = rust<{ handle: number; port: number }>('ingressServe', { dir: d, partial: join(d, 'partial'), inbox: join(d, 'inbox') });
  const call = <T>(c: string, x: Record<string, unknown> = {}) => rust<T>('ingressCall', { handle, call: c, ...x });
  closers.push(() => call('stop'));
  const imp = (x: LinkImport) => ({ ...x, manifest: x.manifest.toString('base64') });
  return {
    base: `http://127.0.0.1:${port}`,
    dir: d,
    async create(c) {
      const r = call<{ id: string; key: string }>('linkCreate', { ...c });
      return { id: r.id, key: Buffer.from(r.key, 'base64url') };
    },
    revoke: async (id) => void call('linkRevoke', { id }),
    list: async () => call('linkList'),
    sessions: () => call('linkSessions'),
    importBegin: (owner, x) => outcome(async () => call('linkImportBegin', { owner, import: imp(x) })),
    importPut: (owner, id, i, offset, data) => outcome(async () => call('linkImportPut', { owner, id, i, offset, data: data.toString('base64') })),
    importDone: (owner, id) => outcome(async () => call('linkImportDone', { owner, id })),
    listOwned: async (owner) => call('linkListOwned', { owner }),
    revokeOwned: (owner, id) => outcome(async () => call('linkRevokeOwned', { owner, id })),
    accept: async (id) => void call('accept', { id }),
    pending: () => call('pending'),
    events: () => call('events'),
    room: (name) => call('watchCreate', { name }),
    view: (code) => call('watchView', { code }),
    end: async (code) => void call('watchEnd', { code }),
  };
}

const HEADERS = ['content-type', 'content-length', 'content-range', 'accept-ranges', 'cache-control', 'x-content-type-options', 'referrer-policy', 'content-security-policy', 'strict-transport-security', 'access-control-allow-origin', 'location', 'connection', 'x-accel-buffering'];
/** Clock values: only their type is compared. */
const CLOCK = new Set(['expiresAt', 'createdAt', 'at', 'now', 'updatedAt']);

/** Records a conversation, replacing secrets and ids by placeholders in the order they appear. */
class Transcript {
  readonly #raw: unknown[] = [];
  readonly #names = new Map<string, string>();
  readonly #dir: string;
  constructor(dir: string) {
    this.#dir = dir;
  }
  get log(): unknown[] {
    return this.#raw.map((e) => this.value(e));
  }
  name(secret: string, kind: string): string {
    if (!this.#names.has(secret)) this.#names.set(secret, `<${kind}${this.#names.size}>`);
    return secret;
  }
  norm(s: string): string {
    let out = s.split(this.#dir).join('<dir>');
    for (const [k, v] of this.#names) out = out.split(k).join(v);
    return out;
  }
  value(v: unknown): unknown {
    if (typeof v === 'string') return this.norm(v);
    if (Array.isArray(v)) return v.map((x) => this.value(x));
    if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, CLOCK.has(k) ? typeof x : this.value(x)]));
    return v;
  }
  async http(label: string, r: Response, binary?: (b: Buffer) => unknown): Promise<{ status: number; json?: unknown; body: Buffer }> {
    const body = Buffer.from(await r.arrayBuffer());
    const text = body.toString('latin1');
    const headers: Record<string, string> = {};
    for (const h of HEADERS) {
      const v = r.headers.get(h);
      if (v !== null) headers[h] = v;
    }
    // An empty answer: hyper states content-length 0 where Node leaves it out (both valid HTTP).
    if (text === '' && headers['content-length'] === '0') delete headers['content-length'];
    // Node's keep-alive default; hyper says nothing unless asked (close on a 413 is compared)
    if (headers.connection === 'keep-alive' && !headers['content-type']?.startsWith('text/event-stream')) delete headers.connection;
    let json: unknown;
    try {
      json = JSON.parse(text);
    } catch {
      /* not JSON */
    }
    // ciphertext differs per key: the decrypted contents are compared instead
    const shown = r.ok && binary ? { decrypted: binary(body) } : json !== undefined ? json : text;
    if (r.ok && binary) delete headers['content-length'];
    this.#raw.push({ label, status: r.status, headers, body: shown });
    return { status: r.status, json, body };
  }
  note(label: string, v: unknown): void {
    this.#raw.push({ label, value: v });
  }
}

/** Every file under `root` with its bytes, relative names sorted. */
function tree(root: string): Record<string, string> {
  const out: Record<string, string> = {};
  const walk = (dir: string, rel: string) => {
    if (!existsSync(dir)) return;
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      if (e.isDirectory()) walk(join(dir, e.name), `${rel}${e.name}/`);
      else out[`${rel}${e.name}`] = readFileSync(join(dir, e.name), 'latin1');
    }
  };
  walk(root, '');
  return Object.fromEntries(Object.entries(out).sort());
}

async function linkScenario(x: Side): Promise<unknown[]> {
  const t = new Transcript(x.dir);
  const get = (label: string, path: string, init: RequestInit = {}, binary?: (b: Buffer) => unknown) => fetch(`${x.base}${path}`, init).then((r) => t.http(label, r, binary));
  writeFileSync(join(x.dir, 'note.txt'), 'top secret');
  const big = Buffer.alloc(LINK_CHUNK + 5, 7);
  big.write('head', 0);
  writeFileSync(join(x.dir, 'big.bin'), big);
  t.note('bad expiry', await outcome(() => x.create({ files: [join(x.dir, 'note.txt')], expiresInMs: 5 })));
  t.note('bad max', await outcome(() => x.create({ files: [join(x.dir, 'note.txt')], maxDownloads: 1.5 })));
  t.note('empty', await outcome(() => x.create({ files: [] })));
  t.note('a folder', await outcome(() => x.create({ files: [x.dir] })));
  const a = await x.create({ files: [join(x.dir, 'note.txt'), join(x.dir, 'big.bin')], text: 'hello there', allowUploads: true });
  t.name(a.id, 'link');
  const b = await x.create({ files: [], text: 'just words', password: 'pässword', maxDownloads: 1 });
  t.name(b.id, 'link');
  t.note('list', await x.list());

  await get('page', `/l/${a.id}`);
  await get('script', '/l/app.js');
  await get('style', '/l/app.css');
  await get('bad id', '/l/short');
  await get('outside', '/nope');
  await get('info', `/l/${a.id}/api/info`);
  await get('info behind https', `/l/${b.id}/api/info`, { headers: { 'x-forwarded-proto': 'https' } });
  await get('unknown link', `/l/${'Q'.repeat(22)}/api/info`);
  await get('not api', `/l/${a.id}/other`);
  await get('bad open JSON', `/l/${a.id}/api/open`, { method: 'POST', body: '{' });
  await get('open too large', `/l/${a.id}/api/open`, { method: 'POST', body: 'x'.repeat(5000) });
  const opened = await get('open', `/l/${a.id}/api/open`, { method: 'POST' });
  const session = t.name((opened.json as { session: string }).session, 'session');
  const h = { 'x-link-session': session };
  await get('manifest without session', `/l/${a.id}/api/manifest`);
  await get('manifest', `/l/${a.id}/api/manifest`, { headers: h }, (s) => openManifest(a.key, a.id, s));
  await get('chunk', `/l/${a.id}/api/chunk/0/0`, { headers: h }, (s) => openChunk(a.key, a.id, 0, 0, true, s).toString());
  await get('big chunk 0', `/l/${a.id}/api/chunk/1/0`, { headers: h }, (s) => openChunk(a.key, a.id, 1, 0, false, s).subarray(0, 8).toString('latin1'));
  await get('big chunk 1', `/l/${a.id}/api/chunk/1/1`, { headers: h }, (s) => openChunk(a.key, a.id, 1, 1, true, s).toString('hex'));
  await get('chunk past the end', `/l/${a.id}/api/chunk/1/2`, { headers: h });
  await get('no such file', `/l/${a.id}/api/chunk/9/0`, { headers: h });
  await get('chunk not a number', `/l/${a.id}/api/chunk/x/0`, { headers: h });
  await get('session of another link', `/l/${b.id}/api/manifest`, { headers: h });

  // password, throttle, download cap
  await get('password missing', `/l/${b.id}/api/open`, { method: 'POST' });
  for (let i = 0; i < 5; i++) await get(`wrong password ${i}`, `/l/${b.id}/api/open`, { method: 'POST', body: JSON.stringify({ password: 'nope' }) });
  await get('throttled', `/l/${b.id}/api/open`, { method: 'POST', body: JSON.stringify({ password: 'pässword' }) });
  t.note('sessions', x.sessions());

  // sending back: needs the key
  await get('offers without key', `/l/${a.id}/api/offers`, { method: 'POST', headers: h });
  await get('wrong key', `/l/${a.id}/api/key`, { method: 'POST', headers: { ...h, 'x-link-key': randomBytes(32).toString('base64url') } });
  await get('key on a link without uploads', `/l/${b.id}/api/key`, { method: 'POST', headers: { ...h, 'x-link-key': a.key.toString('base64url') } });
  await get('right key', `/l/${a.id}/api/key`, { method: 'POST', headers: { ...h, 'x-link-key': a.key.toString('base64url') } });
  const withKey = await get('open with key', `/l/${a.id}/api/open`, { method: 'POST', headers: { 'x-link-key': a.key.toString('base64url') } });
  t.name((withKey.json as { session: string }).session, 'session');
  await get('offer without salt', `/l/${a.id}/api/offers`, { method: 'POST', headers: h, body: 'x' });
  const salt = randomBytes(16);
  const up = uploadKey(a.key, a.id, salt);
  const sh = { ...h, 'x-upload-salt': salt.toString('base64url') };
  await get('offer that does not decrypt', `/l/${a.id}/api/offers`, { method: 'POST', headers: sh, body: randomBytes(40) });
  await get('offer not JSON', `/l/${a.id}/api/offers`, { method: 'POST', headers: sh, body: sealChunk(up, a.id, OFFER_FILE, 0, true, Buffer.from('{')) });
  await get('bad offer', `/l/${a.id}/api/offers`, { method: 'POST', headers: sh, body: sealChunk(up, a.id, OFFER_FILE, 0, true, Buffer.from(JSON.stringify({ files: [{ name: '../x', size: 1 }] }))) });
  const payload = Buffer.from('sent back to the owner');
  const made = await get('offer', `/l/${a.id}/api/offers`, { method: 'POST', headers: sh, body: sealChunk(up, a.id, OFFER_FILE, 0, true, Buffer.from(JSON.stringify({ files: [{ name: 'back.txt', size: payload.length }], text: 'hi' }))) });
  const oid = t.name((made.json as { id: string }).id, 'offer');
  await get('status', `/l/${a.id}/api/offers/${oid}`, { headers: h });
  const slice = sealChunk(up, a.id, UPLOAD_BASE, 0, true, payload);
  await get('slice before accept', `/l/${a.id}/api/offers/${oid}/0?offset=0`, { method: 'PUT', headers: h, body: slice });
  t.note('pending', x.pending());
  await x.accept(oid);
  await get('bad offset', `/l/${a.id}/api/offers/${oid}/0?offset=3`, { method: 'PUT', headers: h, body: slice });
  await get('no such file in offer', `/l/${a.id}/api/offers/${oid}/4?offset=0`, { method: 'PUT', headers: h, body: slice });
  await get('slice sealed as not last', `/l/${a.id}/api/offers/${oid}/0?offset=0`, { method: 'PUT', headers: h, body: sealChunk(up, a.id, UPLOAD_BASE, 0, false, payload) });
  await get('slice', `/l/${a.id}/api/offers/${oid}/0?offset=0`, { method: 'PUT', headers: h, body: slice });
  await sleep(100);
  t.note('events', x.events());
  await get('unknown offers route', `/l/${a.id}/api/offers/${oid}/0/x`, { headers: h });

  // links made on a member (M9b)
  const mk = randomBytes(32);
  const mid = t.name(randomBytes(16).toString('base64url'), 'link');
  const sealedFile = sealChunk(mk, mid, 0, 0, true, Buffer.from('member file'));
  const imp: LinkImport = { id: mid, keyHash: keyHash(mk), label: 'm'.repeat(250), expiresInMs: 3_600_000, files: [{ size: 11 }], manifest: sealManifest(mk, mid, { v: 1, files: [{ name: 'm.txt', size: 11 }] }), password: { salt: 'c2FsdA==', hash: 'aGFzaA==' }, maxDownloads: 3 };
  t.note('import bad hash', await x.importBegin('owner1', { ...imp, keyHash: 'XYZ' }));
  t.note('import bad expiry', await x.importBegin('owner1', { ...imp, expiresInMs: 10 }));
  t.note('import', await x.importBegin('owner1', imp));
  t.note('put wrong owner', await x.importPut('owner2', mid, 0, 0, sealedFile));
  t.note('put wrong offset', await x.importPut('owner1', mid, 0, 5, sealedFile));
  t.note('put too long', await x.importPut('owner1', mid, 0, 0, Buffer.concat([sealedFile, Buffer.alloc(1)])));
  t.note('done too early', await x.importDone('owner1', mid));
  t.note('put', await x.importPut('owner1', mid, 0, 0, sealedFile));
  t.note('done', await x.importDone('owner1', mid));
  t.note('owned', await x.listOwned('owner1'));
  t.note('revoke not owned', await x.revokeOwned('owner2', mid));
  const mopen = await get('member link needs its password', `/l/${mid}/api/open`, { method: 'POST' });
  t.note('member open status', mopen.status);
  t.note('revoke owned', await x.revokeOwned('owner1', mid));

  await x.revoke(a.id);
  await get('chunk after revoke', `/l/${a.id}/api/chunk/0/0`, { headers: h });
  await get('info after revoke', `/l/${a.id}/api/info`);
  t.note('list after', await x.list());
  t.note('landed', tree(join(x.dir, 'inbox')));
  t.note('stored', Object.keys(tree(join(x.dir, 'links'))).map((k) => k.replace(/link\.json\.[0-9a-f]+$/, 'link.json.tmp')));
  return t.log;
}

/** Reads a Server-Sent Events stream into a list of {event, data}. */
function sse(url: string, out: unknown[], signal: AbortSignal): Promise<number> {
  return fetch(url, { signal }).then(async (r) => {
    const reader = r.body!.getReader();
    let buf = '';
    for (;;) {
      const { value, done } = await reader.read().catch(() => ({ value: undefined, done: true }));
      if (done) break;
      buf += Buffer.from(value!).toString('utf8');
      let i;
      while ((i = buf.indexOf('\n\n')) >= 0) {
        const block = buf.slice(0, i);
        buf = buf.slice(i + 2);
        const ev = /^event: (.*)$/m.exec(block)?.[1];
        const data = /^data: (.*)$/m.exec(block)?.[1];
        if (ev) out.push({ event: ev, data: JSON.parse(data!) });
      }
    }
    return r.status;
  });
}

async function watchScenario(x: Side): Promise<unknown[]> {
  const t = new Transcript(x.dir);
  const get = (label: string, path: string, init: RequestInit = {}) => fetch(`${x.base}${path}`, { redirect: 'manual', ...init }).then((r) => t.http(label, r));
  const { code, hostToken } = x.room('  Movie\u0001night  ');
  t.name(code, 'code');
  t.name(hostToken, 'host');
  t.note('view', x.view(code));
  await get('bare /w', '/w');
  await get('join page', '/w/');
  await get('room page', `/w/${code.toLowerCase()}`);
  await get('script', '/w/app.js');
  await get('style', '/w/app.css');
  await get('time', '/w/api/time');
  await get('room', `/w/api/${code}`);
  await get('room, lower case', `/w/api/${code.toLowerCase()}`);
  await get('not api', '/w/other');
  await get('bad member', `/w/api/${code}/events?m=x`);
  await get('cmd without header', `/w/api/${code}/cmd`, { method: 'POST', body: '{}' });
  const cmd = (label: string, body: unknown) => get(label, `/w/api/${code}/cmd`, { method: 'POST', headers: { 'x-watch': '1' }, body: typeof body === 'string' ? body : JSON.stringify(body) });
  await cmd('not in room', { m: 'member0001', type: 'play' });
  await cmd('bad JSON', '[1]');

  const ann: unknown[] = [];
  const host: unknown[] = [];
  const stop = new AbortController();
  const annDone = sse(`${x.base}/w/api/${code}/events?m=member0001&n=%20Ann%0A`, ann, stop.signal);
  await sleep(150);
  const hostDone = sse(`${x.base}/w/api/${code}/events?m=hostmember1&n=Host&h=${hostToken}`, host, stop.signal);
  await sleep(150);
  await cmd('play', { m: 'member0001', type: 'play', position: 5 });
  await cmd('pause', { m: 'member0001', type: 'pause', position: 7.25 });
  await cmd('seek without position', { m: 'member0001', type: 'seek' });
  await cmd('seek', { m: 'member0001', type: 'seek', position: -3 });
  await cmd('rate', { m: 'member0001', type: 'rate', rate: 9 });
  await cmd('bad rate', { m: 'member0001', type: 'rate', rate: 'fast' });
  await cmd('source', { m: 'member0001', type: 'source', url: 'https://youtu.be/dQw4w9WgXcQ?t=1m5s', title: '  My\u0002 clip ' });
  await cmd('bad link', { m: 'member0001', type: 'source', url: 'ftp://nope' });
  await cmd('dropbox', { m: 'member0001', type: 'source', url: 'https://www.dropbox.com/s/abc/Film%20One.mp4?dl=0&x=1' });
  await cmd('chat', { m: 'member0001', type: 'chat', text: ' hi\u0000 all ' });
  await cmd('empty chat', { m: 'member0001', type: 'chat', text: '   ' });
  await cmd('lock by a guest', { m: 'member0001', type: 'hostOnly', on: true });
  await cmd('lock by the host', { m: 'hostmember1', type: 'hostOnly', on: true });
  await cmd('guest locked out', { m: 'member0001', type: 'play' });
  await cmd('guest with the host key', { m: 'member0001', h: hostToken, type: 'pause', position: 1 });
  await cmd('unknown command', { m: 'hostmember1', type: 'dance' });
  await get('drive file not playing', `/w/media/${code}/drive-1234567890abc`);
  await get('upload by a guest', `/w/api/${code}/upload?h=nope`, { method: 'POST', headers: { 'x-watch': '1' }, body: 'x' });
  const upl = await get('upload', `/w/api/${code}/upload?h=${hostToken}&m=hostmember1&name=a%2Fclip%01.MP4`, { method: 'POST', headers: { 'x-watch': '1' }, body: 'videodata!' });
  const vid = t.name((upl.json as { id: string }).id, 'media');
  await get('media', `/w/media/${code}/${vid}`);
  await get('media range', `/w/media/${code}/${vid}`, { headers: { range: 'bytes=2-5' } });
  await get('media suffix', `/w/media/${code}/${vid}`, { headers: { range: 'bytes=-3' } });
  await get('media past the end', `/w/media/${code}/${vid}`, { headers: { range: 'bytes=50-' } });
  await get('media head', `/w/media/${code}/${vid}`, { method: 'HEAD' });
  await get('no such media', `/w/media/${code}/nothing`);
  await get('media of no room', `/w/media/ZZZZZZ/${vid}`);
  for (let i = 0; i < 21; i++) await get(`wrong code ${i}`, '/w/api/ZZZZZZ');
  await sleep(150);
  t.note('view after', x.view(code));
  await x.end(code);
  await sleep(150);
  stop.abort();
  t.note('stream statuses', [await annDone, await hostDone]);
  t.note('ann saw', ann);
  t.note('host saw', host);
  t.note('room gone', await fetch(`${x.base}/w/api/${code}`).then((r) => r.status));
  t.note('media folder gone', existsSync(join(x.dir, 'watch', code)));
  return t.log;
}

describe.skipIf(!have)('Rust internet ingress (Phase 5)', () => {
  it('internet links: the same conversation gets the same answers', async () => {
    const want = await linkScenario(await tsSide());
    const got = await linkScenario(await rustSide());
    expect(got).toEqual(want);
    expect(JSON.stringify(want)).toContain('sent back to the owner');
    expect(JSON.stringify(want)).toContain('"decrypted":"top secret"');
  }, 120_000);

  it('watch parties: the same conversation gets the same answers and events', async () => {
    const want = await watchScenario(await tsSide());
    const got = await watchScenario(await rustSide());
    expect(got).toEqual(want);
    expect(JSON.stringify(want)).toContain('"event":"ended"');
    expect(JSON.stringify(want)).toContain('slow-down');
  }, 60_000);
});
