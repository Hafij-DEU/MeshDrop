// Phase 5 (CORE_RUST_PLAN.md): internet reach (reach/*) in Rust. The same fakes answer both engines:
// a UPnP gateway, a NAT-PMP gateway, DuckDNS, an ACME CA and fake tailscale / cloudflared programs on
// PATH. Every answer, error, program call and manager status must match the TypeScript ones.
// Skipped until the addon is built.
import { execFile, spawn } from 'node:child_process';
import { X509Certificate, createPublicKey } from 'node:crypto';
import { createSocket, type Socket } from 'node:dgram';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import { request } from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { detect, isShared } from '../src/reach/detect.ts';
import { duckdnsUpdate } from '../src/reach/duckdns.ts';
import { ReachManager, type ReachConfig } from '../src/reach/manager.ts';
import { defaultGateway, igdFromLocation, pmpExternalIp, pmpMap, ssdpDiscover, upnpExternalIp, upnpMap, upnpUnmap } from '../src/reach/nat.ts';
import type { Runner, Spawner } from '../src/reach/runner.ts';
import { execRunner } from '../src/reach/runner.ts';
import { fakeAcme } from './fake-acme.ts';

const ADDON = join(__dirname, '../../../apps/desktop/build/core/meshdrop_core.node');
const have = existsSync(ADDON);

function rust<T>(op: string, args: Record<string, unknown> = {}): T {
  const m = { exports: {} as { call(req: string): string } };
  process.dlopen(m, ADDON);
  const r = JSON.parse(m.exports.call(JSON.stringify({ op, ...args }))) as { ok: boolean; value?: T; error?: string };
  if (!r.ok) throw new Error(r.error);
  return r.value as T;
}

/** A blocking Rust call in a child process (the fakes here must keep answering meanwhile). */
function rustChild<T>(op: string, args: Record<string, unknown>): Promise<T> {
  const script = `
    const m = { exports: {} };
    process.dlopen(m, ${JSON.stringify(ADDON)});
    process.stdout.write(m.exports.call(process.argv[1]));`;
  return new Promise((resolve, reject) => {
    execFile(process.execPath, ['-e', script, JSON.stringify({ op, ...args })], { maxBuffer: 1 << 24 }, (err, out) => {
      if (err) return reject(err);
      const r = JSON.parse(out) as { ok: boolean; value?: T; error?: string };
      if (!r.ok) return reject(new Error(r.error));
      resolve(r.value!);
    });
  });
}
const rcall = <T>(fn: string, args: Record<string, unknown> = {}) => rustChild<T>('reachCall', { fn, ...args });
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** Waits for a Rust background job. */
async function job<T>(id: number): Promise<T> {
  for (;;) {
    const r = rust<{ ok: boolean; value?: T; error?: string } | null>('job', { job: id });
    if (r) {
      if (!r.ok) throw new Error(r.error);
      return r.value as T;
    }
    await sleep(20);
  }
}
const err = (p: Promise<unknown>) => p.then(() => 'no error', (e: Error) => e.message);

const closers: (() => unknown)[] = [];
afterEach(async () => {
  for (const c of closers.splice(0).reverse()) await c();
});
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), 'md-rreach-'));
  closers.push(() => rmSync(d, { recursive: true, force: true }));
  return d;
};

async function serve(fn: (url: string) => string): Promise<string> {
  const s: Server = createServer((req, res) => res.end(fn(req.url ?? '')));
  await new Promise<void>((r) => s.listen(0, '127.0.0.1', () => r()));
  closers.push(() => s.close());
  return `http://127.0.0.1:${(s.address() as { port: number }).port}`;
}

