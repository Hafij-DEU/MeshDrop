// The saved Google Drive queue. The Rust core keeps it (core-rs/src/drive_queue.rs); without the core,
// TsQueue does the same in the same file.
import { closeSync, mkdirSync, openSync } from 'node:fs';
import { dirname } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreCall } from '@meshdrop/core/src/rust-engine.ts';
import type { GDriveTransfer } from './gdrive.ts';

type Stored<T> = Omit<T, 'transfers'> & { transfers: GDriveTransfer[] };

/** What starts now, and when the next waiting transfer is due. */
interface Pick {
  start: string[];
  next?: number | null;
}

interface PickArgs {
  now: number;
  running: Iterable<string>;
  /** How many uploads, and how many downloads, run at once. */
  large: number;
  /** How many small uploads run at once. */
  small: number;
}

export class DriveQueue {
  readonly #queue: number | undefined;
  readonly #ts: TsQueue | undefined;

  constructor(path: string) {
    if (engineKind() === 'rust') this.#queue = coreCall<number>('driveQueue', { do: 'open', path });
    else this.#ts = new TsQueue(path);
  }

  #core<T>(what: string, args: Record<string, unknown> = {}): T {
    return coreCall<T>('driveQueue', { queue: this.#queue, do: what, ...args });
  }

  load<T>(): Stored<T> | undefined {
    if (this.#ts) return this.#ts.load<T>();
    const s = this.#core<{ meta: string; transfers: string[] } | null>('load');
    return s ? { ...JSON.parse(s.meta), transfers: s.transfers.map((t) => JSON.parse(t) as GDriveTransfer) } : undefined;
  }

  /** `changed` newest first; `moveToFront` puts them before all others. */
  write(changed: readonly GDriveTransfer[], removed: readonly GDriveTransfer[], metadata?: unknown, moveToFront = false): void {
    if (!changed.length && !removed.length && metadata === undefined) return;
    if (this.#ts) this.#ts.write(changed, removed, metadata, moveToFront);
    else this.#core('write', { changed, removed: removed.map((t) => t.id), meta: metadata, front: moveToFront });
  }

  pick(args: PickArgs): Pick {
    return this.#ts ? this.#ts.pick(args) : this.#core<Pick>('pick', { ...args, running: [...args.running] });
  }
}

class TsQueue {
  private readonly db: DatabaseSync;
  private readonly insert;
  private readonly remove;
  private readonly saveMetadata;
  private order: number;

  constructor(path: string) {
    mkdirSync(dirname(path), { recursive: true });
    closeSync(openSync(path, 'a', 0o600));
    this.db = new DatabaseSync(path);
    this.db.exec(`
      PRAGMA busy_timeout = 5000;
      PRAGMA journal_mode = WAL;
      PRAGMA synchronous = FULL;
      CREATE TABLE IF NOT EXISTS meta (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS transfers (
        id TEXT PRIMARY KEY, seq INTEGER NOT NULL, direction TEXT NOT NULL, status TEXT NOT NULL,
        priority INTEGER NOT NULL, retry_at INTEGER NOT NULL, lane INTEGER NOT NULL, data TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS ready_transfers ON transfers (direction, lane, priority DESC, seq DESC)
        WHERE status = 'active';
      CREATE INDEX IF NOT EXISTS delayed_transfers ON transfers (retry_at)
        WHERE status = 'active' AND retry_at > 0;
    `);
    this.order = Number(this.db.prepare('SELECT coalesce(max(seq), 0) AS latest FROM transfers').get()?.latest);
    this.insert = this.db.prepare(`
      INSERT INTO transfers VALUES (?, ?, ?, ?, ?, ?, ?, ?)
      ON CONFLICT(id) DO UPDATE SET status=excluded.status, priority=excluded.priority,
        retry_at=excluded.retry_at, lane=excluded.lane, data=excluded.data,
        seq=CASE WHEN ? THEN excluded.seq ELSE transfers.seq END
    `);
    this.remove = this.db.prepare('DELETE FROM transfers WHERE id = ?');
    this.saveMetadata = this.db.prepare('INSERT INTO meta VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET data=excluded.data');
  }

  load<T>(): Stored<T> | undefined {
    const row = this.db.prepare('SELECT data FROM meta WHERE id = 1').get();
    if (!row) return;
    const transfers = this.db.prepare('SELECT data FROM transfers ORDER BY seq DESC').all()
      .map((t) => JSON.parse(String(t.data)) as GDriveTransfer);
    return { ...JSON.parse(String(row.data)), transfers };
  }

  write(changed: readonly GDriveTransfer[], removed: readonly GDriveTransfer[], metadata: unknown, moveToFront: boolean): void {
    this.db.exec('BEGIN IMMEDIATE');
    try {
      for (const t of removed) this.remove.run(t.id);
      // Callers provide new and reprioritized records in newest-first order.
      for (let i = changed.length - 1; i >= 0; i--) {
        const t = changed[i]!;
        this.insert.run(t.id, ++this.order, t.direction, t.status, t.priority ?? 0, t.retryAt ?? 0, Number(t.uploadLane === 'small'), JSON.stringify(t), Number(moveToFront));
      }
      if (metadata !== undefined) this.saveMetadata.run(JSON.stringify(metadata));
      this.db.exec('COMMIT');
    } catch (error) {
      this.db.exec('ROLLBACK');
      throw error;
    }
  }

  pick({ now, running, large, small }: PickArgs): Pick {
    const ids = new Set(running);
    const kind = this.db.prepare('SELECT direction, lane FROM transfers WHERE id = ?');
    const busy = { download: 0, large: 0, small: 0 };
    for (const id of ids) {
      const row = kind.get(id);
      busy[row?.direction === 'download' ? 'download' : row?.lane === 1 ? 'small' : 'large']++;
    }
    const lane = (direction: 'upload' | 'download', free: number, smallLane = false): string[] => free <= 0 ? []
      : this.ready(direction, now, free + ids.size, smallLane).filter((id) => !ids.has(id)).slice(0, free);
    return {
      start: [...lane('download', large - busy.download), ...lane('upload', large - busy.large), ...lane('upload', small - busy.small, true)],
      next: this.nextRetry(now),
    };
  }

  private ready(direction: 'upload' | 'download', now: number, limit: number, small = false): string[] {
    return this.db.prepare(`
      SELECT id FROM transfers WHERE direction = ? AND lane = ? AND status = 'active' AND retry_at <= ?
      ORDER BY priority DESC, seq DESC LIMIT ?
    `).all(direction, Number(small), now, limit).map((t) => String(t.id));
  }

  private nextRetry(now: number): number | undefined {
    const row = this.db.prepare(`
      SELECT retry_at FROM transfers WHERE status = 'active' AND retry_at > 0 AND retry_at > ?
      ORDER BY retry_at LIMIT 1
    `).get(now);
    return row ? Number(row.retry_at) : undefined;
  }
}
