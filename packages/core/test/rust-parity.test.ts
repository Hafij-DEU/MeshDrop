// The Rust engine (packages/core-rs, CORE_RUST_PLAN.md) against this one, layer by layer: the same
// inputs must give the same bytes, and files one engine writes must load in the other. Skipped until
// the addon is built (apps/desktop/scripts/build-core.sh).
import { createHash, createPrivateKey, generateKeyPairSync, randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { connect, createServer } from 'node:tls';
import { afterEach, describe, expect, it } from 'vitest';
import { canonicalJson, signDomain } from '../src/mesh/canonical.ts';
import { loadOrCreateIdentity } from '../src/identity.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function core(): { call(req: string): string } {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  return m.exports;
}

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const r = JSON.parse(core().call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

const tmps: string[] = [];
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-parity-'));
  tmps.push(d);
  return d;
};
afterEach(() => {
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

/** Random JSON-like values: odd keys (astral, lone surrogates, controls), safe integers, nesting. */
function randomValue(depth: number): unknown {
  const r = Math.random();
  const str = () => {
    const units: number[] = [];
    for (let i = Math.floor(Math.random() * 6); i > 0; i--) {
      const pick = Math.random();
      units.push(pick < 0.3 ? 0x20 + Math.floor(Math.random() * 95) : pick < 0.45 ? Math.floor(Math.random() * 0x20) : pick < 0.6 ? 0xd800 + Math.floor(Math.random() * 0x800) : Math.floor(Math.random() * 0xffff));
    }
    return String.fromCharCode(...units);
  };
  if (depth > 3 || r < 0.3) {
    const k = Math.floor(Math.random() * 5);
    return [null, true, false, Math.floor((Math.random() - 0.5) * 2 ** 53), str()][k];
  }
  if (r < 0.6) return Array.from({ length: Math.floor(Math.random() * 4) }, () => randomValue(depth + 1));
  const o: Record<string, unknown> = {};
  for (let i = Math.floor(Math.random() * 5); i > 0; i--) o[str()] = randomValue(depth + 1);
  return o;
}

describe.skipIf(!have)('Rust core parity', () => {
  it('reports its version', () => {
    expect(rust<string>('version')).toMatch(/^\d+\.\d+\.\d+$/);
  });

  it('canonical JSON matches on 2,000 random values', () => {
    for (let i = 0; i < 2000; i++) {
      const v = randomValue(0);
      expect(rust<string>('canonical', { json: JSON.stringify(v) })).toBe(canonicalJson(v));
    }
  });

  it('refuses what canonical JSON refuses', () => {
    for (const bad of ['1.5', '9007199254740992', '['.repeat(70) + ']'.repeat(70)]) {
      expect(() => rust('canonical', { json: bad })).toThrow();
    }
  });

  it('verifies signatures made here', () => {
    const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    const payload = canonicalJson({ b: 1, a: ['é'] });
    const sig = signDomain('meshdrop/v1/test', payload, privateKey);
    const spkiDerHex = publicKey.export({ type: 'spki', format: 'der' }).toString('hex');
    expect(rust('verifyDomain', { domain: 'meshdrop/v1/test', payload, sig, spkiDerHex })).toBe(true);
    expect(rust('verifyDomain', { domain: 'meshdrop/v1/other', payload, sig, spkiDerHex })).toBe(false);
  });

  it('builds the same certificate TBS as x509.ts for the frozen vector', () => {
    const v = JSON.parse(readFileSync(join(__dirname, '../../../protocol/vectors/x509-v1.json'), 'utf8')) as Record<string, string>;
    expect(rust('x509Tbs', { privateKeyPem: v.privateKeyPem, serialHex: v.serialHex, commonName: v.commonName })).toBe(v.tbsHex);
  });

  it('an identity Rust creates loads here with the same device id, and works for TLS', async () => {
    const dir = tmp();
    const made = rust<{ deviceId: string; certDerHex: string }>('identity', { dir });
    const id = await loadOrCreateIdentity(dir);
    expect(id.deviceId).toBe(made.deviceId);
    expect(id.certDer.toString('hex')).toBe(made.certDerHex);
    expect(createPrivateKey(id.keyPem).asymmetricKeyDetails?.namedCurve).toBe('prime256v1');
    // a TLS handshake with that key and certificate
    const server = createServer({ key: id.keyPem, cert: id.certPem }, (s) => s.end('ok'));
    await new Promise<void>((ok) => server.listen(0, '127.0.0.1', ok));
    const port = (server.address() as { port: number }).port;
    const got = await new Promise<string>((ok, bad) => {
      const c = connect({ host: '127.0.0.1', port, rejectUnauthorized: false }, () => {
        expect(c.getPeerX509Certificate()?.raw.toString('hex')).toBe(made.certDerHex);
      });
      let data = '';
      c.on('data', (d) => (data += String(d)));
      c.on('end', () => ok(data));
      c.on('error', bad);
    });
    server.close();
    expect(got).toBe('ok');
  });

  it('an identity created here loads in Rust with the same device id', async () => {
    const dir = tmp();
    const id = await loadOrCreateIdentity(dir);
    expect(rust<{ deviceId: string }>('identity', { dir }).deviceId).toBe(id.deviceId);
  });

  it('device ids match for random certificates', () => {
    for (let i = 0; i < 50; i++) {
      const der = randomBytes(1 + Math.floor(Math.random() * 600));
      expect(rust('deviceId', { certDerHex: der.toString('hex') })).toBe(createHash('sha256').update(der).digest('hex'));
    }
  });
});

// ---- Phase 1, part 2: crypto, mesh formats, links, sanitize ----------------------------------------
import { acceptOffer, createOffer, exportCtx, importCtx, newSessionId, openChunk, sealChunk, serializeManifest, type Manifest } from '../src/chunk.ts';
import { safeRelPath } from '../src/sanitize.ts';
import { signList, type MembershipList } from '../src/mesh/membership.ts';
import { encodeFrame, sealEnvelope } from '../src/mesh/envelope.ts';
import { inviteUri, joinProof, parseInviteUri } from '../src/mesh/invite.ts';
import { pairLinkUri, parsePairLinkUri } from '../src/mesh/pairlink.ts';
import { __exportRecoveryForTest } from '../src/mesh/recovery.ts';
import { sealManifest as linkSealManifest, uploadKey } from '../src/links/crypto.ts';

const der = (k: import('node:crypto').KeyObject, t: 'spki' | 'pkcs8') => k.export({ type: t, format: 'der' }).toString('hex');
const outcome = (f: () => unknown): string => {
  try {
    f();
    return 'ok';
  } catch (e) {
    return `err:${(e as Error).message}`;
  }
};

describe.skipIf(!have)('Rust core parity: crypto and mesh formats', () => {
  it('safeRelPath gives the same path or the same refusal on 3,000 hostile paths', () => {
    const parts = ['..', '.', '', 'a', 'CON', 'lpt3.txt', 'x:y', 'C:', 'é', '\ud800', '😀', 'a\u0000b', '<>|?*"', '\\', '/', 'x'.repeat(250) + '.txt', 'y'.repeat(300)];
    for (let i = 0; i < 3000; i++) {
      let p = '';
      for (let n = Math.floor(Math.random() * 6); n > 0; n--) p += parts[Math.floor(Math.random() * parts.length)] + (Math.random() < 0.6 ? '/' : '');
      let ts: string;
      try {
        ts = `ok:${safeRelPath(p)}`;
      } catch (e) {
        ts = `err:${(e as Error).message}`;
      }
      let rs: string;
      try {
        rs = `ok:${rust<string>('safeRelPath', { json: JSON.stringify(p) })}`;
      } catch (e) {
        rs = `err:${(e as Error).message}`;
      }
      expect(rs, JSON.stringify(p)).toBe(ts);
    }
  });

  it('a TypeScript offer opens in Rust, and a Rust offer opens here; chunks cross both ways', async () => {
    const alice = await loadOrCreateIdentity(tmp());
    const bob = await loadOrCreateIdentity(tmp());
    const m: Manifest = {
      v: 1, sessionId: newSessionId(), from: alice.deviceId, to: bob.deviceId, createdAt: Date.now(),
      files: [{ fileId: 0, path: 'dir/héllo 😀.bin', size: 5, mime: 'application/octet-stream', sha256: 'ab'.repeat(32) }],
      dirs: [{ path: 'empty' }], text: 'line "one"\n ', burn: true,
    };
    expect(rust('serializeManifest', { json: JSON.stringify(m) })).toBe(serializeManifest(m));
    const { offer, ctx } = createOffer(alice, bob.publicKey, m);
    const got = rust<{ manifestJson: string; ctx: string }>('acceptOffer', { pkcs8Hex: der(bob.privateKey, 'pkcs8'), deviceId: bob.deviceId, senderSpkiHex: der(alice.publicKey, 'spki'), offer });
    expect(got.manifestJson).toBe(serializeManifest(m));
    expect(got.ctx).toBe(exportCtx(ctx));
    const sealed = sealChunk(ctx, m.sessionId, 0, 3, Buffer.from('hello'));
    expect(rust('openChunk', { ctx: got.ctx, sessionId: m.sessionId, fileId: 0, index: 3, dataHex: sealed.toString('hex') })).toBe('68656c6c6f');
    const made = rust<{ offer: Parameters<typeof acceptOffer>[2]; ctx: string }>('createOffer', { pkcs8Hex: der(alice.privateKey, 'pkcs8'), deviceId: alice.deviceId, peerSpkiHex: der(bob.publicKey, 'spki'), json: JSON.stringify(m) });
    const opened = acceptOffer(bob, alice.publicKey, made.offer);
    expect(serializeManifest(opened.manifest)).toBe(serializeManifest(m));
    const back = rust<string>('sealChunk', { ctx: made.ctx, sessionId: m.sessionId, fileId: 7, index: 1, dataHex: '00ff' });
    expect(openChunk(importCtx(made.ctx), m.sessionId, 7, 1, Buffer.from(back, 'hex')).toString('hex')).toBe('00ff');
  });

  it('a signed membership list made here verifies in Rust; a broken one is refused with the same message', () => {
    const root = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    const member = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    const mesh = createHash('sha256').update(root.publicKey.export({ type: 'spki', format: 'der' })).digest('hex');
    const pem = (k: import('node:crypto').KeyObject) => k.export({ type: 'spki', format: 'pem' }) as string;
    const list: MembershipList = {
      v: 1, mesh, version: 4, issuedAt: Date.now(), hub: { deviceId: 'a'.repeat(64), urls: ['wss://hub.example/x'] },
      members: [
        { deviceId: 'a'.repeat(64), alias: 'Hub ✓', publicKeyPem: pem(root.publicKey), role: 'hub', addedAt: 1 },
        { deviceId: 'b'.repeat(64), alias: 'Phone 📱', publicKeyPem: pem(member.publicKey), role: 'member', addedAt: 2 },
      ],
      revoked: [{ deviceId: 'c'.repeat(64), revokedAt: 3 }],
    };
    const signed = signList(list, root.privateKey);
    const anchorSpkiHex = der(root.publicKey, 'spki');
    expect(rust('verifySigned', { json: JSON.stringify(signed), anchorSpkiHex })).toBe(canonicalJson(signed.list));
    expect(() => rust('verifySigned', { json: JSON.stringify({ ...signed, list: { ...signed.list, version: 5 } }), anchorSpkiHex })).toThrow('bad signature');
    const dup = { ...list, members: [...list.members, list.members[1]] };
    expect(() => rust('validateList', { json: JSON.stringify(dup) })).toThrow('invalid list: duplicate deviceId members[2]');
    expect(() => rust('validateList', { json: JSON.stringify({ ...list, extra: 1 }) })).toThrow('invalid list: unknown field list.extra');
  });

  it('a relay envelope sealed here opens in Rust', () => {
    const k = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    const body = randomBytes(300);
    const e = sealEnvelope({ v: 1, kind: 'req', id: randomBytes(16).toString('base64url'), from: 'a'.repeat(64), to: 'b'.repeat(64), method: 'POST', path: '/mesh/v1/offer', contentType: 'application/json', holdBytes: 99 }, body, k.privateKey);
    const r = rust<{ header: string; bodyHex: string }>('openFrame', { frameHex: encodeFrame(e).toString('hex'), senderSpkiHex: der(k.publicKey, 'spki') });
    expect(r.header).toBe(canonicalJson(e.header));
    expect(r.bodyHex).toBe(body.toString('hex'));
    const other = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    expect(() => rust('openFrame', { frameHex: encodeFrame(e).toString('hex'), senderSpkiHex: der(other.publicKey, 'spki') })).toThrow('invalid envelope: bad signature');
  });

  it('invite and pair links round-trip the same; proofs and refusals match', () => {
    const inv = { secret: randomBytes(16), inviter: 'd'.repeat(64), mesh: 'e'.repeat(64), lan: [{ host: 'fe80::1', port: 53318 }, { host: '10.0.0.2', port: 1 }], hubUrls: ['wss://h.example/mesh/v1/hub?x=1&y=2'], expiresAt: 1_790_000_000_000 };
    const uri = inviteUri(inv);
    const r = rust<{ uri: string; secretHex: string }>('parseInvite', { uri });
    expect(r.uri).toBe(uri);
    expect(r.secretHex).toBe(parseInviteUri(uri).secret.toString('hex'));
    expect(rust('joinProof', { secretHex: r.secretHex, newId: 'f'.repeat(64), inviter: inv.inviter })).toBe(joinProof(inv.secret, 'f'.repeat(64), inv.inviter));
    for (const bad of [uri.replace('v=1', 'v=2'), uri + '&v=1', uri.replace('wss%3A', 'ws%3A'), 'meshdrop://join?v=1', uri.replace('l=', 'l=%ZZ')]) {
      expect(outcome(() => rust('parseInvite', { uri: bad })), bad).toBe(outcome(() => parseInviteUri(bad)));
    }
    const link = { secret: randomBytes(16), owner: 'a'.repeat(64), alias: 'Zoë’s phone & co 😀', lan: [{ host: '192.168.1.5', port: 53317 }], expiresAt: 1_700_000_000_000 };
    const puri = pairLinkUri(link);
    const p = rust<{ uri: string; alias: string }>('parsePair', { uri: puri });
    expect(p.uri).toBe(puri);
    expect(p.alias).toBe(parsePairLinkUri(puri).alias);
  });

  it('a recovery file written here opens in Rust (weak KDF for speed); the production floor holds', () => {
    const root = generateKeyPairSync('ec', { namedCurve: 'P-256' });
    const mesh = createHash('sha256').update(root.publicKey.export({ type: 'spki', format: 'der' })).digest('hex');
    const pem = root.publicKey.export({ type: 'spki', format: 'pem' }) as string;
    const list: MembershipList = { v: 1, mesh, version: 1, issuedAt: 0, hub: { deviceId: 'a'.repeat(64), urls: [] }, members: [{ deviceId: 'a'.repeat(64), alias: 'Hub', publicKeyPem: pem, role: 'hub', addedAt: 0 }], revoked: [] };
    const signed = signList(list, root.privateKey);
    const pass = 'correct horse café battery';
    const text = __exportRecoveryForTest(root.privateKey, signed, pass, { scrypt: { N: 1024, r: 8, p: 1 } });
    const r = rust<{ rootKeyPem: string; membership: string }>('recoveryImport', { text, passphrase: pass.normalize('NFD'), weak: true });
    expect(r.rootKeyPem).toBe(root.privateKey.export({ type: 'pkcs8', format: 'pem' }));
    expect(r.membership).toBe(canonicalJson(signed));
    expect(() => rust('recoveryImport', { text, passphrase: pass })).toThrow('bad-kdf-params');
    expect(() => rust('recoveryImport', { text, passphrase: 'wrong passphrase', weak: true })).toThrow('bad-passphrase-or-corrupt');
  });

  it('internet link manifests and upload keys match', () => {
    const key = randomBytes(32);
    const id = randomBytes(16).toString('base64url');
    const m = { v: 1 as const, files: [{ name: 'ünï "x".txt', size: 21, type: 'text/plain' }], text: 'for you\n' };
    expect(rust('linkSealManifest', { keyHex: key.toString('hex'), linkId: id, json: JSON.stringify(m) })).toBe(linkSealManifest(key, id, m).toString('hex'));
    const salt = randomBytes(16);
    expect(rust('uploadKey', { keyHex: key.toString('hex'), linkId: id, saltHex: salt.toString('hex') })).toBe(uploadKey(key, id, salt).toString('hex'));
  });
});

// ---- Phase 2: trust store and pinned TLS ------------------------------------------------------------
import { spawn } from 'node:child_process';
import { TrustStore, pairingCode } from '../src/trust.ts';
import { connectPinned, pinnedRequest, PinMismatchError } from '../src/tls.ts';

describe.skipIf(!have)('Rust core parity: trust store and pinned TLS', () => {
  it('trust.json is byte-identical whichever engine writes it, and each reads the other', () => {
    const dir = tmp();
    const pem = (generateKeyPairSync('ec', { namedCurve: 'P-256' }).publicKey.export({ type: 'spki', format: 'pem' }) as string);
    const pem2 = (generateKeyPairSync('ec', { namedCurve: 'P-256' }).publicKey.export({ type: 'spki', format: 'pem' }) as string);
    const devs = [
      { deviceId: 'a'.repeat(64), alias: 'Zoë’s phone 😀 "x"', publicKeyPem: pem, addedAt: 1_790_000_000_123 },
      { deviceId: 'b'.repeat(64), alias: '', publicKeyPem: pem2.replace(/\n/g, '\r\n'), addedAt: 0.5 },
    ];
    const ts = new TrustStore(join(dir, 'ts.json'));
    for (const d of devs) {
      ts.add(d);
      rust('trustAdd', { file: join(dir, 'rs.json'), device: d });
    }
    expect(readFileSync(join(dir, 'rs.json'), 'utf8')).toBe(readFileSync(join(dir, 'ts.json'), 'utf8'));
    expect(new TrustStore(join(dir, 'rs.json')).list()).toEqual(ts.list());
    expect(rust('trustList', { file: join(dir, 'ts.json') })).toEqual(ts.list());
    expect(() => rust('trustAdd', { file: join(dir, 'rs.json'), device: { ...devs[0], publicKeyPem: 'nope' } })).toThrow('invalid public key: expected an EC P-256 SPKI PEM');
    expect(rust('pairingCode', { a: 'c'.repeat(64), b: 'd'.repeat(64) })).toBe(pairingCode('d'.repeat(64), 'c'.repeat(64)));
  });

  it('Node pins a Rust server, and the Rust server sees the Node client device id', async () => {
    const rsDir = tmp();
    const rsId = rust<{ deviceId: string }>('identity', { dir: rsDir });
    const nodeId = await loadOrCreateIdentity(tmp());
    const port = rust<number>('tlsEchoServe', { dir: rsDir });
    const sock = await connectPinned('127.0.0.1', port, nodeId, rsId.deviceId);
    expect(sock.getProtocol()).toBe('TLSv1.3');
    const res = await pinnedRequest(sock, 'POST', '/mesh/v1/echo', Buffer.from('hi'), { 'content-type': 'application/octet-stream' });
    expect(res.status).toBe(200);
    expect(res.json).toEqual({ peer: nodeId.deviceId, method: 'POST', path: '/mesh/v1/echo', bodyHex: '6869' });
    await expect(connectPinned('127.0.0.1', port, nodeId, 'f'.repeat(64))).rejects.toBeInstanceOf(PinMismatchError);
  });

  it('Rust pins a Node server, presents its certificate, and refuses a wrong pin before sending', async () => {
    const nodeDir = tmp();
    const nodeId = await loadOrCreateIdentity(nodeDir);
    const rsDir = tmp();
    const rsId = rust<{ deviceId: string }>('identity', { dir: rsDir });
    // the Node server runs in a child: the Rust client call blocks this thread
    const script = `
      const https = require('node:https'); const crypto = require('node:crypto'); const fs = require('node:fs');
      const [key, cert] = [fs.readFileSync(process.argv[1], 'utf8'), fs.readFileSync(process.argv[2])];
      const certPem = '-----BEGIN CERTIFICATE-----\\n' + cert.toString('base64').match(/.{1,64}/g).join('\\n') + '\\n-----END CERTIFICATE-----\\n';
      let hits = 0;
      const s = https.createServer({ key, cert: certPem, requestCert: true, rejectUnauthorized: false, minVersion: 'TLSv1.3' }, (req, res) => {
        hits++;
        const raw = req.socket.getPeerCertificate(true).raw;
        let body = []; req.on('data', (d) => body.push(d)); req.on('end', () => {
          res.setHeader('content-type', 'application/json');
          res.end(JSON.stringify({ peer: raw ? crypto.createHash('sha256').update(raw).digest('hex') : null, path: req.url, body: Buffer.concat(body).toString(), hits }));
        });
      });
      s.listen(0, '127.0.0.1', () => process.stdout.write(String(s.address().port) + '\\n'));`;
    const child = spawn(process.execPath, ['-e', script, join(nodeDir, 'identity/key.pem'), join(nodeDir, 'identity/cert.der')], { stdio: ['ignore', 'pipe', 'inherit'] });
    try {
      const port = Number(await new Promise<string>((ok) => child.stdout.once('data', (d) => ok(String(d).trim()))));
      const r = rust<{ status: number; json: { peer: string; path: string; body: string; hits: number } }>('tlsRequest', { dir: rsDir, host: '127.0.0.1', port, expect: nodeId.deviceId, method: 'PUT', path: '/mesh/v1/x?y=1', bodyHex: Buffer.from('payload').toString('hex') });
      expect(r.status).toBe(200);
      expect(r.json).toEqual({ peer: rsId.deviceId, path: '/mesh/v1/x?y=1', body: 'payload', hits: 1 });
      expect(() => rust('tlsRequest', { dir: rsDir, host: '127.0.0.1', port, expect: 'e'.repeat(64), method: 'GET', path: '/', bodyHex: '' })).toThrow(`TLS pin mismatch: expected device ${'e'.repeat(64)}, peer presented ${nodeId.deviceId}`);
      const again = rust<{ json: { hits: number } }>('tlsRequest', { dir: rsDir, host: '127.0.0.1', port, expect: nodeId.deviceId, method: 'GET', path: '/', bodyHex: '' });
      expect(again.json.hits).toBe(2); // the refused connection never reached the handler
    } finally {
      child.kill();
    }
  });
});

// ---- Phase 2: transfers into the Rust receiver ----------------------------------------------------
import { createPublicKey } from 'node:crypto';
import { mkdirSync, writeFileSync, statSync } from 'node:fs';
import { Outbox, sendTo } from '../src/transfer/send.ts';

describe.skipIf(!have)('Rust receiver: transfers from the TypeScript sender', () => {
  async function setup() {
    const rsDir = tmp();
    const inbox = tmp();
    const rs = rust<{ deviceId: string; spkiDerHex: string }>('identity', { dir: rsDir });
    const sender = await loadOrCreateIdentity(tmp());
    const trustFile = join(tmp(), 'trust.json');
    rust('trustAdd', { file: trustFile, device: { deviceId: sender.deviceId, alias: 'TS sender', publicKeyPem: sender.publicKey.export({ type: 'spki', format: 'pem' }), addedAt: Date.now() } });
    const port = rust<number>('receiverServe', { dir: rsDir, inbox, trustFile });
    const target = { deviceId: rs.deviceId, host: '127.0.0.1', port, publicKey: createPublicKey({ key: Buffer.from(rs.spkiDerHex, 'hex'), format: 'der', type: 'spki' }) };
    return { sender, target, inbox, port, events: () => rust<{ type: string }[]>('receiverEvents', { port }) };
  }

  it('a 1-byte file, an empty file, a folder and a text arrive intact', async () => {
    const { sender, target, inbox, events } = await setup();
    const src = tmp();
    writeFileSync(join(src, 'one.bin'), 'x');
    writeFileSync(join(src, 'empty.txt'), '');
    mkdirSync(join(src, 'Photos/sub'), { recursive: true });
    writeFileSync(join(src, 'Photos/sub/héllo 😀.jpg'), randomBytes(1000));
    mkdirSync(join(src, 'Photos/empty'));
    const r = await sendTo(sender, target, [
      { kind: 'file', srcPath: join(src, 'one.bin') },
      { kind: 'file', srcPath: join(src, 'empty.txt') },
      { kind: 'dir', srcPath: join(src, 'Photos') },
    ]);
    expect(r).toMatchObject({ status: 'done' });
    expect(readFileSync(join(inbox, 'one.bin'), 'utf8')).toBe('x');
    expect(statSync(join(inbox, 'empty.txt')).size).toBe(0);
    expect(readFileSync(join(inbox, 'Photos/sub/héllo 😀.jpg'))).toEqual(readFileSync(join(src, 'Photos/sub/héllo 😀.jpg')));
    expect(statSync(join(inbox, 'Photos/empty')).isDirectory()).toBe(true);
    const ev = events();
    expect(ev.map((e) => e.type)).toContain('offer');
    expect(ev.at(-1)).toMatchObject({ type: 'received', from: sender.deviceId });
    // a text-only send
    const t = await sendTo(sender, target, [{ kind: 'text', text: 'hello "rust" ✓' }]);
    expect(t.status).toBe('done');
    expect(events().at(-1)).toMatchObject({ type: 'received', text: 'hello "rust" ✓', files: [] });
  });

  it('a 40 MB file arrives with the right hash, and a second copy gets a new name', async () => {
    const { sender, target, inbox } = await setup();
    const src = tmp();
    const data = randomBytes(40 * 1024 * 1024 + 123);
    writeFileSync(join(src, 'big.bin'), data);
    expect((await sendTo(sender, target, [{ kind: 'file', srcPath: join(src, 'big.bin') }])).status).toBe('done');
    expect(createHash('sha256').update(readFileSync(join(inbox, 'big.bin'))).digest('hex')).toBe(createHash('sha256').update(data).digest('hex'));
    expect((await sendTo(sender, target, [{ kind: 'file', srcPath: join(src, 'big.bin') }])).status).toBe('done');
    expect(statSync(join(inbox, 'big (1).bin')).size).toBe(data.length);
  }, 60_000);

  it('an interrupted transfer resumes and sends only the missing chunks', async () => {
    const { sender, target, inbox, events } = await setup();
    const src = tmp();
    const data = randomBytes(64 * 1024 * 1024);
    writeFileSync(join(src, 'resume.bin'), data);
    const outbox = new Outbox(tmp());
    const ac = new AbortController();
    const first = await sendTo(sender, target, [{ kind: 'file', srcPath: join(src, 'resume.bin') }], {
      outbox, signal: ac.signal, concurrency: 1,
      onProgress: (p) => { if (p.sent >= 5 * 4 * 1024 * 1024) ac.abort(); },
    });
    expect(first.status).toBe('cancelled');
    const before = events().filter((e) => e.type === 'progress').length;
    expect(before).toBeGreaterThan(0);
    expect(before).toBeLessThan(16);
    const second = await sendTo(sender, target, [{ kind: 'file', srcPath: join(src, 'resume.bin') }], { outbox });
    expect(second).toMatchObject({ status: 'done', sessionId: first.sessionId });
    const resent = events().filter((e) => e.type === 'progress').length;
    expect(before + resent).toBe(16); // every chunk crossed exactly once
    expect(createHash('sha256').update(readFileSync(join(inbox, 'resume.bin'))).digest('hex')).toBe(createHash('sha256').update(data).digest('hex'));
  }, 60_000);

  it('refuses an untrusted sender with 403', async () => {
    const { target } = await setup();
    const stranger = await loadOrCreateIdentity(tmp());
    const src = tmp();
    writeFileSync(join(src, 'a.txt'), 'a');
    const r = await sendTo(stranger, target, [{ kind: 'file', srcPath: join(src, 'a.txt') }], { retryDelaysMs: [] });
    expect(r.status).toBe('failed');
    expect(r.error).toMatch(/403|untrusted/);
  });
});

// ---- Phase 3: mesh state files, the root key ------------------------------------------------------
import { MembershipStore as TsMembers } from '../src/mesh/members.ts';
import { loadOrCreateRootKey as tsRootKey, saveRootKey as tsSaveRootKey } from '../src/mesh/rootkey.ts';
import { spkiSha256 as tsSpkiSha256 } from '../src/mesh/canonical.ts';
import { chmodSync as chmod3, mkdirSync as mkdir3, statSync as stat3, writeFileSync as write3 } from 'node:fs';
import { createPublicKey as pub3 } from 'node:crypto';

describe.skipIf(!have)('mesh state and root key: files shared by both engines', () => {
  const root = generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
  const anchorPem = root.publicKey.export({ type: 'spki', format: 'pem' }) as string;
  const mesh = tsSpkiSha256(root.publicKey);
  const dev = (c: string) => c.repeat(64);
  const pemOf = () => generateKeyPairSync('ec', { namedCurve: 'prime256v1' }).publicKey.export({ type: 'spki', format: 'pem' }) as string;
  const pems = { a: pemOf(), b: pemOf(), c: pemOf() };
  const listV = (version: number, ids: ('a' | 'b' | 'c')[], revoked: string[] = []) =>
    signList({
      v: 1, mesh, version, issuedAt: 1700000000000 + version, hub: { deviceId: dev('a'), urls: ['wss://hub.example:8443/mesh/v1/hub'] },
      members: ids.map((k) => ({ deviceId: dev(k), alias: k === 'a' ? 'Hub ✓' : `Dev ${k} "q"`, publicKeyPem: pems[k], role: k === 'a' ? 'hub' : 'member', addedAt: 1700000000000 })),
      revoked: revoked.map((r) => ({ deviceId: dev(r), revokedAt: 1700000000999 })),
    } as unknown as MembershipList, root.privateKey);

  it('init writes byte-identical files in both engines, and each loads the other', async () => {
    const s1 = listV(1, ['a', 'b']);
    const tsHome = tmp();
    const rsHome = tmp();
    await TsMembers.init(tsHome, root.publicKey, s1);
    expect(rust('membersInit', { home: rsHome, anchorPem, json: JSON.stringify(s1) })).toBe(1);
    for (const f of ['mesh/anchor.pem', 'mesh/membership.json']) {
      expect(readFileSync(join(rsHome, f), 'utf8')).toBe(readFileSync(join(tsHome, f), 'utf8'));
      if (process.platform !== 'win32') expect(stat3(join(rsHome, f)).mode & 0o777).toBe(0o600);
    }
    expect(rust<{ version: number }>('membersLoad', { home: tsHome }).version).toBe(1);
    expect((await TsMembers.load(rsHome))!.list().version).toBe(1);
    expect(() => rust('membersInit', { home: rsHome, anchorPem, json: JSON.stringify(s1) })).toThrow('mesh state already exists');
    expect(rust('membersLoad', { home: tmp() })).toBeNull();
  });

  it('accept: updated, same, stale and fork, with revocation; TypeScript loads what Rust stored', async () => {
    const home = tmp();
    await TsMembers.init(home, root.publicKey, listV(1, ['a', 'b']));
    const v2 = listV(2, ['a', 'c'], ['b']);
    const r = rust<{ result: string; trusted: boolean[]; revoked: boolean[] }>('membersAccept', { home, json: JSON.stringify(v2), check: [dev('b'), dev('c')] });
    expect(r).toEqual({ result: 'updated', trusted: [false, true], revoked: [true, false] });
    const ts = (await TsMembers.load(home))!;
    expect(ts.list().version).toBe(2);
    expect(ts.isRevoked(dev('b'))).toBe(true);
    expect(rust<{ result: string }>('membersAccept', { home, json: JSON.stringify(v2) }).result).toBe('same');
    expect(rust<{ result: string }>('membersAccept', { home, json: JSON.stringify(listV(1, ['a'])) }).result).toBe('stale');
    expect(() => rust('membersAccept', { home, json: JSON.stringify(listV(2, ['a'])) })).toThrow(/^fork$/);
    // a list signed by another root changes nothing
    const other = generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
    const forged = signList(listV(3, ['a']).list, other.privateKey);
    expect(() => rust('membersAccept', { home, json: JSON.stringify(forged) })).toThrow('bad signature');
    expect((await TsMembers.load(home))!.list().version).toBe(2);
  });

  it('load fails closed the same way in both engines', async () => {
    const half = tmp();
    mkdir3(join(half, 'mesh'), { recursive: true });
    write3(join(half, 'mesh/anchor.pem'), anchorPem);
    await expect(TsMembers.load(half)).rejects.toThrow(/^incomplete mesh state/);
    expect(() => rust('membersLoad', { home: half })).toThrow(/^incomplete mesh state/);
    write3(join(half, 'mesh/membership.json'), '{nope');
    await expect(TsMembers.load(half)).rejects.toThrow('corrupt membership.json');
    expect(() => rust('membersLoad', { home: half })).toThrow('corrupt membership.json');
  });

  it('a root key made by one engine is the same key in the other; bad files are refused alike', async () => {
    const tsHome = tmp();
    const k = await tsRootKey(tsHome);
    const point = (key: import('node:crypto').KeyObject) => {
      const j = pub3(key).export({ format: 'jwk' });
      return '04' + Buffer.from(j.x!, 'base64url').toString('hex') + Buffer.from(j.y!, 'base64url').toString('hex');
    };
    expect(rust('rootKey', { home: tsHome })).toEqual({ had: true, point: point(k) });
    const rsHome = tmp();
    const made = rust<{ had: boolean; point: string }>('rootKey', { home: rsHome });
    expect(made.had).toBe(false);
    if (process.platform !== 'win32') expect(stat3(join(rsHome, 'hub/root-key.pem')).mode & 0o777).toBe(0o600);
    expect(point(await tsRootKey(rsHome))).toBe(made.point);
    // saving never replaces a key
    const der = k.export({ type: 'pkcs8', format: 'der' }).toString('hex');
    expect(() => rust('saveRootKey', { home: rsHome, pkcs8: der })).toThrow();
    const fresh = tmp();
    rust('saveRootKey', { home: fresh, pkcs8: der });
    expect(point(await tsRootKey(fresh))).toBe(point(k));
    await expect(tsSaveRootKey(fresh, k)).rejects.toThrow();
    // a file that is not a key, and an RSA key
    const bad = tmp();
    mkdir3(join(bad, 'hub'), { recursive: true });
    write3(join(bad, 'hub/root-key.pem'), 'hello');
    chmod3(join(bad, 'hub/root-key.pem'), 0o600);
    await expect(tsRootKey(bad)).rejects.toThrow(/not a PEM private key$/);
    expect(() => rust('rootKey', { home: bad })).toThrow(/not a PEM private key$/);
    const rsa = generateKeyPairSync('rsa', { modulusLength: 2048 }).privateKey.export({ type: 'pkcs8', format: 'pem' }) as string;
    write3(join(bad, 'hub/root-key.pem'), rsa);
    await expect(tsRootKey(bad)).rejects.toThrow(/not an EC P-256 key$/);
    expect(() => rust('rootKey', { home: bad })).toThrow(/not an EC P-256 key$/);
  });
});