async function fakeIgd() {
  const mappings = new Map<string, string>();
  const http: Server = createServer((req, res) => {
    let body = '';
    req.on('data', (c) => (body += c));
    req.on('end', () => {
      if (req.url === '/desc.xml') {
        res.end(`<root><device><serviceList><service><serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</serviceType><controlURL>/common</controlURL></service><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/ctl</controlURL></service></serviceList></device></root>`);
        return;
      }
      const action = /#(\w+)"/.exec(String(req.headers.soapaction))?.[1];
      if (action === 'GetExternalIPAddress') res.end('<s:Envelope><s:Body><u:R><NewExternalIPAddress>203.0.113.7</NewExternalIPAddress></u:R></s:Body></s:Envelope>');
      else if (action === 'AddPortMapping') {
        if (body.includes('<NewExternalPort>1</NewExternalPort>')) {
          res.writeHead(500);
          return res.end('<s:Envelope><errorDescription>ConflictInMappingEntry &amp; more</errorDescription></s:Envelope>');
        }
        mappings.set(/<NewExternalPort>(\d+)/.exec(body)![1]!, `${/<NewInternalClient>([^<]+)/.exec(body)![1]}:${/<NewInternalPort>(\d+)/.exec(body)![1]} ${/<NewPortMappingDescription>([^<]+)/.exec(body)![1]}`);
        res.end('<ok/>');
      } else if (action === 'DeletePortMapping') {
        mappings.delete(/<NewExternalPort>(\d+)/.exec(body)![1]!);
        res.end('<ok/>');
      } else {
        res.writeHead(500);
        res.end('nothing');
      }
    });
  });
  await new Promise<void>((r) => http.listen(0, '127.0.0.1', () => r()));
  closers.push(() => http.close());
  const port = (http.address() as { port: number }).port;
  const ssdp: Socket = createSocket('udp4');
  ssdp.on('message', (m, rinfo) => {
    if (m.toString().startsWith('M-SEARCH')) ssdp.send(`HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nLocation: http://127.0.0.1:${port}/desc.xml\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n`, rinfo.port, rinfo.address);
  });
  await new Promise<void>((r) => ssdp.bind(0, '127.0.0.1', () => r()));
  closers.push(() => ssdp.close());
  return { mappings, ssdpPort: ssdp.address().port };
}

async function fakePmp(refuse = false) {
  const s = createSocket('udp4');
  s.on('message', (m, r) => {
    if (m[1] === 0) {
      const b = Buffer.alloc(12);
      b[1] = 128;
      Buffer.from([198, 51, 100, 9]).copy(b, 8);
      s.send(b, r.port, r.address);
    } else if (m[1] === 2) {
      const b = Buffer.alloc(16);
      b[1] = 130;
      if (refuse) b.writeUInt16BE(2, 2);
      b.writeUInt16BE(m.readUInt16BE(4), 8);
      b.writeUInt16BE(m.readUInt16BE(6) + 1, 10);
      b.writeUInt32BE(m.readUInt32BE(8), 12);
      s.send(b, r.port, r.address);
    }
  });
  await new Promise<void>((r) => s.bind(0, '127.0.0.1', () => r()));
  closers.push(() => s.close());
  return s.address().port;
}

/** A DuckDNS that knows one token and keeps the TXT record. */
async function fakeDuck(seen: string[] = []) {
  let txt: string | undefined;
  const url = await serve((u) => {
    seen.push(u.replace(/token=[^&]*/, 'token=T'));
    const q = new URL(u, 'http://x').searchParams;
    if (q.get('token') !== 'tok-12345678') return 'KO';
    if (q.has('txt') && !q.has('clear')) txt = q.get('txt')!;
    return 'OK';
  });
  return { url, txt: () => txt };
}

