// Phase 3 (CORE_RUST_PLAN.md): pairing and joining a mesh across engines over the LAN. A Rust device
// redeems TypeScript pair links and invites and the reverse, then the newly trusted device sends a
// file. Rust client calls that talk to a server in this process run in a child process (the addon
// call blocks its thread). Skipped until the addon is built.
import { execFile } from 'node:child_process';
import { createPublicKey, generateKeyPairSync, type KeyObject } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import type { Server } from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { createMeshServer } from '../src/api/server.ts';
import { loadOrCreateIdentity, type Identity } from '../src/identity.ts';
import { Inbox } from '../src/inbox.ts';
import { spkiSha256 } from '../src/mesh/canonical.ts';
import { InviteBook, inviteUri } from '../src/mesh/invite.ts';
import { completeJoin, createJoinHandler, joinViaLan } from '../src/mesh/join.ts';
import { CompositeTrust, MembershipStore } from '../src/mesh/members.ts';
import { signList, type MembershipList } from '../src/mesh/membership.ts';
import { PairBook, pairLinkUri, pairProof, parsePairLinkUri } from '../src/mesh/pairlink.ts';
import { connectPinned, pinnedRequest } from '../src/tls.ts';
import { sendTo } from '../src/transfer/send.ts';
import { TrustStore } from '../src/trust.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);
const LO = '127.0.0.1';

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

/** A blocking Rust call in a child process, for calls to a server living in this process. */
function rustChild<T>(op: string, args: Record<string, unknown>): Promise<T> {
  const script = `const m={exports:{}};process.dlopen(m,${JSON.stringify(ADDON)});process.stdout.write(m.exports.call(process.argv[1]));`;
  return new Promise((resolve, reject) => {
    execFile(process.execPath, ['-e', script, JSON.stringify({ op, ...args })], (err, out) => {
      if (err) return reject(err);
      const r = JSON.parse(out) as { ok: boolean; value?: T; error?: string };
      if (!r.ok) reject(new Error(r.error));
      else resolve(r.value as T);
    });
  });
}

