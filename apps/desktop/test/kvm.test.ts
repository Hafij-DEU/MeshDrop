// Shared keyboard and mouse on the PC (src/main/kvm.ts) with a fake capture helper and a fake phone
// that answers kvm-start and listens on a real UDP lane.
import { EventEmitter } from 'node:events';
import { createSocket } from 'node:dgram';
import { PassThrough } from 'node:stream';
import { execFileSync, type ChildProcess } from 'node:child_process';
import { chmodSync, createWriteStream, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { rustCoreAvailable } from '@meshdrop/core/src/rust-engine.ts';
import { DIR_BACK, DIR_DRIVE, T_ACK, T_EVENTS, T_MOVE, open, seal } from '@meshdrop/core/src/kvm/lane.ts';
import { Adb, Kvm, accelGain, entryPoint, parseDevices, parseMdns, step, type KvmDeps } from '../src/main/kvm.ts';
import { CoreKvm } from '../src/main/kvm-core.ts';
import type { KvmSettings } from '../src/shared/api.ts';

const DESK = { left: 0, top: 0, right: 1920, bottom: 1080 };
const PHONE = 'a'.repeat(64);

describe('kvm geometry', () => {
  it('enters the phone on the edge facing the PC, at the same height', () => {
    expect(entryPoint('right', DESK, 1919, 540, 1080, 2400)).toEqual([0, 1200]);
    expect(entryPoint('left', DESK, 0, 0, 1080, 2400)).toEqual([1079, 0]);
    expect(entryPoint('top', DESK, 960, 0, 1080, 2400)).toEqual([540, 2399]);
    expect(entryPoint('bottom', DESK, 0, 1079, 1080, 2400)).toEqual([0, 0]);
  });

  it('comes home past the edge that faces the PC and clamps the other edges', () => {
    expect(step('right', DESK, 10, 1200, -20, 0, 1080, 2400)).toEqual({ home: [1918, 539.5] });
    expect(step('right', DESK, 1070, 1200, 50, 0, 1080, 2400)).toEqual({ x: 1079, y: 1200 });
    expect(step('left', DESK, 1070, 0, 50, -5, 1080, 2400)).toEqual({ home: [1, 0] });
    expect(step('top', DESK, 540, 2390, 0, 20, 1080, 2400)).toEqual({ home: [959.5, 1] });
    const b = step('bottom', DESK, 0, 5, 3, -10, 1080, 2400) as { home: [number, number] };
    expect(b.home[0]).toBeCloseTo((3 / 1080) * 1919, 6);
    expect(b.home[1]).toBe(1078);
  });
});

describe('adb parsing', () => {
  it('finds the phone on a USB cable by its Wi-Fi address', async () => {
    const bin = join(mkdtempSync(join(tmpdir(), 'adb-')), 'adb');
    writeFileSync(
      bin,
      `#!/bin/sh
case "$*" in
  "devices -l") printf 'List of devices attached\\nUSB1 device usb:1 model:A\\nUSB2 device usb:2 model:B\\n' ;;
  "-s USB1 shell ip -o -4 addr") echo "3: wlan0    inet 192.168.1.20/24 brd 192.168.1.255" ;;
  "-s USB2 shell ip -o -4 addr") echo "3: wlan0    inet 192.168.1.9/24 brd 192.168.1.255" ;;
  *) exit 1 ;;
esac
`,
    );
    chmodSync(bin, 0o755);
    expect(await new Adb(bin).connect('192.168.1.9')).toBe('USB2');
    expect(await new Adb(bin).connect('192.168.1.7')).toBeNull();
  });

  it('reads devices and mDNS services', () => {
    expect(parseDevices('List of devices attached\n192.168.1.9:41235 device product:x model:Redmi_Note_12 device:y\nR5CT unauthorized usb:1\n\n')).toEqual([
      { serial: '192.168.1.9:41235', state: 'device', model: 'Redmi Note 12' },
      { serial: 'R5CT', state: 'unauthorized' },
    ]);
    expect(parseMdns('List of discovered mdns services\nadb-R5CT-abc\t_adb-tls-connect._tcp\t192.168.1.9:41235\nadb-R5CT-abc\t_adb-tls-pairing._tcp\t192.168.1.9:37000\n')).toEqual([
      { name: 'adb-R5CT-abc', ip: '192.168.1.9', port: 41235 },
    ]);
  });
});

const dirs: string[] = [];
const closing: (() => void)[] = [];
afterEach(() => {
  for (const c of closing.splice(0)) c();
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});
function folder(): string {
  const d = mkdtempSync(join(tmpdir(), 'mdrop-kvm-'));
  dirs.push(d);
  return d;
}

/** The same for the core, which starts its helper itself: a script that passes the lines on. */
function helperProgram() {
  const d = folder();
  const bin = join(d, 'helper');
  execFileSync('mkfifo', [join(d, 'say')]);
  writeFileSync(join(d, 'written'), '');
  writeFileSync(bin, `#!/bin/bash\ncat '${d}/say' &\nexec cat > '${d}/written'\n`);
  chmodSync(bin, 0o755);
  const say = createWriteStream(join(d, 'say'), { flags: 'r+' });
  closing.push(() => say.destroy());
  return {
    p: null as unknown as ChildProcess,
    bin,
    say: (l: string) => void say.write(`${l}\n`),
    get written() { return readFileSync(join(d, 'written'), 'utf8').split('\n').filter(Boolean); },
  };
}

/** A capture helper that the test feeds with lines, and records what Kvm writes to it. */
function scriptedHelper() {
  const p = new EventEmitter() as ChildProcess & EventEmitter;
  const stdout = new PassThrough();
  const stdin = new PassThrough();
  const written: string[] = [];
  stdin.on('data', (c: Buffer) => written.push(...c.toString().split('\n').filter(Boolean)));
  Object.assign(p, { stdout, stdin, kill: () => true });
  return { p, bin: '', say: (l: string) => void stdout.write(`${l}\n`), written };
}

/** A phone: answers kvm-start with a UDP port and collects what arrives on the lane. */
async function fakePhone() {
  const sock = createSocket('udp4');
  await new Promise<void>((r) => sock.bind(0, '127.0.0.1', () => r()));
  let key: Buffer | null = null;
  let seq = 0n;
  let applied = 0;
  const moves: [number, number][] = [];
  const events: Record<string, unknown>[] = [];
  sock.on('message', (m, r) => {
    if (!key) return;
    const pk = open(key, DIR_DRIVE, m);
    if (!pk) return;
    if (pk.type === T_MOVE) moves.push([pk.body.readFloatBE(0), pk.body.readFloatBE(4)]);
    if (pk.type === T_EVENTS) {
      const { n, e } = JSON.parse(pk.body.toString()) as { n: number; e: Record<string, unknown>[] };
      e.forEach((ev, i) => {
        if (n + i === applied + 1) {
          applied++;
          events.push(ev);
        }
      });
      const b = Buffer.alloc(8);
      b.writeBigUInt64BE(BigInt(applied));
      seq++;
      sock.send(seal(key, DIR_BACK, T_ACK, seq, b), r.port, r.address);
    }
  });
  const sent: Record<string, unknown>[] = [];
  return {
    sock,
    moves,
    events,
    sent,
    appSend: async (_id: string, msg: Record<string, unknown>) => {
      sent.push(msg);
      if (msg.kind === 'kvm-start') {
        key = Buffer.from(String(msg.key), 'base64');
        return { status: 200, body: { ok: true, port: sock.address().port, w: 1000, h: 2000, density: 2, inject: true } };
      }
      return { status: 200, body: { ok: true } };
    },
  };
}

const engines = ['typescript', ...(process.platform === 'linux' && rustCoreAvailable() ? ['core'] : [])];

describe.each(engines)('Kvm (%s)', (engine) => {
  // the core's helper is a process of its own
  const wait = (ms: number) => new Promise((r) => setTimeout(r, engine === 'core' ? ms + 200 : ms));
  const fakeHelper = () => (engine === 'core' ? helperProgram() : scriptedHelper());
  const share = (h: ReturnType<typeof fakeHelper>, d: Omit<KvmDeps, 'spawnCapture' | 'adb' | 'changed'>, adb = '/nonexistent-adb', find: string[] = []) =>
    engine === 'core' ? new CoreKvm({ ...d, helper: [h.bin], adb, find, changed: () => {} }) : new Kvm({ ...d, spawnCapture: () => h.p, adb: new Adb(adb, find), changed: () => {} });

  it('uses Accessibility when a Wireless debugging phone has no adb link', async () => {
    const h = fakeHelper();
    const phone = await fakePhone();
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'right', mode: 'adb' }], speed: 1, accel: 'off', rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: phone.appSend, lanHost: async () => '127.0.0.1' });
    h.say('z 1920 1080 0 0');
    h.say('r');
    await wait(100);
    expect(phone.sent.find((m) => m.kind === 'kvm-start')?.mode).toBe('a11y');
    h.say('a 2 1919.0 540.0');
    await wait(50);
    expect(kvm.view().driving).toBe(PHONE);
    h.say('b 272 1');
    await wait(80);
    expect(phone.events).toContainEqual({ t: 'btn', b: 1, d: true, x: 0, y: 1000 });
    kvm.dispose();
    phone.sock.close();
  });

  it('arms the edges with the shortcut and comes home on it', async () => {
    const h = fakeHelper();
    const phone = await fakePhone();
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'right', mode: 'a11y' }], speed: 1, accel: 'off', rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: phone.appSend, lanHost: async () => '127.0.0.1' });
    h.say('z 1920 1080 0 0');
    h.say('r');
    await wait(30);
    expect(h.written).toEqual(expect.arrayContaining(['barriers right', 'edges armed', 'hotkey superz']));
    h.say('w 1');
    await wait(10);
    expect(kvm.view().armed).toBe(true);
    h.say('a 2 1919.0 540.0');
    await wait(50);
    expect(kvm.view().driving).toBe(PHONE);
    h.say('h');
    await wait(20);
    expect(kvm.view().driving).toBeUndefined();
    expect(h.written.at(-1)).toBe('release');
    h.say('x');
    await wait(10);
    expect(kvm.view().armed).toBeUndefined();
    // a new shortcut, recorded by the helper
    const rec = kvm.record();
    await wait(10);
    expect(h.written.at(-1)).toBe('record');
    h.say('c alt+45');
    await expect(rec).resolves.toBe('alt+45');
    const bad = kvm.record();
    h.say('c -');
    await expect(bad).rejects.toThrow();
    kvm.dispose();
    phone.sock.close();
  });

  it('starts the phone session ahead and sends at most one move per 8 ms', async () => {
    const h = fakeHelper();
    const phone = await fakePhone();
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'right', mode: 'a11y' }], speed: 1, accel: 'off', rightClick: 'back', edges: true };
    const kvm = share(h, { settings: () => settings, appSend: phone.appSend, lanHost: async () => '127.0.0.1' });
    h.say('z 1920 1080 0 0');
    h.say('r');
    await wait(30);
    // ready before any crossing
    expect(phone.sent.filter((m) => m.kind === 'kvm-start')).toHaveLength(1);
    h.say('a 2 1919.0 540.0');
    await wait(30);
    expect(phone.sent.filter((m) => m.kind === 'kvm-start')).toHaveLength(1);
    const before = phone.moves.length;
    for (let i = 0; i < 50; i++) h.say('m 1 0');
    await wait(60);
    // 50 mouse reports in one burst: a few moves (each repeated twice by the lane), ending where the pointer is
    expect(phone.moves.length - before).toBeLessThan(15);
    expect(phone.moves.at(-1)).toEqual([100, 1000]);
    kvm.dispose();
    phone.sock.close();
  });

  it('crosses to the phone, drives it over the lane, and comes home past the edge', async () => {
    const h = fakeHelper();
    const phone = await fakePhone();
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'right', mode: 'a11y' }], speed: 1, accel: 'off', rightClick: 'back', edges: true };
    const kvm = share(h, { settings: () => settings, appSend: phone.appSend, lanHost: async () => '127.0.0.1' });
    h.say('z 1920 1080 0 0');
    h.say('r');
    await wait(20);
    expect(h.written).toContain('barriers right');
    expect(kvm.view().running).toBe(true);

    h.say('a 2 1919.0 540.0');
    await wait(50);
    expect(kvm.view().driving).toBe(PHONE);
    h.say('m 10 5'); // x 2 per PC pixel (density 2, speed 1)
    h.say('b 272 1');
    h.say('b 272 0');
    h.say('k 42 1'); // Shift
    h.say('k 30 1'); // A
    h.say('d 0 120');
    await wait(120);
    expect(phone.moves.at(-1)).toEqual([20, 1010]);
    expect(phone.events).toEqual([
      { t: 'show', on: true },
      { t: 'btn', b: 1, d: true, x: 20, y: 1010 },
      { t: 'btn', b: 1, d: false, x: 20, y: 1010 },
      { t: 'key', k: 42, d: true, m: 1 },
      { t: 'key', k: 30, d: true, m: 1 },
      { t: 'wheel', dx: 0, dy: 1, x: 20, y: 1010 },
    ]);

    h.say('m -20 0'); // past the left edge of the phone: home at the PC's right edge
    await wait(50);
    expect(kvm.view().driving).toBeUndefined();
    expect(h.written.some((l) => /^release 1918\.0 /.test(l))).toBe(true);
    expect(phone.events.at(-1)).toEqual({ t: 'show', on: false });

    kvm.dispose();
    await wait(80);
    expect(phone.sent.some((m) => m.kind === 'kvm-stop')).toBe(true);
    phone.sock.close();
  });

  it('gives the pointer back when the phone has not allowed this PC', async () => {
    const h = fakeHelper();
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'left', mode: 'a11y' }], speed: 1, rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: async () => ({ status: 403, body: { error: 'remote-off' } }), lanHost: async () => '127.0.0.1' });
    h.say('z 1920 1080 0 0');
    h.say('r');
    h.say('a 1 0.0 300.0');
    await wait(50);
    expect(kvm.view().driving).toBeUndefined();
    expect(kvm.view().error).toMatch(/Allow this PC on the phone/);
    expect(h.written).toContain('release 0 300');
    kvm.dispose();
  });

  it('drives a real mouse and keyboard over adb, and comes home when adb goes away', async () => {
    const h = fakeHelper();
    const phone = await fakePhone();
    const d = folder();
    const adb = join(d, 'adb');
    writeFileSync(adb, `#!/bin/bash
case "$*" in
  "devices -l") printf 'List of devices attached\\nUSB1 device usb:1 model:A\\n' ;;
  *"ip -o -4 addr") echo "3: wlan0    inet 127.0.0.1/8 brd x" ;;
  *KvmInjector) echo $$ > '${d}/pid'; echo ready; exec cat > '${d}/injected' ;;
  *) exit 1 ;;
esac
`);
    chmodSync(adb, 0o755);
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'right', mode: 'adb' }], speed: 1, accel: 'off', rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: phone.appSend, lanHost: async () => '127.0.0.1' }, adb);
    h.say('z 1920 1080 0 0');
    h.say('r');
    await wait(400);
    expect(phone.sent.find((m) => m.kind === 'kvm-start')?.mode).toBe('adb');
    h.say('a 2 1919.0 540.0');
    await wait(60);
    h.say('m 10 5');
    h.say('b 272 1');
    h.say('b 273 1'); // the right button is Back
    h.say('k 58 1'); // Caps Lock
    h.say('d 0 -60');
    await wait(100);
    const injected = () => readFileSync(join(d, 'injected'), 'utf8').split('\n').filter(Boolean);
    expect(injected().filter((l) => !l.startsWith('m '))).toEqual(['b 1 1 20.0 1010.0', 'k 158 1 0', 'k 58 1 16', 'w 0.000 -0.500 20.0 1010.0']);
    expect(phone.events).toEqual([{ t: 'show', on: true }]);
    expect(await kvm.refreshAdb()).toEqual([{ serial: 'USB1', state: 'device', model: 'A' }]);
    process.kill(Number(readFileSync(join(d, 'pid'), 'utf8')));
    await wait(100);
    h.say('m 1 1');
    await wait(50);
    expect(kvm.view().driving).toBeUndefined();
    expect(kvm.view().error).toBe('Wireless debugging ended.');
    expect(h.written.at(-1)).toBe('release');
    kvm.dispose();
    phone.sock.close();
  });

  it('goes on with app messages when UDP does not get through', async () => {
    const h = fakeHelper();
    const phone = await fakePhone();
    const settings: KvmSettings = { on: true, targets: [{ deviceId: PHONE, side: 'right', mode: 'a11y' }], speed: 1, accel: 'off', rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: phone.appSend, lanHost: async () => null });
    h.say('z 1920 1080 0 0');
    h.say('r');
    await wait(50);
    h.say('a 2 1919.0 540.0');
    await wait(50);
    h.say('m 10 5');
    h.say('k 30 1');
    h.say('k 70 1'); // Scroll Lock: home, and the key is let go
    await wait(100);
    const sent = phone.sent.filter((m) => m.kind === 'kvm');
    expect(sent.flatMap((m) => m.events)).toEqual([{ t: 'show', on: true }, { t: 'key', k: 30, d: true, m: 0 }, { t: 'key', k: 30, d: false, m: 0 }, { t: 'show', on: false }]);
    expect(sent.at(-1)).toMatchObject({ x: 20, y: 1010 });
    expect(kvm.view().driving).toBeUndefined();
    // switched off: the phone hears that it is over
    settings.on = false;
    kvm.apply();
    await wait(50);
    expect(kvm.view().running).toBe(false);
    expect(phone.sent.at(-1)).toEqual({ kind: 'kvm-stop' });
    kvm.dispose();
    phone.sock.close();
  });

  it('pairs a phone that scanned the QR code', async () => {
    const h = fakeHelper();
    const d = folder();
    const adb = join(d, 'adb');
    writeFileSync(adb, `#!/bin/bash
case "$*" in
  "mdns services") [ -e '${d}/service' ] && printf '%s\\t_adb-tls-pairing._tcp\\t127.0.0.1:37000\\n' "$(<'${d}/service')" ;;
  pair*) echo "$*" > '${d}/paired'; echo "Successfully paired to 127.0.0.1:37000" ;;
  "devices -l") printf 'List\\n127.0.0.1:4000 device model:B_C\\n' ;;
esac
`);
    chmodSync(adb, 0o755);
    const settings: KvmSettings = { on: false, targets: [], speed: 1, rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: async () => ({ status: 200, body: {} }), lanHost: async () => null }, adb);
    await kvm.startQrPair();
    expect(kvm.view().qrPair).toMatchObject({ state: 'waiting', svg: expect.stringContaining('<svg') });
    kvm.stopQrPair();
    await wait(20);
    expect(kvm.view().qrPair).toBeUndefined();
    await expect(kvm.pairAdb('nonsense!', '1')).rejects.toThrow('Enter the IP address and port');
    await kvm.startQrPair();
    writeFileSync(join(d, 'service'), 'studio-'); // any phone will do here
    await wait(300);
    expect(existsSync(join(d, 'paired'))).toBe(false); // another code's name
    await kvm.pairAdb('127.0.0.1:37000', '123456');
    expect(readFileSync(join(d, 'paired'), 'utf8')).toBe('pair 127.0.0.1:37000 123456\n');
    expect(kvm.view().adb).toEqual([{ serial: '127.0.0.1:4000', state: 'device', model: 'B C' }]);
    kvm.dispose();
  });

  it('pairs by QR code when adb itself cannot find phones', async () => {
    const h = fakeHelper();
    const d = folder();
    const [adb, find] = [join(d, 'adb'), join(d, 'find')];
    writeFileSync(adb, `#!/bin/bash
case "$*" in
  "mdns services") echo "List of discovered mdns services" ;;
  pair*) echo "$*" >> '${d}/calls'; echo "Successfully paired to 127.0.0.1:37000" ;;
  connect*) echo "$*" >> '${d}/calls'; echo "connected to 127.0.0.1:41000" ;;
  "devices -l") printf 'List\\n' ;;
esac
`);
    writeFileSync(find, `#!/bin/bash
[ "$1 $2" = "adb-mdns pairing" ] && printf '%s\\t_adb-tls-pairing._tcp\\t127.0.0.1:37000\\n' "$3"
[ "$1 $2" = "adb-mdns connect" ] && printf 'adb-X-1\\t_adb-tls-connect._tcp\\t127.0.0.1:41000\\n'
exit 0
`);
    for (const f of [adb, find]) chmodSync(f, 0o755);
    const settings: KvmSettings = { on: false, targets: [], speed: 1, rightClick: 'back' };
    const kvm = share(h, { settings: () => settings, appSend: async () => ({ status: 200, body: {} }), lanHost: async () => null }, adb, [find, 'adb-mdns']);
    await kvm.startQrPair();
    for (let i = 0; i < 60 && kvm.view().qrPair?.state === 'waiting'; i++) await wait(50);
    expect(kvm.view().qrPair).toMatchObject({ state: 'paired', message: '127.0.0.1' });
    expect(readFileSync(join(d, 'calls'), 'utf8')).toMatch(/^pair 127\.0\.0\.1:37000 [\w-]{8}\nconnect 127\.0\.0\.1:41000\n$/);
    kvm.dispose();
  });
});

describe('pointer acceleration', () => {
  it('keeps slow moves precise, speeds up quick ones, respects the level and its cap', () => {
    expect(accelGain('medium', 0.2, 0, 16)).toBe(1); // slow: no boost
    const quick = accelGain('medium', 12, 0, 16);
    expect(quick).toBeGreaterThan(2);
    expect(quick).toBeLessThanOrEqual(4);
    expect(accelGain('off', 40, 0, 8)).toBe(1);
    expect(accelGain('high', 40, 0, 8)).toBe(7);
    expect(accelGain('low', 12, 0, 16)).toBeLessThan(quick);
    expect(accelGain(undefined, 12, 0, 16)).toBe(quick); // old settings: medium
  });
});
