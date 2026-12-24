// Google Drive as a folder in the file manager: in the Rust core (packages/core-rs/src/drive_mount.rs) and in
// TypeScript, the same, against a Drive server on this computer.
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreAsync } from '@meshdrop/core/src/rust-engine.ts';
import { GDriveManager } from '../src/main/gdrive.ts';
import type { MountedPaste } from '../src/main/gdrive-mount-paste.ts';
import { fakeDrive } from './fake-drive.ts';

let server: Awaited<ReturnType<typeof fakeDrive>>;
beforeAll(async () => {
  server = await fakeDrive();
  if (engineKind() === 'rust') await coreAsync('driveBase', { base: server.base });
  const real = globalThis.fetch;
  vi.stubGlobal('fetch', (url: string | URL, init?: RequestInit) => real(String(url).replace('https://www.googleapis.com', server.base), init));
});
afterAll(() => {
  vi.unstubAllGlobals();
  server.close();
});

describe.each(engineKind() === 'rust' ? ['core', 'typescript'] : ['typescript'])('the mounted Drive in %s', (where) => {
  let dir = '';
  let drive: GDriveManager;
  let port = 0;
  type Inner = {
    getAccessToken: () => Promise<string>; isOnMeteredOrCellular: () => Promise<boolean>; isAuthenticated: () => boolean;
    state: { config: { webdavPort: number } }; handleHttp: (...a: unknown[]) => Promise<void>;
  };
  let inner: Inner;

  beforeEach(() => {
    [server.nodes, dir] = [[], realpathSync(mkdtempSync(join(tmpdir(), 'mdrop-mount-')))];
    drive = new GDriveManager(join(dir, 'home'), undefined, where === 'core' ? '/no/helper' : undefined);
    inner = drive as unknown as Inner;
    inner.getAccessToken = async () => 'tok';
    inner.isOnMeteredOrCellular = async () => false;
    inner.isAuthenticated = () => true;
    port = inner.state.config.webdavPort;
  });
  afterEach(() => {
    drive.stop();
    rmSync(dir, { recursive: true, force: true });
  });

  const put = (name: string, text: string) => {
    mkdirSync(dirname(join(dir, name)), { recursive: true });
    writeFileSync(join(dir, name), text);
  };
  const paste = async (args: Partial<MountedPaste> & { paths: string[] }) => {
    const message = await drive.uploadMountedPaste({ port, destination: ['Work'], cut: false, ...args, paths: args.paths.map((p) => join(dir, p)) });
    for (let i = 0; i < 200 && drive.getPublicState().transfers.some((t) => t.status !== 'completed'); i++) await new Promise((r) => setTimeout(r, 25));
    expect(drive.getPublicState().transfers.filter((t) => t.status !== 'completed')).toEqual([]);
    return message;
  };
  const refused = async (p: Promise<unknown>) => p.then(() => 'done', (e: { message: string; itemName?: string; canMerge?: boolean }) => (e.itemName === undefined ? e.message : [e.itemName, e.canMerge]));

  it('takes files and folders, and asks when a name is taken', async () => {
    const work = server.add('Work', 'root');
    put('a.txt', 'one');
    put('dir/b.txt', 'two');
    put('dir/in/c.txt', 'three');
    expect(await paste({ paths: ['a.txt', 'dir'] })).toBe('Queued 3 file(s) in Reefora Drop.');
    expect(server.onDrive()).toEqual({ 'Work/a.txt': 'one', 'Work/dir/b.txt': 'two', 'Work/dir/in/c.txt': 'three' });
    expect(drive.getPublicState().transfers.map((t) => [t.fileName, t.driveFolderName, t.batchName]).sort()).toEqual([
      ['a.txt', 'My Drive / Work', '2 items from Reefora Files'], ['b.txt', 'My Drive / Work / dir', '2 items from Reefora Files'], ['c.txt', 'My Drive / Work / dir / in', '2 items from Reefora Files'],
    ]);
    expect(await paste({ paths: ['a.txt'] })).toBe('Already available on Google Drive.');
    expect(await refused(paste({ paths: ['dir'] }))).toEqual(['dir', true]);
    put('a.txt', 'one, changed');
    expect(await refused(paste({ paths: ['a.txt'] }))).toEqual(['a.txt', false]);
    expect(await paste({ paths: ['a.txt'], conflict: 'numbered' })).toBe('Queued 1 file(s) in Reefora Drop.');
    put('dir/b.txt', 'two, changed');
    put('dir/new.txt', 'four');
    server.add('in 2', work.id, Buffer.from('x'));
    await paste({ paths: ['dir'], conflict: 'merge' });
    await paste({ paths: ['dir'], conflict: 'numbered' });
    expect(server.onDrive()).toEqual({
      'Work/a.txt': 'one', 'Work/a (2).txt': 'one, changed', 'Work/in 2': 'x',
      'Work/dir/b.txt': 'two', 'Work/dir/b (2).txt': 'two, changed', 'Work/dir/new.txt': 'four', 'Work/dir/in/c.txt': 'three',
      'Work/dir (2)/b.txt': 'two, changed', 'Work/dir (2)/new.txt': 'four', 'Work/dir (2)/in/c.txt': 'three',
    });
    symlinkSync('a.txt', join(dir, 'link'));
    expect(await refused(paste({ paths: ['link'] }))).toContain('is a link or special file');
    expect(await refused(paste({ paths: ['a.txt'], destination: ['None'] }))).toBe('Drive folder “None” is missing or ambiguous.');
    expect(await refused(paste({ paths: ['a.txt', 'dir/../a.txt'] }))).toBe('Choose source items with distinct names.');
  });

  it('a Cut leaves nothing here that is on Drive, and keeps what changed', async () => {
    const work = server.add('Work', 'root');
    put('dir/b.txt', 'two');
    put('dir/in/c.txt', 'three');
    mkdirSync(join(dir, 'dir/empty/deep'), { recursive: true });
    put('there.txt', 'same');
    server.add('there.txt', work.id, Buffer.from('same'));
    await paste({ paths: ['dir', 'there.txt'], cut: true });
    expect(server.onDrive()).toEqual({ 'Work/there.txt': 'same', 'Work/dir/b.txt': 'two', 'Work/dir/in/c.txt': 'three' });
    expect(server.nodes.filter((n) => !n.data).map((n) => n.name).sort()).toEqual(['Work', 'deep', 'dir', 'empty', 'in']);
    expect([existsSync(join(dir, 'dir')), existsSync(join(dir, 'there.txt')), existsSync(dir)]).toEqual([false, false, true]);
    expect(drive.getPublicState().transfers.every((t) => t.deletedLocal)).toBe(true);
    // changed between the paste and the upload: the upload does not take it for the pasted one
    put('late.txt', 'before');
    const queued = drive.uploadMountedPaste({ port, destination: ['Work'], cut: true, paths: [join(dir, 'late.txt')] });
    inner.isOnMeteredOrCellular = async () => { put('late.txt', 'after that, more'); return false; };
    await queued;
    for (let i = 0; i < 100 && drive.getPublicState().transfers.some((t) => t.status === 'active'); i++) await new Promise((r) => setTimeout(r, 25));
    expect(existsSync(join(dir, 'late.txt'))).toBe(true);
  });

  it('moves, copies and trashes on Drive itself', async () => {
    const [a, b] = [server.add('A', 'root'), server.add('B', 'root')];
    const sub = server.add('sub', a.id);
    server.add('1.txt', sub.id, Buffer.from('1'));
    server.add('2.txt', a.id, Buffer.from('2'));
    const run = (args: object) => refused(drive.manageMountedDrive({ port, destination: [], ...args } as unknown as Parameters<typeof drive.manageMountedDrive>[0]).then((m) => { throw new Error(m); }));
    expect(await run({ operation: 'new-folder', name: 'C' })).toBe('Folder created on Google Drive.');
    expect(await run({ operation: 'new-folder', name: 'C' })).toBe('“C” already exists here.');
    expect(await run({ operation: 'relocate', destination: ['B'], sources: [['A', 'sub'], ['A', '2.txt']], cut: false })).toBe('Copied on Google Drive.');
    expect(server.onDrive()).toEqual({ 'A/sub/1.txt': '1', 'A/2.txt': '2', 'B/sub/1.txt': '1', 'B/2.txt': '2' });
    expect(await run({ operation: 'relocate', destination: ['B'], sources: [['A', 'sub']], cut: true })).toEqual(['sub', true]);
    expect(await run({ operation: 'relocate', destination: ['B'], sources: [['A', '2.txt']], cut: true })).toEqual(['2.txt', false]);
    expect(await run({ operation: 'relocate', destination: ['B'], sources: [['A', 'sub'], ['A', '2.txt']], cut: true, conflict: 'merge' })).toBe('Moved on Google Drive.');
    expect(server.onDrive()).toEqual({ 'B/sub/1.txt': '1', 'B/sub/1 (2).txt': '1', 'B/2.txt': '2', 'B/2 (2).txt': '2' });
    expect(sub.trashed).toBe(true); // empty after the move
    expect(await run({ operation: 'relocate', destination: ['B'], sources: [['B', '2.txt']], cut: true })).toBe('Already in this Google Drive folder.');
    expect(await run({ operation: 'relocate', destination: ['B', 'sub'], sources: [['B']], cut: true })).toBe('Choose a destination outside the selected folders.');
    expect(await run({ operation: 'relocate', destination: [], sources: [['B', 'sub'], ['B', 'sub', '1.txt']], cut: true })).toBe('Select each item once without also selecting its parent folder.');
    expect(await run({ operation: 'relocate', destination: [], sources: [['B', 'sub']], cut: true })).toBe('Moved on Google Drive.');
    expect(await run({ operation: 'trash', sources: [['sub', '1.txt'], ['B', '2.txt']] })).toBe('Moved to Google Drive Trash.');
    expect(server.onDrive()).toEqual({ 'sub/1 (2).txt': '1', 'B/2 (2).txt': '2' });
    expect(await run({ operation: 'trash', sources: [['nothing']] })).toBe('Drive item “nothing” is missing or ambiguous.');
    expect(b.parent).toBe('root');
  });

  it('answers WebDAV', async () => {
    const odd = server.add("a & b's (100%)", 'root');
    server.add('ünï <1>.txt', odd.id, Buffer.from('0123456789'));
    const web = createServer((req, res) => void inner.handleHttp(req, res).catch((e: Error) => { res.statusCode = 500; res.end(e.message); }));
    await new Promise<void>((r) => web.listen(0, '127.0.0.1', r));
    const get = async (method: string, path: string, headers: Record<string, string> = {}) => {
      const r = await fetch(`http://127.0.0.1:${(web.address() as AddressInfo).port}/webdav/${path}`, { method, headers });
      return { status: r.status, text: await r.text(), type: r.headers.get('content-type'), length: r.headers.get('content-length'), range: r.headers.get('content-range') };
    };
    const folder = encodeURIComponent(odd.name);
    const file = `${folder}/${encodeURIComponent('ünï <1>.txt')}`;
    const top = await get('PROPFIND', '');
    expect([top.status, top.type]).toEqual([207, 'application/xml; charset=utf-8']);
    expect(top.text).toContain(`<D:href>/webdav/${folder}/</D:href><D:propstat><D:prop><D:displayname>a &amp; b's (100%)</D:displayname><D:resourcetype><D:collection/></D:resourcetype>`);
    expect((await get('PROPFIND', '', { depth: '0' })).text).not.toContain('100%');
    expect((await get('PROPFIND', folder)).text).toBe('<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">'
      + `<D:response><D:href>/webdav/${folder}/</D:href><D:propstat><D:prop><D:displayname>a &amp; b's (100%)</D:displayname><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>`
      + `<D:response><D:href>/webdav/${file}</D:href><D:propstat><D:prop><D:displayname>ünï &lt;1&gt;.txt</D:displayname><D:resourcetype/><D:getcontentlength>10</D:getcontentlength><D:getcontenttype>text/plain</D:getcontenttype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>`);
    expect(await get('HEAD', file)).toMatchObject({ status: 200, length: '10', type: 'text/plain' });
    expect(await get('GET', file)).toMatchObject({ status: 200, text: '0123456789', type: 'text/plain' });
    expect(await get('GET', file, { range: 'bytes=2-4' })).toMatchObject({ status: 206, text: '234', range: 'bytes 2-4/10' });
    expect(await get('GET', folder)).toMatchObject({ status: 200, text: 'MeshDrop Google Drive WebDAV' });
    expect(await get('GET', 'none')).toMatchObject({ status: 404, text: 'Not found' });
    expect((await get('MKCOL', `${folder}/new`)).status).toBe(201);
    expect((await get('MKCOL', 'none/new')).status).toBe(409);
    expect((await get('MKCOL', '')).status).toBe(405);
    expect((await get('DELETE', file)).status).toBe(405);
    expect((await get('OPTIONS', '')).status).toBe(200);
    expect(server.nodes.at(-1)).toMatchObject({ name: 'new', parent: odd.id });
    inner.getAccessToken = async () => { throw new Error('signed out'); };
    expect((await get('GET', '')).status).toBe(200);
    expect(await get('GET', file)).toMatchObject({ status: 500, text: 'signed out' });
    web.close();
  });
});
