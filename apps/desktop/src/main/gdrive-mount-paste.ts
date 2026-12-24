import { chmodSync, lstatSync, unlinkSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';

export type MountedConflictChoice = 'merge' | 'numbered';

export class MountedDriveConflict extends Error {
  readonly itemName: string;
  readonly canMerge: boolean;

  constructor(itemName: string, canMerge: boolean) {
    super(`“${itemName}” already exists in the destination.`);
    this.itemName = itemName;
    this.canMerge = canMerge;
  }
}

export interface MountedPaste {
  port: number;
  destination: string[];
  paths: string[];
  cut: boolean;
  conflict?: MountedConflictChoice;
}

export type MountedDriveAction =
  | { operation: 'new-folder'; port: number; destination: string[]; name: string }
  | { operation: 'relocate'; port: number; destination: string[]; sources: string[][]; cut: boolean; conflict?: MountedConflictChoice }
  | { operation: 'trash'; port: number; destination: string[]; sources: string[][] };

function isSegment(value: unknown): value is string {
  return typeof value === 'string' && value.length > 0 && value !== '.' && value !== '..' && !/[\/\0]/.test(value);
}

export function startMountPasteServer(
  port: number,
  upload: (input: MountedPaste) => Promise<string>,
  manage: (input: MountedDriveAction) => Promise<string>,
): () => void {
  const runtime = process.env.XDG_RUNTIME_DIR;
  if (process.platform !== 'linux' || !runtime || !process.getuid) return () => {};
  const uid = process.getuid();
  const directory = lstatSync(runtime);
  if (!directory.isDirectory() || directory.uid !== uid || (directory.mode & 0o077)) return () => {};
  const path = join(runtime, `meshdrop-drive-paste-${port}.sock`);
  try {
    const entry = lstatSync(path);
    if (!entry.isSocket() || entry.uid !== uid) return () => {};
    unlinkSync(path);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
  }

  let pending: Promise<unknown> = Promise.resolve();
  const server = createServer(async (req, res) => {
    if (req.method !== 'POST' || req.url !== '/paste') {
      res.writeHead(404).end();
      return;
    }
    try {
      let size = 0;
      const chunks: Buffer[] = [];
      for await (const chunk of req) {
        const data = Buffer.from(chunk);
        size += data.length;
        if (size > 1024 * 1024) throw new Error('Paste selection is too large.');
        chunks.push(data);
      }
      const input = JSON.parse(Buffer.concat(chunks).toString('utf8')) as MountedPaste | MountedDriveAction;
      if (!input || !Number.isInteger(input.port) || !Array.isArray(input.destination) || !input.destination.every(isSegment)) {
        throw new Error('Invalid mounted Drive destination.');
      }
      if ('conflict' in input && input.conflict !== undefined && input.conflict !== 'merge' && input.conflict !== 'numbered') {
        throw new Error('Invalid conflict choice.');
      }
      const job = pending.then(() => {
        if (!('operation' in input)) {
          if (typeof input.cut !== 'boolean' || !Array.isArray(input.paths) || !input.paths.length
            || !input.paths.every((p) => typeof p === 'string' && p.startsWith('/') && !p.includes('\0'))) {
            throw new Error('Invalid mounted Drive paste.');
          }
          return upload(input);
        }
        if (input.operation === 'new-folder' && isSegment(input.name)) return manage(input);
        if ((input.operation === 'trash' || (input.operation === 'relocate' && typeof input.cut === 'boolean'))
          && Array.isArray(input.sources) && input.sources.length && input.sources.every((parts) =>
            Array.isArray(parts) && parts.length && parts.every(isSegment))) return manage(input);
        throw new Error('Invalid mounted Drive action.');
      });
      pending = job.catch(() => {});
      const message = await job;
      res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ message }));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      const conflict = error instanceof MountedDriveConflict
        ? { name: error.itemName, canMerge: error.canMerge }
        : undefined;
      res.writeHead(conflict ? 409 : 400, { 'Content-Type': 'application/json' }).end(JSON.stringify({ message, conflict }));
    }
  });
  server.on('error', (error) => console.error('Reefora Drop mounted Drive paste:', error));
  server.listen(path, () => {
    try {
      chmodSync(path, 0o600);
    } catch (error) {
      console.error('Could not restrict mounted Drive paste socket:', error);
      server.close();
    }
  });
  return () => { server.close(); };
}
