import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { isIPv4 } from 'node:net';
import { homedir } from 'node:os';
import { join } from 'node:path';

const SERVICE = '_adb-tls-connect._tcp';
const GUID = /^adb-[A-Za-z0-9-]{1,59}$/;
const RETRY_MS = 2_000;

interface WirelessAnnouncement {
  name: string;
  address: string;
  port: number;
}

function readVarint(data: Buffer, offset: number): [number, number] {
  let value = 0;
  let scale = 1;
  for (let count = 0; count < 10; count++) {
    const byte = data[offset++];
    if (byte === undefined) break;
    value += (byte & 0x7f) * scale;
    if (byte < 0x80) return [value, offset];
    scale *= 128;
  }
  throw new Error('Truncated ADB pairing record');
}

/** Reads field 1 of the ADB protobuf, skipping unrelated fields. */
function* messages(data: Buffer): Iterable<Buffer> {
  let offset = 0;
  while (offset < data.length) {
    const [tag, start] = readVarint(data, offset);
    offset = start;
    if (tag < 8 || tag > 0xffff_ffff) throw new Error('Invalid ADB pairing record');
    switch (tag % 8) {
      case 0:
        offset = readVarint(data, offset)[1];
        break;
      case 1:
        offset += 8;
        break;
      case 2: {
        const [length, content] = readVarint(data, offset);
        offset = content + length;
        if (offset > data.length) throw new Error('Truncated ADB pairing field');
        if (tag === 10) yield data.subarray(content, offset);
        break;
      }
      case 5:
        offset += 4;
        break;
      default:
        throw new Error('Unsupported ADB pairing field');
    }
    if (offset > data.length) throw new Error('Truncated ADB pairing field');
  }
}

/** AdbKnownHosts.host_infos and HostInfo.guid are both protobuf field 1. */
export function knownAdbGuids(data: Buffer): Set<string> {
  if (data.length > 1024 * 1024) return new Set();
  try {
    const guids = new Set<string>();
    for (const host of messages(data)) {
      for (const field of messages(host)) {
        const guid = field.toString('utf8');
        if (GUID.test(guid)) guids.add(guid);
      }
    }
    return guids;
  } catch {
    return new Set();
  }
}

function pairedGuid(advertisedName: string, paired: ReadonlySet<string>): string | undefined {
  const name = advertisedName.replace(/\.$/, '').replace(/\._adb-tls-connect\._tcp$/, '');
  if (paired.has(name)) return name;
  // Modern Android advertises a random suffix alongside the paired GUID.
  const match = /^(adb-[A-Za-z\d-]+)-[A-Za-z\d]{1,16}$/.exec(name);
  const base = match?.[1];
  return base && paired.has(base) ? base : undefined;
}

function isLocalAddress(address: string): boolean {
  if (!isIPv4(address)) return false;
  const [first = 0, second = 0] = address.split('.').map(Number);
  return first === 10
    || (first === 172 && second >= 16 && second <= 31)
    || (first === 192 && second === 168)
    || (first === 169 && second === 254)
    || (first === 100 && second >= 64 && second <= 127);
}

export function planWirelessAdbReconnect(
  announcements: readonly WirelessAnnouncement[],
  paired: ReadonlySet<string>,
  active: ReadonlySet<string>,
): string[][] {
  const connected = new Set([...active].map((serial) => pairedGuid(serial, paired)));
  const byDevice = new Map<string, Set<string>>();
  for (const { name, address, port } of announcements) {
    const guid = pairedGuid(name, paired);
    if (!guid || connected.has(guid) || !isLocalAddress(address) || !Number.isInteger(port) || port < 1 || port > 65535) continue;
    const endpoints = byDevice.get(guid) ?? new Set<string>();
    endpoints.add(`${address}:${port}`);
    byDevice.set(guid, endpoints);
  }
  return [...byDevice.entries()].sort(([a], [b]) => a.localeCompare(b))
    .filter(([, endpoints]) => ![...endpoints].some((endpoint) => active.has(endpoint)))
    .map(([, endpoints]) => [...endpoints].sort());
}

interface ReconnectOps {
  paired(): Promise<ReadonlySet<string>>;
  discover(paired: ReadonlySet<string>): Promise<readonly WirelessAnnouncement[]>;
  active(): Promise<ReadonlySet<string>>;
  connect(endpoint: string): Promise<boolean>;
}

export async function runWirelessAdbReconnect(ops: ReconnectOps, signal: AbortSignal): Promise<boolean> {
  const paired = await ops.paired();
  if (signal.aborted || !paired.size) return false;
  const announcements = await ops.discover(paired);
  if (signal.aborted || !announcements.length) return false;
  const active = await ops.active();
  let connected = false;
  for (const alternatives of planWirelessAdbReconnect(announcements, paired, active)) {
    for (const endpoint of alternatives) {
      if (signal.aborted) return false;
      if (await ops.connect(endpoint)) {
        connected = true;
        break;
      }
    }
  }
  return connected;
}

