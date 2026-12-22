// The transfer rows of the UI. The Rust core keeps them next to its engine (core-rs/src/book.rs), so progress
// events never reach this process; TsRows does the same for the TypeScript engine.
import type { Engine, EngineEvent } from '@meshdrop/core/src/engine.ts';
import { CHUNK_SIZE } from '@meshdrop/core/src/chunk.ts';
import { coreCall, type RustEngine } from '@meshdrop/core/src/rust-engine.ts';
import type { AppState, TransferView } from '../shared/api.ts';

export interface TransferRows {
  /** From now on `e`'s transfers go in these rows. */
  bind(e: Engine): void;
  /** An engine event (the core has seen its own already). */
  event(ev: EngineEvent): void;
  /** One 'preparing' row per target, tied to this send by `tag`. */
  start(ids: string[], tag: string, files: number, bytes: number): void;
  /** The send of `tag` failed as a whole. */
  fail(tag: string, error: string): void;
  /** A read receipt: whether a row got it for the first time. */
  opened(deviceId: string, sessionId: string): boolean;
  /** `e`'s unfinished sends; the rows follow them (waiting, cancelled). */
  outbox(e: Engine): Promise<AppState['outbox']>;
  /** Newest first. */
  view(): TransferView[];
}

/** `book`: the core's book (HistoryStore.book); undefined without the core. */
export function transferRows(book: number | undefined, name: (id: string) => string): TransferRows {
  return book === undefined ? new TsRows(name) : new CoreRows(book, name);
}

class CoreRows implements TransferRows {
  readonly #book: number;
  readonly #name: (id: string) => string;
  #e: RustEngine | null = null;

  constructor(book: number, name: (id: string) => string) {
    this.#book = book;
    this.#name = name;
  }

  #call<T>(rows: string, args: Record<string, unknown> = {}): T {
    return coreCall<T>('book', { book: this.#book, rows, ...args });
  }

  bind(e: Engine): void {
    this.#e = e as unknown as RustEngine;
    this.#e.bindBook(this.#book);
  }

  event(): void {}

  start(ids: string[], tag: string, files: number, bytes: number): void {
    this.#call('start', { targets: ids.map((deviceId) => ({ deviceId, alias: this.#name(deviceId) })), tag, files, bytes });
  }

  fail(tag: string, error: string): void {
    this.#call('fail', { tag, error });
  }

  opened(deviceId: string, sessionId: string): boolean {
    return this.#call('opened', { deviceId, sessionId });
  }

  async outbox(e: Engine): Promise<AppState['outbox']> {
    return (e as unknown as RustEngine).bookOutbox() as unknown as AppState['outbox'];
  }

  view(): TransferView[] {
    this.#e?.nameBookRows();
    return this.#call('view');
  }
}

const MAX_TRANSFERS = 100;
const RATE_WINDOW_MS = 500;

interface Transfer extends TransferView {
  /** Per-file bytes done (out: plaintext bytes; in: estimated from chunks). */
  done: Map<number, number>;
  sizes: Map<number, number>;
  /** Out: the send()'s tag (`deviceId\0tag`) and the engine session, once known. */
  tagKey?: string;
  sessionId?: string;
  /** Start of the current speed window and the bytes done at that time. */
  rateAt?: number;
  rateSent?: number;
}

class TsRows implements TransferRows {
  readonly #name: (id: string) => string;
  readonly #transfers = new Map<string, Transfer>();
  /** `deviceId\0tag` of a send() → its row; engine sessionId → its row. */
  readonly #byTag = new Map<string, string>();
  readonly #bySession = new Map<string, string>();
  #kept: AppState['outbox'] = [];

  constructor(name: (id: string) => string) {
    this.#name = name;
  }

  bind(): void {}

  event(ev: EngineEvent): void {
    if (ev.source === 'sender') this.#onSender(ev);
    else if (ev.source === 'receiver') this.#onReceiver(ev);
  }

  view(): TransferView[] {
    return [...this.#transfers.values()].reverse().map(({ done: _d, sizes: _s, rateAt: _a, rateSent: _r, tagKey: _t, ...t }) => t);
  }

  start(ids: string[], tag: string, files: number, bytes: number): void {
    const startedAt = Date.now();
    for (const id of ids) {
      const tagKey = `${id}\0${tag}`;
      const t = this.#addTransfer({ key: `${id}:${tag}`, direction: 'out', deviceId: id, alias: this.#name(id), files, bytes, sent: 0, status: 'preparing', startedAt, tagKey });
      this.#byTag.set(tagKey, t.key);
    }
  }

  fail(tag: string, error: string): void {
    for (const t of this.#transfers.values()) {
      if (!t.tagKey?.endsWith(`\0${tag}`) || (t.status !== 'preparing' && t.status !== 'sending')) continue;
      t.status = 'failed';
      t.error = error;
    }
  }

  opened(deviceId: string, sessionId: string): boolean {
    let any = false;
    for (const t of this.#transfers.values()) {
      if (t.direction === 'out' && t.deviceId === deviceId && t.sessionId === sessionId && t.openedAt === undefined) {
        t.openedAt = Date.now();
        any = true;
      }
    }
    return any;
  }

  async outbox(e: Engine): Promise<AppState['outbox']> {
    this.#kept = (await e.listOutbox()).map((o) => ({
      sessionId: o.sessionId, deviceId: o.deviceId, ...(o.alias !== undefined ? { alias: o.alias } : {}), files: o.files, bytes: o.bytes,
      waiting: o.waiting, ...(o.lastError !== undefined && !o.waiting ? { error: o.lastError } : {}),
    }));
    // A failed send the engine kept for auto-resume because the device was away (not one the device
    // answered, e.g. 'http-503 paused') is waiting, not failed. One the owner cancelled stops waiting.
    const waiting = new Set(this.#kept.filter((o) => o.waiting).map((o) => o.sessionId));
    for (const t of this.#transfers.values()) {
      if (t.direction !== 'out' || t.sessionId === undefined) continue;
      if (t.status === 'failed' && waiting.has(t.sessionId) && !/^http-/.test(t.error ?? '')) {
        t.status = 'waiting';
        t.error = `${t.alias} is not reachable now. It gets this when it is back online (or cancel it under Unfinished sends).`;
      } else if (t.status === 'waiting' && !this.#kept.some((o) => o.sessionId === t.sessionId)) {
        t.status = 'failed';
        t.error = 'Send cancelled.';
      }
    }
    return this.#kept;
  }