const tmps: string[] = [];
const closers: (() => void)[] = [];
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-pair-'));
  tmps.push(d);
  return d;
};
afterEach(() => {
  for (const c of closers.splice(0)) c();
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

/** A Rust identity: its directory, id and public key. */
function rustIdentity() {
  const dir = tmp();
  const r = rust<{ deviceId: string; spkiDerHex: string }>('identity', { dir });
  const pub = createPublicKey({ key: Buffer.from(r.spkiDerHex, 'hex'), format: 'der', type: 'spki' });
  return { dir, deviceId: r.deviceId, publicKey: pub, pem: pub.export({ type: 'spki', format: 'pem' }) as string };
}

/** A mesh root with a list builder. */
function meshRoot() {
  const root = generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
  const mesh = spkiSha256(root.publicKey);
  const sign = (version: number, members: { deviceId: string; publicKey: KeyObject }[]) =>
    signList({
      v: 1, mesh, version, issuedAt: 1700000000000 + version, hub: { deviceId: members[0]!.deviceId, urls: [] },
      members: members.map((m, i) => ({ deviceId: m.deviceId, alias: i === 0 ? 'Hub' : `Device ${i}`, publicKeyPem: m.publicKey.export({ type: 'spki', format: 'pem' }) as string, role: i === 0 ? 'hub' : 'member', addedAt: 1700000000000 })),
      revoked: [],
    } as MembershipList, root.privateKey);
  return { root, mesh, anchorPem: root.publicKey.export({ type: 'spki', format: 'pem' }) as string, sign };
}

async function listen(s: Server): Promise<number> {
  await new Promise<void>((r) => s.listen(0, LO, () => r()));
  closers.push(() => {
    s.close();
    s.closeAllConnections();
  });
  return (s.address() as { port: number }).port;
}

describe.skipIf(!have)('joining a mesh across engines', () => {
  it('a TypeScript device joins through a Rust inviter: provisional, then member', async () => {
    const m = meshRoot();
    const inviter = rustIdentity();
    const rsHome = tmp();
    rust('membersInit', { home: rsHome, anchorPem: m.anchorPem, json: JSON.stringify(m.sign(1, [inviter])) });
    const port = rust<number>('meshServe', { dir: inviter.dir, home: rsHome, inbox: tmp(), alias: 'Rust inviter' });
    const uri = rust<string>('inviteCreate', { port, mesh: m.mesh });

    const tsHome = tmp();
    const joiner = await loadOrCreateIdentity(tsHome);
    expect(await joinViaLan(joiner, uri, 'TS joiner', tsHome)).toBe('provisional');
    // the inviter trusts it provisionally, and the joiner trusts the inviter
    expect(new TrustStore(join(rsHome, 'trust.json')).list().map((d) => [d.deviceId, d.alias])).toEqual([[joiner.deviceId, 'TS joiner']]);
    expect(new TrustStore(join(tsHome, 'trust.json')).get(inviter.deviceId)?.alias).toBe('inviter');

    // the hub signs it in; the joiner fetches the list from the inviter
    const v2 = m.sign(2, [inviter, joiner]);
    expect(rust<{ result: string }>('membersAccept', { home: rsHome, json: JSON.stringify(v2) }).result).toBe('updated');
    const store = await completeJoin(joiner, tsHome);
    expect(store.list().version).toBe(2);
    expect(readFileSync(join(tsHome, 'mesh/membership.json'), 'utf8')).toBe(readFileSync(join(rsHome, 'mesh/membership.json'), 'utf8'));
    expect(existsSync(join(tsHome, 'mesh-pending.json'))).toBe(false);

    // the invite was single-use
    const other = await loadOrCreateIdentity(tmp());
    await expect(joinViaLan(other, uri, 'late', tmp())).rejects.toThrow('join refused: used');
  });

  it('a Rust device joins through a TypeScript inviter: provisional, then member', async () => {
    const m = meshRoot();
    const tsHome = tmp();
    const id = await loadOrCreateIdentity(tsHome);
    const store = await MembershipStore.init(tsHome, m.root.publicKey, m.sign(1, [id]));
    const manualTrust = new TrustStore(join(tsHome, 'trust.json'));
    const invites = new InviteBook();
    const server = createMeshServer({
      id, trust: new CompositeTrust(store, manualTrust), inbox: new Inbox(tmp()), onEvent: () => {},
      onJoin: createJoinHandler({ id, invites, members: () => store, manualTrust }),
      membership: () => store.current(),
    });
    const port = await listen(server);
    const uri = inviteUri(invites.create(id.deviceId, m.mesh, [{ host: LO, port }], []));

    const joiner = rustIdentity();
    const rsHome = tmp();
    expect(await rustChild('joinViaLan', { dir: joiner.dir, uri, alias: 'Rust joiner', home: rsHome })).toBe('provisional');
    expect(manualTrust.get(joiner.deviceId)?.alias).toBe('Rust joiner');
    const pending = JSON.parse(readFileSync(join(rsHome, 'mesh-pending.json'), 'utf8')) as { inviter: string; mesh: string };
    expect(pending).toMatchObject({ inviter: id.deviceId, mesh: m.mesh });

    // not in the list yet: completing fails and keeps the pending join
    await expect(rustChild('completeJoin', { dir: joiner.dir, home: rsHome })).rejects.toThrow('the signed list does not include this device');
    expect(store.accept(m.sign(2, [id, joiner]))).toBe('updated');
    expect(await rustChild('completeJoin', { dir: joiner.dir, home: rsHome })).toBe(2);
    expect(readFileSync(join(rsHome, 'mesh/membership.json'), 'utf8')).toBe(readFileSync(join(tsHome, 'mesh/membership.json'), 'utf8'));
    expect(existsSync(join(rsHome, 'mesh-pending.json'))).toBe(false);

    const late = rustIdentity();
    await expect(rustChild('joinViaLan', { dir: late.dir, uri, alias: 'late', home: tmp() })).rejects.toThrow('join refused: used');
  });

  it('an invite for another mesh is refused by the joiner', async () => {
    const m = meshRoot();
    const inviter = rustIdentity();
    const rsHome = tmp();
    rust('membersInit', { home: rsHome, anchorPem: m.anchorPem, json: JSON.stringify(m.sign(1, [inviter])) });
    const port = rust<number>('meshServe', { dir: inviter.dir, home: rsHome, inbox: tmp(), alias: 'Rust inviter' });
    const uri = rust<string>('inviteCreate', { port, mesh: meshRoot().mesh }); // claims a different mesh
    const joiner = await loadOrCreateIdentity(tmp());
    await expect(joinViaLan(joiner, uri, 'TS joiner', tmp())).rejects.toThrow('anchor does not match the invite mesh id');
  });
});

describe.skipIf(!have)('pair links across engines', () => {
  async function tsPairByLink(id: Identity, uri: string, alias: string): Promise<{ status: number; json: unknown }> {
    const link = parsePairLinkUri(uri);
    const body = Buffer.from(JSON.stringify({ deviceId: id.deviceId, alias, cert: id.certDer.toString('base64'), proof: pairProof(link.secret, id.deviceId, link.owner) }));
    const a = link.lan[0]!;
    const sock = await connectPinned(a.host, a.port, id, link.owner, { timeoutMs: 5000 });
    const r = await pinnedRequest(sock, 'POST', '/mesh/v1/pair', body, { 'content-type': 'application/json' }, { timeoutMs: 5000 });
    return { status: r.status, json: r.json };
  }

  it('a TypeScript phone pairs with a Rust device by link, then sends it a file', async () => {
    const dev = rustIdentity();
    const home = tmp();
    const inbox = tmp();
    const port = rust<number>('meshServe', { dir: dev.dir, home, inbox, alias: 'Rust laptop' });
    const uri = rust<string>('pairLinkCreate', { port, alias: 'Rust laptop' });
    expect(parsePairLinkUri(uri)).toMatchObject({ owner: dev.deviceId, alias: 'Rust laptop' });

    const phone = await loadOrCreateIdentity(tmp());
    // a wrong proof counts against the link and is refused
    const forged = parsePairLinkUri(uri);
    forged.secret = Buffer.alloc(16, 7);
    expect((await tsPairByLink(phone, pairLinkUri(forged), 'Phone')).status).toBe(403);
    expect(await tsPairByLink(phone, uri, 'Phone ✓')).toEqual({ status: 200, json: { alias: 'Rust laptop' } });
    const events = rust<{ type: string; deviceId?: string; alias?: string }[]>('receiverEvents', { port });
    expect(events).toContainEqual({ type: 'paired', deviceId: phone.deviceId, alias: 'Phone ✓' });
    // a second phone cannot reuse the link
    const other = await loadOrCreateIdentity(tmp());
    expect(await tsPairByLink(other, uri, 'Other')).toEqual({ status: 403, json: { error: 'used' } });

    // the phone is trusted now: it can send
    const f = join(tmp(), 'hello.txt');
    writeFileSync(f, 'paired!');
    const r = await sendTo(phone, { deviceId: dev.deviceId, host: LO, port, publicKey: dev.publicKey }, [{ kind: 'file', srcPath: f }]);
    expect(r.status).toBe('done');
    expect(readFileSync(join(inbox, 'hello.txt'), 'utf8')).toBe('paired!');
  });

  it('a Rust phone pairs with a TypeScript device by link', async () => {
    const home = tmp();
    const id = await loadOrCreateIdentity(home);
    const trust = new TrustStore(join(home, 'trust.json'));
    const book = new PairBook();
    // the TypeScript side of `POST pair`, as engine.ts onPair does it
    const server = createMeshServer({
      id, trust, inbox: new Inbox(tmp()), onEvent: () => {},
      onPair: async (peer, body) => {
        const b = body as { alias: string; proof: string; cert: string };
        const r = book.consume(peer, id.deviceId, b.proof);
        if (r !== 'ok') return { status: 403, body: { error: r } };
        const { X509Certificate } = await import('node:crypto');
        trust.add({ deviceId: peer, alias: b.alias, publicKeyPem: new X509Certificate(Buffer.from(b.cert, 'base64')).publicKey.export({ type: 'spki', format: 'pem' }) as string, addedAt: Date.now() });
        return { status: 200, body: { alias: 'TS laptop' } };
      },
    });
    const port = await listen(server);
    const uri = pairLinkUri(book.create(id.deviceId, 'TS laptop', [{ host: LO, port }]));
    const phone = rustIdentity();
    expect(await rustChild('pairByLink', { dir: phone.dir, uri, alias: 'Rust phone' })).toEqual({ owner: id.deviceId, host: LO, port });
    expect(trust.get(phone.deviceId)).toMatchObject({ alias: 'Rust phone', publicKeyPem: phone.pem });
    const again = rustIdentity();
    await expect(rustChild('pairByLink', { dir: again.dir, uri, alias: 'x' })).rejects.toThrow('pair refused: used');
  });
});

describe.skipIf(!have)('membership propagation over the LAN', () => {
  it('each engine pulls a newer list from the other; a revocation spreads', async () => {
    const { pullMembership } = await import('../src/mesh/propagate.ts');
    const m = meshRoot();
    const tsHome = tmp();
    const ts = await loadOrCreateIdentity(tsHome);
    const rs = rustIdentity();
    const victim = rustIdentity();
    const rsHome = tmp();
    const v1 = m.sign(1, [ts, rs, victim]);
    const store = await MembershipStore.init(tsHome, m.root.publicKey, v1);
    rust('membersInit', { home: rsHome, anchorPem: m.anchorPem, json: JSON.stringify(v1) });
    const server = createMeshServer({ id: ts, trust: new CompositeTrust(store, new TrustStore(join(tsHome, 'trust.json'))), inbox: new Inbox(tmp()), onEvent: () => {}, membership: () => store.current() });
    const tsPort = await listen(server);
    const rsPort = rust<number>('meshServe', { dir: rs.dir, home: rsHome, inbox: tmp(), alias: 'Rust member' });

    // TypeScript has v2 (victim revoked): Rust pulls it
    const v2 = signList({ ...v1.list, version: 2, members: v1.list.members.filter((x) => x.deviceId !== victim.deviceId), revoked: [{ deviceId: victim.deviceId, revokedAt: 1700000000500 }] }, m.root.privateKey);
    expect(store.accept(v2)).toBe('updated');
    const pull = { dir: rs.dir, home: rsHome, deviceId: ts.deviceId, host: LO, port: tsPort };
    expect(await rustChild('pullMembership', pull)).toBe('updated');
    expect(await rustChild('pullMembership', pull)).toBe('same');
    expect(rust<{ revoked: boolean[] }>('membersAccept', { home: rsHome, json: JSON.stringify(v2), check: [victim.deviceId] }).revoked).toEqual([true]);

    // Rust gets v3: TypeScript pulls it from the Rust device
    const v3 = signList({ ...v2.list, version: 3, issuedAt: 1700000000600 }, m.root.privateKey);
    rust('membersAccept', { home: rsHome, json: JSON.stringify(v3) });
    expect(await pullMembership(ts, store, { deviceId: rs.deviceId, host: LO, port: rsPort })).toBe('updated');
    expect(store.list().version).toBe(3);

    // a revoked device is refused by the Rust device
    const f = join(tmp(), 'x.txt');
    writeFileSync(f, 'x');
    const vid = await loadOrCreateIdentity(victim.dir);
    const r = await sendTo(vid, { deviceId: rs.deviceId, host: LO, port: rsPort, publicKey: rs.publicKey }, [{ kind: 'file', srcPath: f }], { retryDelaysMs: [] });
    expect(r).toMatchObject({ status: 'failed', error: 'http-403 untrusted' });
  });
});
