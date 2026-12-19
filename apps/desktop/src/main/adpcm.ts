import { spawn } from 'node:child_process';
import dgram from 'node:dgram';
import { existsSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { Duplex, PassThrough, Transform, Writable } from 'node:stream';

// The encoders run in Rust (meshdrop-helper adpcm-send / adpcm-encode) when the helper is there;
// the TypeScript ones below are the fallback and give the same bytes.

// Standard IMA-ADPCM step and index tables (zero-latency 4:1 stereo compression: 1536 kbps -> 384 kbps).
const INDEX_TABLE = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const STEP_TABLE = [
  7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
  118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
  1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
  6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
  32767,
];

function encodeSample(sample: number, pred: number, idx: number): [number, number, number] {
  let step = STEP_TABLE[idx];
  let diff = sample - pred;
  let code = 0;
  if (diff < 0) {
    code = 8;
    diff = -diff;
  }
  let delta = step >> 3;
  if (diff >= step) { code |= 4; diff -= step; delta += step; }
  step >>= 1;
  if (diff >= step) { code |= 2; diff -= step; delta += step; }
  step >>= 1;
  if (diff >= step) { code |= 1; delta += step; }
  pred = (code & 8) ? pred - delta : pred + delta;
  if (pred > 32767) pred = 32767;
  else if (pred < -32768) pred = -32768;
  idx += INDEX_TABLE[code];
  if (idx < 0) idx = 0;
  else if (idx > 88) idx = 88;
  return [code, pred, idx];
}

/** Encodes stereo s16le PCM (4 bytes/frame) into stereo IMA-ADPCM (1 byte/frame: low nibble = L, high nibble = R). */
export function adpcmEncoder(): Transform {
  let predL = 0;
  let idxL = 0;
  let predR = 0;
  let idxR = 0;
  let carry = Buffer.alloc(0);

  return new Transform({
    readableHighWaterMark: 1024,
    writableHighWaterMark: 4096,
    transform(chunk: Buffer, _enc, done) {
      const buf = carry.length ? Buffer.concat([carry, chunk]) : chunk;
      const frames = Math.floor(buf.length / 4);
      const out = Buffer.allocUnsafe(frames);
      for (let i = 0; i < frames; i++) {
        const l = buf.readInt16LE(i * 4);
        const r = buf.readInt16LE(i * 4 + 2);
        let codeL: number, codeR: number;
        [codeL, predL, idxL] = encodeSample(l, predL, idxL);
        [codeR, predR, idxR] = encodeSample(r, predR, idxR);
        out[i] = (codeL & 0x0f) | ((codeR & 0x0f) << 4);
      }
      const rem = buf.length - frames * 4;
      carry = rem > 0 ? Buffer.from(buf.subarray(frames * 4)) : Buffer.alloc(0);
      done(null, frames > 0 ? out : undefined);
    },
  });
}

/**
 * Self-synced 5 ms block IMA-ADPCM over UDP (zero TCP bufferbloat, 0 ms codec lookahead).
 * Packet format: [predL:i16le, idxL:u8, predR:i16le, idxR:u8, 240 bytes ADPCM] = 246 bytes / 5 ms (~394 kbps).
 */
export function adpcmUdpSender(host: string, port: number, opts?: { onBytes?: (n: number) => void }): { sink: Writable; stop: () => void } {
  const ip = host.startsWith('::ffff:') ? host.slice(7) : host;
  const BLOCK_FRAMES = 240; // 5 ms at 48 kHz
  const BLOCK_PCM_BYTES = BLOCK_FRAMES * 4;
  const sock = dgram.createSocket('udp4');
  let closed = false;
  let predL = 0;
  let idxL = 0;
  let predR = 0;
  let idxR = 0;
  let carry = Buffer.alloc(0);

  const sink = new Writable({
    highWaterMark: BLOCK_PCM_BYTES * 2,
    write(chunk: Buffer, _enc, done) {
      if (closed) { done(); return; }
      const buf = carry.length ? Buffer.concat([carry, chunk]) : chunk;
      let off = 0;
      while (off + BLOCK_PCM_BYTES <= buf.length) {
        const pkt = Buffer.allocUnsafe(6 + BLOCK_FRAMES);
        pkt.writeInt16LE(predL, 0);
        pkt[2] = idxL;
        pkt.writeInt16LE(predR, 3);
        pkt[5] = idxR;
        for (let i = 0; i < BLOCK_FRAMES; i++) {
          const l = buf.readInt16LE(off + i * 4);
          const r = buf.readInt16LE(off + i * 4 + 2);
          let codeL: number, codeR: number;
          [codeL, predL, idxL] = encodeSample(l, predL, idxL);
          [codeR, predR, idxR] = encodeSample(r, predR, idxR);
          pkt[6 + i] = (codeL & 0x0f) | ((codeR & 0x0f) << 4);
        }
        if (!closed) {
          sock.send(pkt, port, ip);
          opts?.onBytes?.(pkt.length);
        }
        off += BLOCK_PCM_BYTES;
      }
      const rem = buf.length - off;
      carry = rem > 0 ? Buffer.from(buf.subarray(off)) : Buffer.alloc(0);
      done();
    },
  });

  const stop = () => {
    if (closed) return;
    closed = true;
    try { sock.close(); } catch { /* ignore */ }
  };

  return { sink, stop };
}

/** The Rust helper, if it is there. */
const rust = (helper?: string): helper is string => Boolean(helper && existsSync(helper));

/** ADPCM over UDP from the Rust helper (with DSCP 46 when `qos`), or the TypeScript sender without it. */
export function adpcmSender(
  helper: string | undefined,
  host: string,
  port: number,
  opts: { qos?: boolean; onBytes?: (n: number) => void } = {},
): { sink: Writable; stop: () => void } {
  if (!rust(helper)) return adpcmUdpSender(host, port, opts);
  const p = spawn(helper, ['adpcm-send', host, String(port), ...(opts.qos ? ['--qos'] : [])], { stdio: ['pipe', 'pipe', 'ignore'] });
  p.stdin.on('error', () => undefined);
  p.on('error', () => undefined);
  // one line a second: the bytes sent, for the bitrate meter
  createInterface({ input: p.stdout }).on('line', (l) => opts.onBytes?.(Number(l) || 0));
  return {
    sink: p.stdin,
    stop: () => {
      try { p.kill(); } catch { /* gone */ }
    },
  };
}

/** PCM in, ADPCM out: the Rust helper, or the TypeScript encoder without it. */
export function adpcmEncoderFor(helper?: string): Duplex {
  if (!rust(helper)) return adpcmEncoder();
  const p = spawn(helper, ['adpcm-encode'], { stdio: ['pipe', 'pipe', 'ignore'] });
  const out = new PassThrough({ highWaterMark: 1024 });
  p.stdout.pipe(out);
  p.stdin.on('error', () => undefined);
  const d = Duplex.from({ writable: p.stdin, readable: out } as unknown as Parameters<typeof Duplex.from>[0]);
  p.on('error', (e) => d.destroy(e));
  d.on('close', () => p.kill());
  return d;
}
