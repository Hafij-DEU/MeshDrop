// Phase 5 (CORE_RUST_PLAN.md): Bluetooth links across engines. A Rust btmux link and a TypeScript one
// talk over a TCP connection standing in for RFCOMM: streams tunnel both ways to the far mesh port,
// flow control holds 4 MiB, a reset ends one stream only, and protocol errors close the link. Then the
// Rust link manager and the TypeScript one find, dial and keep links to each other over a TCP stand-in
// radio. Skipped until the addon is built.
import { createHash, randomBytes } from 'node:crypto';
import { existsSync } from 'node:fs';
import { createServer, connect, type Server, type Socket } from 'node:net';
import { join } from 'node:path';
import type { Duplex } from 'node:stream';
import { afterEach, describe, expect, it } from 'vitest';
import { BtLinks, type BtPlatform } from '../src/bt/links.ts';
import { BtLink, FT, Mux, encodeFrame } from '../src/bt/mux.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

const A = 'a'.repeat(64);
const B = 'b'.repeat(64);
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
const sha = (b: Buffer) => createHash('sha256').update(b).digest('hex');
const until = async (f: () => boolean, ms = 8000) => {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error('condition not met in time');
    await sleep(15);
  }
};

const closers: (() => void)[] = [];
afterEach(() => {
  for (const c of closers.splice(0).reverse()) {
    try {
      c();
    } catch {
      /* already gone */
    }
  }
});

async function server(handler: (s: Socket) => void): Promise<Server> {
  const srv = createServer({ allowHalfOpen: true }, (s) => {
    s.on('error', () => {});
    handler(s);
  });
  await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
  closers.push(() => srv.close());
  return srv;
}
const portOf = (s: Server) => (s.address() as { port: number }).port;
function dial(port: number): Promise<Socket> {
  return new Promise((resolve, reject) => {
    const s = connect({ host: '127.0.0.1', port, allowHalfOpen: true }, () => resolve(s));
    s.on('error', reject);
  });
}
const readAll = (s: Socket) =>
  new Promise<Buffer>((r) => {
    const got: Buffer[] = [];
    s.on('data', (d: Buffer) => got.push(d));
    s.on('end', () => r(Buffer.concat(got)));
  });

interface RState { peer: string | null; ports: { normal: number; priority: number } | null; streams: number; closed: boolean; error: string | null }
function rustLink(args: Record<string, unknown>) {
  const { handle, port } = rust<{ handle: number; port: number }>('btLink', args);
  const call = <T>(c: string, x: Record<string, unknown> = {}) => rust<T>('btLinkCall', { handle, call: c, ...x });
  closers.push(() => call('close'));
  return { port, state: () => call<RState | null>('state'), call };
}

/** A Rust link (dialler, id A) and a TypeScript link (id B) on one TCP connection. */
async function pair(rustMesh: number, tsMesh: number) {
  let ts!: BtLink;
  const srv = await server((s) => {
    s.setNoDelay(true);
    ts = new BtLink(s, { dialer: false, selfId: B, meshPort: () => tsMesh });
    closers.push(() => ts.close());
  });
  const r = rustLink({ selfId: A, dialer: true, meshPort: rustMesh, connect: portOf(srv) });
  await until(() => !!r.state()?.peer && !!ts);
  expect(r.state()!.peer).toBe(B);
  expect(await ts.ready).toBe(A);
  return { r, ts };
}

