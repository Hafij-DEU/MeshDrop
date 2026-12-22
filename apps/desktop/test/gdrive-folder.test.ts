// Uploading a folder to Google Drive and checking it: in the Rust core (packages/core-rs/src/drive_folder.rs)
// and in TypeScript, the same, against a Drive server on this computer.
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { tmpdir } from 'node:os';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreAsync } from '@meshdrop/core/src/rust-engine.ts';
import { GDriveManager } from '../src/main/gdrive.ts';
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

describe.each(engineKind() === 'rust' ? ['core', 'typescript'] : ['typescript'])('a Drive folder in %s', (where) => {
  let dir = '';
  let local = '';
  let drive: GDriveManager;
  type Inner = { getAccessToken: () => Promise<string>; isOnMeteredOrCellular: () => Promise<boolean>; pumpQueue: () => void };

  beforeEach(() => {
    [server.nodes, dir] = [[], mkdtempSync(join(tmpdir(), 'mdrop-folder-'))];
    local = join(dir, 'Photos');
    mkdirSync(local);
    drive = new GDriveManager(join(dir, 'home'), undefined, where === 'core' ? '/no/helper' : undefined);
    const inner = drive as unknown as Inner;
    inner.getAccessToken = async () => 'tok';
    inner.isOnMeteredOrCellular = async () => false;
  });
  afterEach(() => {
    drive.stop();
    rmSync(dir, { recursive: true, force: true });
  });

  const put = (name: string, text: string) => {
    mkdirSync(dirname(join(local, name)), { recursive: true });
    writeFileSync(join(local, name), text);
  };
  const uploaded = async () => {
    for (let i = 0; i < 200 && drive.getPublicState().transfers.some((t) => t.status !== 'completed'); i++) await new Promise((r) => setTimeout(r, 25));
    expect(drive.getPublicState().transfers.filter((t) => t.status !== 'completed')).toEqual([]);
  };
  const paths = () => drive.getPublicState().transfers.map((t) => t.localPath.slice(local.length + 1)).sort();

  it('is compared, made and filled; the check says so', async () => {
    put('a.txt', 'one');
    put('same.txt', 'same');
    put('changed.txt', 'here');
    put('.hidden', 'x');
    put('half.part', 'x');
    put('sub/deep/b.txt', 'two');
    put('sub/c.txt', 'three');
    put('taken/d.txt', 'four');
    const root = server.add('Photos', 'top');
    server.add('same.txt', root.id, Buffer.from('same'));
    server.add('changed.txt', root.id, Buffer.from('there'));
    server.add('taken', root.id, Buffer.from('a file with the name of a folder'));
    const before = server.nodes.length;
    let asked: unknown;
    expect(await drive.uploadFolder(local, 'top', false, 'My Drive', async (plan) => { asked = { ...plan, examples: plan.examples.length }; return false; })).toMatchObject({ queued: 0 });
    expect(asked).toEqual({ folder: 'Photos', files: 6, queued: 3, alreadyOnDrive: 1, conflicts: 2, examples: 3 });
    expect(server.nodes).toHaveLength(before); // the comparison changes nothing
    const phases: string[] = [];
    const { queued, batchId } = await drive.uploadFolder(local, 'top', false, 'My Drive', async () => true, (p) => phases.push(p.phase));
    expect(queued).toBe(3);
    expect([...new Set(phases)]).toEqual(['scanning', 'comparing', 'review', 'queuing']);
    expect(drive.getPublicState().transfers.every((t) => t.batchId === batchId && t.batchRootDriveId === root.id && t.batchExpectedFiles === 3)).toBe(true);
    expect(drive.getPublicState().transfers.map((t) => t.driveFolderName).sort()).toEqual(['My Drive / Photos', 'My Drive / Photos / sub', 'My Drive / Photos / sub/deep']);
    await uploaded();
    expect(server.onDrive()).toEqual({
      'Photos/a.txt': 'one', 'Photos/same.txt': 'same', 'Photos/changed.txt': 'there', 'Photos/taken': 'a file with the name of a folder', 'Photos/sub/deep/b.txt': 'two', 'Photos/sub/c.txt': 'three',
    });

    const report = await drive.verifyFolder(local, root.id, 'Photos');
    expect(report).toMatchObject({ totalLocalFiles: 6, verifiedFiles: 4, verifiedBytes: 15, totalLocalBytes: 23, extraRemoteFiles: 1, algorithm: 'SHA-256', safeToDelete: false, driveFolderName: 'Photos' });
    expect(report.missing).toEqual([{ localPath: join(local, 'taken/d.txt'), relPath: 'taken/d.txt', size: 4 }]);
    expect(report.mismatched).toEqual([{ localPath: join(local, 'changed.txt'), relPath: 'changed.txt', size: 4, reason: 'Size mismatch (local 4 B vs Drive 5 B)' }]);
  });

  it('is made when it is not there; a file sent again finds its place; then all is safe', async () => {
    put('x/y/1.txt', '1');
    put('2.txt', '2');
    await drive.uploadFolder(local, 'top', false, 'My Drive', async () => true);
    await uploaded();
    const root = server.nodes.find((n) => n.name === 'Photos')!;
    expect(server.nodes.filter((n) => !n.data).map((n) => n.name)).toEqual(['Photos', 'x', 'y']);
    expect(await drive.verifyFolder(local, root.id)).toMatchObject({ verifiedFiles: 2, safeToDelete: true, missing: [], mismatched: [] });
    put('x/z/3.txt', '3');
    put('x/y/4.txt', '4');
    const { missing } = await drive.verifyFolder(local, root.id);
    expect(missing.map((m) => m.relPath).sort()).toEqual(['x/y/4.txt', 'x/z/3.txt']);
    expect(await drive.uploadMissingFiles(local, root.id, 'Photos', [...missing.map((m) => m.relPath), 'gone.txt'])).toMatchObject({ queued: 2 });
    await uploaded();
    expect(await drive.verifyFolder(local, root.id)).toMatchObject({ verifiedFiles: 4, safeToDelete: true });
    expect(server.nodes.filter((n) => !n.data)).toHaveLength(4);
  });

  it('is not safe to delete when a part of it could not be read', async () => {
    if (process.getuid!() === 0) return;
    put('a.txt', 'a');
    put('locked/b.txt', 'b');
    const root = server.add('Photos', 'top');
    server.add('a.txt', root.id, Buffer.from('a'));
    chmodSync(join(local, 'locked'), 0);
    const report = await drive.verifyFolder(local, root.id);
    chmodSync(join(local, 'locked'), 0o755);
    expect(report).toMatchObject({ verifiedFiles: 1, safeToDelete: false });
  });

  it('goes on with what is left, and says why it cannot start', async () => {
    (drive as unknown as Inner).pumpQueue = () => {};
    for (let i = 0; i < 300; i++) put(`d${i % 3}/${i}.txt`, `text ${i}`);
    const { batchId, queued } = await drive.uploadFolder(local, 'top', false, 'My Drive', async () => true);
    expect(queued).toBe(300);
    expect(new Set(paths()).size).toBe(300);
    // one file is not in the queue any more, and one of the others is on Drive already
    const [gone, there] = drive.getPublicState().transfers;
    for (const t of [gone!, there!]) drive.removeTransfer(t.id);
    server.add(there!.fileName, there!.driveId, Buffer.from(`text ${there!.fileName.slice(0, -4)}`));
    expect(await drive.uploadRemaining(batchId)).toMatchObject({ queued: 1, batchId });
    expect(new Set(paths()).size).toBe(300);
    expect(drive.getPublicState().transfers.filter((t) => t.status === 'completed').map((t) => [t.fileName, t.verified])).toEqual([[there!.fileName, 'sha256']]);

    server.add('Photos', 'top');
    await expect(drive.uploadFolder(local, 'top', false, 'My Drive', async () => true)).rejects.toThrow('Choose a different Drive destination. "Photos" already exists there');
    mkdirSync(join(dir, 'Empty'));
    await expect(drive.uploadFolder(join(dir, 'Empty'), 'top', false, 'My Drive', async () => true)).rejects.toThrow('Folder has no files to upload');
  });

  it('single files: only those that are not there', async () => {
    for (const n of ['a', 'b', 'c']) put(n, `text ${n}`);
    server.add('a', 'top', Buffer.from('text a'));
    server.add('b', 'top', Buffer.from('other'));
    const files = ['a', 'b', 'c'].map((n) => join(local, n));
    expect(await drive.uploadSelectedFiles(files, 'top', false, 'My Drive')).toMatchObject({ queued: 2, alreadyAvailable: 1, alreadyQueued: 0 });
    await uploaded();
    await expect(drive.uploadSelectedFiles([local], 'top', false, 'My Drive')).rejects.toThrow('"Photos" is not a file.');
  });
});
