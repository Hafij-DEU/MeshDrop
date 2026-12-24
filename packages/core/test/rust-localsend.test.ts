// Phase 5 (CORE_RUST_PLAN.md): LocalSend v2 across engines. The Rust receiver answers the protocol
// as the TypeScript one does and takes files from the TypeScript sender; the Rust sender delivers to
// the TypeScript receiver and refuses a wrong certificate or plain HTTP before sending anything; both
// parse announces alike and find each other by multicast. Skipped until the addon is built.
import { execFile } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, request, type Server } from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { loadOrCreateIdentity } from '../src/identity.ts';
import { lsSend } from '../src/localsend/client.ts';
import { LocalSendDiscovery, parseAnnounce, type LsPeerInfo } from '../src/localsend/discovery.ts';
import { LocalSendReceiver, type LsEvent, type LsInfo } from '../src/localsend/server.ts';
import { serverTlsOptions } from '../src/tls.ts';
import { multicastIt, probeLoopbackMulticast } from './multicast.ts';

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

const closers: (() => void)[] = [];
afterEach(() => {
  for (const c of closers.splice(0).reverse()) c();
});
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-rls-'));
  closers.push(() => rmSync(d, { recursive: true, force: true }));
  return d;
};
const until = async (f: () => boolean, ms = 4000) => {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error('condition not met in time');
    await new Promise((r) => setTimeout(r, 15));
  }
};

const me: LsInfo = { alias: 'Reefora Drop PC', version: '2.0', deviceModel: 'Linux', deviceType: 'desktop', fingerprint: 'a'.repeat(64), port: 53317, protocol: 'https', download: false };
const sender = { alias: 'Pixel <b>', version: '2.0', deviceModel: 'Pixel 8', deviceType: 'mobile', fingerprint: 'f'.repeat(64), port: 53317, protocol: 'https', download: false };

/** A LocalSend sender written from the protocol text (no client certificate, self-signed server). */
function call(port: number, method: string, path: string, body?: Buffer | string): Promise<{ status: number; json: unknown }> {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port, method, path, rejectUnauthorized: false, headers: body ? { 'content-type': 'application/json' } : {} }, (res) => {
      let b = '';
      res.on('data', (c) => (b += c));
      res.on('end', () => resolve({ status: res.statusCode ?? 0, json: b ? JSON.parse(b) : undefined }));
    });
    req.on('error', reject);
    req.end(body);
  });
}

interface Pending { id: string; alias: string; files: { name: string; size: number }[]; text?: string }
async function rustReceiver(answerTimeoutMs = 5000) {
  const d = tmp();
  const dir = join(d, 'home');
  const id = await loadOrCreateIdentity(dir);
  const r = rust<{ handle: number; port: number }>('lsServe', { dir, partial: join(d, 'partial'), inbox: join(d, 'inbox'), answerTimeoutMs, self: { alias: 'My PC', version: '2.0', deviceModel: 'Linux', deviceType: 'desktop', port: 53317, protocol: 'https', download: false } });
  const events: LsEvent[] = [];
  const api = {
    d, id, port: r.port,
    pending: () => rust<Pending[]>('lsCall', { handle: r.handle, call: 'pending' }),
    accept: (x: string) => rust('lsCall', { handle: r.handle, call: 'accept', id: x }),
    reject: (x: string) => rust('lsCall', { handle: r.handle, call: 'reject', id: x }),
    events: () => (events.push(...rust<LsEvent[]>('lsCall', { handle: r.handle, call: 'events' })), events),
    peer: (): LsPeerInfo => ({ alias: 'My PC', fingerprint: id.deviceId, host: '127.0.0.1', port: r.port, protocol: 'https', lastSeen: Date.now() }),
  };
  return api;
}

