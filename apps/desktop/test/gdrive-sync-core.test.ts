// Live Sync in the Rust core (packages/core-rs/src/drive_sync.rs), against a Drive server on this computer.
import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { engineKind } from '@meshdrop/core/src/engine-select.ts';
import { coreAsync } from '@meshdrop/core/src/rust-engine.ts';
import { GDriveManager, type GDriveLiveRule } from '../src/main/gdrive.ts';

const FOLDER = 'application/vnd.google-apps.folder';
interface Node { id: string; name: string; parent: string; data?: Buffer; trashed?: boolean }

describe.skipIf(engineKind() !== 'rust')('Live Sync in the core', () => {
  let server: Server;
  let nodes: Node[] = [];
  let refuseTrash = false;
  let dir = '';
  let local = '';
  let drive: GDriveManager;
  let rule: GDriveLiveRule;

  const add = (name: string, parent: string, data?: Buffer): Node => {
    const n: Node = { id: `n${nodes.length + 1}`, name, parent, data };
    nodes.push(n);
    return n;
  };
  const view = (n: Node) => ({
    id: n.id, name: n.name, mimeType: n.data ? 'text/plain' : FOLDER,
    ...(n.data ? { size: String(n.data.length), sha256Checksum: createHash('sha256').update(n.data).digest('hex') } : {}),
  });
  /** What is on Drive and not in Trash: path → text. */
  const onDrive = () => {
    const path = (n: Node): string => (n.parent === 'top' ? n.name : `${path(nodes.find((p) => p.id === n.parent)!)}/${n.name}`);
    return Object.fromEntries(nodes.filter((n) => n.data && !n.trashed).map((n) => [path(n), n.data!.toString()]));
  };

  beforeAll(async () => {
    server = createServer(async (req, res) => {
      const u = new URL(req.url!, 'http://x');
      const parts: Buffer[] = [];
      for await (const c of req) parts.push(c as Buffer);
      const body = Buffer.concat(parts);
      const json = (v: unknown, status = 200) => void res.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(v));
      const last = u.pathname.split('/').pop()!;
      if (u.pathname.startsWith('/upload/')) {
        const meta = JSON.parse(/\{.*?\}(?=\r\n)/s.exec(body.toString('latin1'))![0]) as { name?: string; parents?: string[] };
        const at = body.indexOf('octet-stream\r\n\r\n') + 16;
        const data = body.subarray(at, body.lastIndexOf('\r\n--'));
        const old = nodes.find((n) => n.id === last);
        if (old) old.data = data;
        return json(view(old ?? add(meta.name!, meta.parents![0]!, data)));
      }
      if (req.method === 'GET') {
        const q = u.searchParams.get('q')!;
        const parent = /'([^']*)' in parents/.exec(q)![1];
        const name = /name = '([^']*)'/.exec(q)?.[1];
        return json({ files: nodes.filter((n) => n.parent === parent && !n.trashed && (name === undefined || (n.name === name && !n.data))).map(view) });
      }
      if (req.method === 'PATCH') {
        if (refuseTrash) return json({}, 403);
        nodes.find((n) => n.id === last)!.trashed = true;
        return json({});
      }
      const f = JSON.parse(body.toString()) as { name: string; parents: string[] };
      json(view(add(f.name, f.parents[0]!)));
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    await coreAsync('driveBase', { base: `http://127.0.0.1:${(server.address() as AddressInfo).port}` });
  });
  afterAll(() => void server.close());

  beforeEach(() => {
    [nodes, refuseTrash, dir] = [[], false, mkdtempSync(join(tmpdir(), 'mdrop-sync-'))];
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
    add('there.txt', 'top', Buffer.from('same'));
    expect(await round()).toBe('Already available on Google Drive: 1 file. Queued 2 files for upload.');
    expect(onDrive()).toEqual({ 'a.txt': 'one', 'there.txt': 'same', 'sub/deep/b.txt': 'two' });
    expect(await round()).toBe('Up to date. No local changes.');
    expect(Object.keys(rule.synced!).sort()).toEqual(['a.txt', 'sub/deep/b.txt', 'there.txt']);
    put('a.txt', 'one, changed');
    expect(await round()).toBe('Queued 1 file for upload.');
    expect(onDrive()).toMatchObject({ 'a.txt': 'one, changed' });
    rule.syncMode = 'keep-all-numbered';
    put('a.txt', 'another one');
    await round();
    expect(onDrive()).toMatchObject({ 'a.txt': 'one, changed', 'a (2).txt': 'another one' });
  });

  it('trashes a file deleted here, tries again when Drive refuses, and asks before many', async () => {
    mkdirSync(join(local, 'sub'));
    for (let i = 0; i < 8; i++) put(`sub/${i}.txt`, `text ${i}`);
    await round();
    rmSync(join(local, 'sub/0.txt'));
    refuseTrash = true;
    await round();
    expect(rule.synced).toHaveProperty('sub/0.txt'); // still followed
    refuseTrash = false;
    expect(await round()).toBe('Moved 1 deleted file to Drive Trash.');
    expect(Object.keys(onDrive())).toHaveLength(7);
    for (let i = 1; i < 5; i++) rmSync(join(local, `sub/${i}.txt`));
    expect(await round()).toContain('Safety pause: 4 files');
    expect(rule.pendingDelete).toMatchObject({ count: 4, totalTracked: 7, reason: '4 of 7 tracked files were deleted at once.' });
    expect(Object.keys(onDrive())).toHaveLength(7);
    await drive.resolveLiveDeleteWarning('r', true);
    expect(rule.lastStatus).toBe('Confirmed: moved 4 files to Drive Trash.');
    expect(Object.keys(onDrive()).sort()).toEqual(['sub/5.txt', 'sub/6.txt', 'sub/7.txt']);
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
    expect(Object.keys(onDrive())).toHaveLength(3);
  });
});
