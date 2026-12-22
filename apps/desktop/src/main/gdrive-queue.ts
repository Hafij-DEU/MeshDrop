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

/** What a change did: the records it patched (null removes a field), and those that are gone. */
export interface QueueChange {
  changes: Array<{ ids: string[]; patch: Record<string, unknown> }>;
  removed: string[];
  /** Running transfers that are to make room for a batch with a higher priority. */
  yield: string[];
}

/** About one transfer (`id`), one batch, or the whole queue; see `change` in core-rs/src/drive_queue.rs. */
export interface ChangeArgs {
  what: 'pause' | 'resume' | 'remove' | 'cancel' | 'clear' | 'forget' | 'priority' | 'restore';
  id?: string;
  batch?: string;
  direction?: 'upload' | 'download';
  priority?: number;
  running?: string[];
  missing?: string[];
  /** Saved together with the change. */
  meta?: unknown;
}

/** A transfer that ended without being finished. */
export interface Ended {
  direction: 'upload' | 'download';
  /** What it showed last. */
  message: string;
  error?: { message: string; code?: string; wait?: boolean; network?: boolean };
}

/** A folder that could not be made ready for upload. */
export interface FolderEnded {
  attempts: number;
  message: string;
  wait: boolean;
  network: boolean;
}

/** When to try the folder again, or the error to show. */
export type FolderNext = { attempts: number; retryAt: number; error?: undefined } | { error: string };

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

  change(args: ChangeArgs): QueueChange {
    return this.#ts ? this.#ts.change(args) : this.#core<QueueChange>('change', { ...args, now: Date.now() });
  }

  /** What becomes of a transfer that ended without being finished: the change to its record. */
  after(ended: Ended): Record<string, unknown> {
    return this.#ts ? tsAfter(ended, Date.now()) : this.#core('after', { ...ended, now: Date.now() });
  }

  folderAfter(ended: FolderEnded): FolderNext {
    return this.#ts ? tsFolderAfter(ended, Date.now()) : this.#core('folderAfter', { ...ended, now: Date.now() });
  }

  pick(args: PickArgs): Pick {
    return this.#ts ? this.#ts.pick(args) : this.#core<Pick>('pick', { ...args, running: [...args.running] });
  }
}

/** Errors worth retrying later: no network, DNS, resets, timeouts, Google 429/5xx, or a source disk not mounted yet. */
function transient(message: string): boolean {
  return /fetch failed|ENOTFOUND|EAI_AGAIN|ECONN|ETIMEDOUT|ENETUNREACH|EHOSTUNREACH|socket|network|Local file missing|Failed to refresh|retries exhausted|\((429|5\d\d)\)/i.test(message);
}

const missingSource = (now: number): Record<string, unknown> => ({
  status: 'paused', sourceMissing: true, speedBps: 0, updatedAt: now, retryAt: null,
  message: 'Source moved or unavailable. Restore it to the original path, then click Resume.',
});

export function tsAfter({ direction, message, error }: Ended, now: number): Record<string, unknown> {
  const later = (text: string) => ({ speedBps: 0, message: text, updatedAt: now, retryAt: now + 30_000 });
  if (!error) return later('Transfer interrupted — retrying automatically');
  const upload = direction === 'upload';
  const noStorage = ['ENOENT', 'ENOTDIR', 'ENODEV', 'ENXIO', 'ESTALE', 'EIO'].includes(error.code ?? '');
  if (error.wait) return later(error.message);
  if (upload && noStorage && message.startsWith('Waiting for source file')) return missingSource(now);
  if (noStorage || error.code === 'ENOSPC') return later(upload ? 'Waiting for source file — retrying automatically' : 'Waiting for destination storage — retrying automatically');
  if (error.network || transient(error.message)) return later('Waiting for network or disk — retrying automatically');
  return { status: 'failed', speedBps: 0, message: error.message, updatedAt: now };
}

export function tsFolderAfter({ attempts, message, wait, network }: FolderEnded, now: number): FolderNext {
  if (!wait && !network && !transient(message) && !/rate.?limit|quota exceeded/i.test(message)) return { error: message };
  attempts = Math.min(5, attempts + 1);
  return { attempts, retryAt: now + Math.min(300_000, 30_000 * 2 ** (attempts - 1)) };
}

const BATCH = "json_extract(data, '$.batchId')";
const WHICH = `(?1 IS NULL OR id IN (SELECT value FROM json_each(?1))) AND (?2 IS NULL OR ${BATCH} = ?2)
  AND (?3 IS NULL OR direction = ?3) AND status IN (SELECT value FROM json_each(?4))`;
const ANY = ['active', 'paused', 'failed', 'completed'];

export class TsQueue {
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

