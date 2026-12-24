// Device files: a paired device opens this device's files, and this device opens a paired device's.
// The calls ride the app message route (`{kind: 'fs', op, ...}`), so only trusted devices reach them,
// over the LAN or the relay. Paths are virtual, "/<root>/a/b": each root is one shared folder (Home on
// a PC, internal storage on a phone) and nothing outside a root is ever touched (symlinks included).
// Files move in pieces: a read returns at most FS_READ bytes, a write carries at most FS_WRITE.
import { createWriteStream, existsSync, mkdirSync, readdirSync, statSync } from 'node:fs';
import { lstat, mkdir, open, readdir, realpath, rename, rm, stat } from 'node:fs/promises';
import { homedir } from 'node:os';
import { basename, dirname, join, relative, resolve, sep } from 'node:path';
import { t } from './i18n.ts';

export const FS_READ = 512 * 1024;
export const FS_WRITE = 160 * 1024;

export interface FsRoot {
  name: string;
  dir: string;
}
export interface FsEntry {
  name: string;
  dir: boolean;
  size: number;
  mtime: number;
}

type FsCode = 'not-found' | 'bad-path' | 'denied' | 'exists' | 'off' | 'too-large';
export class FsError extends Error {
  readonly code: FsCode;
  constructor(code: FsCode) {
    super(code);
    this.code = code;
  }
}

