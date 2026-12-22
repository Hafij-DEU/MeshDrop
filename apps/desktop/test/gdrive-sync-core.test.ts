// Live Sync in the Rust core (packages/core-rs/src/drive_sync.rs), against a Drive server on this computer.
import { chmodSync, mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreAsync } from '@meshdrop/core/src/rust-engine.ts';
import { GDriveManager, type GDriveLiveRule } from '../src/main/gdrive.ts';
import { fakeDrive } from './fake-drive.ts';

describe.skipIf(engineKind() !== 'rust')('Live Sync in the core', () => {
  let server: Awaited<ReturnType<typeof fakeDrive>>;
  let dir = '';
  let local = '';
  let drive: GDriveManager;
  let rule: GDriveLiveRule;

  beforeAll(async () => {
    server = await fakeDrive();
    await coreAsync('driveBase', { base: server.base });
  });
  afterAll(() => void server.close());

  beforeEach(() => {
    [server.nodes, server.refuseTrash, dir] = [[], false, mkdtempSync(join(tmpdir(), 'mdrop-sync-'))];
    local = join(dir, 'My files');
    mkdirSync(local);
    drive = new GDriveManager(join(dir, 'home'), undefined, '/no/helper');
    rule = { id: 'r', localPath: local, driveFolderId: 'top', driveFolderName: 'Top', deleteLocalAfter: false, enabled: true, syncMode: 'mirror' };
    const inner = drive as unknown as { getAccessToken: () => Promise<string>; isOnMeteredOrCellular: () => Promise<boolean>; state: { liveRules: GDriveLiveRule[] } };
    inner.getAccessToken = async () => 'tok';
    inner.isOnMeteredOrCellular = async () => false;
    inner.state.liveRules.push(rule);
  });
  afterEach(() => {
    drive.stop();
    rmSync(dir, { recursive: true, force: true });
  });

  const put = (name: string, text: string) => writeFileSync(join(local, name), text);
  /** One round, and the uploads it queued: the status it ended with. */
  const round = async () => {
    await drive.runLiveSync('r');
    for (let i = 0; i < 200 && drive.getPublicState().transfers.some((t) => t.status !== 'completed'); i++) await new Promise((r) => setTimeout(r, 25));
    expect(drive.getPublicState().transfers.filter((t) => t.status !== 'completed')).toEqual([]);
    return rule.lastStatus;
  };

  it('uploads what is new or changed, into folders made on Drive, and knows files that are there', async () => {
    mkdirSync(join(local, 'sub/deep'), { recursive: true });
    put('a.txt', 'one');
    put('there.txt', 'same');
    put('sub/deep/b.txt', 'two');
    server.add('there.txt', 'top', Buffer.from('same'));
    expect(await round()).toBe('Already available on Google Drive: 1 file. Queued 2 files for upload.');
    expect(server.onDrive()).toEqual({ 'a.txt': 'one', 'there.txt': 'same', 'sub/deep/b.txt': 'two' });
    expect(await round()).toBe('Up to date. No local changes.');
    expect(Object.keys(rule.synced!).sort()).toEqual(['a.txt', 'sub/deep/b.txt', 'there.txt']);
    put('a.txt', 'one, changed');
    expect(await round()).toBe('Queued 1 file for upload.');
    expect(server.onDrive()).toMatchObject({ 'a.txt': 'one, changed' });
    rule.syncMode = 'keep-all-numbered';
    put('a.txt', 'another one');
    await round();
    expect(server.onDrive()).toMatchObject({ 'a.txt': 'one, changed', 'a (2).txt': 'another one' });
  });

  it('trashes a file deleted here, tries again when Drive refuses, and asks before many', async () => {
    mkdirSync(join(local, 'sub'));
    for (let i = 0; i < 8; i++) put(`sub/${i}.txt`, `text ${i}`);
    await round();
    rmSync(join(local, 'sub/0.txt'));
    server.refuseTrash = true;
    await round();
    expect(rule.synced).toHaveProperty('sub/0.txt'); // still followed
    server.refuseTrash = false;
    expect(await round()).toBe('Moved 1 deleted file to Drive Trash.');
    expect(Object.keys(server.onDrive())).toHaveLength(7);
    for (let i = 1; i < 5; i++) rmSync(join(local, `sub/${i}.txt`));
    expect(await round()).toContain('Safety pause: 4 files');
    expect(rule.pendingDelete).toMatchObject({ count: 4, totalTracked: 7, reason: '4 of 7 tracked files were deleted at once.' });
    expect(Object.keys(server.onDrive())).toHaveLength(7);
    await drive.resolveLiveDeleteWarning('r', true);
    expect(rule.lastStatus).toBe('Confirmed: moved 4 files to Drive Trash.');
    expect(Object.keys(server.onDrive()).sort()).toEqual(['sub/5.txt', 'sub/6.txt', 'sub/7.txt']);
    expect(await round()).toBe('Up to date. No local changes.');
  });

  it('deletes nothing for a folder it cannot read, or one that is gone', async () => {
    mkdirSync(join(local, 'sub'));
    put('a.txt', 'a');
    put('b.txt', 'b');
    put('sub/c.txt', 'c');
    await round();
    if (process.getuid!() !== 0) {
      chmodSync(join(local, 'sub'), 0);
      const status = await round();
      chmodSync(join(local, 'sub'), 0o755);
      expect(status).toContain('nothing was deleted from Google Drive');
    }
    renameSync(local, `${local} moved`);
    expect(await round()).toContain('local folder missing (3 files)');
    expect(rule.pendingDelete).toMatchObject({ count: 3 });
    renameSync(`${local} moved`, local);
    expect(await round()).toBe('Up to date. No local changes.');
    expect(rule.pendingDelete).toBeUndefined();
    expect(Object.keys(server.onDrive())).toHaveLength(3);
  });

  it('watches the folder while the app runs, and tries a waiting folder upload again', async () => {
    const inner = drive as unknown as { isAuthenticated: () => boolean; state: { config: { webdavPort: number }; folderUploads: object[] } };
    inner.isAuthenticated = () => true;
    inner.state.config.webdavPort = 0;
    const other = join(dir, 'Other');
    mkdirSync(other);
    writeFileSync(join(other, 'later.txt'), 'later');
    const wait = async (path: string) => {
      for (let i = 0; i < 200 && !(path in server.onDrive()); i++) await new Promise((r) => setTimeout(r, 50));
      expect(server.onDrive()).toHaveProperty([path]);
    };
    put('a.txt', 'one');
    inner.state.folderUploads.push({ batchId: 'b', localDir: other, destination: 'top', name: 'Top', expected: 1, deleteLocalAfter: false, retryAt: Date.now() + 1500 });
    await drive.start();
    await wait('a.txt'); // the round at the start
    await wait('Other/later.txt');
    expect(inner.state.folderUploads).toEqual([]);
    mkdirSync(join(local, 'new'));
    put('new/b.txt', 'two');
    await wait('new/b.txt');
    drive.removeLiveRule('r');
    put('c.txt', 'three');
    await new Promise((r) => setTimeout(r, 2500));
    expect(server.onDrive()).not.toHaveProperty(['c.txt']);
  });
});
