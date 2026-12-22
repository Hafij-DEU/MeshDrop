// Google Drive in the Rust core (packages/core-rs/src/drive.rs), against a Drive server on this computer.
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreAsync } from '@meshdrop/core/src/rust-engine.ts';
import { GDriveManager, type GDriveTransfer } from '../src/main/gdrive.ts';

const sha = (b: Buffer) => createHash('sha256').update(b).digest('hex');
const MB = 1024 * 1024;

describe.skipIf(engineKind() !== 'rust')('Google Drive in the core', () => {
  let server: Server;
  let origin = '';
  let dir = '';
  const files = new Map<string, Buffer>();
  const sessions = new Map<string, { size: number; got: Buffer }>();
  let log: string[] = [];
  /** Answers given instead of the real one, by `METHOD path`, in order. */
  let faults: Array<{ match: RegExp; status: number }> = [];
  let keep = Infinity;
  let sum = (b: Buffer): string => sha(b);
  let chunkDelay = 0;
  let email = '';
  let forms: URLSearchParams[] = [];

  const read = async (req: IncomingMessage) => {
    const parts: Buffer[] = [];
    for await (const c of req) parts.push(c as Buffer);
    return Buffer.concat(parts);
  };

  beforeAll(async () => {
    server = createServer(async (req, res) => {
      const u = new URL(req.url!, origin);
      const body = await read(req);
      const line = `${req.method} ${u.pathname} ${req.headers['content-range'] ?? req.headers.range ?? ''}`.trim();
      log.push(line);
      const f = faults.findIndex((x) => x.match.test(line));
      if (f >= 0) return void res.writeHead(faults.splice(f, 1)[0]!.status).end('{}');
      const json = (v: unknown, status = 200) => void res.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(v));
      const created = (data: Buffer) => {
        const id = `f${files.size + 1}`;
        files.set(id, data);
        json({ id, sha256Checksum: sum(data) });
      };
      if (u.pathname === '/session') {
        const s = sessions.get(u.searchParams.get('id')!);
        if (!s) return json({}, 404);
        if (body.length) {
          if (chunkDelay) await new Promise((r) => setTimeout(r, chunkDelay));
          expect(Number(/bytes (\d+)-/.exec(String(req.headers['content-range']))![1])).toBe(s.got.length);
          s.got = Buffer.concat([s.got, body.subarray(0, keep)]);
        }
        if (s.got.length === s.size) return created(s.got);
        return void res.writeHead(308, s.got.length ? { Range: `bytes=0-${s.got.length - 1}` } : {}).end();
      }
      if (u.pathname === '/token') {
        const f = new URLSearchParams(body.toString());
        forms.push(f);
        if (f.get('code') === 'bad') return json({ error: 'invalid_grant', error_description: 'Malformed auth code.' }, 400);
        return json({ access_token: 'tok', expires_in: 3600, ...(f.get('code') ? { refresh_token: `refresh of ${email}` } : {}) });
      }
      if (u.pathname === '/revoke') return forms.push(new URLSearchParams(body.toString())), json({});
      if (req.headers.authorization !== 'Bearer tok') return json({ error: { message: 'bad token' } }, 401);
      if (u.pathname === '/upload/drive/v3/files' && u.searchParams.get('uploadType') === 'multipart') {
        const start = body.indexOf('octet-stream\r\n\r\n') + 16;
        return created(body.subarray(start, body.lastIndexOf('\r\n--')));
      }
      if (u.pathname === '/upload/drive/v3/files') {
        const id = `s${sessions.size + 1}`;
        sessions.set(id, { size: Number(req.headers['x-upload-content-length']), got: Buffer.alloc(0) });
        return void res.writeHead(200, { Location: `${origin}/session?id=${id}` }).end();
      }
      if (u.pathname === '/drive/v3/about') return json({ user: { emailAddress: email }, storageQuota: { usage: '5', limit: '100' } });
      if (u.pathname === '/drive/v3/files' && req.method === 'GET') {
        const page = u.searchParams.get('pageToken');
        if (u.searchParams.get('q')!.includes("name = 'Old'")) return json({ files: [{ id: 'old' }] });
        if (u.searchParams.get('q')!.includes('name = ')) return json({ files: [] });
        return json(page ? { files: [{ id: 'b', name: 'b', mimeType: 'text/plain', size: '12' }] } : { nextPageToken: 'p 2', files: [{ id: 'a', name: 'a', mimeType: 'application/vnd.google-apps.folder' }] });
      }
      if (u.pathname === '/drive/v3/files') return json({ id: 'new', name: (JSON.parse(body.toString()) as { name: string }).name });
      const id = u.pathname.split('/').pop()!;
      if (req.method === 'PATCH') return json({}, id === 'gone' ? 404 : 200);
      const data = files.get(id);
      if (!data) return json({}, 404);
      if (u.searchParams.get('alt') !== 'media') return json({ sha256Checksum: sum(data) });
      const from = Number(/bytes=(\d+)-/.exec(req.headers.range ?? '')?.[1] ?? 0);
      if (from >= data.length && from) return void res.writeHead(416, { 'Content-Range': `bytes */${data.length}` }).end();
      res.writeHead(from ? 206 : 200, { 'Content-Length': data.length - from }).end(data.subarray(from));
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    await coreAsync('driveBase', { base: origin });
  });
  afterAll(() => void server.close());
  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'mdrop-drive-'));
    files.clear();
    sessions.clear();
    [log, faults, keep, sum, chunkDelay] = [[], [], Infinity, sha, 0];
    return () => rmSync(dir, { recursive: true, force: true });
  });

  const run = async (args: Record<string, unknown>) => {
    const id = await coreAsync<number>('driveStart', { token: 'tok', chunk: 2 * MB, name: 'x', ...args });
    for (let seen = 0; ; ) {
      const s = await coreAsync<{ version: number; session: string | null; end: Record<string, unknown> | null }>('driveWait', { id, seen });
      if (s.end) return { ...s.end, session: s.session };
      seen = s.version;
    }
  };
  const file = (size: number) => {
    const data = randomBytes(size);
    writeFileSync(join(dir, 'src'), data);
    return { data, path: join(dir, 'src') };
  };

  it('sends a small file in one request, again after a 503', async () => {
    const { data, path } = file(70_000);
    faults.push({ match: /^POST/, status: 503 });
    expect(await run({ direction: 'upload', path })).toMatchObject({ ok: true, verified: 'sha256', hash: sha(data), bytes: 70_000 });
    expect(files.get('f1')!.equals(data)).toBe(true);
    writeFileSync(path, '');
    expect(await run({ direction: 'upload', path })).toMatchObject({ ok: true, bytes: 0 });
  });

  it('sends a big file in chunks and goes on from the byte the server has', async () => {
    const { data, path } = file(9 * MB + 5);
    keep = 1.5 * MB; // the server takes only part of each chunk
    faults.push({ match: /session bytes 3\d+-/, status: 500 });
    expect(await run({ direction: 'upload', path })).toMatchObject({ ok: true, verified: 'sha256' });
    expect(files.get('f1')!.equals(data)).toBe(true);
  });

  it('resumes a saved session, and starts again when Google forgot it', async () => {
    const { data, path } = file(6 * MB);
    sessions.set('old', { size: 6 * MB, got: data.subarray(0, 4 * MB) });
    expect(await run({ direction: 'upload', path, session: `${origin}/session?id=old` })).toMatchObject({ ok: true });
    expect(log).toEqual([`PUT /session bytes */${6 * MB}`, `PUT /session bytes ${4 * MB}-${6 * MB - 1}/${6 * MB}`]);
    expect(await run({ direction: 'upload', path, session: `${origin}/session?id=lost` })).toMatchObject({ ok: true });
    expect(files.get('f2')!.equals(data)).toBe(true);
  });

  it('says what went wrong: a busy status check, a bad checksum, a missing file, a bad token', async () => {
    const { path } = file(6 * MB);
    faults.push({ match: /session/, status: 503 });
    sessions.set('old', { size: 6 * MB, got: Buffer.alloc(0) });
    const session = `${origin}/session?id=old`;
    expect(await run({ direction: 'upload', path, session })).toMatchObject({ ok: false, error: 'Upload status check failed (503)', session });
    sum = () => 'ab';
    expect(await run({ direction: 'upload', path })).toMatchObject({ ok: false, kind: 'mismatch' });
    expect(await run({ direction: 'upload', path: join(dir, 'none') })).toMatchObject({ ok: false, kind: 'file', code: 'ENOENT' });
    expect(await run({ direction: 'upload', path, token: 'old' })).toMatchObject({ ok: false, status: 401 });
  });

  it('downloads, resumes a partial file and throws away a wrong one', async () => {
    const data = randomBytes(3 * MB);
    files.set('d', data);
    const path = join(dir, 'out');
    writeFileSync(`${path}.part`, data.subarray(0, MB));
    expect(await run({ direction: 'download', driveId: 'd', path })).toMatchObject({ ok: true, verified: 'sha256', bytes: 3 * MB });
    expect(log[0]).toBe(`GET /drive/v3/files/d bytes=${MB}-`);
    expect(readFileSync(path).equals(data)).toBe(true);
    // complete but not renamed yet
    writeFileSync(`${path}.part`, data);
    expect(await run({ direction: 'download', driveId: 'd', path })).toMatchObject({ ok: true });
    writeFileSync(`${path}.part`, randomBytes(MB));
    expect(await run({ direction: 'download', driveId: 'd', path })).toMatchObject({ ok: false, kind: 'mismatch' });
    expect(existsSync(`${path}.part`)).toBe(false);
  });

  it('stops at once', async () => {
    const { path } = file(8 * MB);
    chunkDelay = 1500;
    const id = await coreAsync<number>('driveStart', { direction: 'upload', token: 'tok', chunk: 2 * MB, name: 'x', path });
    await coreAsync('driveWait', { id, seen: 2 });
    const t0 = Date.now();
    await coreAsync('driveStop', { id });
    expect(Date.now() - t0).toBeLessThan(500);
    await expect(coreAsync('driveWait', { id, seen: 0 })).rejects.toThrow('no such Drive transfer');
  });

  it('lists every page, makes or finds folders, trashes and hashes', async () => {
    const l = await coreAsync<Array<Record<string, unknown>>>('driveList', { token: 'tok', parentId: "it's" });
    expect(l).toMatchObject([{ id: 'a', isFolder: true, size: 0 }, { id: 'b', isFolder: false, size: 12 }]);
    await expect(coreAsync('driveList', { token: 'no' })).rejects.toThrow('Drive list failed (401): bad token');
    expect(await coreAsync('driveFolder', { token: 'tok', name: 'Old', find: true })).toMatchObject({ id: 'old' });
    expect(await coreAsync('driveFolder', { token: 'tok', name: 'New', find: true })).toMatchObject({ id: 'new' });
    expect(await coreAsync('driveTrash', { token: 'tok', ids: ['1', '2', 'gone'] })).toEqual({ trashed: 2, failed: 1 });
    const { data, path } = file(100);
    expect(await coreAsync('driveHash', { paths: [path, join(dir, 'none')] })).toEqual({ [path]: sha(data) });
    expect(await coreAsync('driveHash', { paths: [path], md5: true })).toEqual({ [path]: createHash('md5').update(data).digest('hex') });
  });

  it('runs the desktop queue: upload, delete the local copy, download', async () => {
    const drive = new GDriveManager(dir, undefined, '/no/helper');
    const inner = drive as unknown as { getAccessToken: () => Promise<string>; isOnMeteredOrCellular: () => Promise<boolean>; state: { transfers: GDriveTransfer[] } };
    inner.getAccessToken = async () => 'tok';
    inner.isOnMeteredOrCellular = async () => false;
    const { data, path } = file(6 * MB);
    drive.queueFileUpload(path, 'root', true);
    const done = async (n: number) => {
      for (let i = 0; i < 100 && drive.getPublicState().transfers.filter((t) => t.status === 'completed').length < n; i++) await new Promise((r) => setTimeout(r, 50));
      return drive.getPublicState().transfers;
    };
    expect(await done(1)).toMatchObject([{ status: 'completed', deletedLocal: true, verified: 'sha256', doneBytes: 6 * MB }]);
    expect(existsSync(path)).toBe(false);
    expect(files.get('f1')!.equals(data)).toBe(true);
    drive.stop();
  });

  it('signs in to two accounts, renews a token, switches and signs out', async () => {
    const drive = new GDriveManager(dir, undefined, '/no/helper');
    drive.saveConfig({ clientId: 'client', clientSecret: 'secret' });
    const inner = drive as unknown as { exchangeCode: (code: string, state: string) => Promise<string>; getAccessToken: () => Promise<string>; state: { config: { expiresAt?: number; refreshToken?: string } } };
    forms = [];
    const signIn = async (as: string, code = 'c0de') => {
      email = as;
      return inner.exchangeCode(code, new URL(drive.startAuthUrl()).searchParams.get('state')!);
    };
    expect(await signIn('a@example.com')).toBe('a@example.com');
    expect(Object.fromEntries(forms[0]!)).toMatchObject({ client_id: 'client', client_secret: 'secret', code: 'c0de', grant_type: 'authorization_code', code_verifier: expect.stringMatching(/^[\w-]{43}$/) as string });
    await signIn('b@example.com');
    expect(drive.getPublicState()).toMatchObject({ accountEmail: 'b@example.com', quotaUsageBytes: 5, quotaLimitBytes: 100, accounts: [{ email: 'a@example.com' }, { email: 'b@example.com', active: true }] });
    drive.startAuthUrl();
    await expect(inner.exchangeCode('c0de', 'other')).rejects.toThrow('state mismatch');
    await expect(signIn('c@example.com', 'bad')).rejects.toThrow('Malformed auth code.');

    drive.switchAccount('a@example.com');
    expect(inner.state.config.refreshToken).toBe('refresh of a@example.com');
    inner.state.config.expiresAt = 1;
    expect(await inner.getAccessToken()).toBe('tok');
    expect(Object.fromEntries(forms.at(-1)!)).toEqual({ client_id: 'client', client_secret: 'secret', grant_type: 'refresh_token', refresh_token: 'refresh of a@example.com' });
    // what is saved survives a restart
    expect(new GDriveManager(dir, undefined, '/no/helper').getPublicState()).toMatchObject({ accountEmail: 'a@example.com', accounts: [{}, {}] });

    expect(drive.removeAccount('a@example.com')).toMatchObject({ accountEmail: 'b@example.com', accounts: [{ email: 'b@example.com' }] });
    expect(drive.logout()).toMatchObject({ authenticated: false, accounts: [] });
    for (let i = 0; i < 60 && forms.filter((f) => f.has('token')).length < 2; i++) await new Promise((r) => setTimeout(r, 50));
    expect(forms.flatMap((f) => f.getAll('token')).sort()).toEqual(['refresh of a@example.com', 'refresh of b@example.com']);
    drive.stop();
  });
});
