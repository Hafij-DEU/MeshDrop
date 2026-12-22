// Device files for other apps: a WebDAV address on this PC (127.0.0.1 only) that shows each paired
// device's shared folders. Harbor Files, GNOME Files or any WebDAV client opens
// dav://127.0.0.1:<port>/<token>/<device>/ with one click; every request goes over the trusted mesh
// link as the same {kind:'fs'} messages the Device files page uses. The token (in the path, kept in a
// 0600 file) keeps other local users and web pages out.
//
// With the Rust engine the server runs inside the engine's core (`core`), and its device calls go
// straight to the core's mesh link. With the TypeScript engine it runs in meshdrop-helper fsdav when
// the helper is there: that asks this process for device names and {kind:'fs'} calls over JSON
// lines. The TypeScript server below stays as the last fallback.
import { spawn, type ChildProcess } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { chmodSync, existsSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { FS_READ, FS_WRITE, type FsEntry, type FsSend } from './fsshare.ts';

export interface DavDevice {
  deviceId: string;
  alias: string;
}

/**
 * Pieces in flight at once. One piece at a time made the speed one piece per round trip of the mesh
 * link (a 512 KB read every 30 to 80 ms on Wi-Fi); a few at once keep the link busy.
 */
export const DAV_WINDOW = 4;

/** The port the bridge tries first, so sidebar bookmarks keep working across restarts. */
export const DAV_PORT = 47820;

const MIME: Record<string, string> = {
  jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png', gif: 'image/gif', webp: 'image/webp', heic: 'image/heic', svg: 'image/svg+xml',
  mp4: 'video/mp4', mkv: 'video/x-matroska', webm: 'video/webm', mov: 'video/quicktime', mp3: 'audio/mpeg', m4a: 'audio/mp4', ogg: 'audio/ogg',
  opus: 'audio/ogg', flac: 'audio/flac', wav: 'audio/wav', pdf: 'application/pdf', txt: 'text/plain', md: 'text/markdown', json: 'application/json',
  zip: 'application/zip', apk: 'application/vnd.android.package-archive', html: 'text/html', csv: 'text/csv',
  docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document', xlsx: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  pptx: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
};
const mimeOf = (name: string) => MIME[name.slice(name.lastIndexOf('.') + 1).toLowerCase()] ?? 'application/octet-stream';
const xml = (s: string) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const href = (segs: string[], dir: boolean) => '/' + segs.map(encodeURIComponent).join('/') + (dir && segs.length ? '/' : '');

class DavError extends Error {
  readonly status: number;
  constructor(status: number) {
    super(String(status));
    this.status = status;
  }
}

/** The Rust engine's own bridge (RustEngine.fsdavStart / fsdavStop). */
export interface CoreDav {
  fsdavStart(o: { dir: string; port: number; window: number; read: number; write: number }): Promise<{ port: number; token: string }>;
  fsdavStop(): Promise<void>;
}

export class FsDav {
  #core: CoreDav | undefined;
  #coreOn = false;
  readonly #send: FsSend;
  readonly #devices: () => DavDevice[];
  #token: string;
  #server: Server | null = null;
  #child: ChildProcess | null = null;
  readonly #helper: string | undefined;
  #port = 0;
  readonly #want: number;
  readonly #dir: string;

  /**
   * `dir`: where the token is kept (the app's config folder); `port`: the port to try first (0: any);
   * `helper`: the meshdrop-helper binary, which serves the bridge in Rust (absent: the code below).
   * `core`: the Rust engine, which serves it in its core (tried first).
   */
  constructor(send: FsSend, devices: () => DavDevice[], dir: string, port = DAV_PORT, helper?: string, core?: CoreDav) {
    this.#core = core;
    this.#want = port;
    this.#helper = helper;
    this.#dir = dir;
    this.#send = send;
    this.#devices = devices;
    const file = join(dir, 'fsdav-token');
    let tok = '';
    try {
      tok = readFileSync(file, 'utf8').trim();
    } catch {
      /* first start */
    }
    if (!/^[0-9a-f]{32,}$/.test(tok)) {
      tok = randomBytes(20).toString('hex');
      try {
        writeFileSync(file, tok, { mode: 0o600 });
        chmodSync(file, 0o600);
      } catch {
        /* the token then lasts until MeshDrop quits */
      }
    }
    this.#token = tok;
  }

  /** Starts the bridge (once) and returns its base URL, e.g. dav://127.0.0.1:47820/<token>/. */
  async start(): Promise<string> {
    if (!this.#coreOn && !this.#server && !this.#child && this.#core) {
      try {
        const r = await this.#core.fsdavStart({ dir: this.#dir, port: this.#want, window: DAV_WINDOW, read: FS_READ, write: FS_WRITE });
        this.#port = r.port;
        this.#token = r.token;
        this.#coreOn = true;
      } catch (e) {
        console.warn('the core\'s WebDAV bridge did not start; trying the helper:', e);
      }
    }
    if (this.#coreOn) return `dav://127.0.0.1:${this.#port}/${this.#token}/`;
    if (!this.#server && !this.#child && this.#helper && existsSync(this.#helper)) {
      try {
        await this.#startRust(this.#helper);
      } catch (e) {
        console.warn('meshdrop-helper fsdav did not start; using the TypeScript bridge:', e);
        (this.#child as ChildProcess | null)?.kill();
        this.#child = null;
      }
    }
    if (!this.#server && !this.#child) {
      const s = createServer((req, res) => void this.#handle(req, res));
      s.keepAliveTimeout = 30_000;
      const listen = (port: number) =>
        new Promise<number>((ok, bad) => {
          s.once('error', bad);
          s.listen(port, '127.0.0.1', () => {
            s.off('error', bad);
            const a = s.address();
            ok(typeof a === 'object' && a ? a.port : port);
          });
        });
      this.#port = await listen(this.#want).catch(() => listen(0));
      this.#server = s;
      // Harbor Files reads this to show "My devices (MeshDrop)" in its sidebar
      try {
        writeFileSync(join(this.#dir, 'fsdav-url'), `dav://127.0.0.1:${this.#port}/${this.#token}/\n`, { mode: 0o600 });
      } catch {
        /* no sidebar entry then */
      }
    }
    return `dav://127.0.0.1:${this.#port}/${this.#token}/`;
  }

  /** The Rust bridge: answers its name and fs requests until it exits. */
  #startRust(helper: string): Promise<void> {
    const args = ['fsdav', '--dir', this.#dir, '--port', String(this.#want), '--window', String(DAV_WINDOW), '--read', String(FS_READ), '--write', String(FS_WRITE)];
    const child = spawn(helper, args, { stdio: ['pipe', 'pipe', 'ignore'] });
    this.#child = child;
    child.stdin!.on('error', () => undefined);
    const reply = (v: unknown) => {
      if (child.stdin!.writable) child.stdin!.write(JSON.stringify(v) + '\n');
    };
    return new Promise<void>((ok, bad) => {
      child.once('error', bad);
      child.once('exit', () => {
        if (this.#child === child) this.#child = null;
        bad(new Error('meshdrop-helper fsdav exited'));
      });
      createInterface({ input: child.stdout! }).on('line', (line) => {
        let m: { ready?: { port: number; token: string }; q?: number; names?: boolean; dev?: string; msg?: Record<string, unknown>; ms?: number };
        try {
          m = JSON.parse(line) as typeof m;
        } catch {
          return;
        }
        if (m.ready) {
          this.#port = m.ready.port;
          this.#token = m.ready.token;
          return ok();
        }
        const q = m.q;
        if (q === undefined) return;
        if (m.names) return reply({ q, names: [...this.names()] });
        if (m.dev && m.msg) {
          this.#send(m.dev, m.msg, m.ms ?? 30_000).then(
            (r) => reply({ q, status: r.status, body: r.body ?? null }),
            (e: unknown) => reply({ q, error: String(e) }),
          );
        }
      });
    });
  }

  stop(): void {
    if (this.#coreOn) void this.#core?.fsdavStop().catch(() => undefined);
    this.#coreOn = false;
    this.#child?.kill();
    this.#child = null;
    this.#server?.close();
    this.#server?.closeAllConnections();
    this.#server = null;
  }

  /** The folder name a device has in the bridge (aliases made unique). */
  names(): Map<string, string> {
    const out = new Map<string, string>();
    const used = new Set<string>();
    for (const d of this.#devices()) {
      const base = (d.alias || 'Device').replace(/[/\\]/g, '_').trim() || 'Device';
      let n = base;
      for (let i = 2; used.has(n); i++) n = `${base} (${i})`;
      used.add(n);
      out.set(n, d.deviceId);
    }
    return out;
  }

  async #fs(deviceId: string, msg: Record<string, unknown>, ms = 30_000): Promise<Record<string, unknown>> {
    let r: { status: number; body: unknown };
    try {
      r = await this.#send(deviceId, { kind: 'fs', ...msg }, ms);
    } catch {
      throw new DavError(502);
    }
    if (r.status === 200) return (r.body ?? {}) as Record<string, unknown>;
    throw new DavError(r.status === 404 ? 404 : r.status === 409 ? 409 : r.status === 403 ? 403 : 502);
  }

  /** "/<token>/<device>/<root>/a" → the device and its virtual path; null for the top or a stranger. */
  #parse(url: string | undefined): { segs: string[]; deviceId?: string; vpath: string } | null {
    const raw = (url ?? '/').split('?')[0]!.split('/').filter(Boolean);
    let segs: string[];
    try {
      segs = raw.map((s) => decodeURIComponent(s));
    } catch {
      return null;
    }
    if (segs[0] !== this.#token || segs.some((s) => s === '..' || s === '.' || s.includes('\0'))) return null;
    const rest = segs.slice(1);
    const deviceId = rest[0] !== undefined ? this.names().get(rest[0]) : undefined;
    if (rest[0] !== undefined && !deviceId) return { segs, vpath: '\0' };
    return { segs, deviceId, vpath: '/' + rest.slice(1).join('/') };
  }

  /** What a path is: the top, a device, a root, or an entry of its parent folder. */
  async #stat(p: { segs: string[]; deviceId?: string; vpath: string }): Promise<FsEntry> {
    if (p.vpath === '\0') throw new DavError(404);
    const depth = p.segs.length - 1; // 0 top, 1 device, 2 root, 3+ inside
    const name = p.segs[p.segs.length - 1]!;
    if (depth === 0 || depth === 1) return { name, dir: true, size: 0, mtime: 0 };
    if (depth === 2) {
      const roots = ((await this.#fs(p.deviceId!, { op: 'roots' })).roots ?? []) as { name: string }[];
      if (!roots.some((r) => r.name === name)) throw new DavError(404);
      return { name, dir: true, size: 0, mtime: 0 };
    }
    const parent = p.vpath.slice(0, p.vpath.lastIndexOf('/')) || '/';
    const l = await this.#fs(p.deviceId!, { op: 'list', path: parent });
    const e = ((l.entries ?? []) as FsEntry[]).find((x) => x.name === name);
    if (!e) throw new DavError(404);
    return e;
  }

  async #children(p: { segs: string[]; deviceId?: string; vpath: string }): Promise<FsEntry[]> {
    const depth = p.segs.length - 1;
    if (depth === 0) return [...this.names().keys()].map((name) => ({ name, dir: true, size: 0, mtime: 0 }));
    if (depth === 1) {
      const roots = ((await this.#fs(p.deviceId!, { op: 'roots' })).roots ?? []) as { name: string }[];
      return roots.map((r) => ({ name: r.name, dir: true, size: 0, mtime: 0 }));
    }
    return ((await this.#fs(p.deviceId!, { op: 'list', path: p.vpath })).entries ?? []) as FsEntry[];
  }

  async #handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    try {
      // only this machine, and not a web page that rebinds a name to 127.0.0.1
      const host = String(req.headers.host ?? '').replace(/:\d+$/, '');
      if (host !== '127.0.0.1' && host !== 'localhost' && host !== '[::1]') throw new DavError(403);
      const p = this.#parse(req.url);
      if (!p) throw new DavError(404);
      const m = req.method ?? 'GET';
      if (m === 'OPTIONS') {
        res.writeHead(200, { DAV: '1', Allow: 'OPTIONS, PROPFIND, GET, HEAD, PUT, MKCOL, DELETE, MOVE', 'MS-Author-Via': 'DAV', 'Content-Length': 0 });
        return void res.end();
      }
      if (m === 'PROPFIND') return await this.#propfind(req, res, p);
      if (m === 'GET' || m === 'HEAD') return await this.#get(req, res, p, m === 'HEAD');
      if (p.segs.length < 4) throw new DavError(m === 'MKCOL' || m === 'PUT' ? 403 : 405); // the top, devices and roots stay
      if (m === 'PUT') return await this.#put(req, res, p);
      req.resume();
      if (m === 'MKCOL') {
        await this.#fs(p.deviceId!, { op: 'mkdir', path: p.vpath }).catch((e: unknown) => {
          throw e instanceof DavError && e.status === 409 ? new DavError(405) : e;
        });
        return this.#empty(res, 201);
      }
      if (m === 'DELETE') {
        await this.#fs(p.deviceId!, { op: 'delete', path: p.vpath }, 120_000);
        return this.#empty(res, 204);
      }
      if (m === 'MOVE') {
        let dest: URL;
        try {
          dest = new URL(String(req.headers.destination ?? ''), 'http://127.0.0.1');
        } catch {
          throw new DavError(400);
        }
        const to = this.#parse(dest.pathname);
        if (!to || to.deviceId !== p.deviceId || to.segs.length < 4) throw new DavError(502); // only within one device
        let existed = false;
        try {
          await this.#stat(to);
          existed = true;
        } catch (e) {
          if (!(e instanceof DavError && e.status === 404)) throw e;
        }
        if (existed) {
          if (String(req.headers.overwrite ?? 'T').toUpperCase() === 'F') throw new DavError(412);
          await this.#fs(p.deviceId!, { op: 'delete', path: to.vpath });
        }
        await this.#fs(p.deviceId!, { op: 'rename', path: p.vpath, to: to.vpath });
        return this.#empty(res, existed ? 204 : 201);
      }
      throw new DavError(405);
    } catch (e) {
      req.resume();
      const status = e instanceof DavError ? e.status : 500;
      if (!res.headersSent) this.#empty(res, status);
      else res.destroy();
    }
  }

  #empty(res: ServerResponse, status: number): void {
    res.writeHead(status, { 'Content-Length': 0 });
    res.end();
  }

  async #propfind(req: IncomingMessage, res: ServerResponse, p: { segs: string[]; deviceId?: string; vpath: string }): Promise<void> {
    req.resume();
    const self = await this.#stat(p);
    const depth = String(req.headers.depth ?? '1');
    const rows: [string[], FsEntry][] = [[p.segs, self]];
    if (self.dir && depth !== '0') for (const c of await this.#children(p)) rows.push([[...p.segs, c.name], c]);
    const body =
      '<?xml version="1.0" encoding="utf-8"?>\n<D:multistatus xmlns:D="DAV:">' +
      rows
        .map(([segs, e]) => {
          const props = [
            `<D:displayname>${xml(segs.length > 1 ? e.name : 'MeshDrop')}</D:displayname>`,
            e.dir ? '<D:resourcetype><D:collection/></D:resourcetype>' : '<D:resourcetype/>',
            e.mtime ? `<D:getlastmodified>${new Date(e.mtime).toUTCString()}</D:getlastmodified>` : '',
            e.dir ? '' : `<D:getcontentlength>${e.size}</D:getcontentlength><D:getcontenttype>${xml(mimeOf(e.name))}</D:getcontenttype>`,
          ].join('');
          return `<D:response><D:href>${xml(href(segs, e.dir))}</D:href><D:propstat><D:prop>${props}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>`;
        })
        .join('') +
      '</D:multistatus>';
    const buf = Buffer.from(body);
    res.writeHead(207, { 'Content-Type': 'application/xml; charset=utf-8', 'Content-Length': buf.length });
    res.end(buf);
  }

  async #get(req: IncomingMessage, res: ServerResponse, p: { segs: string[]; deviceId?: string; vpath: string }, head: boolean): Promise<void> {
    req.resume();
    const e = await this.#stat(p);
    if (e.dir) {
      // a plain listing for a browser
      const list = (await this.#children(p)).map((c) => `<li><a href="${xml(href([...p.segs, c.name], c.dir))}">${xml(c.name)}${c.dir ? '/' : ''}</a></li>`).join('');
      const buf = Buffer.from(`<!doctype html><meta charset="utf-8"><ul>${list}</ul>`);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Content-Length': buf.length });
      return void res.end(head ? undefined : buf);
    }
    let start = 0;
    let end = e.size - 1;
    let status = 200;
    const range = /^bytes=(\d*)-(\d*)$/.exec(String(req.headers.range ?? ''));
    if (range && e.size > 0) {
      if (range[1]) {
        start = Number(range[1]);
        if (range[2]) end = Math.min(end, Number(range[2]));
      } else if (range[2]) {
        start = Math.max(0, e.size - Number(range[2]));
      }
      if (start > end || start >= e.size) {
        res.writeHead(416, { 'Content-Range': `bytes */${e.size}`, 'Content-Length': 0 });
        return void res.end();
      }
      status = 206;
    }
    const len = e.size === 0 ? 0 : end - start + 1;
    res.writeHead(status, {
      'Content-Type': mimeOf(e.name),
      'Content-Length': len,
      'Accept-Ranges': 'bytes',
      ...(e.mtime ? { 'Last-Modified': new Date(e.mtime).toUTCString() } : {}),
      ...(status === 206 ? { 'Content-Range': `bytes ${start}-${end}/${e.size}` } : {}),
    });
    if (head || len === 0) return void res.end();
    let closed = false;
    res.on('close', () => (closed = true));
    // read ahead: up to DAV_WINDOW pieces requested, written in order
    const ahead: Promise<Buffer>[] = [];
    const piece = (at: number) => {
      const want = Math.min(FS_READ, end - at + 1);
      const job = this.#fs(p.deviceId!, { op: 'read', path: p.vpath, off: at, len: want }, 60_000).then((r) => Buffer.from(String(r.data ?? ''), 'base64'));
      job.catch(() => undefined); // an error is raised where the piece is awaited
      return job;
    };
    let next = start;
    let sent = start;
    try {
      while (!closed && sent <= end) {
        while (ahead.length < DAV_WINDOW && next <= end) {
          ahead.push(piece(next));
          next += Math.min(FS_READ, end - next + 1);
        }
        const data = await ahead.shift()!;
        if (data.length === 0) break;
        if (!res.write(data)) await new Promise<void>((ok) => res.once('drain', ok).once('close', ok));
        // a short piece (the phone sent less than asked): continue from where it stopped
        if (data.length < Math.min(FS_READ, end - sent + 1)) {
          sent += data.length;
          ahead.length = 0;
          next = sent;
        } else {
          sent += data.length;
        }
      }
    } finally {
      await Promise.allSettled(ahead);
    }
    res.end();
  }

  async #put(req: IncomingMessage, res: ServerResponse, p: { segs: string[]; deviceId?: string; vpath: string }): Promise<void> {
    let off = 0;
    let pend: Buffer[] = [];
    let pendLen = 0;
    // pieces in flight. The first (offset 0) goes alone: it creates the part file; the last (done) waits
    // for all the others, because it moves the file into place
    const flying = new Set<Promise<unknown>>();
    let failed: unknown;
    const settle = async () => {
      await Promise.allSettled([...flying]);
      if (failed) throw failed;
    };
    const flush = async (done: boolean) => {
      const all = Buffer.concat(pend, pendLen);
      pend = [];
      pendLen = 0;
      for (let i = 0; i < all.length || (done && i === 0); i += FS_WRITE) {
        const piece = all.subarray(i, i + FS_WRITE);
        const last = done && i + FS_WRITE >= all.length;
        const at = off;
        off += piece.length;
        const send = () => this.#fs(p.deviceId!, { op: 'write', path: p.vpath, off: at, data: piece.toString('base64'), done: last }, 60_000);
        if (at === 0 || last) {
          await settle();
          await send();
        } else {
          while (flying.size >= DAV_WINDOW) await Promise.race([...flying]).catch(() => undefined);
          if (failed) throw failed;
          const job: Promise<unknown> = send().catch((e: unknown) => {
            failed ??= e;
          }).finally(() => flying.delete(job));
          flying.add(job);
        }
        if (last) break;
      }
    };
    for await (const chunk of req as AsyncIterable<Buffer>) {
      pend.push(chunk);
      pendLen += chunk.length;
      // keep one piece back so the last request can carry done:true
      if (pendLen > FS_WRITE * 2) {
        const all = Buffer.concat(pend, pendLen);
        const keep = all.length % FS_WRITE || FS_WRITE;
        pend = [all.subarray(0, all.length - keep)];
        pendLen = all.length - keep;
        await flush(false);
        pend = [all.subarray(all.length - keep)];
        pendLen = keep;
      }
    }
    await flush(true);
    this.#empty(res, 201);
  }
}