  change({ what, id, batch, direction, priority = 0, running = [], missing = [], meta }: ChangeArgs, now = Date.now()): QueueChange {
    const out: QueueChange = { changes: [], removed: [], yield: [] };
    const ids = (sql: string, ...args: Array<string | number | null>) => this.db.prepare(sql).all(...args).map((r) => String(r.id));
    const which = (statuses: string[], only: string[] | undefined, dir = direction) =>
      [only ? JSON.stringify(only) : null, only && only[0] !== id ? null : batch ?? null, dir ?? null, JSON.stringify(statuses)] as const;
    const one = id === undefined ? undefined : [id];
    const set = (statuses: string[], patch: Record<string, unknown>, only = one) => {
      const hit = ids(`
        UPDATE transfers SET data = json_patch(data, ?5), status = coalesce(json_extract(?5, '$.status'), status),
          priority = coalesce(json_extract(?5, '$.priority'), priority),
          retry_at = CASE json_type(?5, '$.retryAt') WHEN 'null' THEN 0 ELSE coalesce(json_extract(?5, '$.retryAt'), retry_at) END
        WHERE ${WHICH} RETURNING id`, ...which(statuses, only), JSON.stringify(patch));
      if (hit.length) out.changes.push({ ids: hit, patch });
    };
    const remove = (statuses: string[], dir = direction) => {
      out.removed = ids(`DELETE FROM transfers WHERE ${WHICH} RETURNING id`, ...which(statuses, one, dir));
    };
    const scoped = (single: string, ofBatch: string, all: string) => (id !== undefined ? single : batch !== undefined ? ofBatch : all);
    let order = this.order;
    this.db.exec('BEGIN IMMEDIATE');
    try {
      if (what === 'pause') {
        const message = scoped('Paused — will resume from exact byte', 'Batch paused — click Resume to continue from exact byte', 'Paused — click Resume All to continue from exact byte');
        set(['active'], { status: 'paused', speedBps: 0, message, updatedAt: now, retryAt: null });
      } else if (what === 'resume') {
        const message = scoped('Resuming from last saved byte...', 'Resuming batch from last saved byte...', 'Queued to resume from last saved byte...');
        set(id === undefined ? ['paused', 'failed'] : ANY, { status: 'active', message, updatedAt: now, retryAt: null, sourceMissing: null });
      } else if (what === 'remove') remove(ANY);
      else if (what === 'cancel') remove(['active', 'paused', 'failed']);
      else if (what === 'clear') remove(['completed']);
      else if (what === 'forget') remove(ANY, 'upload');
      else if (what === 'priority') {
        const prio = priority > 0 ? 2 : priority < 0 ? -1 : 0;
        const busy = JSON.stringify(running);
        set(ANY, { priority: prio });
        const pending = ids(`SELECT id FROM transfers WHERE ${BATCH} = ? AND status = 'active' AND retry_at <= ? AND id NOT IN (SELECT value FROM json_each(?))`, batch!, now, busy);
        const dir = this.db.prepare(`SELECT direction FROM transfers WHERE ${BATCH} = ? ORDER BY seq DESC LIMIT 1`).get(batch!)?.direction;
        if (prio > 0) {
          const fresh = ids('SELECT id FROM transfers WHERE retry_at = 0 AND id IN (SELECT value FROM json_each(?))', JSON.stringify(pending));
          set(ANY, { message: 'High priority — taking next available upload slot...' }, fresh);
          order += Number(this.db.prepare(`UPDATE transfers SET seq = ? + r.n
            FROM (SELECT id AS i, row_number() OVER (ORDER BY seq) AS n FROM transfers WHERE ${BATCH} = ?) AS r WHERE id = r.i`).run(order, batch!).changes);
        }
        if (pending.length) {
          out.yield = ids(`SELECT id FROM transfers WHERE id IN (SELECT value FROM json_each(?)) AND direction = ? AND coalesce(${BATCH}, '') <> ? AND priority < ?`, busy, String(dir), batch!, prio);
        }
      } else {
        const gone = ids("SELECT id FROM transfers WHERE status = 'active' AND direction = 'upload' AND json_extract(data, '$.batchRootLocal') IN (SELECT value FROM json_each(?))", JSON.stringify(missing));
        const again = this.db.prepare("SELECT id, coalesce(json_extract(data, '$.message'), '') AS message FROM transfers WHERE status = 'failed'").all()
          .filter((t) => transient(String(t.message))).map((t) => String(t.id));
        set(ANY, missingSource(now), gone);
        set(ANY, { status: 'active', message: 'Queued to resume from last saved byte...' }, again);
      }
      if (meta !== undefined) this.saveMetadata.run(JSON.stringify(meta));
      this.db.exec('COMMIT');
    } catch (error) {
      this.db.exec('ROLLBACK');
      throw error;
    }
    this.order = order;
    return out;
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