/** Fake tailscale and cloudflared programs whose answers come from files in `state`; calls go to `log`. */
function fakePrograms(names: ('tailscale' | 'cloudflared')[]) {
  const d = tmp();
  const bin = join(d, 'bin');
  const state = join(d, 'state');
  mkdirSync(bin);
  mkdirSync(state);
  const log = join(d, 'log');
  writeFileSync(log, '');
  const scripts = {
    tailscale: `#!/bin/sh
PATH=/usr/bin:/bin
S='${state}'
echo "tailscale $*" >> '${log}'
case "$1 $2" in
  "status --json") cat "$S/status.json" ;;
  "funnel status") cat "$S/funnel.json" 2>/dev/null || echo '{}' ;;
  "funnel --bg")
    case "$(cat "$S/bg")" in
      ok) echo '{"AllowFunnel":{"pc.tail9.ts.net:443":true}}' > "$S/funnel.json" ;;
      approve) printf 'Funnel is not enabled on your tailnet.\\nTo enable, visit:\\n\\n         https://login.tailscale.com/f/funnel?node=abc123\\n'; exit 1 ;;
      *) echo 'Funnel not available; "funnel" node attribute not set' >&2; exit 1 ;;
    esac ;;
  *) exit 0 ;;
esac
`,
    cloudflared: `#!/bin/sh
PATH=/usr/bin:/bin
S='${state}'
echo "cloudflared $*" >> '${log}'
case "$1 $2" in
  "tunnel list") if [ -f "$S/loggedout" ]; then echo 'Cannot determine default origin certificate path' >&2; exit 1; fi; cat "$S/list.json" ;;
  "tunnel --no-autoupdate")
    trap 'echo "cloudflared got TERM" >> '"'${log}'"'; exit 0' TERM
    echo 'INF Registered tunnel connection connIndex=0' >&2
    while :; do sleep 0.05; done ;;
  *) exit 0 ;;
esac
`,
  };
  for (const n of names) {
    writeFileSync(join(bin, n), scripts[n]);
    chmodSync(join(bin, n), 0o755);
  }
  const set = (name: string, content: string | null) => (content === null ? rmSync(join(state, name), { force: true }) : writeFileSync(join(state, name), content));
  return { bin, set, calls: () => readFileSync(log, 'utf8').trim().split('\n').filter(Boolean) };
}

/** execRunner with PATH replaced (as the Rust ExecRunner { path }). */
function tsRunner(path: string): { runner: Runner; spawner: Spawner } {
  const env = { ...process.env, PATH: path };
  const runner: Runner = (cmd, args, opts = {}) =>
    new Promise((resolve) => {
      execFile(cmd, args, { timeout: opts.timeoutMs ?? 30_000, killSignal: 'SIGKILL', env }, (e, stdout, stderr) => {
        const x = e as (NodeJS.ErrnoException & { code?: number | string }) | null;
        const code = !x ? 0 : x.code === 'ENOENT' ? 127 : typeof x.code === 'number' ? x.code : 1;
        resolve({ code, stdout: String(stdout), stderr: String(stderr) || (x && x.code === 'ENOENT' ? `${cmd}: not found` : '') });
      });
    });
  const spawner: Spawner = (cmd, args) => spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'], env });
  return { runner, spawner };
}

interface Side {
  set(cfg: ReachConfig, token?: string): Promise<Record<string, unknown>>;
  stop(unpublish: boolean): Promise<void>;
  status(): Record<string, unknown>;
  events(): unknown[];
}

function tsSide(o: { home: string; path: string; acme?: string; duck?: string; ssdpPort?: number }): Side {
  const events: unknown[] = [];
  const { runner, spawner } = tsRunner(o.path);
  const m = new ReachManager({
    home: o.home, ingressPort: () => 53319, runner, spawner,
    attachPublic: (s) => s.on('request', (req, res) => res.end(`public ${req.method} ${req.url}`)),
    publish: async (url, previous) => void events.push({ type: 'publish', url, previous }),
    ...(o.acme ? { acmeDirectory: o.acme } : {}), ...(o.duck ? { duckdnsUrl: o.duck } : {}), propagationMs: 0,
    detect: { ssdp: { address: '127.0.0.1', port: o.ssdpPort ?? 9, timeoutMs: 500 }, gateway: null },
  });
  closers.push(() => m.stop());
  return {
    set: async (cfg, token) => (await m.set(cfg, token !== undefined ? { duckdnsToken: token } : {})) as unknown as Record<string, unknown>,
    stop: (u) => m.stop(u),
    status: () => m.status() as unknown as Record<string, unknown>,
    events: () => events.splice(0),
  };
}

