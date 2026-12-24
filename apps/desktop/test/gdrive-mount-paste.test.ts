import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { GDriveManager, type GDriveFile, type GDriveTransfer } from '../src/main/gdrive.ts';

let home: string;
let manager: GDriveManager;
const contents = 'original bytes';
const checksum = createHash('sha256').update(contents).digest('hex');
const mount = { port: 47295, destination: ['Archive'] };

beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), 'meshdrop-harbor-paste-'));
  writeFileSync(join(home, 'gdrive-state.json'), JSON.stringify({
    config: { accessToken: 'fake-token', expiresAt: Date.now() + 60_000, webdavPort: mount.port },
  }));
  manager = new GDriveManager(home);
  vi.spyOn(manager as unknown as { pumpQueue(): void }, 'pumpQueue').mockImplementation(() => {});
  vi.spyOn(manager, 'listFiles').mockImplementation(async (parent) => parent === 'root' ? [{
    id: 'archive-id', name: 'Archive', mimeType: 'application/vnd.google-apps.folder', size: 0, isFolder: true,
  }] : []);
});

afterEach(() => {
  manager.stop();
  rmSync(home, { recursive: true, force: true });
});

async function verifyTransfer(transfer: GDriveTransfer, hash = checksum) {
  await (manager as unknown as {
    finalizeUpload(t: GDriveTransfer, sha256: string): Promise<void>;
  }).finalizeUpload(transfer, hash);
}

it('queues a Copy at the exact mounted subfolder and keeps the source', async () => {
  const path = join(home, 'copy.txt');
  writeFileSync(path, contents);
  await expect(manager.uploadMountedPaste({ ...mount, paths: [path], cut: false })).resolves.toContain('Queued 1');
  const [transfer] = manager.getPublicState().transfers;
  expect(transfer).toMatchObject({ driveId: 'archive-id', deleteLocalAfter: false, status: 'active' });
  await verifyTransfer(transfer!);
  expect(existsSync(path)).toBe(true);
});

it('removes a Cut folder after its files verify and preserves a changed source', async () => {
  const folder = join(home, 'move');
  mkdirSync(folder);
  const nested = join(folder, 'move.txt');
  writeFileSync(nested, contents);
  const changed = join(home, 'changed.txt');
  writeFileSync(changed, contents);
  vi.spyOn(manager, 'findOrCreateFolder').mockResolvedValue('move-id');

  await manager.uploadMountedPaste({ ...mount, paths: [folder, changed], cut: true });
  expect(existsSync(nested)).toBe(true);
  expect(existsSync(changed)).toBe(true);
  writeFileSync(changed, 'changed after queueing');
  const entries = manager.getPublicState().transfers;
  await verifyTransfer(entries.find((entry) => entry.localPath === nested)!);
  await verifyTransfer(entries.find((entry) => entry.localPath === changed)!);
  expect(existsSync(folder)).toBe(false);
  expect(existsSync(changed)).toBe(true);
});

it('rejects a different mount without queuing or removing a Cut source', async () => {
  const path = join(home, 'other.txt');
  writeFileSync(path, contents);
  await expect(manager.uploadMountedPaste({ ...mount, port: 47296, paths: [path], cut: true }))
    .rejects.toThrow('different Reefora Drop session');
  expect(manager.getPublicState().transfers).toEqual([]);
  expect(existsSync(path)).toBe(true);
});

it('uses Drive-side copy and move for a file from the mounted Drive', async () => {
  vi.spyOn(manager, 'listFiles').mockImplementation(async (id) => {
    if (id !== 'root') return [];
    return [
      { id: 'archive-id', name: 'Archive', mimeType: 'application/vnd.google-apps.folder', size: 0, isFolder: true },
      { id: 'file-id', name: 'file.txt', mimeType: 'text/plain', size: 5, isFolder: false },
    ];
  });
  const fetchDrive = vi.fn(async (_url: string | URL, _options?: RequestInit) => Response.json({ id: 'actual-root' }));
  vi.stubGlobal('fetch', fetchDrive);
  try {
    const action = { ...mount, operation: 'relocate' as const, sources: [['file.txt']] };
    await expect(manager.manageMountedDrive({ ...action, cut: false })).resolves.toContain('Copied');
    expect(fetchDrive).toHaveBeenCalledWith(expect.stringContaining('/file-id/copy'), expect.objectContaining({
      method: 'POST', body: JSON.stringify({ name: 'file.txt', parents: ['archive-id'] }),
    }));
    await expect(manager.manageMountedDrive({ ...action, cut: true })).resolves.toContain('Moved');
    const move = fetchDrive.mock.calls.find(([, options]) => options?.method === 'PATCH');
    const url = new URL(move![0]);
    expect(url.searchParams.get('addParents')).toBe('archive-id');
    expect(url.searchParams.get('removeParents')).toBe('actual-root');
    expect(manager.getPublicState().transfers).toEqual([]);
  } finally {
    vi.unstubAllGlobals();
  }
});

it('creates folders and sends selected items to Drive Trash', async () => {
  const create = vi.spyOn(manager, 'findOrCreateFolder').mockResolvedValue('drive-new');
  const trash = vi.spyOn(manager, 'trashFile').mockResolvedValue();
  await manager.manageMountedDrive({ ...mount, operation: 'new-folder', name: 'New Folder' });
  expect(create).toHaveBeenCalledWith('New Folder', 'archive-id');
  await manager.manageMountedDrive({ ...mount, operation: 'trash', sources: [['Archive']] });
  expect(trash).toHaveBeenCalledWith('archive-id');
});

