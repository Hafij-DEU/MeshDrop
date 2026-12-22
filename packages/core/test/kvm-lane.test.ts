import { createSocket } from 'node:dgram';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { afterAll, describe, expect, it } from 'vitest';
import { createEngine } from '../src/engine-select.ts';
import type { LaneOptions } from '../src/kvm/lane.ts';
import { rustCoreAvailable, type RustEngine } from '../src/rust-engine.ts';
import { DIR_BACK, DIR_DRIVE, LaneDrive, T_ACK, T_EVENTS, T_INFO, T_MOVE, T_PING, T_PONG, moveBody, open, seal } from '../src/kvm/lane.ts';

const vectors = JSON.parse(readFileSync(join(import.meta.dirname, '../../../protocol/vectors/kvm-lane.json'), 'utf8')) as {
  key: string;
  packets: { dir: number; type: number; seq: string; body: string; packet: string }[];
};

describe('kvm lane crypto', () => {
  it('matches the vectors both engines test against', () => {
    const key = Buffer.from(vectors.key, 'hex');
    for (const v of vectors.packets) {
      const pkt = seal(key, v.dir, v.type, BigInt(v.seq), Buffer.from(v.body, 'hex'));
      expect(pkt.toString('hex')).toBe(v.packet);
      const o = open(key, v.dir, pkt)!;
      expect(o.type).toBe(v.type);
      expect(o.body.toString('hex')).toBe(v.body);
    }
  });

  it('rejects a wrong direction, a wrong key and a flipped bit', () => {
    const key = Buffer.alloc(32, 7);
    const pkt = seal(key, DIR_DRIVE, T_MOVE, 5n, moveBody(10, 20));
    expect(open(key, DIR_DRIVE, pkt)).not.toBeNull();
    expect(open(key, DIR_BACK, pkt)).toBeNull();
    expect(open(Buffer.alloc(32, 8), DIR_DRIVE, pkt)).toBeNull();
    const bad = Buffer.from(pkt);
    bad[3] = T_EVENTS; // the header is authenticated
    expect(open(key, DIR_DRIVE, bad)).toBeNull();
  });
});

/** A driven side in a few lines: applies events in order once, acknowledges, answers pings. */
function fakeDriven(key: Buffer) {
  const sock = createSocket('udp4');
  let seq = 0n;
  let lastIn = 0n;
  let applied = 0;
  const moves: [number, number][] = [];
  const events: unknown[] = [];
  let dropNextEvents = 0;
  const reply = (type: number, body: Buffer, port: number, host: string) => {
    seq += 1n;
    sock.send(seal(key, DIR_BACK, type, seq, body), port, host);
  };
  sock.on('message', (m, r) => {
    const p = open(key, DIR_DRIVE, m);
    if (!p || p.seq <= lastIn) return;
    lastIn = p.seq;
    if (p.type === T_MOVE) moves.push([p.body.readFloatBE(0), p.body.readFloatBE(4)]);
    else if (p.type === T_PING) {
      reply(T_PONG, Buffer.alloc(0), r.port, r.address);
      reply(T_INFO, Buffer.from(JSON.stringify({ w: 1080, h: 2400, rot: 0 })), r.port, r.address);
    } else if (p.type === T_EVENTS) {
      if (dropNextEvents > 0) {
        dropNextEvents--;
        return;
      }
      const { n, e } = JSON.parse(p.body.toString()) as { n: number; e: unknown[] };
      e.forEach((ev, i) => {
        if (n + i === applied + 1) {
          events.push(ev);
          applied++;
        }
      });
      const ack = Buffer.alloc(8);
      ack.writeBigUInt64BE(BigInt(applied));
      reply(T_ACK, ack, r.port, r.address);
    }
  });
  return {
    sock,
    moves,
    events,
    drop(n: number) {
      dropNextEvents = n;
    },
    port: () => new Promise<number>((res) => sock.bind(0, '127.0.0.1', () => res(sock.address().port))),
  };
}

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

// the lane in this process (kvm/lane.ts) and in the Rust core (kvm_lane.rs), against the same fake phone
let core: RustEngine | null = null;
const home = mkdtempSync(join(tmpdir(), 'md-lane-'));
afterAll(async () => {
  await core?.stop();
  rmSync(home, { recursive: true, force: true });
});
type Opened = { move(x: number, y: number): void; event(e: unknown): void; pending(): unknown[]; close(): void; alive: boolean };
const IMPLS: [string, (o: LaneOptions) => Promise<Opened>][] = [
  ['TypeScript', async (o) => new LaneDrive(o)],
  ...(rustCoreAvailable()
    ? [
        [
          'Rust core',
          async (o: LaneOptions) => {
            core ??= (await createEngine({ home, inbox: join(home, 'inbox'), port: 0, alias: 'pc', discovery: false, autoResume: false, guest: false, localsend: false, hub: { ingressPort: 0 } }, 'rust')) as unknown as RustEngine;
            return core.openLane(o);
          },
        ] as [string, (o: LaneOptions) => Promise<Opened>],
      ]
    : []),
];

describe.each(IMPLS)('LaneDrive (%s)', (_impl, openLane) => {
  it('sends moves, delivers events in order through loss, and hears the screen size', async () => {
    const key = LaneDrive.newKey();
    const d = fakeDriven(key);
    const port = await d.port();
    let info: unknown = null;
    const lane = await openLane({ host: '127.0.0.1', port, key, onInfo: (i) => (info = i) });
    lane.move(100, 200);
    d.drop(2); // the first two EVENTS packets are lost: the resend timer covers them
    lane.event({ t: 'btn', b: 1, d: true, x: 100, y: 200 });
    lane.event({ t: 'btn', b: 1, d: false, x: 100, y: 200 });
    lane.event({ t: 'key', k: 30, d: true, m: 0 });
    await wait(200);
    expect(d.moves[0]).toEqual([100, 200]);
    expect(d.moves.length).toBe(3); // the move and its two repeats
    expect(d.events).toEqual([
      { t: 'btn', b: 1, d: true, x: 100, y: 200 },
      { t: 'btn', b: 1, d: false, x: 100, y: 200 },
      { t: 'key', k: 30, d: true, m: 0 },
    ]);
    expect(lane.pending()).toEqual([]);
    expect(lane.alive).toBe(true);
    expect(info).toEqual({ w: 1080, h: 2400, rot: 0 });
    lane.close();
    d.sock.close();
  });

  it('reports a dead lane when nothing answers', async () => {
    const key = LaneDrive.newKey();
    const quiet = createSocket('udp4');
    const port = await new Promise<number>((res) => quiet.bind(0, '127.0.0.1', () => res(quiet.address().port)));
    let dead = false;
    const lane = await openLane({ host: '127.0.0.1', port, key, onDead: () => (dead = true) });
    lane.event({ t: 'key', k: 30, d: true, m: 0 });
    await wait(4800);
    expect(dead).toBe(true);
    expect(lane.pending()).toHaveLength(1);
    quiet.close();
  }, 8000);
});