async function tsReceiver() {
  const d = tmp();
  const id = await loadOrCreateIdentity(join(d, 'home'));
  const events: LsEvent[] = [];
  const r = new LocalSendReceiver({ self: () => ({ ...me, alias: 'Other', fingerprint: id.deviceId }), partialDir: join(d, 'p'), inboxRoot: join(d, 'inbox'), onEvent: (e) => events.push(e), answerTimeoutMs: 3000 });
  const seen = { requests: 0 };
  const s: Server = createServer({ ...serverTlsOptions(id), requestCert: false }, (q, a) => (seen.requests++, void r.handle(q, a)));
  await new Promise<void>((ok) => s.listen(0, '127.0.0.1', () => ok()));
  closers.push(() => s.close());
  const peer: LsPeerInfo = { alias: 'Other', fingerprint: id.deviceId, host: '127.0.0.1', port: (s.address() as { port: number }).port, protocol: 'https', lastSeen: Date.now() };
  return { d, r, peer, seen, events };
}

describe.skipIf(!have)('Rust LocalSend receiver', () => {
  it('answers info/register, waits for Accept, then takes the uploads', async () => {
    const r = await rustReceiver();
    expect((await call(r.port, 'GET', '/api/localsend/v2/info')).json).toMatchObject({ alias: 'My PC', fingerprint: r.id.deviceId });
    expect((await call(r.port, 'POST', '/api/localsend/v2/register', JSON.stringify(sender))).json).toMatchObject({ alias: 'My PC' });
    expect(r.events()[0]).toMatchObject({ type: 'register', info: { alias: 'Pixel <b>' }, address: '127.0.0.1' });
    const prep = call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { a: { id: 'a', fileName: 'photo.jpg', size: 5, fileType: 'image/jpeg' }, b: { id: 'b', fileName: 'empty.txt', size: 0, fileType: 'application/octet-stream' } } }));
    await until(() => r.pending().length === 1);
    expect(r.pending()[0]).toMatchObject({ alias: 'Pixel <b>', files: [{ name: 'photo.jpg', size: 5 }, { name: 'empty.txt', size: 0 }] });
    expect((await call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { x: { id: 'x', fileName: 'x', size: 1, fileType: 'a/b' } } }))).status).toBe(409);
    r.accept(r.pending()[0]!.id);
    const p = (await prep) as { status: number; json: { sessionId: string; files: Record<string, string> } };
    expect(p.status).toBe(200);
    expect(Object.keys(p.json.files)).toEqual(['a']);
    expect((await call(r.port, 'POST', `/api/localsend/v2/upload?sessionId=${p.json.sessionId}&fileId=a&token=wrong`, 'hello')).status).toBe(403);
    expect((await call(r.port, 'POST', `/api/localsend/v2/upload?sessionId=${p.json.sessionId}&fileId=a&token=${p.json.files.a}`, 'hello')).status).toBe(200);
    expect(readFileSync(join(r.d, 'inbox', 'photo.jpg'), 'utf8')).toBe('hello');
    expect(existsSync(join(r.d, 'inbox', 'empty.txt'))).toBe(true);
    const last = r.events().at(-1) as { type: string; files: string[] };
    expect(last.type).toBe('received');
    expect(last.files.sort()).toEqual([join(r.d, 'inbox', 'empty.txt'), join(r.d, 'inbox', 'photo.jpg')]);
  });

  it('takes a message from its preview without an upload (204)', async () => {
    const r = await rustReceiver();
    const prep = call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { m: { id: 'm', fileName: 'msg.txt', size: 5, fileType: 'text/plain', preview: 'hi pc' } } }));
    await until(() => r.pending().length === 1);
    expect(r.pending()[0]).toMatchObject({ files: [], text: 'hi pc' });
    r.accept(r.pending()[0]!.id);
    expect((await prep).status).toBe(204);
    expect(r.events().at(-1)).toMatchObject({ type: 'received', files: [], text: 'hi pc' });
  });

  it('a decline, a timeout, too much data and a hostile name all store nothing', async () => {
    const r = await rustReceiver(300);
    const prep = call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { a: { id: 'a', fileName: 'a.bin', size: 1, fileType: 'x/y' } } }));
    await until(() => r.pending().length === 1);
    r.reject(r.pending()[0]!.id);
    expect((await prep).status).toBe(403);
    expect((await call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { a: { id: 'a', fileName: 'late.bin', size: 1, fileType: 'x/y' } } }))).status).toBe(403);
    expect((await call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { a: { id: 'a', fileName: '../evil', size: 1, fileType: 'x/y' } } }))).status).toBe(400);
    const big = call(r.port, 'POST', '/api/localsend/v2/prepare-upload', JSON.stringify({ info: sender, files: { a: { id: 'a', fileName: 'small.bin', size: 2, fileType: 'x/y' } } }));
    await until(() => r.pending().length === 1);
    r.accept(r.pending()[0]!.id);
    const p = (await big) as { json: { sessionId: string; files: Record<string, string> } };
    expect((await call(r.port, 'POST', `/api/localsend/v2/upload?sessionId=${p.json.sessionId}&fileId=a&token=${p.json.files.a}`, 'too long')).status).toBe(400);
    expect(existsSync(join(r.d, 'inbox')) ? readdirSync(join(r.d, 'inbox')) : []).toEqual([]);
    expect(r.events().map((e) => e.type)).toContain('rejected');
  });

  it('a sender that gives up while waiting frees the session', async () => {
    const r = await rustReceiver(10_000);
    const req = request({ host: '127.0.0.1', port: r.port, method: 'POST', path: '/api/localsend/v2/prepare-upload', rejectUnauthorized: false, headers: { 'content-type': 'application/json' } });
    req.on('error', () => {});
    req.end(JSON.stringify({ info: sender, files: { a: { id: 'a', fileName: 'a.bin', size: 1, fileType: 'x/y' } } }));
    await until(() => r.pending().length === 1);
    req.destroy();
    await until(() => r.pending().length === 0);
    // the session goes first, the event once its partial folder is removed (as in TypeScript)
    await until(() => r.events().some((e) => (e as { type?: string }).type === 'rejected'));
    expect(r.events().at(-1)).toMatchObject({ type: 'rejected' });
  });

  it('takes files and a note from the TypeScript sender; the name of an existing file is kept', async () => {
    const r = await rustReceiver();
    const src = tmp();
    writeFileSync(join(src, 'a.txt'), 'hello localsend');
    writeFileSync(join(src, 'big.bin'), Buffer.alloc(3 * 1024 * 1024 + 5, 7));
    const auto = setInterval(() => {
      const p = r.pending()[0];
      if (p) r.accept(p.id);
    }, 20);
    closers.push(() => clearInterval(auto));
    await lsSend(r.peer(), me, { paths: [join(src, 'a.txt'), join(src, 'big.bin')], text: 'and a note' });
    await lsSend(r.peer(), me, { paths: [join(src, 'a.txt')] });
    clearInterval(auto);
    expect(readFileSync(join(r.d, 'inbox', 'a.txt'), 'utf8')).toBe('hello localsend');
    expect(readFileSync(join(r.d, 'inbox', 'a (1).txt'), 'utf8')).toBe('hello localsend');
    expect(readFileSync(join(r.d, 'inbox', 'big.bin')).length).toBe(3 * 1024 * 1024 + 5);
    expect(r.events().find((e) => e.type === 'received' && (e as { text?: string }).text === 'and a note')).toBeTruthy();
  });
});