/** A PC's shared roots: Home, and each drive mounted under /media/<user> or /mnt. */
export function homeRoots(): FsRoot[] {
  const out: FsRoot[] = [{ name: 'Home', dir: homedir() }];
  const user = basename(homedir());
  for (const base of [join('/media', user), '/run/media/' + user, '/mnt']) {
    let names: string[] = [];
    try {
      names = readdirSync(base);
    } catch {
      continue;
    }
    for (const n of names) {
      const dir = join(base, n);
      try {
        if (!statSync(dir).isDirectory()) continue;
      } catch {
        continue;
      }
      let name = n.replace(/\//g, '_');
      while (out.some((r) => r.name === name)) name += '_';
      out.push({ name, dir });
    }
  }
  return out;
}

/** "/Home/a/b" → the real path inside its root; throws bad-path for anything that leaves it. */
export async function resolveIn(roots: FsRoot[], vpath: unknown, mustExist = true): Promise<{ root: FsRoot; real: string }> {
  if (typeof vpath !== 'string' || vpath.length > 4096 || vpath.includes('\0')) throw new FsError('bad-path');
  const parts = vpath.split('/').filter((p) => p !== '' && p !== '.');
  if (parts.some((p) => p === '..')) throw new FsError('bad-path');
  const root = roots.find((r) => r.name === parts[0]);
  if (!root) throw new FsError('not-found');
  const base = await realpath(root.dir);
  const want = resolve(base, ...parts.slice(1));
  // the nearest existing ancestor decides where a (maybe new) path really is
  let probe = want;
  for (;;) {
    try {
      const real = await realpath(probe);
      const inside = (p: string) => p === base || p.startsWith(base + sep);
      if (!inside(real)) throw new FsError('denied');
      const full = probe === want ? real : join(real, relative(probe, want));
      if (!inside(full)) throw new FsError('denied');
      if (mustExist && probe !== want) throw new FsError('not-found');
      return { root, real: full };
    } catch (e) {
      if (e instanceof FsError) throw e;
      if ((e as NodeJS.ErrnoException).code !== 'ENOENT') throw new FsError('denied');
      const up = dirname(probe);
      if (up === probe) throw new FsError('not-found');
      probe = up;
    }
  }
}

const isRoot = (vpath: string) => vpath.split('/').filter(Boolean).length <= 1;

/** One request from a paired device. */
export async function fsServe(roots: FsRoot[], msg: Record<string, unknown>): Promise<unknown> {
  switch (msg.op) {
    case 'roots':
      return { roots: roots.map((r) => ({ name: r.name, path: `/${r.name}` })) };
    case 'list': {
      const { real } = await resolveIn(roots, msg.path);
      const names = await readdir(real).catch(() => {
        throw new FsError('denied');
      });
      const entries: FsEntry[] = [];
      for (const name of names.slice(0, 5000)) {
        try {
          const st = await stat(join(real, name));
          entries.push({ name, dir: st.isDirectory(), size: st.isDirectory() ? 0 : st.size, mtime: Math.round(st.mtimeMs) });
        } catch {
          /* a broken link or a file that went away */
        }
      }
      return { path: msg.path, entries };
    }
    case 'read': {
      const { real } = await resolveIn(roots, msg.path);
      const off = Math.max(0, Math.trunc(Number(msg.off) || 0));
      const len = Math.min(FS_READ, Math.max(0, Math.trunc(Number(msg.len) || FS_READ)));
      const st = await stat(real);
      if (!st.isFile()) throw new FsError('bad-path');
      const fh = await open(real, 'r');
      try {
        const buf = Buffer.alloc(Math.max(0, Math.min(len, st.size - off)));
        const { bytesRead } = buf.length ? await fh.read(buf, 0, buf.length, off) : { bytesRead: 0 };
        return { data: buf.subarray(0, bytesRead).toString('base64'), size: st.size, eof: off + bytesRead >= st.size };
      } finally {
        await fh.close();
      }
    }
    case 'write': {
      // pieces go to "<name>.meshdrop-part"; the last one (done) puts the file in place
      const { real } = await resolveIn(roots, msg.path, false);
      if (isRoot(String(msg.path))) throw new FsError('bad-path');
      const data = Buffer.from(typeof msg.data === 'string' ? msg.data : '', 'base64');
      if (data.length > FS_WRITE) throw new FsError('too-large');
      const off = Math.max(0, Math.trunc(Number(msg.off) || 0));
      const part = `${real}.meshdrop-part`;
      const fh = await open(part, off === 0 ? 'w' : 'r+');
      try {
        if (data.length) await fh.write(data, 0, data.length, off);
      } finally {
        await fh.close();
      }
      if (msg.done === true) await rename(part, real);
      return { ok: true };
    }
    case 'mkdir': {
      const { real } = await resolveIn(roots, msg.path, false);
      if (existsSync(real)) throw new FsError('exists');
      await mkdir(real, { recursive: true });
      return { ok: true };
    }
    case 'delete': {
      if (isRoot(String(msg.path))) throw new FsError('denied');
      const { real } = await resolveIn(roots, msg.path);
      await lstat(real);
      await rm(real, { recursive: true, force: false });
      return { ok: true };
    }
    case 'rename': {
      if (isRoot(String(msg.path)) || isRoot(String(msg.to))) throw new FsError('denied');
      const from = await resolveIn(roots, msg.path);
      const to = await resolveIn(roots, msg.to, false);
      if (existsSync(to.real)) throw new FsError('exists');
      await rename(from.real, to.real);
      return { ok: true };
    }
    default:
      throw new FsError('bad-path');
  }
}

/** The status and body a request gets: errors are codes the other side shows in words. */
export async function fsReply(on: boolean, roots: FsRoot[], msg: Record<string, unknown>): Promise<{ status: number; body: unknown }> {
  if (!on) return { status: 403, body: { error: 'off' } };
  try {
    return { status: 200, body: await fsServe(roots, msg) };
  } catch (e) {
    const code = e instanceof FsError ? e.code : (e as NodeJS.ErrnoException).code === 'ENOENT' ? 'not-found' : (e as NodeJS.ErrnoException).code === 'EEXIST' ? 'exists' : 'denied';
    return { status: code === 'not-found' ? 404 : code === 'exists' ? 409 : 403, body: { error: code } };
  }
}

/** The calling side: one request to a paired device, or an error in words. */
export type FsSend = (deviceId: string, msg: Record<string, unknown>, timeoutMs?: number) => Promise<{ status: number; body: unknown }>;

export async function fsCall(send: FsSend, deviceId: string, msg: Record<string, unknown>, timeoutMs = 20_000): Promise<Record<string, unknown>> {
  const r = await send(deviceId, { kind: 'fs', ...msg }, timeoutMs);
  const body = (r.body ?? {}) as Record<string, unknown>;
  if (r.status === 200) return body;
  throw fsRefused(r.status, typeof body.error === 'string' ? body.error : '');
}

/** What the UI shows when a device says no: its HTTP status and its error code. */
export function fsRefused(status: number, code: string): Error {
  return new Error(
    code === 'off'
      ? t('That device does not share its files. Turn on "Let my devices open my files" there.')
      : code === 'not-found'
        ? t('That file or folder is not there any more.')
        : code === 'exists'
          ? t('Something with that name is already there.')
          : code === 'denied'
            ? t('That device does not allow this.')
            : status === 400 || code === 'bad-message' || code === 'unknown'
              ? t('Update Reefora Drop on that device to open its files.')
              : t('The device answered {status}.', { status: `${status}${code ? ` (${code})` : ''}` }),
  );
}

/** The Rust engine copies device files itself (RustEngine.fsDownload / fsUpload). */
export interface CoreFs {
  setFsShare(h: (peer: string) => { on: boolean; roots: 'home' }): void;
  fsDownload(deviceId: string, path: string, dest: string): Promise<void>;
  fsUpload(deviceId: string, srcPath: string, dir: string): Promise<string>;
}

/** Runs one of its copies, with a device's refusal in words. */
export async function coreFs<T>(copy: Promise<T>): Promise<T> {
  try {
    return await copy;
  } catch (e) {
    const x = e as Error & { data?: { status: number; code: string } };
    throw x.name === 'FsError' && x.data ? fsRefused(x.data.status, x.data.code) : e;
  }
}

/** Copies a file from a paired device to a local path, piece by piece; `progress` gets 0..1. */
export async function fsDownload(send: FsSend, deviceId: string, vpath: string, dest: string, progress?: (f: number) => void): Promise<string> {
  mkdirSync(dirname(dest), { recursive: true });
  const part = `${dest}.meshdrop-part`;
  const out = createWriteStream(part);
  try {
    let off = 0;
    for (;;) {
      const r = await fsCall(send, deviceId, { op: 'read', path: vpath, off, len: FS_READ }, 60_000);
      const data = Buffer.from(String(r.data ?? ''), 'base64');
      if (data.length) await new Promise<void>((ok, bad) => out.write(data, (e) => (e ? bad(e) : ok())));
      off += data.length;
      const size = Number(r.size) || off;
      progress?.(size ? Math.min(1, off / size) : 1);
      if (r.eof === true || data.length === 0) break;
    }
  } finally {
    await new Promise<void>((ok) => out.end(ok));
  }
  await rename(part, dest);
  return dest;
}

/** Copies a local file into a folder of a paired device. */
export async function fsUpload(send: FsSend, deviceId: string, local: string, vdir: string, progress?: (f: number) => void): Promise<string> {
  // never over a file that is there: "a.txt" becomes "a (2).txt"
  const listed = await fsCall(send, deviceId, { op: 'list', path: vdir });
  const taken = new Set(((listed.entries ?? []) as FsEntry[]).map((e) => e.name));
  const name = basename(local);
  const dot = name.lastIndexOf('.');
  const [stem, ext] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ''];
  let free = name;
  for (let i = 2; taken.has(free); i++) free = `${stem} (${i})${ext}`;
  const target = `${vdir.replace(/\/+$/, '')}/${free}`;
  const fh = await open(local, 'r');
  try {
    const { size } = await fh.stat();
    let off = 0;
    const buf = Buffer.alloc(FS_WRITE);
    do {
      const { bytesRead } = await fh.read(buf, 0, FS_WRITE, off);
      const done = off + bytesRead >= size;
      await fsCall(send, deviceId, { op: 'write', path: target, off, data: buf.subarray(0, bytesRead).toString('base64'), done }, 60_000);
      off += bytesRead;
      progress?.(size ? off / size : 1);
      if (done) break;
    } while (true);
  } finally {
    await fh.close();
  }
  return target;
}

/** A free name in a local folder: "a.txt", then "a (2).txt"… */
export function freeLocalName(dir: string, name: string): string {
  const dot = name.lastIndexOf('.');
  const [stem, ext] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ''];
  for (let i = 1; ; i++) {
    const p = join(dir, i === 1 ? name : `${stem} (${i})${ext}`);
    if (!existsSync(p)) return p;
  }
}
