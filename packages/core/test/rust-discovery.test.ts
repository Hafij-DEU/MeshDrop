// Phase 3 (CORE_RUST_PLAN.md): LAN discovery in the Rust engine against this one. Both listen on the
// same multicast group over loopback: each must see the other, accept and refuse exactly the same
// announce packets, and probe the other's info endpoint. Skipped until the addon is built, and
// where loopback multicast is unavailable.
import { createHash, randomBytes } from 'node:crypto';
import { createSocket } from 'node:dgram';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { createServer as createHttpsServer, type Server } from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { Discovery, type PeerInfo } from '../src/discovery.ts';
import { loadOrCreateIdentity } from '../src/identity.ts';
import { serverTlsOptions } from '../src/tls.ts';
import { cleanupEngines, makeEngines } from './engines.ts';
import { probeLoopbackMulticast } from './multicast.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);
const GROUP = '224.0.0.168';
const LO = '127.0.0.1';
const hex64 = () => randomBytes(32).toString('hex');
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
let nextPort = 54400 + (process.pid % 50) * 10;
const freshPort = () => nextPort++;

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

interface RustEvents { events: { type: string; peer?: PeerInfo; ok?: boolean; error?: string }[]; peers: PeerInfo[] }

const cleanups: (() => void)[] = [];
const tmps: string[] = [];
afterEach(() => {
  for (const c of cleanups.splice(0)) c();
  cleanupEngines();
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

function rustDiscovery(self: { deviceId: string; alias: string; port: number }, discoveryPort: number, announce = true, ttlMs = 400): number {
  const h = rust<number>('discoveryStart', { ...self, deviceType: 'desktop', discoveryPort, iface: LO, intervalMs: 100, ttlMs, announce });
  cleanups.push(() => rust('discoveryStop', { handle: h }));
  return h;
}

function tsDiscovery(self: { deviceId: string; alias: string; port: number }, port: number, announce = true, ttlMs = 400): Discovery {
  const d = new Discovery({ self: { v: 1, deviceType: 'desktop', ...self }, port, iface: LO, intervalMs: 100, ttlMs, announce });
  cleanups.push(() => d.stop());
  d.start();
  return d;
}

async function until<T>(f: () => T | undefined, ms = 2000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const v = f();
    if (v !== undefined) return v;
    if (Date.now() > end) throw new Error('timed out');
    await sleep(25);
  }
}

let mcast = false;
beforeAll(async () => {
  mcast = have && (await probeLoopbackMulticast(freshPort()));
});

describe.skipIf(!have)('Rust discovery against TypeScript discovery', () => {
  it('each engine hears the other announce, with the packet source as host', async (ctx) => {
    if (!mcast) ctx.skip();
    const port = freshPort();
    const tsSelf = { deviceId: hex64(), alias: 'TS ✓', port: 4001 };
    const rsSelf = { deviceId: hex64(), alias: 'Rust "😀"', port: 4002 };
    const ts = tsDiscovery(tsSelf, port);
    const h = rustDiscovery(rsSelf, port);
    const seenByTs = await until(() => ts.peers().find((p) => p.deviceId === rsSelf.deviceId));
    expect(seenByTs).toMatchObject({ alias: rsSelf.alias, port: 4002, host: LO, deviceType: 'desktop' });
    const seenByRust = await until(() => rust<RustEvents>('discoveryEvents', { handle: h }).peers.find((p) => p.deviceId === tsSelf.deviceId));
    expect(seenByRust).toMatchObject({ alias: tsSelf.alias, port: 4001, host: LO, deviceType: 'desktop' });
    // a peer that stops announcing is lost after the TTL
    ts.stop();
    await until(() => (rust<RustEvents>('discoveryEvents', { handle: h }).peers.some((p) => p.deviceId === tsSelf.deviceId) ? undefined : true), 3000);
  });

  it('both accept and refuse exactly the same announce packets', async (ctx) => {
    if (!mcast) ctx.skip();
    const port = freshPort();
    // a long TTL: under load the first packet must not expire before the tables are compared
    const ts = tsDiscovery({ deviceId: hex64(), alias: 'ts', port: 1 }, port, false, 10_000);
    const h = rustDiscovery({ deviceId: hex64(), alias: 'rs', port: 1 }, port, false, 10_000);
    const base = () => ({ v: 1, deviceId: hex64(), alias: 'x', deviceType: 'desktop', port: 1234 });
    const cases: { id: string; bytes: Buffer }[] = [];
    const add = (o: Record<string, unknown>, raw?: (s: string) => string) => {
      const s = JSON.stringify(o);
      cases.push({ id: String(o.deviceId), bytes: Buffer.from(raw ? raw(s) : s) });
    };
    add(base());
    add({ ...base(), v: 2 });
    add({ ...base(), v: '1' });
    add(base(), (s) => s.replace('"v":1', '"v":1.0'));
    add(base(), (s) => s.replace('"v":1', '"v":1e0'));
    add({ ...base(), alias: 'a'.repeat(64) });
    add({ ...base(), alias: 'a'.repeat(65) });
    add({ ...base(), alias: '😀'.repeat(32) }); // 64 UTF-16 units
    add({ ...base(), alias: '😀'.repeat(32) + 'a' });
    add({ ...base(), alias: 'é'.repeat(64) });
    add(base(), (s) => s.replace('"alias":"x"', '"alias":"\\ud800"'));
    add({ ...base(), alias: 5 });
    add({ ...base(), deviceType: 'mobile' });
    add({ ...base(), deviceType: 'headless' });
    add({ ...base(), deviceType: 'Desktop' });
    add({ ...base(), port: 0 });
    add({ ...base(), port: 65535 });
    add({ ...base(), port: 65536 });
    add({ ...base(), port: 1.5 });
    add({ ...base(), port: '80' });
    add({ ...base(), extra: { nested: [1, 2] } });
    add(base(), (s) => s.replace('{', '{"port":"bad",'));
    add(base(), (s) => s.replace('}', ',"port":"bad"}'));
    add(base(), (s) => ` \n${s}\t `);
    add(base(), (s) => `﻿${s}`);
    add(base(), (s) => `[${s}]`);
    add({ ...base(), deviceId: hex64().toUpperCase() });
    add({ ...base(), padding: 'p'.repeat(900) });
    add({ ...base(), padding: 'p'.repeat(1100) });
    const invalidUtf8 = base();
    cases.push({ id: invalidUtf8.deviceId, bytes: Buffer.concat([Buffer.from(JSON.stringify(invalidUtf8).slice(0, -1) + ',"z":"'), Buffer.from([0xff, 0xfe]), Buffer.from('"}')]) });

    const tx = createSocket({ type: 'udp4', reuseAddr: true });
    await new Promise<void>((r) => tx.bind(0, LO, () => r()));
    tx.setMulticastInterface(LO);
    tx.setMulticastLoopback(true);
    for (const c of cases) await new Promise<void>((r) => tx.send(c.bytes, port, GROUP, () => r()));
    tx.close();
    await sleep(400);
    const want = cases.map((c) => c.id.toLowerCase());
    const tsGot = new Set(ts.peers().map((p) => p.deviceId));
    const rsGot = new Set(rust<RustEvents>('discoveryEvents', { handle: h }).peers.map((p) => p.deviceId));
    const verdict = (got: Set<string>) => want.map((id) => got.has(id));
    expect(verdict(rsGot)).toEqual(verdict(tsGot));
    expect(verdict(tsGot).filter(Boolean).length).toBeGreaterThan(8); // sanity: the valid ones arrived
  });
});

describe.skipIf(!have)('probe across engines', () => {
  const tmp = () => {
    const d = mkdtempSync(join(tmpdir(), 'md-disc-'));
    tmps.push(d);
    return d;
  };

  it('Rust probes a TypeScript receiver; TypeScript probes a Rust receiver', async () => {
    const [eng] = await makeEngines(1);
    const h = rustDiscovery({ deviceId: hex64(), alias: 'rs', port: 1 }, freshPort(), false);
    rust('discoveryProbe', { handle: h, host: LO, port: eng!.port });
    const res = await until(() => rust<RustEvents>('discoveryEvents', { handle: h }).events.find((e) => e.type === 'probe'), 6000);
    expect(res).toEqual({ type: 'probe', ok: true });
    const p = rust<RustEvents>('discoveryEvents', { handle: h }).peers.find((x) => x.deviceId === eng!.id.deviceId);
    expect(p).toMatchObject({ host: LO, port: eng!.port, manual: true, deviceType: 'desktop' });

    const rsDir = tmp();
    const rsId = rust<{ deviceId: string }>('identity', { dir: rsDir });
    const trustFile = join(tmp(), 'trust.json');
    const rxPort = rust<number>('receiverServe', { dir: rsDir, inbox: tmp(), trustFile });
    const ts = new Discovery({ self: { v: 1, deviceId: hex64(), alias: 'ts', deviceType: 'desktop', port: 1 } });
    cleanups.push(() => ts.stop());
    await ts.probe(LO, rxPort);
    expect(ts.peers().find((x) => x.deviceId === rsId.deviceId)).toMatchObject({ host: LO, port: rxPort, manual: true, alias: 'Rust receiver' });
  });

  it('a server whose info lies about its device id is refused with the same message', async () => {
    const id = await loadOrCreateIdentity(tmp());
    const liar: Server = createHttpsServer(serverTlsOptions(id), (_req, res) => {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ v: 1, deviceId: createHash('sha256').update('other').digest('hex'), alias: 'liar', deviceType: 'desktop' }));
    });
    await new Promise<void>((r) => liar.listen(0, LO, () => r()));
    cleanups.push(() => liar.close());
    const port = (liar.address() as { port: number }).port;
    const ts = new Discovery({ self: { v: 1, deviceId: hex64(), alias: 'ts', deviceType: 'desktop', port: 1 } });
    const tsErr = await ts.probe(LO, port).then(() => 'ok', (e: Error) => e.message);
    const h = rustDiscovery({ deviceId: hex64(), alias: 'rs', port: 1 }, freshPort(), false);
    rust('discoveryProbe', { handle: h, host: LO, port });
    const res = await until(() => rust<RustEvents>('discoveryEvents', { handle: h }).events.find((e) => e.type === 'probe'), 6000);
    expect(tsErr).toBe('probe: info deviceId does not match the peer certificate');
    expect(res.error).toBe(tsErr);
  });
});