function rustSide(o: { home: string; path: string; acme?: string; duck?: string; ssdpPort?: number }): Side {
  const handle = rust<number>('reachNew', {
    home: o.home, path: o.path, ingressPort: 53319, acmeDirectory: o.acme, duckdnsUrl: o.duck, propagationMs: 0,
    detect: { ssdp: { address: '127.0.0.1', port: o.ssdpPort ?? 9, timeoutMs: 500 }, gateway: null },
  });
  const act = (action: string, extra: Record<string, unknown> = {}) => rust<unknown>('reachDo', { handle, action, ...extra });
  closers.push(() => job(act('stop') as number));
  return {
    set: (cfg, token) => job(act('set', { cfg, ...(token !== undefined ? { token } : {}) }) as number),
    stop: async (u) => void (await job(act('stop', { unpublish: u }) as number)),
    status: () => act('status') as Record<string, unknown>,
    events: () => act('events') as unknown[],
  };
}

/** Status with its moving parts (port, expiry) replaced by their types. */
const norm = (s: Record<string, unknown>) => Object.fromEntries(Object.entries(s).map(([k, v]) => [k, k === 'listenPort' || k === 'certExpiresAt' ? typeof v : v]));

function getPublic(port: number, ca: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port, path: '/l/abc/api/info?x=1', ca, servername: 'myhub.duckdns.org' }, (res) => {
      let b = '';
      res.on('data', (c) => (b += c));
      res.on('end', () => resolve(b));
    });
    req.on('error', reject);
    req.end();
  });
}

