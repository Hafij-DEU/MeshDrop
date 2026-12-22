// A small Google Drive on this computer: folders, files, uploads, Trash.
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';

const FOLDER = 'application/vnd.google-apps.folder';
export interface Node { id: string; name: string; parent: string; data?: Buffer; trashed?: boolean }

export async function fakeDrive() {
  const state = { nodes: [] as Node[], refuseTrash: false, base: '', close: () => {} };
  const add = (name: string, parent: string, data?: Buffer): Node => {
    const n: Node = { id: `n${state.nodes.length + 1}`, name, parent, data };
    state.nodes.push(n);
    return n;
  };
  const view = (n: Node) => ({
    id: n.id, name: n.name, mimeType: n.data ? 'text/plain' : FOLDER,
    ...(n.data ? { size: String(n.data.length), sha256Checksum: createHash('sha256').update(n.data).digest('hex') } : {}),
  });
  /** What is on Drive and not in Trash: path → text. */
  const onDrive = () => {
    const path = (n: Node): string => (n.parent === 'top' || n.parent === 'root' ? n.name : `${path(state.nodes.find((p) => p.id === n.parent)!)}/${n.name}`);
    return Object.fromEntries(state.nodes.filter((n) => n.data && !n.trashed).map((n) => [path(n), n.data!.toString()]));
  };
  const server = createServer(async (req, res) => {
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
      const old = state.nodes.find((n) => n.id === last);
      if (old) old.data = data;
      return json(view(old ?? add(meta.name!, meta.parents![0]!, data)));
    }
    if (last === 'about') return json({ user: { emailAddress: 'someone@example.com' }, storageQuota: { usage: '1', limit: '2' } });
    if (req.method === 'GET' && last === 'root') return json({ id: 'root' });
    if (req.method === 'GET' && u.searchParams.get('alt') === 'media') {
      const data = state.nodes.find((n) => n.id === last)!.data!;
      const range = /bytes=(\d+)-(\d+)/.exec(req.headers.range ?? '');
      if (!range) return void res.writeHead(200, { 'Content-Length': data.length }).end(data);
      const part = data.subarray(Number(range[1]), Number(range[2]) + 1);
      return void res.writeHead(206, { 'Content-Length': part.length, 'Content-Range': `bytes ${range[1]}-${range[2]}/${data.length}` }).end(part);
    }
    if (req.method === 'GET') {
      const q = u.searchParams.get('q')!;
      const parent = /'([^']*)' in parents/.exec(q)![1];
      const name = /name = '([^']*)'/.exec(q)?.[1];
      return json({ files: state.nodes.filter((n) => n.parent === parent && !n.trashed && (name === undefined || (n.name === name && !n.data))).map(view) });
    }
    if (req.method === 'POST' && last === 'copy') {
      const f = JSON.parse(body.toString()) as { name: string; parents: string[] };
      const id = u.pathname.split('/').at(-2);
      return json(view(add(f.name, f.parents[0]!, state.nodes.find((n) => n.id === id)!.data)));
    }
    if (req.method === 'PATCH' && u.searchParams.has('addParents')) {
      const n = state.nodes.find((f) => f.id === last)!;
      if (n.parent !== u.searchParams.get('removeParents')) return json({}, 400);
      [n.name, n.parent] = [(JSON.parse(body.toString()) as { name: string }).name, u.searchParams.get('addParents')!];
      return json(view(n));
    }
    if (req.method === 'PATCH') {
      if (state.refuseTrash) return json({}, 403);
      state.nodes.find((n) => n.id === last)!.trashed = true;
      return json({});
    }
    const f = JSON.parse(body.toString()) as { name: string; parents: string[] };
    json(view(add(f.name, f.parents[0]!)));
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  state.base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  state.close = () => void server.close();
  return Object.assign(state, { add, onDrive });
}