function run(bin: string, args: string[], signal: AbortSignal, input?: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = execFile(bin, args, { timeout: 6_000, maxBuffer: 1024 * 1024, signal }, (error, stdout) => {
      if (error) reject(error);
      else resolve(stdout);
    });
    if (input !== undefined && child.stdin) {
      // The helper may exit before reading stdin, for example without GI.
      child.stdin.on('error', () => {});
      child.stdin.end(input);
    }
  });
}

function parseAvahiOutput(output: string): WirelessAnnouncement[] {
  const data: unknown = JSON.parse(output);
  if (!Array.isArray(data)) return [];
  return data.filter((entry): entry is WirelessAnnouncement =>
    entry !== null && typeof entry === 'object'
    && typeof entry.name === 'string' && typeof entry.address === 'string' && typeof entry.port === 'number');
}

async function discover(script: string, paired: ReadonlySet<string>, signal: AbortSignal, helper?: string): Promise<WirelessAnnouncement[]> {
  // the Rust helper (meshdrop-helper adb-discovery) replaced the Python script; the script stays as a fallback
  const [bin, args] = helper && existsSync(helper) ? [helper, ['adb-discovery']] : ['/usr/bin/python3', [script]];
  const fromAvahi = await run(bin, args, signal, JSON.stringify([...paired]))
    .then(parseAvahiOutput).catch(() => []);
  if (fromAvahi.length || signal.aborted) return fromAvahi;
  const out = await run('adb', ['mdns', 'services'], signal);
  return out.split('\n').flatMap((line) => {
    const [name, type, endpoint] = line.trim().split(/\s+/);
    if (!name || type?.replace(/\.$/, '') !== SERVICE || !endpoint) return [];
    const match = /^([\d.]+):(\d+)$/.exec(endpoint);
    return match?.[1] ? [{ name, address: match[1], port: Number(match[2]) }] : [];
  });
}

/** Linux fallback for paired devices whose current port is missing from ADB's own discovery. */
export function startWirelessAdbReconnect(discoveryScript: string, onConnected: () => void, helper?: string): () => void {
  if (process.platform !== 'linux') return () => {};
  // the whole loop in Rust (meshdrop-helper wifi-adb): it prints "changed"; the code below is the fallback
  if (helper && existsSync(helper)) {
    let stopped = false;
    let child: ChildProcess | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const start = () => {
      if (stopped) return;
      const c = spawn(helper, ['wifi-adb'], { stdio: ['pipe', 'pipe', 'ignore'] });
      child = c;
      c.stdin?.on('error', () => {});
      c.on('error', () => {});
      c.stdout?.on('data', () => {
        if (!stopped) onConnected();
      });
      c.once('close', () => {
        if (!stopped) retry = setTimeout(start, RETRY_MS).unref();
      });
    };
    start();
    return () => {
      stopped = true;
      if (retry) clearTimeout(retry);
      child?.kill();
    };
  }
  const controller = new AbortController();
  const { signal } = controller;
  const knownHosts = join(process.env.ANDROID_USER_HOME || join(homedir(), '.android'), 'adb_known_hosts.pb');
  let timer: ReturnType<typeof setTimeout> | undefined;
  let tracker: ChildProcess | undefined;
  let trackerRetry: ReturnType<typeof setTimeout> | undefined;
  let notifyTimer: ReturnType<typeof setTimeout> | undefined;
  const notify = () => {
    if (signal.aborted || notifyTimer) return;
    notifyTimer = setTimeout(() => {
      notifyTimer = undefined;
      if (!signal.aborted) onConnected();
    }, 80).unref();
  };
  const watchAdb = () => {
    if (signal.aborted) return;
    tracker = spawn('adb', ['track-devices', '-l'], { stdio: ['ignore', 'pipe', 'ignore'] });
    tracker.stdout?.on('data', notify);
    tracker.on('error', () => {});
    tracker.once('close', () => {
      if (!signal.aborted) trackerRetry = setTimeout(watchAdb, RETRY_MS).unref();
    });
  };
  watchAdb();
  const ops: ReconnectOps = {
    paired: () => readFile(knownHosts).then(knownAdbGuids).catch(() => new Set()),
    discover: (paired) => discover(discoveryScript, paired, signal, helper),
    active: async () => {
      const rows = (await run('adb', ['devices', '-l'], signal)).split('\n');
      return new Set(rows.flatMap((row) => {
        const [serial, status] = row.trim().split(/\s+/);
        return serial && status === 'device' ? [serial] : [];
      }));
    },
    connect: async (endpoint) => {
      const reply = await run('adb', ['connect', endpoint], signal).catch(() => '');
      return /^(?:already )?connected to /m.test(reply);
    },
  };
  const poll = async () => {
    // No overlapping checks. A missing network or ADB service gets retried on the next poll.
    const connected = await runWirelessAdbReconnect(ops, signal).catch(() => false);
    if (connected) notify();
    if (!signal.aborted) timer = setTimeout(() => void poll(), RETRY_MS).unref();
  };
  void poll();
  return () => {
    controller.abort();
    tracker?.kill();
    if (trackerRetry) clearTimeout(trackerRetry);
    if (notifyTimer) clearTimeout(notifyTimer);
    if (timer) clearTimeout(timer);
  };
}
