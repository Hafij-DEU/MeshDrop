// Phase 5 (CORE_RUST_PLAN.md): the LAN guest server (guest links and room mode) in Rust. The same
// scripted browser conversation runs against the TypeScript server and the Rust one; the transcripts
// (statuses, headers, bodies, owner events and the files that land) must be equal once random ids are
// replaced by placeholders. The embedded pages must equal the TypeScript ones. Skipped until the
// addon is built.
import { createReadStream, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import type { Server } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { GuestBook } from '../src/guest/book.ts';
import { GUEST_PAGE } from '../src/guest/page.ts';
import { Room } from '../src/guest/room.ts';
import { ROOM_PAGE } from '../src/guest/room-page.ts';
import { createGuestServer, type SharedFile } from '../src/guest/server.ts';
import { GuestUploads, type GuestEvent } from '../src/guest/uploads.ts';
import { LINK_PAGE } from '../src/links/page.ts';
import { WATCH_PAGE } from '../src/watch/page.ts';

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
  const d = mkdtempSync(join(tmpdir(), 'md-rguest-'));
  closers.push(() => rmSync(d, { recursive: true, force: true }));
  return d;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** What the scenario needs from one engine: its server and the owner's side of it. */
interface Side {
  base: string;
  dir: string;
  open(ttlMs?: number): Promise<string>;
  end(): Promise<void>;
  accept(id: string): Promise<void>;
  reject(id: string): Promise<void>;
  pending(): unknown[];
  events(): unknown[];
  roomOpen(title: string): Promise<string>;
  roomAdd(path: string, name: string): Promise<void>;
  roomClose(): Promise<void>;
}

/** The files the owner shares, the same in both engines' folders. */
function sharedFiles(d: string): SharedFile[] {
  writeFileSync(join(d, 'shared.bin'), Buffer.from('0123456789abcdef'));
  writeFileSync(join(d, 'empty.txt'), '');
  return [
    { id: 's1', name: 'Grüße & notes.bin', size: 16, path: join(d, 'shared.bin') },
    { id: 's2', name: 'empty.txt', size: 0, path: join(d, 'empty.txt') },
  ];
}

async function tsSide(): Promise<Side> {
  const d = tmp();
  const shared = sharedFiles(d);
  const book = new GuestBook();
  let uploads: GuestUploads | null = null;
  let room: Room | null = null;
  const events: unknown[] = [];
  const server: Server = createGuestServer({
    book, uploads: () => uploads, shared: () => shared, alias: () => 'My PC', page: GUEST_PAGE,
    onClaim: () => events.push({ type: 'guest-claimed' }), room: () => room,
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
  closers.push(() => new Promise((r) => server.close(r)));
  return {
    base: `http://127.0.0.1:${(server.address() as { port: number }).port}`,
    dir: d,
    async open(ttlMs) {
      const { token } = book.open(ttlMs);
      uploads = new GuestUploads(join(d, 'partial'), join(d, 'inbox'), (e: GuestEvent) => events.push(e));
      return token;
    },
    async end() {
      book.end();
      await uploads?.cancelAll();
      uploads = null;
    },
    accept: (id) => uploads!.accept(id),
    reject: (id) => uploads!.reject(id),
    pending: () => uploads!.pending(),
    events: () => events.splice(0),
    async roomOpen(title) {
      room = await Room.open(join(d, 'rooms'), title, 3_600_000, () => events.push({ type: 'room-change' }));
      return room.token;
    },
    async roomAdd(path, name) {
      await room!.add(name, 'Host', createReadStream(path), statSync(path).size);
    },
    async roomClose() {
      await room?.close();
      room = null;
    },
  };
}

async function rustSide(): Promise<Side> {
  const d = tmp();
  const shared = sharedFiles(d);
  const { handle, port } = rust<{ handle: number; port: number }>('guestServe', { partial: join(d, 'partial'), inbox: join(d, 'inbox'), rooms: join(d, 'rooms'), alias: 'My PC', shared });
  const call = <T>(c: string, x: Record<string, unknown> = {}) => rust<T>('guestCall', { handle, call: c, ...x });
  closers.push(() => call('end'));
  return {
    base: `http://127.0.0.1:${port}`,
    dir: d,
    open: async (ttlMs) => call<{ token: string }>('open', ttlMs ? { ttlMs } : {}).token,
    end: async () => void call('end'),
    accept: async (id) => void call('accept', { id }),
    reject: async (id) => void call('reject', { id }),
    pending: () => call('pending'),
    events: () => call('events'),
    roomOpen: async (title) => call<string>('roomOpen', { title }),
    roomAdd: async (path, name) => void call('roomAdd', { path, name }),
    roomClose: async () => void call('roomClose'),
  };
}

const HEADERS = ['content-type', 'content-length', 'content-range', 'content-disposition', 'accept-ranges', 'cache-control', 'x-content-type-options', 'referrer-policy', 'content-security-policy', 'set-cookie'];

/** Records a conversation, replacing secrets and ids by placeholders in the order they appear. */
class Transcript {
  readonly #raw: unknown[] = [];
  /** The conversation with every secret named so far replaced (ids seen later included). */
  get log(): unknown[] {
    return this.#raw.map((e) => this.value(e));
  }
  readonly #names = new Map<string, string>();
  readonly #dir: string;
  constructor(dir: string) {
    this.#dir = dir;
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
    if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, k === 'expiresAt' || k === 'at' ? typeof x : this.value(x)]));
    return v;
  }
  async http(label: string, r: Response): Promise<{ status: number; text: string; json?: unknown; headers: Headers }> {
    const text = Buffer.from(await r.arrayBuffer()).toString('latin1');
    const headers: Record<string, string> = {};
    for (const h of HEADERS) {
      const v = r.headers.get(h);
      if (v !== null) headers[h] = v.replace(/^mdg=[A-Za-z0-9_-]+/, (m) => (this.name(m.slice(4), 'cookie'), m));
    }
    // An empty answer: hyper states content-length 0 where Node leaves it out (both valid HTTP).
    if (text === '' && headers['content-length'] === '0') delete headers['content-length'];
    let json: unknown;
    try {
      json = JSON.parse(text);
    } catch {
      /* not JSON */
    }
    this.#raw.push({ label, status: r.status, headers, body: json !== undefined ? json : text });
    return { status: r.status, text, json, headers: r.headers };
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

const PNG = 'data:image/png;base64,iVBORw0KGgo=';

async function guestScenario(x: Side): Promise<unknown[]> {
  const t = new Transcript(x.dir);
  const get = (label: string, path: string, init: RequestInit = {}) => fetch(`${x.base}${path}`, init).then((r) => t.http(label, r));
  await get('unissued token', `/g/${'A'.repeat(22)}`);
  const token = t.name(await x.open(), 'token');
  const first = await get('claim', `/g/${token}`);
  const cookie = (first.headers.get('set-cookie') ?? '').split(';')[0]!;
  t.note('claim events', x.events());
  await get('second browser', `/g/${token}`);
  await get('same browser again', `/g/${token}`, { headers: { cookie } });
  const api = (label: string, path: string, init: RequestInit = {}, c = cookie) =>
    get(label, path, { ...init, headers: { 'x-guest-token': token, cookie: c, ...(init.headers as Record<string, string>) } });
  await api('session', '/g/api/session');
  await api('session without cookie', '/g/api/session', {}, '');
  await get('session without token', '/g/api/session', { headers: { cookie } });
  await get('elsewhere', '/nope');
  await get('script', '/g/app.js');
  await get('style', '/g/app.css');
  await api('unknown api', '/g/api/whatever');
  await api('shared list', '/g/api/shared');
  await api('shared file', '/g/api/shared/s1');
  await api('empty shared file', '/g/api/shared/s2');
  for (const range of ['bytes=0-4', 'bytes=-3', 'bytes=10-', 'bytes=4-2', 'bytes=100-', 'bytes=abc', 'bytes=0-1,3-4', 'bytes=3-99'])
    await api(`range ${range}`, '/g/api/shared/s1', { headers: { range } });
  await get('download by ?t=', `/g/api/shared/s1?t=${token}`, { headers: { cookie } });
  await get('download by ?t= without cookie', `/g/api/shared/s1?t=${token}`);
  await api('missing shared file', '/g/api/shared/zz');

  const post = (label: string, body: unknown) => api(label, '/g/api/offers', { method: 'POST', body: typeof body === 'string' ? body : JSON.stringify(body), headers: { 'content-type': 'application/json' } });
  const put = (label: string, id: string, i: string, offset: string | null, body: string) =>
    api(label, `/g/api/offers/${id}/${i}${offset === null ? '' : `?offset=${offset}`}`, { method: 'PUT', body });
  for (const [label, body] of [
    ['not json', '{'],
    ['empty offer', {}],
    ['not an object', [1]],
    ['climbing name', { files: [{ name: '../x', size: 1 }] }],
    ['negative size', { files: [{ name: 'x', size: -1 }] }],
    ['fractional size', { files: [{ name: 'x', size: 1.5 }] }],
    ['bad type', { files: [{ name: 'x', size: 1, type: ' x' }] }],
    ['bad thumb', { files: [{ name: 'x', size: 1, thumb: 'data:image/gif;base64,AA' }] }],
    ['partial area', { files: [{ name: '.MeshDrop-Partial/a', size: 1 }] }],
    ['file and folder', { files: [{ name: 'a', size: 1 }, { name: 'A/b', size: 1 }] }],
    ['text not a string', { text: 5 }],
  ] as [string, unknown][])
    await post(label, body);

  const o1 = await post('offer', { files: [{ name: 'a.txt', size: 11, type: 'text/plain', thumb: PNG }, { name: 'dir/b.bin', size: 0 }], text: 'hello there' });
  const id1 = t.name((o1.json as { id: string }).id, 'offer');
  t.note('offer events', x.events());
  t.note('pending', x.pending());
  await api('status pending', `/g/api/offers/${id1}`);
  await put('write before accept', id1, '0', '0', 'hello');
  await x.accept(id1);
  await api('status accepted', `/g/api/offers/${id1}`);
  await put('wrong offset', id1, '0', '5', 'hello');
  await put('first slice', id1, '0', '0', 'hello');
  await put('missing offset is 0', id1, '0', null, 'x');
  await put('last slice', id1, '0', '5', ' world');
  t.note('landing events', x.events());
  await api('status done', `/g/api/offers/${id1}`);
  await put('repeated last slice', id1, '0', '5', ' world');
  await put('no such file', id1, '9', '0', 'x');
  await put('file index not a number', id1, 'x', '0', 'x');
  await put('offset not a number', id1, '0', 'abc', 'x');
  await api('no such offer', '/g/api/offers/nope');

  const o2 = await post('second offer', { files: [{ name: 'c.bin', size: 3 }] });
  const id2 = t.name((o2.json as { id: string }).id, 'offer');
  await x.accept(id2);
  await put('more than declared', id2, '0', '0', 'abcd');
  await x.reject(id2);
  await put('after reject', id2, '0', '0', 'abc');
  await api('status rejected', `/g/api/offers/${id2}`);
  t.note('reject events', x.events());

  const ids: string[] = [];
  for (let i = 0; i < 4; i++) ids.push(t.name(((await post(`pending ${i}`, { text: `t${i}` })).json as { id: string }).id, 'offer'));
  await post('one too many', { text: 'x' });
  for (const id of ids) await x.reject(id);
  t.note('many events', x.events());

  const o3 = await post('same name again', { files: [{ name: 'a.txt', size: 3 }] });
  const id3 = t.name((o3.json as { id: string }).id, 'offer');
  await x.accept(id3);
  await put('second a.txt', id3, '0', '0', 'abc');
  t.note('rename events', x.events());

  await x.end();
  await api('session after end', '/g/api/session');
  await get('page after end', `/g/${token}`);
  const short = t.name(await x.open(30), 'token');
  await sleep(80);
  await get('page after ttl', `/g/${short}`);
  t.note('inbox', tree(join(x.dir, 'inbox')));
  t.note('partial left', tree(join(x.dir, 'partial')));
  return t.log;
}

async function roomScenario(x: Side): Promise<unknown[]> {
  const t = new Transcript(x.dir);
  const get = (label: string, path: string, init: RequestInit = {}) => fetch(`${x.base}${path}`, init).then((r) => t.http(label, r));
  await get('no room', `/r/${'B'.repeat(22)}`);
  const room = t.name(await x.roomOpen('Party <3'), 'room');
  await get('board', `/r/${room}`);
  await get('script', '/r/app.js');
  await get('style', '/r/app.css');
  await get('other token', `/r/${'B'.repeat(22)}`);
  await get('posts', `/r/api/${room}/posts`);
  await get('post without header', `/r/api/${room}/posts?name=a.txt&by=Ann`, { method: 'POST', body: 'x' });
  const p1 = await get('post photo', `/r/api/${room}/posts?name=pic.PNG&by=Ann`, { method: 'POST', body: 'png bytes', headers: { 'x-room': '1' } });
  const id1 = t.name((p1.json as { id: string }).id, 'post');
  const p2 = await get('post odd name', `/r/api/${room}/posts?name=${encodeURIComponent('..\u0001evil/\\x ')}&by=%20%20`, { method: 'POST', body: '', headers: { 'x-room': '1' } });
  t.name((p2.json as { id: string }).id, 'post');
  const p3 = await get('post no name', `/r/api/${room}/posts`, { method: 'POST', body: 'zzz', headers: { 'x-room': '1' } });
  t.name((p3.json as { id: string }).id, 'post');
  writeFileSync(join(x.dir, 'host.txt'), 'from the host');
  await x.roomAdd(join(x.dir, 'host.txt'), 'notes ünïcode.txt');
  const list = await get('posts after', `/r/api/${room}/posts`);
  for (const p of (list.json as { posts: { id: string }[] }).posts) t.name(p.id, 'post');
  await get('photo inline', `/r/api/${room}/posts/${id1}?inline=1`);
  await get('photo download', `/r/api/${room}/posts/${id1}`);
  await get('missing post', `/r/api/${room}/posts/AAAAAAAAAAAA`);
  await get('bad route', `/r/api/${room}/nope`);
  t.note('room events', x.events());
  await x.roomClose();
  await get('after close', `/r/${room}`);
  t.note('room files left', tree(join(x.dir, 'rooms')));
  return t.log;
}

describe.skipIf(!have)('Rust guest server', () => {
  it('embeds the same pages as the TypeScript engine', () => {
    const pages = rust<Record<string, { html: string; js: string; css: string }>>('pages');
    expect(pages.guest).toEqual({ ...GUEST_PAGE });
    expect(pages.room).toEqual({ ...ROOM_PAGE });
    expect(pages.link).toEqual({ ...LINK_PAGE });
    expect(pages.watch).toEqual({ html: WATCH_PAGE.html, js: WATCH_PAGE.js, css: WATCH_PAGE.css });
  });

  it('answers a guest link conversation exactly as the TypeScript server', async () => {
    const want = await guestScenario(await tsSide());
    const got = await guestScenario(await rustSide());
    expect(want.length).toBeGreaterThan(60);
    expect(JSON.stringify(want)).toContain('a (1).txt');
    for (let i = 0; i < Math.max(want.length, got.length); i++) expect(got[i], JSON.stringify((want[i] as { label: string })?.label)).toEqual(want[i]);
  });

  it('runs a room exactly as the TypeScript server', async () => {
    const want = await roomScenario(await tsSide());
    const got = await roomScenario(await rustSide());
    expect(want.length).toBeGreaterThan(15);
    expect(JSON.stringify(want)).toContain('"by":"Host"');
    for (let i = 0; i < Math.max(want.length, got.length); i++) expect(got[i], JSON.stringify((want[i] as { label: string })?.label)).toEqual(want[i]);
  });

  it('uploads a 9 MiB file in slices and resumes after a cut', async () => {
    const x = await rustSide();
    const token = await x.open();
    const first = await fetch(`${x.base}/g/${token}`);
    const cookie = (first.headers.get('set-cookie') ?? '').split(';')[0]!;
    const h = { 'x-guest-token': token, cookie };
    const data = Buffer.alloc(9 * 1024 * 1024 + 3, 0);
    for (let i = 0; i < data.length; i++) data[i] = (i * 31) & 0xff;
    const { id } = (await (await fetch(`${x.base}/g/api/offers`, { method: 'POST', headers: h, body: JSON.stringify({ files: [{ name: 'big.bin', size: data.length }] }) })).json()) as { id: string };
    await x.accept(id);
    const slice = 4 * 1024 * 1024;
    expect((await fetch(`${x.base}/g/api/offers/${id}/0?offset=0`, { method: 'PUT', headers: h, body: Buffer.alloc(slice + 1) })).status).toBe(413);
    let at = 0;
    while (at < data.length) {
      const r = await fetch(`${x.base}/g/api/offers/${id}/0?offset=${at}`, { method: 'PUT', headers: h, body: data.subarray(at, at + slice) });
      at = ((await r.json()) as { received: number }).received;
    }
    expect(readFileSync(join(x.dir, 'inbox', 'big.bin')).equals(data)).toBe(true);
  });
});
