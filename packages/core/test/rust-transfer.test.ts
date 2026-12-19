// Phase 2 gate (CORE_RUST_PLAN.md): transfers between the Rust engine and this one, both ways,
// including interrupted sends that resume (in the same engine and across engines), plus a speed
// comparison. The Rust sender runs in a child process (the addon call blocks its thread, and the
// TypeScript receiver needs this process's event loop). Skipped until the addon is built.
import { execFile } from 'node:child_process';
import { createHash, createPublicKey, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { loadOrCreateIdentity } from '../src/identity.ts';
import { Outbox, sendTo, type Target } from '../src/transfer/send.ts';
import { cleanupEngines, makeEngines, tmpDir, writesOf, type Engine } from './engines.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);
const MB = 1024 * 1024;
const sha = (b: Buffer) => createHash('sha256').update(b).digest('hex');

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

interface RustResult { deviceId: string; status: string; sessionId: string; error?: string; ms: number }

/** One Rust `sendFiles` in a child Node process. */
function rustSend(args: Record<string, unknown>): Promise<RustResult> {
  const script = `
    const m = { exports: {} };
    process.dlopen(m, ${JSON.stringify(ADDON)});
    const r = JSON.parse(m.exports.call(process.argv[1]));
    process.stdout.write(JSON.stringify(r));`;
  return new Promise((resolve, reject) => {
    execFile(process.execPath, ['-e', script, JSON.stringify({ op: 'sendFiles', ...args })], { maxBuffer: 1 << 20 }, (err, out) => {
      if (err) return reject(err);
      const r = JSON.parse(out) as { ok: boolean; value?: RustResult; error?: string };
      if (!r.ok) return reject(new Error(r.error));
      resolve(r.value!);
    });
  });
}

/** Uncompressed P-256 point (hex) of a TypeScript identity's key. */
function pointHex(eng: Engine): string {
  const jwk = eng.id.publicKey.export({ format: 'jwk' });
  return '04' + Buffer.from(jwk.x!, 'base64url').toString('hex') + Buffer.from(jwk.y!, 'base64url').toString('hex');
}

/** A Rust identity trusted by `eng`, ready to send to it. */
function rustSenderFor(eng: Engine) {
  const dir = tmpDir('md-rs-');
  const rs = rust<{ deviceId: string; spkiDerHex: string }>('identity', { dir });
  const pem = createPublicKey({ key: Buffer.from(rs.spkiDerHex, 'hex'), format: 'der', type: 'spki' }).export({ type: 'spki', format: 'pem' }) as string;
  eng.trust.add({ deviceId: rs.deviceId, alias: 'Rust sender', publicKeyPem: pem, addedAt: 1 });
  const to = { deviceId: eng.id.deviceId, host: '127.0.0.1', port: eng.port, point: pointHex(eng) };
  // the same device as a TypeScript identity (it reads the identity files Rust wrote)
  return { dir, deviceId: rs.deviceId, to, ts: () => loadOrCreateIdentity(dir) };
}

/** A Rust receiver that trusts the given TypeScript identity. */
function rustReceiver(trusted: { deviceId: string; publicKey: import('node:crypto').KeyObject }) {
  const dir = tmpDir('md-rsrx-');
  const inbox = tmpDir('md-rsin-');
  const rs = rust<{ deviceId: string; spkiDerHex: string }>('identity', { dir });
  const trustFile = join(tmpDir(), 'trust.json');
  rust('trustAdd', { file: trustFile, device: { deviceId: trusted.deviceId, alias: 'peer', publicKeyPem: trusted.publicKey.export({ type: 'spki', format: 'pem' }), addedAt: 1 } });
  const port = rust<number>('receiverServe', { dir, inbox, trustFile });
  const pub = createPublicKey({ key: Buffer.from(rs.spkiDerHex, 'hex'), format: 'der', type: 'spki' });
  const target: Target = { deviceId: rs.deviceId, host: '127.0.0.1', port, publicKey: pub };
  const jwk = pub.export({ format: 'jwk' });
  const point = '04' + Buffer.from(jwk.x!, 'base64url').toString('hex') + Buffer.from(jwk.y!, 'base64url').toString('hex');
  return { target, inbox, port, to: { deviceId: rs.deviceId, host: '127.0.0.1', port, point } };
}

afterEach(() => cleanupEngines());

describe.skipIf(!have)('Rust sender to the TypeScript receiver', () => {
  it('a 1-byte file, an empty file, a folder and a text arrive intact', async () => {
    const [b] = await makeEngines(1);
    const s = rustSenderFor(b!);
    const src = tmpDir();
    writeFileSync(join(src, 'one.bin'), 'x');
    writeFileSync(join(src, 'empty.txt'), '');
    mkdirSync(join(src, 'Album/sub'), { recursive: true });
    writeFileSync(join(src, 'Album/sub/ünï 😀.jpg'), randomBytes(5000));
    mkdirSync(join(src, 'Album/empty'));
    const r = await rustSend({ dir: s.dir, ...s.to, items: [
      { kind: 'file', srcPath: join(src, 'one.bin') },
      { kind: 'file', srcPath: join(src, 'empty.txt') },
      { kind: 'dir', srcPath: join(src, 'Album') },
    ] });
    expect(r).toMatchObject({ status: 'done', deviceId: b!.id.deviceId });
    expect(readFileSync(join(b!.inboxRoot, 'one.bin'), 'utf8')).toBe('x');
    expect(statSync(join(b!.inboxRoot, 'empty.txt')).size).toBe(0);
    expect(readFileSync(join(b!.inboxRoot, 'Album/sub/ünï 😀.jpg'))).toEqual(readFileSync(join(src, 'Album/sub/ünï 😀.jpg')));
    expect(statSync(join(b!.inboxRoot, 'Album/empty')).isDirectory()).toBe(true);
    const received = b!.events.filter((e) => e.type === 'received');
    expect(received).toHaveLength(1);
    expect(received[0]).toMatchObject({ from: s.deviceId, sessionId: r.sessionId });

    const t = await rustSend({ dir: s.dir, ...s.to, items: [{ kind: 'text', text: 'from "rust" ✓' }] });
    expect(t.status).toBe('done');
    expect(b!.events.at(-1)).toMatchObject({ type: 'received', text: 'from "rust" ✓', files: [] });
  });

  it('a 40 MB file arrives with the right hash', async () => {
    const [b] = await makeEngines(1);
    const s = rustSenderFor(b!);
    const data = randomBytes(40 * MB + 77);
    const f = join(tmpDir(), 'big.bin');
    writeFileSync(f, data);
    expect((await rustSend({ dir: s.dir, ...s.to, items: [{ kind: 'file', srcPath: f }] })).status).toBe('done');
    expect(sha(readFileSync(join(b!.inboxRoot, 'big.bin')))).toBe(sha(data));
  }, 60_000);

  it('an interrupted Rust send resumes from its outbox and sends only the missing chunks', async () => {
    const [b] = await makeEngines(1);
    const s = rustSenderFor(b!);
    const data = randomBytes(64 * MB);
    const f = join(tmpDir(), 'resume.bin');
    writeFileSync(f, data);
    const outbox = tmpDir('md-outbox-');
    const first = await rustSend({ dir: s.dir, ...s.to, outbox, concurrency: 1, abortAfterBytes: 20 * MB, items: [{ kind: 'file', srcPath: f }] });
    expect(first.status).toBe('cancelled');
    const before = writesOf(b!, first.sessionId).length;
    expect(before).toBeGreaterThan(0);
    expect(before).toBeLessThan(16);
    const entry = JSON.parse(readFileSync(join(outbox, `${first.sessionId}.json`), 'utf8')) as { lastError: string };
    expect(entry.lastError).toBe('cancelled');
    const second = await rustSend({ dir: s.dir, ...s.to, outbox, items: [{ kind: 'file', srcPath: f }] });
    expect(second).toMatchObject({ status: 'done', sessionId: first.sessionId });
    const idx = writesOf(b!, first.sessionId).map((w) => w.index).sort((x, y) => x - y);
    expect(idx).toEqual(Array.from({ length: 16 }, (_, i) => i)); // every chunk stored exactly once
    expect(sha(readFileSync(join(b!.inboxRoot, 'resume.bin')))).toBe(sha(data));
    expect(existsSync(join(outbox, `${first.sessionId}.json`))).toBe(false);
  }, 60_000);

  it('a send one engine paused, the other engine resumes (shared outbox)', async () => {
    const [b] = await makeEngines(1);
    const s = rustSenderFor(b!);
    const tsId = await s.ts();
    expect(tsId.deviceId).toBe(s.deviceId);
    const target = b!.target();
    const outboxDir = tmpDir('md-outbox-');

    // Rust pauses, TypeScript resumes
    const f1 = join(tmpDir(), 'a.bin');
    const d1 = randomBytes(40 * MB);
    writeFileSync(f1, d1);
    const p1 = await rustSend({ dir: s.dir, ...s.to, outbox: outboxDir, concurrency: 1, abortAfterBytes: 12 * MB, items: [{ kind: 'file', srcPath: f1 }] });
    expect(p1.status).toBe('cancelled');
    const r1 = await sendTo(tsId, target, [{ kind: 'file', srcPath: f1 }], { outbox: new Outbox(outboxDir) });
    expect(r1).toMatchObject({ status: 'done', sessionId: p1.sessionId });
    expect(writesOf(b!, p1.sessionId)).toHaveLength(10);
    expect(sha(readFileSync(join(b!.inboxRoot, 'a.bin')))).toBe(sha(d1));

    // TypeScript pauses, Rust resumes
    const f2 = join(tmpDir(), 'b.bin');
    const d2 = randomBytes(40 * MB);
    writeFileSync(f2, d2);
    const ac = new AbortController();
    const p2 = await sendTo(tsId, target, [{ kind: 'file', srcPath: f2 }], {
      outbox: new Outbox(outboxDir), concurrency: 1, signal: ac.signal,
      onProgress: (p) => { if (p.sent >= 12 * MB) ac.abort(); },
    });
    expect(p2.status).toBe('cancelled');
    const r2 = await rustSend({ dir: s.dir, ...s.to, outbox: outboxDir, items: [{ kind: 'file', srcPath: f2 }] });
    expect(r2).toMatchObject({ status: 'done', sessionId: p2.sessionId });
    expect(writesOf(b!, p2.sessionId)).toHaveLength(10);
    expect(sha(readFileSync(join(b!.inboxRoot, 'b.bin')))).toBe(sha(d2));
  }, 90_000);

  it('a wrong pin fails with pin-mismatch and an untrusted sender gets http-403', async () => {
    const [b, c] = await makeEngines(2);
    const s = rustSenderFor(b!);
    const f = join(tmpDir(), 'x.txt');
    writeFileSync(f, 'x');
    const wrongPin = await rustSend({ dir: s.dir, ...s.to, deviceId: c!.id.deviceId, retryDelaysMs: [], items: [{ kind: 'file', srcPath: f }] });
    expect(wrongPin).toMatchObject({ status: 'failed', error: 'pin-mismatch' });
    const strangerDir = tmpDir('md-rs-');
    rust('identity', { dir: strangerDir });
    const untrusted = await rustSend({ dir: strangerDir, ...s.to, retryDelaysMs: [], items: [{ kind: 'file', srcPath: f }] });
    expect(untrusted).toMatchObject({ status: 'failed', error: 'http-403 untrusted' });
  });
});

describe.skipIf(!have)('transfer speed: the Rust engine is at least as fast', () => {
  const SIZE = Number(process.env.MESHDROP_SPEED_MB ?? 256) * MB;

  it(`${SIZE / MB} MB in each direction`, async () => {
    const [a, b] = await makeEngines(2);
    const f = join(tmpDir(), 'speed.bin');
    writeFileSync(f, randomBytes(SIZE));
    const mbps = (ms: number) => Math.round((SIZE / MB / ms) * 1000);
    const rows: string[] = [];

    let t0 = Date.now();
    expect((await sendTo(a!.id, b!.target(), [{ kind: 'file', srcPath: f }])).status).toBe('done');
    const tsTs = Date.now() - t0;
    rows.push(`TS   -> TS   ${mbps(tsTs)} MB/s`);

    const s = rustSenderFor(b!);
    t0 = Date.now();
    const r = await rustSend({ dir: s.dir, ...s.to, items: [{ kind: 'file', srcPath: f }] });
    expect(r.status).toBe('done');
    const rsTs = Date.now() - t0;
    rows.push(`Rust -> TS   ${mbps(rsTs)} MB/s`);

    const rx = rustReceiver(a!.id);
    t0 = Date.now();
    expect((await sendTo(a!.id, rx.target, [{ kind: 'file', srcPath: f }])).status).toBe('done');
    const tsRs = Date.now() - t0;
    rows.push(`TS   -> Rust ${mbps(tsRs)} MB/s`);

    const s2 = (() => {
      const dir = tmpDir('md-rs-');
      const id = rust<{ deviceId: string; spkiDerHex: string }>('identity', { dir });
      return { dir, id };
    })();
    const rx2 = rustReceiver({ deviceId: s2.id.deviceId, publicKey: createPublicKey({ key: Buffer.from(s2.id.spkiDerHex, 'hex'), format: 'der', type: 'spki' }) });
    t0 = Date.now();
    const rr = await rustSend({ dir: s2.dir, ...rx2.to, items: [{ kind: 'file', srcPath: f }] });
    expect(rr.status).toBe('done');
    const rsRs = Date.now() - t0;
    rows.push(`Rust -> Rust ${mbps(rsRs)} MB/s`);
    console.log(`transfer speed, ${SIZE / MB} MB over loopback:\n  ` + rows.join('\n  '));

    // The gate: an all-Rust transfer is no slower than an all-TypeScript one (10 % noise margin).
    expect(rsRs).toBeLessThanOrEqual(tsTs * 1.1);
  }, 300_000);
});