// its waits allow 8 s: the test must not be cut before them when many suites run at once
describe.skipIf(!have)('Rust btmux link ↔ TypeScript btmux link', { timeout: 20_000 }, () => {
  it('tunnels streams both ways to the far side mesh port', async () => {
    const echo = await server((s) => s.pipe(s));
    const { r, ts } = await pair(portOf(echo), portOf(echo));
    // into the Rust link (odd ids), out at the TypeScript side's mesh port
    const s1 = await dial(r.state()!.ports!.normal);
    s1.end('hello from the rust side');
    expect((await readAll(s1)).toString()).toBe('hello from the rust side');
    // into the TypeScript link (even ids), out at the Rust side's mesh port
    const s2 = await dial(ts.ports!.priority);
    s2.end('and back from typescript');
    expect((await readAll(s2)).toString()).toBe('and back from typescript');
    await until(() => r.state()!.streams === 0 && ts.streams === 0);
  });

  it('moves 4 MiB both ways intact under flow control', async () => {
    const data = randomBytes(4 * 1024 * 1024);
    const seen: string[] = [];
    const stub = await server((s) => {
      const h = createHash('sha256');
      s.on('data', (d: Buffer) => h.update(d));
      s.on('end', () => {
        seen.push(h.digest('hex'));
        s.end(data);
      });
    });
    const { r, ts } = await pair(portOf(stub), portOf(stub));
    const [x, y] = await Promise.all([dial(r.state()!.ports!.normal), dial(ts.ports!.normal)]);
    const back = Promise.all([readAll(x), readAll(y)]);
    x.end(data);
    y.end(data);
    const [bx, by] = await back;
    expect(seen).toEqual([sha(data), sha(data)]);
    expect([sha(bx), sha(by)]).toEqual([sha(data), sha(data)]);
  });

  it('a priority stream is not held behind a bulk stream', async () => {
    const order: string[] = [];
    const sink = await server((s) => {
      let first = true;
      s.on('data', (d: Buffer) => {
        if (first) order.push(d.subarray(0, 4).toString());
        first = false;
      });
    });
    const { r } = await pair(1, portOf(sink));
    const bulk = await dial(r.state()!.ports!.normal);
    bulk.write(Buffer.concat([Buffer.from('BULK'), Buffer.alloc(200_000)]));
    const live = await dial(r.state()!.ports!.priority);
    live.write('LIVE');
    await until(() => order.includes('LIVE'));
    bulk.destroy();
    live.destroy();
  });

  it('a local abort resets only that stream', async () => {
    let closed = 0;
    let accepted = 0;
    const stub = await server((s) => {
      accepted++;
      s.on('close', () => closed++);
      s.resume();
    });
    const { r, ts } = await pair(1, portOf(stub));
    const s1 = await dial(r.state()!.ports!.normal);
    const s2 = await dial(r.state()!.ports!.normal);
    s1.write('x');
    s2.write('y');
    await until(() => ts.streams === 2);
    // both mesh connections are up (under load the far side may still be connecting)
    await until(() => accepted === 2);
    s1.resetAndDestroy();
    await until(() => closed === 1);
    await sleep(50);
    expect(closed).toBe(1);
    expect(r.state()!.streams).toBe(1);
    expect(ts.streams).toBe(1);
    s2.destroy();
  });

  it('reports the bytes of a stream the far side has not credited yet', async () => {
    let served: Socket | undefined;
    const stub = await server((s) => {
      served = s;
      s.write(Buffer.alloc(5000));
    });
    let far!: Mux;
    const srv = await server((s) => {
      far = new Mux(s, { dialer: true, selfId: A });
      closers.push(() => far.close());
    });
    const r = rustLink({ selfId: B, dialer: false, meshPort: portOf(stub), connect: portOf(srv) });
    await until(() => !!r.state()?.peer);
    const id = far.open(false);
    await until(() => !!served && r.call<number | null>('backlog', { port: served.remotePort }) === 5000);
    far.credit(id, 2000);
    await until(() => r.call<number | null>('backlog', { port: served!.remotePort }) === 3000);
    expect(r.call('backlog', { port: 1 })).toBeNull();
  });

  it('closes a link that falls silent', async () => {
    const srv = await server(() => {});
    const r = rustLink({ selfId: A, dialer: true, connect: portOf(srv), pingMs: 30 });
    await until(() => !!r.state()?.closed);
    expect(r.state()!.error).toMatch(/silent/);
  });

  it('closes on a bad HELLO, a frame before HELLO, or an OPEN with the wrong id parity', async () => {
    const firsts = [
      [encodeFrame(FT.HELLO, 0, Buffer.from('{"v":1,"id":"nope"}'))],
      [encodeFrame(FT.OPEN, 2, Buffer.from([0]))],
      [encodeFrame(FT.HELLO, 0, Buffer.from(JSON.stringify({ v: 1, id: B }))), encodeFrame(FT.OPEN, 3, Buffer.from([0]))],
    ];
    const want = [/bad HELLO/, /before HELLO/, /bad OPEN/];
    for (let i = 0; i < firsts.length; i++) {
      const srv = await server((s) => {
        for (const f of firsts[i]!) s.write(f);
      });
      const r = rustLink({ selfId: A, dialer: true, connect: portOf(srv) });
      await until(() => !!r.state()?.closed);
      expect(r.state()!.error).toMatch(want[i]!);
    }
  });
});