  #addTransfer(t: Omit<Transfer, 'done' | 'sizes'>, sizes = new Map<number, number>()): Transfer {
    const x: Transfer = { ...t, done: new Map(), sizes };
    this.#transfers.delete(x.key);
    this.#transfers.set(x.key, x);
    while (this.#transfers.size > MAX_TRANSFERS) {
      const old = this.#transfers.get(this.#transfers.keys().next().value!)!;
      this.#transfers.delete(old.key);
      if (old.tagKey !== undefined) this.#byTag.delete(old.tagKey);
      if (old.sessionId !== undefined) this.#bySession.delete(old.sessionId);
    }
    return x;
  }

  #sum(t: Transfer): void {
    let n = 0;
    for (const v of t.done.values()) n += v;
    t.sent = Math.min(n, t.bytes || n);
    // Speed: bytes over windows of at least RATE_WINDOW_MS, smoothed so the time left does not jump.
    const now = Date.now();
    if (t.rateAt === undefined) {
      t.rateAt = now;
      t.rateSent = t.sent;
    } else if (now - t.rateAt >= RATE_WINDOW_MS) {
      const r = ((t.sent - (t.rateSent ?? 0)) * 1000) / (now - t.rateAt);
      t.bytesPerSec = t.bytesPerSec === undefined ? r : 0.7 * t.bytesPerSec + 0.3 * r;
      t.rateAt = now;
      t.rateSent = t.sent;
    }
  }

  /**
   * The outgoing row an engine event belongs to: by the send()'s tag, else by session (a resume).
   * A resume gets a row on its first progress; a result for a session that never started (e.g.
   * "Resume all" for a device that is away) gets none.
   */
  #outRow(ev: { deviceId: string; sessionId: string; tag?: string }, create: boolean): Transfer | undefined {
    let key = ev.tag !== undefined ? this.#byTag.get(`${ev.deviceId}\0${ev.tag}`) : undefined;
    key ??= ev.sessionId ? this.#bySession.get(ev.sessionId) : undefined;
    let t = key !== undefined ? this.#transfers.get(key) : undefined;
    if (!t && create && ev.sessionId) {
      const ob = this.#kept.find((o) => o.sessionId === ev.sessionId);
      t = this.#addTransfer({
        key: `${ev.deviceId}:${ev.sessionId}`, direction: 'out', deviceId: ev.deviceId, alias: this.#name(ev.deviceId),
        files: ob?.files ?? 0, bytes: ob?.bytes ?? 0, sent: 0, status: 'sending', startedAt: Date.now(),
      });
    }
    if (t && ev.sessionId && t.sessionId !== ev.sessionId) {
      t.sessionId = ev.sessionId;
      this.#bySession.set(ev.sessionId, t.key);
    }
    return t;
  }

  #onSender(ev: Extract<EngineEvent, { source: 'sender' }>): void {
    if (ev.type === 'progress') {
      const t = this.#outRow(ev, true)!;
      t.status = 'sending';
      t.done.set(ev.fileId, ev.sent);
      this.#sum(t);
      return;
    }
    const t = this.#outRow(ev, false);
    if (t) {
      t.status = ev.status;
      if (ev.status === 'done') t.sent = t.bytes;
      if (ev.error !== undefined) t.error = ev.error;
      else delete t.error;
    }
  }

  #onReceiver(ev: Extract<EngineEvent, { source: 'receiver' }>): void {
    const key = `${ev.from}:${ev.sessionId}`;
    if (ev.type === 'offer') {
      const sizes = new Map(ev.manifest.files.map((f) => [f.fileId, f.size]));
      let bytes = 0;
      for (const v of sizes.values()) bytes += v;
      if (ev.manifest.text !== undefined) bytes += Buffer.byteLength(ev.manifest.text);
      this.#addTransfer({
        key, direction: 'in', deviceId: ev.from, alias: this.#name(ev.from),
        files: ev.manifest.files.length, bytes, sent: 0, status: 'receiving', startedAt: Date.now(),
      }, sizes);
      return;
    }
    const t = this.#transfers.get(key);
    if (ev.type === 'progress' && t) {
      const size = t.sizes.get(ev.fileId) ?? 0;
      t.done.set(ev.fileId, ev.total > 0 ? Math.min(size, ev.chunks * CHUNK_SIZE) : size);
      this.#sum(t);
    } else if (ev.type === 'file' && t) {
      t.done.set(ev.fileId, t.sizes.get(ev.fileId) ?? 0);
      this.#sum(t);
    } else if (ev.type === 'error' && t) {
      t.status = 'failed';
      t.error = ev.code;
    } else if (ev.type === 'cancelled' && t) {
      t.status = 'cancelled';
    } else if (ev.type === 'received') {
      if (t) {
        t.status = 'done';
        t.sent = t.bytes;
      }
    }
  }
}