describe.skipIf(!have)('Rust LocalSend sender', () => {
  it('sends files and a message to the TypeScript receiver after it accepts; reports a decline', async () => {
    const { d, r, peer, events } = await tsReceiver();
    writeFileSync(join(d, 'a.txt'), 'hello from rust');
    const auto = setInterval(() => r.pending()[0] && r.accept(r.pending()[0]!.id), 20);
    closers.push(() => clearInterval(auto));
    await rustChild('lsSend', { peer, self: me, paths: [join(d, 'a.txt')], text: 'and a note' });
    expect(readFileSync(join(d, 'inbox', 'a.txt'), 'utf8')).toBe('hello from rust');
    expect(events.find((e) => e.type === 'received')).toMatchObject({ text: 'and a note', from: { alias: 'Reefora Drop PC' } });
    clearInterval(auto);
    const no = setInterval(() => r.pending()[0] && r.reject(r.pending()[0]!.id), 20);
    closers.push(() => clearInterval(no));
    await expect(rustChild('lsSend', { peer, self: me, paths: [], text: 'hi' })).rejects.toThrow(/^declined/);
  });

  it('refuses a device whose certificate is not the announced fingerprint, before any request', async () => {
    const { peer, r, seen } = await tsReceiver();
    await expect(rustChild('lsSend', { peer: { ...peer, fingerprint: 'b'.repeat(64) }, self: me, paths: [], text: 'secret note' })).rejects.toThrow(/^fingerprint/);
    await new Promise((ok) => setTimeout(ok, 100));
    expect(seen.requests).toBe(0);
    expect(r.pending()).toEqual([]);
  });

  it('refuses a device with LocalSend encryption turned off (plain HTTP)', async () => {
    const { peer, seen } = await tsReceiver();
    await expect(rustChild('lsSend', { peer: { ...peer, protocol: 'http' }, self: me, paths: [], text: 'x' })).rejects.toThrow(/^insecure/);
    expect(seen.requests).toBe(0);
  });

  it('registers with the TypeScript receiver', async () => {
    const { peer, events } = await tsReceiver();
    expect(await rustChild<boolean>('lsRegister', { peer, self: me })).toBe(true);
    expect(events[0]).toMatchObject({ type: 'register', info: { alias: 'Reefora Drop PC' } });
  });
});

