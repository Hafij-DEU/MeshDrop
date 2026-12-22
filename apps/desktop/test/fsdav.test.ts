import { mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { createEngine } from '@meshdrop/core/src/engine-select.ts';
import type { Engine } from '@meshdrop/core/src/engine.ts';
import { rustCoreAvailable, type RustEngine } from '@meshdrop/core/src/rust-engine.ts';
import { FsDav } from '../src/main/fsdav.ts';
import { FS_READ, fsReply } from '../src/main/fsshare.ts';

// both servers: the TypeScript one and, once built, the Rust one (meshdrop-helper fsdav)
const HELPER = join(__dirname, '..', 'build', 'meshdrop-helper');
// 'core': the Rust engine's own bridge, over a real mesh link between two paired engines
const IMPLS: [string, string | undefined][] = [
  ['TypeScript', undefined],
  ...(existsSync(HELPER) ? [['Rust helper', HELPER] as [string, string]] : []),
  ...(rustCoreAvailable() ? [['Rust core', 'core'] as [string, string]] : []),
];
const engines: Engine[] = [];

const tmps: string[] = [];
const daves: FsDav[] = [];
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-dav-'));
  tmps.push(d);
  return d;
};
afterEach(async () => {
  for (const d of daves.splice(0)) d.stop();
  for (const e of engines.splice(0)) await e.stop();
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

/** Two paired Rust engines: `b` shares `roots`, and the bridge runs in `a`'s core. */
async function coreBridge(roots: { name: string; dir: string }[], alias: string) {
  const mk = async (name: string) => {
    const home = tmp();
    const e = await createEngine({ home, inbox: join(home, 'inbox'), port: 0, alias: name, discovery: false, autoResume: false, guest: false, localsend: false, hub: { ingressPort: 0 } }, 'rust');
    engines.push(e);
    await e.start();
    return e;
  };
  const a = await mk('ay');
  const b = await mk('bee');
  await a.pairManual('127.0.0.1', b.port, alias);
  await b.pairManual('127.0.0.1', a.port, 'ay');
  b.setAppHandler(async (_peer, msg) => fsReply(true, roots, msg as Record<string, unknown>));
  const dav = new FsDav(async () => { throw new Error('the core must not ask the app'); }, () => [], tmp(), 0, undefined, a as unknown as RustEngine);
  daves.push(dav);
  return dav;
}

async function bridge(dir: string, helper?: string) {
  const roots = [{ name: 'Phone', dir }];
  if (helper === 'core') {
    const base = (await (await coreBridge(roots, 'Redmi Pad')).start()).replace(/^dav:/, 'http:');
    return { base, dev: base + 'Redmi%20Pad/' };
  }
  const dav = new FsDav(async (_id, msg) => fsReply(true, roots, msg), () => [{ deviceId: 'a'.repeat(64), alias: 'Redmi Pad' }], tmp(), 0, helper);
  daves.push(dav);
  const base = (await dav.start()).replace(/^dav:/, 'http:');
  return { base, dev: base + 'Redmi%20Pad/' };
}

describe.each(IMPLS)('Device files WebDAV bridge (%s)', (_impl, helper) => {
  it('lists devices, roots and folders with PROPFIND', async () => {
    const d = tmp();
    writeFileSync(join(d, 'a b.txt'), 'hello');
    const { base, dev } = await bridge(d, helper);
    const top = await (await fetch(base, { method: 'PROPFIND', headers: { Depth: '1' } })).text();
    expect(top).toContain('<D:href>/');
    expect(top).toContain('Redmi%20Pad/</D:href>');
    const r = await fetch(dev + 'Phone/', { method: 'PROPFIND', headers: { Depth: '1' } });
    expect(r.status).toBe(207);
    const x = await r.text();
    expect(x).toContain('Phone/a%20b.txt</D:href>');
    expect(x).toContain('<D:getcontentlength>5</D:getcontentlength>');
    expect((await fetch(base.replace(/\/[0-9a-f]+\/$/, '/nope/'), { method: 'PROPFIND' })).status).toBe(404);
  });

  it('reads with ranges and writes, moves and deletes', async () => {
    const d = tmp();
    const big = Buffer.alloc(FS_READ + 5000, 3);
    big[FS_READ + 1] = 9;
    writeFileSync(join(d, 'big.bin'), big);
    const { dev } = await bridge(d, helper);
    const all = Buffer.from(await (await fetch(dev + 'Phone/big.bin')).arrayBuffer());
    expect(all.equals(big)).toBe(true);
    const part = await fetch(dev + 'Phone/big.bin', { headers: { Range: `bytes=${FS_READ}-${FS_READ + 2}` } });
    expect(part.status).toBe(206);
    expect([...Buffer.from(await part.arrayBuffer())]).toEqual([3, 9, 3]);

    const up = Buffer.alloc(400_000, 1);
    up[399_999] = 2;
    expect((await fetch(dev + 'Phone/up.bin', { method: 'PUT', body: up })).status).toBe(201);
    expect(readFileSync(join(d, 'up.bin')).equals(up)).toBe(true);
    expect((await fetch(dev + 'Phone/New', { method: 'MKCOL' })).status).toBe(201);
    expect((await fetch(dev + 'Phone/up.bin', { method: 'MOVE', headers: { Destination: dev + 'Phone/New/moved.bin' } })).status).toBe(201);
    expect(existsSync(join(d, 'New', 'moved.bin'))).toBe(true);
    expect((await fetch(dev + 'Phone/New', { method: 'DELETE' })).status).toBe(204);
    expect(existsSync(join(d, 'New'))).toBe(false);
    expect((await fetch(dev + 'Phone', { method: 'DELETE' })).status).toBe(405);
  });
});

// the fake slow link sits in the app's send, which the core bridge never uses
describe.each(IMPLS.filter(([, h]) => h !== 'core'))('Device files WebDAV bridge over a slow link (%s)', (_impl, helper) => {
  // a link with 20 to 60 ms of delay per request, answers arriving out of order
  const slow = (dir: string) => {
    const roots = [{ name: 'Phone', dir }];
    let flight = 0;
    let maxFlight = 0;
    const dav = new FsDav(
      async (_id, msg) => {
        flight++;
        maxFlight = Math.max(maxFlight, flight);
        await new Promise((ok) => setTimeout(ok, 20 + Math.random() * 40));
        flight--;
        return fsReply(true, roots, msg);
      },
      () => [{ deviceId: 'a'.repeat(64), alias: 'Pad' }],
      tmp(),
      0,
      helper,
    );
    daves.push(dav);
    return { dav, maxFlight: () => maxFlight };
  };

  it('downloads and uploads big files correctly, with several pieces in flight', async () => {
    const d = tmp();
    const size = FS_READ * 9 + 1234; // a short last piece
    const body = Buffer.alloc(size);
    for (let i = 0; i < size; i++) body[i] = (i * 31 + (i >> 8)) & 255;
    writeFileSync(join(d, 'big.bin'), body);
    const { dav, maxFlight } = slow(d);
    const base = (await dav.start()).replace(/^dav:/, 'http:') + 'Pad/Phone/';

    const t0 = Date.now();
    const got = Buffer.from(await (await fetch(base + 'big.bin')).arrayBuffer());
    const down = Date.now() - t0;
    expect(got.equals(body)).toBe(true);
    if (!process.env.DAV_TIMING) expect(maxFlight()).toBeGreaterThan(1);

    const part = Buffer.from(await (await fetch(base + 'big.bin', { headers: { Range: `bytes=${FS_READ + 5}-${FS_READ * 3 + 9}` } })).arrayBuffer());
    expect(part.equals(body.subarray(FS_READ + 5, FS_READ * 3 + 10))).toBe(true);

    const t1 = Date.now();
    const put = await fetch(base + 'up.bin', { method: 'PUT', body });
    const up = Date.now() - t1;
    expect(put.status).toBe(201);
    expect(readFileSync(join(d, 'up.bin')).equals(body)).toBe(true);
    expect(existsSync(join(d, 'up.bin.meshdrop-part'))).toBe(false);
    if (process.env.DAV_TIMING) writeFileSync(process.env.DAV_TIMING, `${process.env.DAV_WIN} ${down} ${up}\n`, { flag: 'a' });
    console.log(`slow link, ${(size / 1e6).toFixed(1)} MB: download ${down} ms, upload ${up} ms, max in flight ${maxFlight()}`);
    // one piece at a time would need about 10 downloads x 40 ms and 30 uploads x 40 ms of waiting
    expect(down).toBeLessThan(900);
  }, 30_000);
});
