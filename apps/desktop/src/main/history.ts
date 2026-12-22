// What this device received, newest first, capped (<home>/desktop-history.json, 0600). The Rust core keeps
// it (core-rs/src/book.rs); without the core, the class at the end does the same in TypeScript.
import { readFileSync } from 'node:fs';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreCall } from '@meshdrop/core/src/rust-engine.ts';
import { writeFileAtomic } from '@meshdrop/core/src/trust.ts';
import type { ReceivedRecord } from '../shared/api.ts';

export class HistoryStore {
  /** The core's book, which also holds the transfer rows; undefined without the core. */
  readonly book: number | undefined;
  readonly #ts: TsHistory | undefined;
  /** The core's records as last read: they change only through this store. */
  #records: ReceivedRecord[] | undefined;

  constructor(file: string, cap = 500) {
    if (engineKind() === 'rust') this.book = coreCall<number>('bookOpen', { file, cap });
    else this.#ts = new TsHistory(file, cap);
  }

  #change<T>(change: string, args: Record<string, unknown> = {}): T[] {
    if (this.#ts) return this.#ts.change(change, args) as T[];
    const r = coreCall<{ hit: T[]; records?: ReceivedRecord[] }>('book', { book: this.book, change, ...args });
    if (r.records) this.#records = r.records;
    return r.hit;
  }

  received(): ReceivedRecord[] {
    if (!this.#ts && !this.#records) this.#change('list');
    return (this.#ts ? this.#ts.records : this.#records!).map((r) => ({ ...r, files: [...r.files] }));
  }

  addReceived(record: ReceivedRecord): void {
    this.#change('add', { record });
  }

  /** M11: the records this is the first open of; it starts the clock of burn-after-reading ones. */
  opened(file: string, now: number, burnAfterMs: number): ReceivedRecord[] {
    return this.#change('opened', { file, now, burnAfterMs });
  }

  /** M11: marks the burn-after-reading records whose time came; the files to delete. */
  burnDue(now: number, unopenedMs: number): string[] {
    return this.#change('burnDue', { now, unopenedMs });
  }

  /** Marks the records received at `before` or earlier as cleaned; the files to delete. */
  cleanOld(before: number): string[] {
    return this.#change('cleanOld', { before });
  }

  /** Pinned: it stays on top and Clear history keeps it. */
  pin(at: number, from: string, pinned: boolean): void {
    this.#change('pin', { at, from, pinned });
  }

  remove(at: number, from: string): ReceivedRecord[] {
    return this.#change('remove', { at, from });
  }

  /** Drops every record that is not pinned (the files stay). */
  clear(): void {
    this.#change('clear');
  }
}

const isRecord = (x: unknown): x is ReceivedRecord => {
  if (typeof x !== 'object' || x === null) return false;
  const r = x as Record<string, unknown>;
  return typeof r.at === 'number' && typeof r.from === 'string' && typeof r.alias === 'string' && Array.isArray(r.files) && r.files.every((f) => typeof f === 'string');
};

/** The same changes without the core. */
class TsHistory {
  records: ReceivedRecord[] = [];
  readonly #file: string;
  readonly #cap: number;

  constructor(file: string, cap: number) {
    this.#file = file;
    this.#cap = cap;
    try {
      const j = JSON.parse(readFileSync(file, 'utf8')) as unknown;
      if (Array.isArray(j)) this.records = j.filter(isRecord).slice(0, cap);
    } catch {
      /* missing or damaged: empty */
    }
  }

  #update(pick: (r: ReceivedRecord) => boolean, patch: (r: ReceivedRecord) => Partial<ReceivedRecord>): ReceivedRecord[] {
    const old = this.records.filter(pick);
    if (old.length) this.#save(this.records.map((r) => (old.includes(r) ? { ...r, ...patch(r) } : r)));
    return old;
  }

  #save(records: ReceivedRecord[]): void {
    this.records = records.slice(0, this.#cap);
    writeFileAtomic(this.#file, JSON.stringify(this.records));
  }

  change(change: string, a: Record<string, unknown>): unknown[] {
    const mine = (r: ReceivedRecord) => r.at === a.at && r.from === a.from;
    const drop = (pick: (r: ReceivedRecord) => boolean) => {
      const gone = this.records.filter(pick);
      if (gone.length) this.#save(this.records.filter((r) => !pick(r)));
      return gone;
    };
    const now = a.now as number;
    if (change === 'add') this.#save([a.record as ReceivedRecord, ...this.records]);
    if (change === 'opened') return this.#update((r) => r.files.includes(a.file as string) && r.openedAt === undefined, (r) => ({ openedAt: now, ...(r.burn ? { burnAt: now + (a.burnAfterMs as number) } : {}) }));
    if (change === 'burnDue') {
      const due = (r: ReceivedRecord) => r.burn === true && !r.burned && ((r.burnAt !== undefined && r.burnAt <= now) || r.at + (a.unopenedMs as number) <= now);
      return this.#update(due, () => ({ burned: true, files: [], text: undefined })).flatMap((r) => r.files);
    }
    if (change === 'cleanOld') return this.#update((r) => !r.burned && !r.cleaned && r.files.length > 0 && r.at <= (a.before as number), () => ({ cleaned: true, files: [] })).flatMap((r) => r.files);
    if (change === 'pin') this.#update(mine, () => ({ pinned: a.pinned === true || undefined }));
    if (change === 'remove') return drop(mine);
    if (change === 'clear') drop((r) => !r.pinned);
    return [];
  }
}