it('warns when a saved upload folder disappears and forgets the canceled upload only', async () => {
  const dir = join(home, 'gone');
  const batchId = 'partial';
  const original = join(home, 'still-here.txt');
  writeFileSync(original, contents);
  const completed = {
    id: 'uploaded', batchId, batchName: 'Partial', direction: 'upload', status: 'completed',
    localPath: original, batchRootLocal: dir, batchRootDriveId: 'archive-id', batchExpectedFiles: 2,
    totalBytes: contents.length, doneBytes: contents.length, driveId: 'archive-id',
    fileName: 'still-here.txt', deleteLocalAfter: false, speedBps: 0, message: 'Done', updatedAt: 1,
  } satisfies GDriveTransfer;
  const seed = join(home, 'removal');
  mkdirSync(seed);
  writeFileSync(join(seed, 'gdrive-state.json'), JSON.stringify({
    config: { accessToken: 'fake-token' }, cancelledFolderBatches: [batchId], transfers: [
      completed, { ...completed, id: 'download', direction: 'download' },
    ],
  }));
  const seeded = new GDriveManager(seed);
  try {
    await expect(seeded.requireUploadSource(batchId)).rejects.toThrow('original folder is missing');
    const state = seeded.removeUploadBatch(batchId);
    expect(state.cancelledFolderBatches).toEqual([]);
    expect(state.transfers.map((t) => t.id)).toEqual(['download']);
    expect(existsSync(original)).toBe(true);
    expect(new GDriveManager(seed).getPublicState().transfers.map((t) => t.id)).toEqual(['download']);
  } finally {
    seeded.stop();
  }
});

it('prompts for a Drive folder conflict, merges children safely and can keep a numbered folder', async () => {
  const folder = (id: string, name: string) => ({
    id, name, mimeType: 'application/vnd.google-apps.folder', size: 0, isFolder: true,
  });
  const file = (id: string, name: string) => ({ id, name, mimeType: 'text/plain', size: 1, isFolder: false });
  const listings: Record<string, GDriveFile[]> = {
    root: [folder('archive-id', 'Archive'), folder('original', 'Windows EXE')],
    'archive-id': [folder('existing', 'Windows EXE'), folder('numbered', 'Windows EXE (2)')],
    original: [file('original-readme', 'readme.txt')],
    existing: [file('existing-readme', 'readme.txt')],
  };
  vi.spyOn(manager, 'listFiles').mockImplementation(async (id = 'root') => listings[id] ?? []);
  const create = vi.spyOn(manager, 'findOrCreateFolder').mockResolvedValue('new-folder');
  const fetchDrive = vi.fn(async () => Response.json({ id: 'copy-id' }));
  vi.stubGlobal('fetch', fetchDrive);
  const action = { ...mount, operation: 'relocate' as const, sources: [['Windows EXE']], cut: false };
  try {
    await expect(manager.manageMountedDrive(action)).rejects.toMatchObject({ itemName: 'Windows EXE', canMerge: true });
    expect(create).not.toHaveBeenCalled();
    expect(fetchDrive).not.toHaveBeenCalled();
    await manager.manageMountedDrive({ ...action, conflict: 'merge' });
    expect(create).not.toHaveBeenCalled();
    expect(fetchDrive).toHaveBeenCalledWith(expect.stringContaining('/original-readme/copy'), expect.objectContaining({
      body: JSON.stringify({ name: 'readme (2).txt', parents: ['existing'] }),
    }));
    await manager.manageMountedDrive({ ...action, conflict: 'numbered' });
    expect(create).toHaveBeenCalledWith('Windows EXE (3)', 'archive-id');
  } finally {
    vi.unstubAllGlobals();
  }
});

it('prompts before uploading into an existing folder and queues numbered file names during Merge', async () => {
  const local = join(home, 'Documents');
  mkdirSync(local);
  const source = join(local, 'notes.txt');
  writeFileSync(source, contents);
  vi.spyOn(manager, 'listFiles').mockImplementation(async (id) => {
    if (id === 'root') return [{
      id: 'archive-id', name: 'Archive', mimeType: 'application/vnd.google-apps.folder', size: 0, isFolder: true,
    }];
    if (id === 'archive-id') return [{
      id: 'documents', name: 'Documents', mimeType: 'application/vnd.google-apps.folder', size: 0, isFolder: true,
    }];
    return [{ id: 'notes-original', name: 'notes.txt', mimeType: 'text/plain', size: 3, isFolder: false }];
  });
  const create = vi.spyOn(manager, 'findOrCreateFolder');
  const input = { ...mount, paths: [local], cut: false };
  await expect(manager.uploadMountedPaste(input)).rejects.toMatchObject({ itemName: 'Documents', canMerge: true });
  expect(create).not.toHaveBeenCalled();
  expect(manager.getPublicState().transfers).toEqual([]);
  await manager.uploadMountedPaste({ ...input, conflict: 'merge' });
  expect(manager.getPublicState().transfers[0]).toMatchObject({
    localPath: source, driveId: 'documents', fileName: 'notes (2).txt',
  });
});