describe.skipIf(!have)('Rust LocalSend discovery', () => {
  it('parses announces as the TypeScript engine does', () => {
    const samples = [
      JSON.stringify({ alias: 'Phone', version: '2.1', fingerprint: 'x', port: 53317, protocol: 'https', announce: true, deviceModel: 'Pixel' }),
      JSON.stringify({ alias: 'Old', version: '2', fingerprint: 'y', announcement: true, deviceType: 'mobile', protocol: 'http', port: 70000 }),
      JSON.stringify({ alias: 'x'.repeat(129), version: '2.0', fingerprint: 'z' }),
      JSON.stringify({ alias: 'NoAnnounce', version: '2.0', fingerprint: 'w', port: 1.5, deviceModel: '' }),
      '{"alias":"x","version":"1.0","fingerprint":"y"}',
      'not json',
    ];
    for (const m of samples) expect(rust('lsParseAnnounce', { msg: m, host: '192.168.1.9', now: 5 })).toEqual(parseAnnounce(m, '192.168.1.9', 5));
  });

  let mc = false;
  beforeAll(async () => {
    mc = await probeLoopbackMulticast(53397, '224.0.0.167');
  });
  multicastIt(() => mc)('a Rust and a TypeScript peer find each other by multicast and register', async () => {
    const tsSeen: string[] = [];
    const ts = new LocalSendDiscovery({ self: () => ({ ...me, fingerprint: 'T'.repeat(64), alias: 'TS' }), port: 53396, iface: '127.0.0.1', register: async (p) => (tsSeen.push(p.alias), false) });
    ts.start();
    closers.push(() => ts.stop());
    await new Promise((r) => setTimeout(r, 100));
    const h = rust<number>('lsDiscoveryStart', { self: { ...me, fingerprint: 'R'.repeat(64), alias: 'Rust' }, port: 53396, iface: '127.0.0.1' });
    closers.push(() => rust('lsDiscoveryCall', { handle: h, call: 'stop' }));
    await until(() => !!ts.peer('R'.repeat(64)) && rust<{ alias: string }[]>('lsDiscoveryCall', { handle: h, call: 'peers' }).some((p) => p.alias === 'TS'));
    expect(ts.peer('R'.repeat(64))).toMatchObject({ alias: 'Rust', host: '127.0.0.1' });
    expect(tsSeen).toContain('Rust');
  });
});