/** The TypeScript side's radio: addresses map to TCP ports; incoming connections are from `inbound`. */
class TcpRadio implements BtPlatform {
  peers: Record<string, number> = {};
  away = false;
  dialled = 0;
  port = 0;
  #srv: Server | null = null;
  #cb: ((c: Duplex, a: string) => void) | null = null;
  readonly inbound: string;
  constructor(inbound: string) {
    this.inbound = inbound;
  }
  async bind(): Promise<number> {
    this.#srv = createServer((s) => {
      s.setNoDelay(true);
      if (this.#cb) this.#cb(s, this.inbound);
      else s.destroy();
    });
    await new Promise<void>((r) => this.#srv!.listen(0, '127.0.0.1', r));
    closers.push(() => this.#srv?.close());
    this.port = portOf(this.#srv);
    return this.port;
  }
  async bonded() {
    return Object.keys(this.peers).map((address) => ({ address, name: address }));
  }
  async dial(address: string): Promise<Duplex> {
    this.dialled++;
    const port = this.peers[address];
    if (this.away || !port) throw new Error('host is down');
    const s = await dial(port);
    s.setNoDelay(true);
    return s;
  }
  async listen(cb: (c: Duplex, a: string) => void) {
    this.#cb = cb;
  }
  stop() {
    this.#cb = null;
  }
}

const RA = 'AA:AA:AA:AA:AA:AA'; // the Rust device's address
const TB = 'BB:BB:BB:BB:BB:BB'; // the TypeScript device's address

async function managers(o: { rustTrusts?: string[]; tsTick?: boolean; rustMesh?: number; tsMesh?: number; backoffMs?: [number, number] } = {}) {
  const radio = new TcpRadio(RA);
  await radio.bind();
  const { handle, port } = rust<{ handle: number; port: number }>('btLinksStart', {
    selfId: A, trusted: o.rustTrusts ?? [B], onLan: [], meshPort: o.rustMesh ?? 1, inbound: TB, peers: { [TB]: radio.port }, tickMs: 0, connectedDelayMs: 0,
    ...(o.backoffMs ? { backoffMs: o.backoffMs } : {}),
  });
  const call = <T>(c: string, x: Record<string, unknown> = {}) => rust<T>('btLinksCall', { handle, call: c, ...x });
  closers.push(() => call('stop'));
  radio.peers = { [RA]: port };
  const tsEvents: string[] = [];
  const ts = new BtLinks({ platform: radio, selfId: B, meshPort: () => o.tsMesh ?? 1, isTrusted: (id) => id === A, trustedIds: () => [A], onLan: () => false, tickMs: 0, connectedDelayMs: 0 });
  ts.on('up', (id: string) => tsEvents.push(`up ${id.slice(0, 1)}`));
  ts.on('down', (id: string) => tsEvents.push(`down ${id.slice(0, 1)}`));
  await ts.start();
  closers.push(() => ts.stop());
  const events: { type: string; deviceId?: string; ok?: boolean }[] = [];
  const ev = () => (events.push(...call<typeof events>('events')), events);
  return { radio, ts, tsEvents, call, ev, rustPort: port };
}

// its waits allow 8 s: the test must not be cut before them when many suites run at once
describe.skipIf(!have)('Rust link manager ↔ TypeScript link manager', { timeout: 20_000 }, () => {
  it('the Rust side dials the TypeScript side, both keep one link, and streams flow over it', async () => {
    const echo = await server((s) => s.pipe(s));
    const m = await managers({ rustMesh: portOf(echo), tsMesh: portOf(echo) });
    await until(() => m.call<string[]>('linked').includes(B) && m.ts.linked().includes(A));
    // Both sides dial at start: each keeps the link dialled by the lower id (A, the Rust side).
    await sleep(300);
    expect(m.ts.link(A)!.mux.dialer).toBe(false);
    expect(m.ev().filter((e) => e.type === 'up').every((e) => e.deviceId === B)).toBe(true);
    expect(m.call('addressOf', { deviceId: B })).toBe(TB);
    expect(m.ts.addressOf(A)).toBe(RA);
    // the TypeScript side asking for a link gets the one that is up, not a second one
    expect(await m.ts.ensure(A)).toBe(m.ts.link(A));
    const s = await dial(m.call<{ normal: number }>('linkPorts', { deviceId: B }).normal);
    s.end('over the managed link');
    expect((await readAll(s)).toString()).toBe('over the managed link');
    const t = await dial(m.ts.link(A)!.ports!.normal);
    t.end('and the other way');
    expect((await readAll(t)).toString()).toBe('and the other way');
    expect(m.tsEvents.every((e) => e === 'up a')).toBe(true);
  });

  it('an on-demand dial from the TypeScript side reaches the Rust side', async () => {
    const m = await managers();
    await until(() => m.call<string[]>('linked').includes(B));
    m.ts.link(A)!.close();
    await until(() => !m.call<string[]>('linked').includes(B));
    expect(m.ev().map((e) => e.type)).toContain('down');
    const l = await m.ts.ensure(A);
    expect(l?.peerId).toBe(A);
    await until(() => m.call<string[]>('linked').includes(B));
  });

  it('a link whose HELLO names an untrusted device is closed', async () => {
    const m = await managers({ rustTrusts: [] });
    m.call('ensure', { deviceId: B, timeoutMs: 2000 });
    await m.ts.ensure(A, 2000);
    await sleep(200);
    expect(m.call('linked')).toEqual([]);
    expect(m.ts.linked()).toEqual([]);
  });

  it('Wi-Fi only closes the link; the switch back dials again', async () => {
    const m = await managers();
    await until(() => m.call<string[]>('linked').includes(B));
    m.call('setPolicy', { policy: { bluetooth: true, allBluetooth: false, deviceLinks: { [B]: 'wifi' } } });
    expect(m.call('mode', { deviceId: B })).toBe('wifi');
    await until(() => !m.ts.linked().includes(A));
    m.call('setPolicy', { policy: { bluetooth: true, allBluetooth: false, deviceLinks: {} } });
    await until(() => m.call<string[]>('linked').includes(B) && m.ts.linked().includes(A));
  });

  it('backs off after a failed dial', async () => {
    const radio = new TcpRadio(RA);
    await radio.bind();
    const { handle } = rust<{ handle: number }>('btLinksStart', { selfId: A, trusted: [B], onLan: [], inbound: TB, peers: { [TB]: radio.port }, tickMs: 0, backoffMs: [60_000, 60_000] });
    const call = <T>(c: string, x: Record<string, unknown> = {}) => rust<T>('btLinksCall', { handle, call: c, ...x });
    closers.push(() => call('stop'));
    // the TypeScript device has no link manager listening: the dial fails
    await until(() => call<number>('dialled') >= 1);
    await sleep(100);
    const n = call<number>('dialled');
    call('tick');
    await until(() => call<{ type: string }[]>('events').some((e) => e.type === 'ticked'));
    expect(call('dialled')).toBe(n);
  });
});
