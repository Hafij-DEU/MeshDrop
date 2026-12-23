// The switch gate (CORE_RUST_PLAN.md Phase 6): the TypeScript engine and the Rust engine talk to each
// other in both directions. Send, resume, pair (by address and by link), join, relay through the hub,
// held files, and LocalSend. Run without MESHDROP_ENGINE: this file picks each engine itself.
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { createEngine, type EngineKind } from '../src/engine-select.ts';
import type { Engine, EngineEvent, EngineOptions } from '../src/engine.ts';
import { lsRegister } from '../src/localsend/client.ts';

const sha = (b: Buffer) => createHash('sha256').update(b).digest('hex');
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until(cond: () => boolean, ms = 15_000): Promise<void> {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error('condition not met in time');
    await sleep(25);
  }
}
const freePort = () =>
  new Promise<number>((ok) => {
    const s = createServer().listen(0, '127.0.0.1', () => {
      const p = (s.address() as { port: number }).port;
      s.close(() => ok(p));
    });
  });

const tmps: string[] = [];
const engines: Engine[] = [];
function tmp(prefix = 'md-interop-'): string {
  const d = mkdtempSync(join(tmpdir(), prefix));
  tmps.push(d);
  return d;
}
afterEach(async () => {
  for (const e of engines.splice(0)) await e.stop();
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true, maxRetries: 5 }); // on Windows a file just closed may still be busy
});

interface Dev {
  kind: EngineKind;
  e: Engine;
  home: string;
  inbox: string;
  events: EngineEvent[];
}

async function make(kind: EngineKind, extra: Partial<EngineOptions> = {}, start = true): Promise<Dev> {
  const home = extra.home ?? tmp('md-home-');
  const inbox = extra.inbox ?? join(home, 'inbox');
  const e = await createEngine(
    {
      home, inbox, port: 0, alias: `${kind}-dev`, discovery: false, autoResume: false, guest: false, localsend: false,
      hub: { ingressPort: 0 }, hubBackoffMs: [50, 100], allowLoopbackHubUrls: true, ...extra,
    },
    kind,
  );
  engines.push(e);
  const events: EngineEvent[] = [];
  e.on('event', (ev: EngineEvent) => events.push(ev));
  if (start) await e.start();
  return { kind, e, home, inbox, events };
}

const other = (k: EngineKind): EngineKind => (k === 'ts' ? 'rust' : 'ts');

