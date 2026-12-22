// The saved Google Drive queue: the Rust core (packages/core-rs/src/drive_queue.rs) and its TypeScript
// fallback do the same, and the records the app holds are the ones that are saved.
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { DriveQueue, TsQueue, tsAfter, tsFolderAfter, type ChangeArgs, type Ended } from '../src/main/gdrive-queue.ts';
import { GDriveManager, type GDriveTransfer } from '../src/main/gdrive.ts';

let dir = '';
let now = 1_000_000;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), 'mdrop-queue-'));
  now = 1_000_000;
  vi.spyOn(Date, 'now').mockImplementation(() => now);
});
afterEach(() => {
  vi.restoreAllMocks();
  rmSync(dir, { recursive: true, force: true });
});

/** The same numbers every run. */
const random = (seed: number) => (n: number) => {
  seed = (seed * 1103515245 + 12345) % 2147483648;
  return Math.floor((seed / 2147483648) * n);
};
const MESSAGES = ['Upload failed (403)', 'network: gone', 'Drive failed (503)', 'Quota (5000)', 'Token has been revoked.', 'read ECONNRESET'];
const make = (r: (n: number) => number, id: string): GDriveTransfer => ({
  id, batchId: `b${r(4)}`, batchName: 'x', direction: r(4) ? 'upload' : 'download', localPath: `/x/${id}`, driveId: 'd', fileName: id, totalBytes: r(9e6), doneBytes: 0, deleteLocalAfter: false,
  status: (['active', 'active', 'paused', 'failed', 'completed'] as const)[r(5)]!, speedBps: r(1000) / 7, message: MESSAGES[r(6)]!, updatedAt: 1,
  ...(r(2) ? { uploadLane: 'small' as const } : {}), ...(r(3) ? {} : { retryAt: now + r(90_000) }), ...(r(3) ? {} : { batchRootLocal: `/root${r(3)}` }),
});
const change = (r: (n: number) => number, ids: string[]): ChangeArgs => {
  const id = ids[r(ids.length)] ?? 'none';
  const batch = `b${r(5)}`;
  const scope = [{ id }, { batch }, {}][r(3)]!;
  const running = ids.filter(() => r(6) === 0);
  return [
    { what: 'pause' as const, ...scope }, { what: 'resume' as const, ...scope }, { what: 'resume' as const, batch }, { what: 'priority' as const, batch, priority: r(3) - 1, running },
    { what: 'priority' as const, batch, priority: 1, running }, { what: 'remove' as const, id }, { what: 'restore' as const, missing: [`/root${r(3)}`] },
    { what: 'clear' as const, batch, direction: 'upload' as const }, r(8) ? { what: 'pause' as const, id } : { what: 'cancel' as const, batch, meta: { n: r(100) } },
    r(8) ? { what: 'resume' as const, id } : { what: 'forget' as const, batch, meta: {} },
  ][r(10)]!;
};

describe.skipIf(engineKind() !== 'rust')('the core and the fallback', () => {
  it('change, pick and save the same', () => {
    const r = random(7);
    const [core, ts] = [new DriveQueue(join(dir, 'core.sqlite3')), new TsQueue(join(dir, 'ts.sqlite3'))];
    let next = 0;
    let effects = 0;
    for (let step = 0; step < 400; step++) {
      now += r(20_000);
      if (step % 8 === 0) {
        const fresh = Array.from({ length: 6 }, () => make(r, `t${next++}`));
        core.write(fresh, [], { step });
        ts.write(fresh, [], { step }, false);
      }
      const ids = ts.load<object>()!.transfers.map((t) => t.id);
      const args = change(r, ids);
      const [a, b] = [core.change(args), ts.change(args)];
      const sorted = (c: typeof a) => ({ changes: c.changes.map((x) => ({ ...x, ids: [...x.ids].sort() })), removed: [...c.removed].sort(), yield: [...c.yield].sort() });
      expect(sorted(a), JSON.stringify(args)).toEqual(sorted(b));
      effects += Number(a.changes.length + a.removed.length > 0);
      expect(core.load(), JSON.stringify(args)).toEqual(ts.load());
      const pick = { now, running: ids.filter(() => r(5) === 0), large: 1 + r(4), small: 1 + r(4) };
      const [p, q] = [core.pick(pick), ts.pick(pick)];
      expect([p.start, p.next ?? null]).toEqual([q.start, q.next ?? null]);
    }
    expect(effects).toBeGreaterThan(200);
  });

  it('say the same about a transfer that ended', () => {
    const queue = new DriveQueue(join(dir, 'q.sqlite3'));
    const errors: Ended['error'][] = [
      undefined, { message: 'later', wait: true }, { message: 'x', network: true }, ...MESSAGES.map((message) => ({ message })), ...['ENOENT', 'EIO', 'ENOSPC', 'EACCES'].map((code) => ({ message: `${code}: no`, code })),
    ];
    for (const direction of ['upload', 'download'] as const) {
      for (const message of ['Uploading', 'Waiting for source file — retrying automatically']) {
        for (const error of errors) expect(queue.after({ direction, message, error })).toEqual(tsAfter({ direction, message, error }, now));
      }
    }
  });
});