describe.skipIf(!have)('Rust internet reach (Phase 5)', () => {
  it('address ranges, the route table, UPnP and NAT-PMP answer like the TypeScript ones', async () => {
    const ips = ['10.1.2.3', '172.20.0.1', '192.168.0.9', '100.64.1.1', '100.127.255.1', '127.0.0.1', '203.0.113.7', '100.128.0.1', '172.32.0.1', '1.2.3', 'x.1.2.3', '1.2.3.4.5', ''];
    expect(ips.map((ip) => rust('reachCall', { fn: 'isShared', ip }))).toEqual(ips.map(isShared));
    const d = tmp();
    const tables = [
      'Iface\tDestination\tGateway\tFlags\nwlan0\t0001A8C0\t00000000\t0001\nwlan0\t00000000\t0101A8C0\t0003\n',
      'Iface\tDestination\tGateway\nwlan0\t0001A8C0\t00000000\n',
      '',
      'Iface\tDestination\tGateway\neth0\t00000000\t00000000\neth1\t00000000\tFE01000A\n',
    ];
    for (const [i, t] of tables.entries()) {
      writeFileSync(join(d, `r${i}`), t);
      expect(rust('reachCall', { fn: 'defaultGateway', file: join(d, `r${i}`) })).toEqual(defaultGateway(join(d, `r${i}`)));
    }
    expect(rust('reachCall', { fn: 'defaultGateway', file: join(d, 'none') })).toBeNull();

    const g = await fakeIgd();
    const opts = { address: '127.0.0.1', port: g.ssdpPort, timeoutMs: 2000 };
    const loc = await rcall<string>('ssdpDiscover', { options: { ssdp: opts } });
    expect(loc).toBe(await ssdpDiscover(opts));
    const igd = await rcall<{ control: string; service: string }>('igdFromLocation', { location: loc });
    expect(igd).toEqual(await igdFromLocation(loc));
    expect(await rcall('upnpExternalIp', igd)).toBe(await upnpExternalIp(igd));
    await rcall('upnpMap', { ...igd, externalPort: 443, internalPort: 53322, internalClient: '192.168.1.5', description: 'Mesh<Drop> & "co"' });
    expect(Object.fromEntries(g.mappings)).toEqual({ 443: '192.168.1.5:53322 Mesh&#60;Drop&#62; &#38; &#34;co&#34;' });
    await rcall('upnpUnmap', { ...igd, externalPort: 443 });
    expect(g.mappings.size).toBe(0);
    const ts1 = await err(upnpMap(igd, { externalPort: 1, internalPort: 2, internalClient: 'x', description: 'y' }));
    expect(await err(rcall('upnpMap', { ...igd, externalPort: 1, internalPort: 2, internalClient: 'x', description: 'y' }))).toBe(ts1);
    expect(ts1).toBe('UPnP AddPortMapping refused: ConflictInMappingEntry &amp; more');
    const other = { ...igd, control: igd.control.replace('/ctl', '/nope') };
    expect(await err(rcall('upnpExternalIp', other))).toBe(await err(upnpExternalIp(other)));
    const missing = loc.replace('/desc.xml', '/missing.xml');
    expect(await err(rcall('igdFromLocation', { location: missing }))).toBe(await err(igdFromLocation(missing)));
    const quiet = { address: '127.0.0.1', port: 9, timeoutMs: 300 };
    expect(await err(rcall('ssdpDiscover', { options: { ssdp: quiet } }))).toBe(await err(ssdpDiscover(quiet)));

    const pmp = await fakePmp();
    expect(await rcall('pmpExternalIp', { gateway: '127.0.0.1', port: pmp })).toBe(await pmpExternalIp('127.0.0.1', { port: pmp }));
    expect(await rcall('pmpMap', { gateway: '127.0.0.1', internalPort: 53322, externalPort: 443, lifetime: 7200, port: pmp })).toBe(await pmpMap('127.0.0.1', 53322, 443, 7200, { port: pmp }));
    const refusing = await fakePmp(true);
    expect(await err(rcall('pmpMap', { gateway: '127.0.0.1', internalPort: 1, externalPort: 2, lifetime: 0, port: refusing }))).toBe(await err(pmpMap('127.0.0.1', 1, 2, 0, { port: refusing })));
    expect(await err(rcall('pmpExternalIp', { gateway: '127.0.0.1', port: 9, timeoutMs: 300 }))).toBe(await err(pmpExternalIp('127.0.0.1', { port: 9, timeoutMs: 300 })));
  }, 60_000);

  it('detection, DuckDNS and the ACME client match', async () => {
    const ipify = await serve(() => '203.0.113.7\n');
    const bad = await serve(() => 'not an address');
    const g = await fakeIgd();
    const pmp = await fakePmp();
    const cases = [
      { publicIpUrls: [bad, ipify], ssdp: { address: '127.0.0.1', port: 9, timeoutMs: 200 }, gateway: null },
      { publicIpUrls: [ipify], ssdp: { address: '127.0.0.1', port: g.ssdpPort, timeoutMs: 2000 }, gateway: null },
      { publicIpUrls: [bad], ssdp: { address: '127.0.0.1', port: 9, timeoutMs: 200 }, gateway: '127.0.0.1', natpmpPort: pmp },
    ];
    for (const c of cases) {
      const { igd: _i, ...want } = await detect(c);
      expect(await rcall('detect', { options: c })).toEqual(want);
    }

    const seenTs: string[] = [];
    const seenRs: string[] = [];
    const a = await fakeDuck(seenTs);
    const b = await fakeDuck(seenRs);
    const calls = [
      { domain: 'MyHub.duckdns.org', token: 'tok-12345678' },
      { domain: 'myhub', token: 'tok-12345678', ip: '1.2.3.4', txt: 'a b&c' },
      { domain: 'myhub', token: 'tok-12345678', txt: '', clearTxt: true },
      { domain: 'myhub', token: 'secret-bad' },
      { domain: 'bad name', token: 'x' },
    ];
    for (const c of calls) {
      const t = await err(duckdnsUpdate({ ...c, baseUrl: a.url }));
      expect(await err(rcall('duckdns', { ...c, baseUrl: b.url }))).toBe(t);
    }
    expect(seenRs).toEqual(seenTs);
    expect(await err(rcall('duckdns', { domain: 'myhub', token: 'x', baseUrl: 'http://127.0.0.1:9' }))).toBe('DuckDNS did not answer');

    const d = tmp();
    const ca = await fakeAcme(d, () => b.txt(), closers as (() => void)[]);
    const r = await rcall<{ certPem: string; keyPem: string }>('acme', { directoryUrl: ca.directoryUrl, domain: 'myhub.duckdns.org', duckUrl: b.url, duckName: 'myhub', token: 'tok-12345678', email: 'owner@example.com' });
    const leaf = new X509Certificate(r.certPem);
    expect(leaf.subjectAltName).toContain('DNS:myhub.duckdns.org');
    expect(leaf.publicKey.equals(createPublicKey(r.keyPem))).toBe(true);
    expect(seenRs.at(-1)).toContain('clear=true');
  }, 60_000);

  it('runs programs like the TypeScript runner', async () => {
    const t0 = Date.now();
    const r = rust<{ code: number }>('reachRun', { cmd: 'sh', args: ['-c', 'trap "" TERM; sleep 20'], timeoutMs: 300 });
    expect(r.code).not.toBe(0);
    expect(Date.now() - t0).toBeLessThan(5000);
    for (const [cmd, args] of [['sh', ['-c', 'echo out; echo err >&2; exit 3']], ['no-such-program-md', []], ['true', []]] as const) {
      expect(rust('reachRun', { cmd, args })).toEqual(await execRunner(cmd, [...args]));
    }
  });

  it('tunnel modes: the same program calls and the same statuses', async () => {
    const runs: { statuses: unknown[]; calls: string[]; events: unknown[] }[] = [];
    for (const side of [tsSide, rustSide]) {
      const p = fakePrograms([]);
      const home = tmp();
      const m = side({ home, path: p.bin });
      const statuses: unknown[] = [];
      const step = async (label: string, cfg: ReachConfig) => statuses.push({ label, set: await m.set(cfg).catch((e: Error) => ({ error: e.message })), status: m.status() });
      await step('tailscale missing', { mode: 'tailscale' });
      await step('cloudflare missing', { mode: 'cloudflare', cloudflareHost: 'drop.example.com' });
      await step('bad host', { mode: 'cloudflare', cloudflareHost: 'nope' });
      await step('bad mode', { mode: 'lan' as never });
      await step('bad port', { mode: 'tailscale', externalPort: 70000 });
      await step('bad duck', { mode: 'port-forward', duckdnsDomain: 'bad name' });
      statuses.push({ label: 'bad token', set: await m.set({ mode: 'port-forward', duckdnsDomain: 'x' }, 'short').catch((e: Error) => ({ error: e.message })) });

      const q = fakePrograms(['tailscale', 'cloudflared']);
      const m2 = side({ home: tmp(), path: q.bin });
      const step2 = async (label: string, cfg: ReachConfig) => statuses.push({ label, set: await m2.set(cfg), status: m2.status() });
      q.set('status.json', JSON.stringify({ BackendState: 'NeedsLogin' }));
      await step2('tailscale logged out', { mode: 'tailscale' });
      q.set('status.json', JSON.stringify({ BackendState: 'Running', Self: { DNSName: 'pc.tail9.ts.net.' } }));
      q.set('bg', 'approve');
      await step2('tailscale funnel not allowed', { mode: 'tailscale' });
      q.set('bg', 'refuse');
      await step2('tailscale funnel refused', { mode: 'tailscale' });
      q.set('bg', 'ok');
      await step2('tailscale on', { mode: 'tailscale' });
      q.set('loggedout', '');
      await step2('cloudflare logged out', { mode: 'cloudflare', cloudflareHost: 'drop.example.com' });
      q.set('loggedout', null);
      q.set('list.json', '[{"name":"other"}]');
      await step2('cloudflare on', { mode: 'cloudflare', cloudflareHost: 'Drop.Example.com' });
      await sleep(300);
      statuses.push({ label: 'cloudflare running', status: m2.status() });
      await step2('off', { mode: 'off' });
      await sleep(100);
      const events = [...m.events(), ...m2.events()];
      runs.push({ statuses, calls: [...p.calls(), ...q.calls()], events });
    }
    expect(runs[1]!.statuses).toEqual(runs[0]!.statuses);
    expect(runs[1]!.calls).toEqual(runs[0]!.calls);
    expect(runs[1]!.events).toEqual(runs[0]!.events);
    expect(runs[0]!.calls).toContain('cloudflared got TERM');
    expect(JSON.stringify(runs[0]!.statuses)).toContain('"state":"on","url":"wss://pc.tail9.ts.net/mesh/v1/hub"');
  }, 60_000);

  it('port-forward mode: DuckDNS, a certificate, the router rule and a public TLS listener', async () => {
    const out: unknown[] = [];
    for (const side of [tsSide, rustSide]) {
      const d = tmp();
      const seen: string[] = [];
      const duck = await fakeDuck(seen);
      const ca = await fakeAcme(d, duck.txt, closers as (() => void)[]);
      const g = await fakeIgd();
      const home = join(d, 'h');
      const m = side({ home, path: '/nonexistent', acme: ca.directoryUrl, duck: duck.url, ssdpPort: g.ssdpPort });
      const run: unknown[] = [];
      run.push({ label: 'no token', set: norm(await m.set({ mode: 'port-forward', duckdnsDomain: 'myhub', internalPort: 0, mapping: 'manual' })) });
      run.push({ label: 'wrong token', set: norm(await m.set({ mode: 'port-forward', duckdnsDomain: 'myhub', internalPort: 0, mapping: 'manual' }, 'tok-87654321')) });
      const st = await m.set({ mode: 'port-forward', duckdnsDomain: 'MyHub.duckdns.org', internalPort: 0, mapping: 'manual', email: 'owner@example.com' }, 'tok-12345678');
      run.push({ label: 'manual', set: norm(st) });
      expect(JSON.stringify(m.status())).not.toContain('tok-12345678');
      run.push({ label: 'public answer', text: await getPublic(st.listenPort as number, ca.caPem()) });
      expect(Number(st.certExpiresAt)).toBeGreaterThan(Date.now());
      const auto = await m.set({ mode: 'port-forward', duckdnsDomain: 'myhub', internalPort: 0, externalPort: 8443 });
      run.push({ label: 'auto', set: norm(auto), mappings: Object.fromEntries([...g.mappings].map(([k, v]) => [k, v.replace(`:${auto.listenPort}`, ':PORT')])) });
      run.push({ label: 'public answer 2', text: await getPublic(auto.listenPort as number, ca.caPem()) });
      run.push({ label: 'config', config: JSON.parse(readFileSync(join(home, 'reach', 'config.json'), 'utf8')) });
      await m.set({ mode: 'off' });
      run.push({ label: 'off', status: m.status(), mappings: g.mappings.size, events: m.events() });
      run.push({ label: 'duckdns calls', seen: seen.map((u) => u.replace(/txt=[^&]+/, 'txt=X')) });
      out.push(run);
    }
    expect(out[1]).toEqual(out[0]);
    expect(JSON.stringify(out[0])).toContain('"mapped":"upnp"');
  }, 120_000);
});