describe.each([
  ['ts', 'rust'],
  ['rust', 'ts'],
] as [EngineKind, EngineKind][])('%s sends to %s', (from, to) => {
  it('pair by address both ways, then send files and text', async () => {
    const a = await make(from);
    const b = await make(to);
    await a.e.pairManual('127.0.0.1', b.e.port, 'bee');
    await b.e.pairManual('127.0.0.1', a.e.port, 'ay');
    expect(a.e.trust.isTrusted(b.e.identity.deviceId)).toBe(true);
    expect(b.e.trust.isTrusted(a.e.identity.deviceId)).toBe(true);
    const dir = tmp();
    const big = randomBytes(3 * 1024 * 1024 + 17);
    writeFileSync(join(dir, 'big.bin'), big);
    writeFileSync(join(dir, 'small.txt'), 'hello across engines');
    const [r] = await a.e.send([b.e.identity.deviceId], [
      { kind: 'file', srcPath: join(dir, 'big.bin') },
      { kind: 'file', srcPath: join(dir, 'small.txt') },
      { kind: 'text', text: 'a note' },
    ]);
    expect(r).toMatchObject({ deviceId: b.e.identity.deviceId, status: 'done' });
    expect(sha(readFileSync(join(b.inbox, 'big.bin')))).toBe(sha(big));
    expect(readFileSync(join(b.inbox, 'small.txt'), 'utf8')).toBe('hello across engines');
    await until(() => b.events.some((x) => x.source === 'receiver' && x.type === 'received'));
    expect(b.events.find((x) => x.source === 'receiver' && x.type === 'received')).toMatchObject({ text: 'a note' });
    // and the clipboard flag survives
    const [c] = await a.e.sendClipboard([b.e.identity.deviceId], 'clip');
    expect(c).toMatchObject({ status: 'done' });
    await until(() => b.events.some((x) => x.source === 'receiver' && x.type === 'received' && (x as { clipboard?: boolean }).clipboard === true));
  }, 60_000);

  it('pair by link: the link maker trusts the scanner and the scanner trusts it', async () => {
    const pc = await make(to);
    const phone = await make(from);
    const { uri } = pc.e.createPairLink();
    const t = await phone.e.pairByLink(uri);
    expect(t.deviceId).toBe(pc.e.identity.deviceId);
    await until(() => pc.e.trust.isTrusted(phone.e.identity.deviceId));
    const f = join(tmp(), 'linked.txt');
    writeFileSync(f, 'paired by link');
    const [r] = await phone.e.send([pc.e.identity.deviceId], [{ kind: 'file', srcPath: f }]);
    expect(r).toMatchObject({ status: 'done' });
    expect(readFileSync(join(pc.inbox, 'linked.txt'), 'utf8')).toBe('paired by link');
  }, 30_000);

  it('resume: a send stopped part-way finishes from a new engine on the same home', async () => {
    const a = await make(from);
    const b = await make(to);
    await a.e.pairManual('127.0.0.1', b.e.port, 'bee');
    await b.e.pairManual('127.0.0.1', a.e.port, 'ay');
    const data = randomBytes(40 * 1024 * 1024);
    const src = join(tmp(), 'forty.bin');
    writeFileSync(src, data);
    let stopping: Promise<void> | undefined;
    a.e.on('event', (ev: EngineEvent) => {
      if (ev.source === 'sender' && ev.type === 'progress' && !stopping) stopping = a.e.stop();
    });
    const res = await a.e.send([b.e.identity.deviceId], [{ kind: 'file', srcPath: src }]);
    await stopping;
    expect(res[0]).toMatchObject({ status: 'cancelled', sessionId: expect.any(String) });
    expect(readdirSync(join(a.home, 'outbox'))).toContain(`${res[0]!.sessionId}.json`);
    // the same home, the same engine kind: what the receiver already has is not sent again
    const a2 = await make(from, { home: a.home });
    const resumed = await a2.e.resumePending();
    expect(resumed).toEqual([{ deviceId: b.e.identity.deviceId, status: 'done', sessionId: res[0]!.sessionId }]);
    expect(sha(readFileSync(join(b.inbox, 'forty.bin')))).toBe(sha(data));
  }, 60_000);

  it('resume across engines: a send stopped on one engine is finished by the other on the same home', async () => {
    const a = await make(from);
    const b = await make(to);
    await a.e.pairManual('127.0.0.1', b.e.port, 'bee');
    await b.e.pairManual('127.0.0.1', a.e.port, 'ay');
    const data = randomBytes(40 * 1024 * 1024);
    const src = join(tmp(), 'switch.bin');
    writeFileSync(src, data);
    let stopping: Promise<void> | undefined;
    a.e.on('event', (ev: EngineEvent) => {
      if (ev.source === 'sender' && ev.type === 'progress' && !stopping) stopping = a.e.stop();
    });
    const res = await a.e.send([b.e.identity.deviceId], [{ kind: 'file', srcPath: src }]);
    await stopping;
    expect(res[0]).toMatchObject({ status: 'cancelled' });
    // the app switched engines between runs: the outbox and the manual address carry over
    const a2 = await make(other(from), { home: a.home });
    expect(a2.e.identity.deviceId).toBe(a.e.identity.deviceId);
    const resumed = await a2.e.resumePending();
    expect(resumed).toEqual([{ deviceId: b.e.identity.deviceId, status: 'done', sessionId: res[0]!.sessionId }]);
    expect(sha(readFileSync(join(b.inbox, 'switch.bin')))).toBe(sha(data));
  }, 60_000);

  it('join a hub of the other engine, relay through it, and fetch a held file', async () => {
    const hIngress = await freePort();
    const H = await make(to, { alias: 'hub', hub: { ingressPort: hIngress } }, false);
    await H.e.hubInit([]);
    await H.e.start();
    await H.e.setHubUrls([`ws://127.0.0.1:${hIngress}/mesh/v1/hub`]);
    // no LAN addresses: members can only reach each other through the hub
    const A = await make(from, { alias: 'a', lanAddrs: () => [] });
    const bHome = tmp('md-home-');
    let B = await make(to, { alias: 'b', home: bHome, lanAddrs: () => [] });
    expect(await A.e.join(H.e.createInvite().uri)).toBe('member');
    expect(await B.e.join(H.e.createInvite().uri)).toBe('member');
    await until(() => [H, A, B].every((x) => x.e.members().length === 3) && A.e.hubStatus().online && B.e.hubStatus().online);

    const f1 = join(tmp(), 'relayed.txt');
    writeFileSync(f1, 'through the hub '.repeat(4000));
    const [r1] = await A.e.send([B.e.identity.deviceId], [{ kind: 'file', srcPath: f1 }]);
    expect(r1, JSON.stringify(r1)).toMatchObject({ status: 'done' });
    expect(readFileSync(join(B.inbox, 'relayed.txt'), 'utf8')).toBe(readFileSync(f1, 'utf8'));
    const f2 = join(tmp(), 'back.txt');
    writeFileSync(f2, 'and back');
    const [r2] = await B.e.send([A.e.identity.deviceId], [{ kind: 'file', srcPath: f2 }]);
    expect(r2, JSON.stringify(r2)).toMatchObject({ status: 'done' });
    expect(readFileSync(join(A.inbox, 'back.txt'), 'utf8')).toBe('and back');

    // B away: the hub holds A's send until B is back
    const bId = B.e.identity.deviceId;
    await B.e.stop();
    await until(() => A.e.devices().find((d) => d.deviceId === bId)?.reach === 'offline');
    const f3 = join(tmp(), 'held.txt');
    writeFileSync(f3, 'kept by the hub');
    const [r3] = await A.e.send([bId], [{ kind: 'file', srcPath: f3 }]);
    expect(r3, JSON.stringify(r3)).toMatchObject({ status: 'held' });
    B = await make(to, { alias: 'b', home: bHome, inbox: B.inbox, lanAddrs: () => [] });
    await until(() => existsSync(join(B.inbox, 'held.txt')), 20_000);
    expect(readFileSync(join(B.inbox, 'held.txt'), 'utf8')).toBe('kept by the hub');
  }, 90_000);

  it('LocalSend: each engine sends to the other over the LocalSend protocol', async () => {
    const A = await make(from, { localsend: { port: 0, answerTimeoutMs: 5000 } });
    const B = await make(to, { localsend: { port: 0, answerTimeoutMs: 5000 } });
    type Ls = { lsPort: number; lsSelf(): Record<string, unknown> & { fingerprint: string } };
    const peerOf = (d: Dev) => {
      const l = d.e as unknown as Ls;
      return { alias: d.e.alias, fingerprint: l.lsSelf().fingerprint, host: '127.0.0.1', port: l.lsPort, protocol: 'https' as const, lastSeen: Date.now() };
    };
    const selfOf = (d: Dev) => {
      const l = d.e as unknown as Ls;
      return { ...l.lsSelf(), port: l.lsPort } as never;
    };
    // each announces itself to the other (what the multicast announce leads to)
    expect(await lsRegister(peerOf(A), selfOf(B))).toBe(true);
    expect(await lsRegister(peerOf(B), selfOf(A))).toBe(true);
    await until(() => A.e.devices().some((d) => d.deviceId === B.e.identity.deviceId && d.role === 'localsend'));
    await until(() => B.e.devices().some((d) => d.deviceId === A.e.identity.deviceId && d.role === 'localsend'));

    const go = async (src: Dev, dst: Dev, name: string, body: string) => {
      writeFileSync(join(src.home, name), body);
      const sending = src.e.localsendSend(dst.e.identity.deviceId, { paths: [join(src.home, name)], text: `note ${name}` });
      await until(() => dst.e.guestState().offers.length > 0);
      const offer = dst.e.guestState().offers[0]!;
      expect(offer).toMatchObject({ via: 'localsend', files: [{ name, size: body.length }] });
      await dst.e.guestAccept(offer.id);
      await sending;
      expect(readFileSync(join(dst.inbox, name), 'utf8')).toBe(body);
    };
    await go(A, B, 'there.txt', 'over LocalSend');
    await go(B, A, 'back-again.txt', 'and back over LocalSend');
  }, 60_000);
});