describe.skipIf(engineKind() !== 'rust')('a folder that could not be made ready', () => {
  it('is tried again at the same time by both', () => {
    const queue = new DriveQueue(join(dir, 'q.sqlite3'));
    for (const message of [...MESSAGES, 'User Rate Limit Exceeded', 'rate-limit', 'rateLimitExceeded', 'rate  limit', 'Quota exceeded', 'separate']) {
      for (const [attempts, wait, network] of [[0, false, false], [2, true, false], [7, false, true]] as const) {
        const ended = { attempts, message, wait, network };
        expect(queue.folderAfter(ended), message).toEqual(tsFolderAfter(ended, now));
      }
    }
  });
});

it('the app holds what is saved, whatever is changed', () => {
  const drive = new GDriveManager(dir);
  const inner = drive as unknown as { pumpQueue: () => void; addTransfers: (t: GDriveTransfer[]) => void; state: { transfers: GDriveTransfer[] }; runningIds: Set<string> };
  inner.pumpQueue = () => {};
  const r = random(3);
  inner.addTransfers(Array.from({ length: 60 }, (_, i) => make(r, `t${i}`)));
  const saved = () => new DriveQueue(join(dir, 'gdrive-queue.sqlite3')).load<object>()!.transfers;
  const steps: Array<() => unknown> = [
    () => drive.pauseTransfer('t3'), () => drive.resumeTransfer('t3'), () => drive.setBatchPriority('b2', 1), () => drive.pauseBatch('b2'), () => drive.setBatchPriority('b1', 1), () => drive.resumeBatch('b2'),
    () => drive.setBatchPriority('b2', -1), () => drive.pauseAllTransfers(), () => drive.removeTransfer('t9'), () => drive.resumeAllTransfers(), () => drive.clearCompleted('upload', 'b0'), () => drive.cancelBatch('b1'),
    () => drive.removeUploadBatch('b3'), () => drive.clearCompleted(), () => drive.cancelAllTransfers(),
  ];
  for (const step of steps) {
    now += 1000;
    const { revision } = drive.getPublicState();
    step();
    expect(inner.state.transfers, step.toString()).toEqual(saved());
    // the window's copy, updated by what changed since, holds the same records
    expect(drive.getPublicState(revision).transfers.every((t) => inner.state.transfers.includes(t))).toBe(true);
  }
  expect(inner.state.transfers).toEqual([]);
  drive.stop();
});

it('a batch that was grouped at the start can be paused after it', () => {
  const file = join(dir, 'gdrive-queue.sqlite3');
  const old = { ...make(random(1), 'old'), batchId: 'old', status: 'active', direction: 'upload', localPath: '/music/a.mp3', retryAt: undefined } as unknown as GDriveTransfer;
  new DriveQueue(file).write([old], [], { config: {} });
  const drive = new GDriveManager(dir);
  const [t] = drive.getPublicState().transfers;
  expect(t!.batchId).toBe('legacy-dir:/music');
  drive.pauseBatch(t!.batchId);
  expect(drive.getPublicState().transfers[0]!.status).toBe('paused');
  drive.stop();
});
