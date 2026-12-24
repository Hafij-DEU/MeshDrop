// With the Rust engine this runs in its core instead (kvm-core.ts, packages/core-rs/src/kvm.rs).
//
// Shared keyboard and mouse (KVM) on the PC: push the pointer off a screen edge and this PC's mouse,
// touchpad and keyboard drive the phone placed on that side, until the pointer comes back over the
// phone's far edge (or Scroll Lock, or Ctrl+Alt+Esc). Ideas after TwinDesk (GPL-3.0).
//
//   capture   build/meshdrop-evdev.py: the mice and keyboards straight from /dev/input, the pointer
//             placed through /dev/uinput (needs that access: the `input` group, or "Set up once")
//   lane      packages/core/src/kvm/lane.ts: pointer and events over encrypted UDP; app messages
//             (`kvm`) when UDP does not get through or the phone is only reachable over Bluetooth
//   phone     "Normal": the phone's Accessibility service taps, swipes and types (KvmService);
//             "Wireless debugging": adb runs our KvmInjector as the shell user, a real mouse and keyboard
//
// The PC keeps the pointer's position on the phone (it knows the phone's screen from the lane), so it
// knows when the pointer reaches the far edge and goes home, and every click carries its position.
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { accessSync, constants, readdirSync } from 'node:fs';
import { promisify } from 'node:util';
import QRCode from 'qrcode';
import { LaneDrive, type KvmEvent, type LaneInfo, type LaneOptions } from '@meshdrop/core/src/kvm/lane.ts';

import { t } from './i18n.ts';
import type { KvmAccel, KvmSettings, KvmSide, KvmTarget, KvmView } from '../shared/api.ts';

const run = promisify(execFile);

export const PACKAGE = 'io.github.hafijbge.meshdrop';
/** "Set up once": lets the signed-in user read the mice and keyboards and make a virtual pointer. */
export const DIRECT_RULE = '/etc/udev/rules.d/70-meshdrop-input.rules';

/** This user may read /dev/input and write /dev/uinput (else "Set up once" is needed). */
export function directInputAccess(): boolean {
  const ok = (path: string, mode: number): boolean => {
    try {
      accessSync(path, mode);
      return true;
    } catch {
      return false;
    }
  };
  if (!ok('/dev/uinput', constants.W_OK)) return false;
  try {
    return readdirSync('/dev/input').some((n) => n.startsWith('event') && ok(`/dev/input/${n}`, constants.R_OK));
  } catch {
    return false;
  }
}

/** The root shell (through pkexec) that puts the rule in place (on) or takes it away, applied at once. */
export function directSetupScript(on: boolean): string {
  // no single quote in these lines, so each goes in '…' as it is
  const rule = [
    '# MeshDrop shared keyboard and mouse: the signed-in user may read the input devices and make a virtual pointer',
    'SUBSYSTEM=="input", KERNEL=="event*", TAG+="uaccess"',
    'KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"',
  ];
  const write = on ? `modprobe uinput 2>/dev/null || true; printf '%s\\n' ${rule.map((l) => `'${l}'`).join(' ')} > ${DIRECT_RULE}` : `rm -f ${DIRECT_RULE}`;
  return `set -e; ${write}; udevadm control --reload; udevadm trigger --action=change --subsystem-match=input --subsystem-match=misc; udevadm settle --timeout=5 || true`;
}
/** A session stays up this long after the pointer came home, so the next crossing is instant. */
const WARM_MS = 600_000;
/** The pointer goes to the phone at most this often (a 1000 Hz mouse would flood the phone). */
const MOVE_MS = 8;
const RESTART_MS = 5000;
const BTN: Record<number, number> = { 272: 1, 273: 3, 274: 2 };
const KEY_SCROLL_LOCK = 70;
const KEY_BACK = 158;
const MODS: Record<number, number> = { 42: 1, 54: 1, 29: 2, 97: 2, 56: 4, 100: 4, 125: 8, 126: 8 };
const KEY_CAPS = 58;
/** Touchpad scroll pixels per wheel step. */
const SMOOTH_PX_PER_STEP = 40;
const SIDE_IDS: Record<string, KvmSide> = { '1': 'left', '2': 'right', '3': 'top', '4': 'bottom' };

export interface Rect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** Where the pointer lands on the phone when it crosses this PC's `side` edge at (x, y). */
export function entryPoint(side: KvmSide, desk: Rect, x: number, y: number, w: number, h: number): [number, number] {
  const fy = (y - desk.top) / Math.max(1, desk.bottom - desk.top);
  const fx = (x - desk.left) / Math.max(1, desk.right - desk.left);
  switch (side) {
    case 'right':
      return [0, clamp(fy * h, 0, h - 1)];
    case 'left':
      return [w - 1, clamp(fy * h, 0, h - 1)];
    case 'top':
      return [clamp(fx * w, 0, w - 1), h - 1];
    default:
      return [clamp(fx * w, 0, w - 1), 0];
  }
}

/**
 * Moves the phone pointer; returns the new position, or the PC point to go home at when the pointer
 * went past the phone's edge that faces the PC.
 */
/** Acceleration levels: gain per unit of pointer speed, and the most it may multiply a move. */
const ACCEL: Record<KvmAccel, [number, number]> = { off: [0, 1], low: [2, 2.5], medium: [4, 4], high: [7, 7] };

/**
 * The helper hands over raw (unaccelerated) motion, so slow touchpad strokes would crawl on a
 * phone. This puts back a desktop-like curve: slow moves stay precise, quick ones go further.
 * dx, dy are the raw deltas since the last motion, dtMs the time between them.
 */
export function accelGain(level: KvmAccel | undefined, dx: number, dy: number, dtMs: number): number {
  const [gain, cap] = ACCEL[level ?? 'medium'] ?? ACCEL.medium;
  const v = Math.hypot(dx, dy) / Math.min(50, Math.max(4, dtMs)); // raw units per ms
  return Math.min(cap, 1 + gain * Math.max(0, v - 0.05));
}

export function step(side: KvmSide, desk: Rect, x: number, y: number, dx: number, dy: number, w: number, h: number): { x: number; y: number } | { home: [number, number] } {
  const nx = x + dx;
  const ny = y + dy;
  const back =
    (side === 'right' && nx < 0) || (side === 'left' && nx > w - 1) || (side === 'top' && ny > h - 1) || (side === 'bottom' && ny < 0);
  if (back) {
    const fy = clamp(ny / h, 0, 1);
    const fx = clamp(nx / w, 0, 1);
    const py = desk.top + fy * (desk.bottom - desk.top - 1);
    const px = desk.left + fx * (desk.right - desk.left - 1);
    if (side === 'right') return { home: [desk.right - 2, py] };
    if (side === 'left') return { home: [desk.left + 1, py] };
    if (side === 'top') return { home: [px, desk.top + 1] };
    return { home: [px, desk.bottom - 2] };
  }
  return { x: clamp(nx, 0, w - 1), y: clamp(ny, 0, h - 1) };
}

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
}

// ---------------------------------------------------------------------------------------------
// adb (wireless debugging mode)

export interface AdbDevice {
  serial: string;
  state: string;
  model?: string;
}

export class Adb {
  readonly bin: string;
  /** Finds phones on the network when adb itself cannot (Linux distributions build it without mDNS):
   * takes the kind and a name's beginning, and answers like `adb mdns services`. */
  readonly find: string[];
  constructor(bin = 'adb', find: string[] = []) {
    this.bin = bin;
    this.find = find;
  }

  async #announced(kind: 'connect' | 'pairing', name = ''): Promise<{ name: string; ip: string; port: number }[]> {
    const parse = kind === 'connect' ? parseMdns : parsePairingMdns;
    const of = (out: string) => parse(out).filter((s) => s.name.startsWith(name));
    const list = of(await this.#adb(['mdns', 'services'], 8000).catch(() => ''));
    const [find, ...args] = this.find;
    if (list.length > 0 || !find) return list;
    return of(await run(find, [...args, kind, ...(name ? [name] : [])], { timeout: 12_000 }).then((r) => `${r.stdout}`, () => ''));
  }

  async #adb(args: string[], timeout = 15_000): Promise<string> {
    const r = await run(this.bin, args, { timeout, maxBuffer: 1 << 20 });
    return `${r.stdout}`;
  }

  async available(): Promise<boolean> {
    return this.#adb(['version'], 5000).then(
      () => true,
      () => false,
    );
  }

  async devices(): Promise<AdbDevice[]> {
    const out = await this.#adb(['devices', '-l']);
    return parseDevices(out);
  }

  /** Pairs with the phone's "Pair device with pairing code" or QR code (Android 11+). */
  async pair(hostPort: string, code: string): Promise<string> {
    if (!/^[\w.:[\]-]{3,80}$/.test(hostPort) || !/^[\w-]{6,32}$/.test(code)) throw new Error(t('Enter the IP address and port, and the 6-digit code the phone shows.'));
    const out = await this.#adb(['pair', hostPort, code], 20_000);
    if (!/Successfully paired/i.test(out)) throw new Error(out.trim() || t('Pairing failed.'));
    return out.trim();
  }

  /** Finds a phone advertising _adb-tls-pairing._tcp on mDNS (after scanning our QR code). */
  async findPairing(service: string): Promise<{ ip: string; port: number } | null> {
    return (await this.#announced('pairing', service))[0] ?? null;
  }

  /** The phone at this LAN address, over a USB cable (its Wi-Fi address tells which phone it is). */
  async #usb(have: AdbDevice[], ip: string): Promise<string | null> {
    for (const d of have) {
      if (d.state !== 'device' || isWirelessSerial(d.serial)) continue;
      const out = await this.#adb(['-s', d.serial, 'shell', 'ip -o -4 addr'], 4000).catch(() => '');
      if (out.includes(` ${ip}/`)) return d.serial;
    }
    return null;
  }

  /** Finds the phone at this LAN address: over USB, or wireless debugging (connecting it); its serial. */
  async connect(ip: string): Promise<string | null> {
    const have = await this.devices().catch(() => []);
    const usb = await this.#usb(have, ip);
    if (usb) return usb;
    const already = have.find((d) => d.state === 'device' && d.serial.startsWith(`${ip}:`));
    if (already) return already.serial;
    const hit = (await this.#announced('connect')).find((s) => s.ip === ip);
    if (!hit) return null;
    const out = await this.#adb(['connect', `${hit.ip}:${hit.port}`], 10_000).catch(() => '');
    return /connected to/i.test(out) ? `${hit.ip}:${hit.port}` : null;
  }

  /** Starts KvmInjector on the phone as the shell user. */
  injector(serial: string): Promise<Injector> {
    return Injector.start(this.bin, serial);
  }
}

export function isWirelessSerial(serial: string): boolean {
  return serial.includes(':') || serial.includes('_adb-tls-connect');
}

export function parseDevices(out: string): AdbDevice[] {
  const list: AdbDevice[] = [];
  for (const line of out.split('\n').slice(1)) {
    const m = /^(\S+)\s+(device|unauthorized|offline|authorizing|connecting)\b(.*)$/.exec(line.trim());
    if (!m) continue;
    const model = /model:(\S+)/.exec(m[3] ?? '')?.[1];
    list.push({ serial: m[1]!, state: m[2]!, ...(model ? { model: model.replace(/_/g, ' ') } : {}) });
  }
  // USB debugging always takes first priority over Wi-Fi debugging
  list.sort((a, b) => {
    const aReady = a.state === 'device' ? 0 : 1;
    const bReady = b.state === 'device' ? 0 : 1;
    if (aReady !== bReady) return aReady - bReady;
    const aWifi = isWirelessSerial(a.serial) ? 1 : 0;
    const bWifi = isWirelessSerial(b.serial) ? 1 : 0;
    return aWifi - bWifi;
  });
  return list;
}

export function parseMdns(out: string): { name: string; ip: string; port: number }[] {
  const list: { name: string; ip: string; port: number }[] = [];
  for (const line of out.split('\n')) {
    const m = /^(\S+)\s+_adb-tls-connect\._tcp\.?\s+([\d.]+):(\d+)/.exec(line.trim());
    if (m) list.push({ name: m[1]!, ip: m[2]!, port: Number(m[3]) });
  }
  return list;
}

export function parsePairingMdns(out: string): { name: string; ip: string; port: number }[] {
  const list: { name: string; ip: string; port: number }[] = [];
  for (const line of out.split('\n')) {
    const m = /^(\S+)\s+_adb-tls-pairing\._tcp\.?\s+([\d.]+):(\d+)/.exec(line.trim());
    if (m) list.push({ name: m[1]!, ip: m[2]!, port: Number(m[3]) });
  }
  return list;
}

/** The phone-side injector: one command per line on adb's stdin (see KvmInjector.java). */
export class Injector {
  #p: ChildProcess;
  dead = false;

  private constructor(p: ChildProcess) {
    this.#p = p;
    p.on('exit', () => (this.dead = true));
    p.stdin!.on('error', () => (this.dead = true));
  }

  static start(bin: string, serial: string): Promise<Injector> {
    const cmd = `CLASSPATH=$(pm path ${PACKAGE} | head -n1 | cut -d: -f2) exec app_process / ${PACKAGE}.KvmInjector`;
    const p = spawn(bin, ['-s', serial, 'shell', cmd], { stdio: ['pipe', 'pipe', 'pipe'] });
    return new Promise((resolve, reject) => {
      let buf = '';
      let err = '';
      const timer = setTimeout(() => {
        p.kill();
        reject(new Error(t('The phone did not start Reefora Drop over wireless debugging.')));
      }, 10_000);
      p.stderr!.on('data', (c: Buffer) => (err += c.toString()));
      p.stdout!.on('data', (c: Buffer) => {
        buf += c.toString();
        if (buf.includes('ready')) {
          clearTimeout(timer);
          p.stdout!.removeAllListeners('data');
          p.stdout!.resume();
          resolve(new Injector(p));
        }
      });
      p.on('exit', () => {
        clearTimeout(timer);
        reject(new Error((err || buf).trim().split('\n').pop() || t('Wireless debugging ended.')));
      });
    });
  }

  write(line: string): void {
    if (this.dead) return;
    this.#p.stdin!.write(`${line}\n`);
  }

  stop(): void {
    this.write('q');
    setTimeout(() => this.#p.kill(), 500);
  }
}

// ---------------------------------------------------------------------------------------------

export interface KvmDeps {
  settings(): KvmSettings;
  appSend(deviceId: string, msg: Record<string, unknown>): Promise<{ status: number; body: unknown }>;
  lanHost(deviceId: string): Promise<string | null>;
  /** Starts the capture helper (python3 build/meshdrop-evdev.py). */
  spawnCapture(): ChildProcess;
  /** This user may read the mice and keyboards (absent: yes), and whether "Set up once" was done. */
  direct?(): { on: boolean; rule: boolean };
  adb: Adb;
  changed(): void;
}

interface Session {
  target: KvmTarget;
  /** the mode the user picked (target.mode is a11y when adb was not there and Accessibility stood in) */
  asked: KvmTarget['mode'];
  /** when it was opened (a stand-in is tried again for adb after a while) */
  opened: number;
  lane: LaneDrive | null;
  injector: Injector | null;
  w: number;
  h: number;
  density: number;
  inject: boolean;
  lastUsed: number;
  /** fallback path: the pointer and events not sent yet, and whether a message is on its way */
  fbEvents: KvmEvent[];
  fbBusy: boolean;
  fbMoved: boolean;
  /** when the pointer last went out, and the timer that sends the latest one */
  movedAt: number;
  moveTimer: NodeJS.Timeout | null;
}

export class Kvm {
  #d: KvmDeps;
  #helper: ChildProcess | null = null;
  #helperBuf = '';
  #desk: Rect = { left: 0, top: 0, right: 1920, bottom: 1080 };
  #sessions = new Map<string, Session>();
  #driving: Session | null = null;
  #starting = false;
  #x = 0;
  #lastMotion = 0;
  #y = 0;
  #mods = 0;
  #caps = false;
  #wheel = { dx: 0, dy: 0, timer: null as NodeJS.Timeout | null };
  #error: string | undefined;
  #running = false;
  #restart: NodeJS.Timeout | null = null;
  /** The running helper got as far as reading the devices. */
  #helperReady = false;
  #direct = { on: true, rule: false };
  #armed = false;
  #recording: { done(combo: string | null): void } | null = null;
  /** keys the phone holds down now (let go when the pointer leaves it) */
  #keysDown = new Set<number>();
  #warm: NodeJS.Timeout;
  #adbDevices: AdbDevice[] = [];
  #sidesSent = '';
  #qrPair: KvmView['qrPair'];
  #qrTimer: NodeJS.Timeout | null = null;
  #qrBusy = false;

  constructor(deps: KvmDeps) {
    this.#d = deps;
    this.#warm = setInterval(() => this.#coolDown(), 15_000);
    this.apply();
  }

  view(): KvmView {
    return {
      running: this.#running,
      ...(this.#error ? { error: this.#error } : {}),
      ...(this.#driving ? { driving: this.#driving.target.deviceId } : {}),
      adb: this.#adbDevices,
      direct: this.#direct.on,
      ...(this.#armed ? { armed: true } : {}),
      directRule: this.#direct.rule,
      ...(this.#qrPair ? { qrPair: this.#qrPair } : {}),
    };
  }

  /** Input access changed ("Set up once"): start the helper again. */
  restart(): void {
    this.#stopHelper();
    this.#error = undefined;
    this.#direct = this.#d.direct?.() ?? this.#direct;
    this.apply();
    this.#d.changed();
  }

  /** Settings changed: start, stop or re-aim the capture. */
  apply(): void {
    const s = this.#d.settings();
    const want = s.on && s.targets.some((t) => t.side !== 'off');
    if (!want) {
      this.#stopHelper();
      this.#error = undefined;
      for (const id of [...this.#sessions.keys()]) this.#endSession(id);
      this.#d.changed();
      return;
    }
    if (!this.#helper) this.#startHelper();
    else this.#sendSides();
    for (const id of [...this.#sessions.keys()]) {
      const t = s.targets.find((x) => x.deviceId === id);
      if (!t || t.side === 'off' || t.mode !== this.#sessions.get(id)!.asked) this.#endSession(id);
    }
    if (this.#running) this.#prewarm();
  }

  /** Waits for the next keys pressed together on this PC (the new switch shortcut): e.g. "super+44". */
  record(): Promise<string> {
    const helper = this.#helper;
    if (!helper || !this.#running) return Promise.reject(new Error(t('Turn sharing on first.')));
    this.#recording?.done(null);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => this.#recording?.done(null), 15_000);
      this.#recording = {
        done: (combo) => {
          clearTimeout(timer);
          this.#recording = null;
          if (combo) resolve(combo);
          else reject(new Error(t('Press two or three keys together, then let them go.')));
        },
      };
      helper.stdin?.write('record\n');
    });
  }

  /** Back home now (the Remote page's button, the tray). */
  release(): void {
    if (this.#driving) this.#goHome(null);
  }

  async refreshAdb(): Promise<AdbDevice[]> {
    this.#adbDevices = await this.#d.adb.devices().catch(() => []);
    this.#d.changed();
    return this.#adbDevices;
  }

  async pairAdb(hostPort: string, code: string): Promise<void> {
    await this.#d.adb.pair(hostPort, code);
    const ip = hostPort.replace(/:\d+$/, '');
    await this.#d.adb.connect(ip).catch(() => null);
    await this.refreshAdb();
  }

  /** Generates a wireless debugging QR code and polls adb mDNS until the phone scans and pairs. */
  async startQrPair(): Promise<void> {
    this.stopQrPair();
    const service = `studio-${randomBytes(5).toString('hex')}`;
    const password = randomBytes(6).toString('base64url');
    const payload = `WIFI:T:ADB;S:${service};P:${password};;`;
    const svg = await QRCode.toString(payload, { type: 'svg', margin: 1 });
    const expires = Date.now() + 120_000;
    this.#qrPair = { state: 'waiting', svg };
    this.#d.changed();
    this.#qrTimer = setInterval(() => {
      if (this.#qrBusy) return;
      if (Date.now() > expires) {
        this.stopQrPair();
        return;
      }
      this.#qrBusy = true;
      void (async () => {
        try {
          const hit = await this.#d.adb.findPairing(service);
          if (!hit || !this.#qrTimer) return;
          clearInterval(this.#qrTimer);
          this.#qrTimer = null;
          await this.pairAdb(`${hit.ip}:${hit.port}`, password);
          this.#qrPair = { state: 'paired', message: hit.ip };
          this.#d.changed();
        } catch (e) {
          if (this.#qrTimer) {
            clearInterval(this.#qrTimer);
            this.#qrTimer = null;
          }
          this.#qrPair = { state: 'error', message: e instanceof Error ? e.message : String(e) };
          this.#d.changed();
        } finally {
          this.#qrBusy = false;
        }
      })();
    }, 1500);
  }

  stopQrPair(): void {
    if (this.#qrTimer) {
      clearInterval(this.#qrTimer);
      this.#qrTimer = null;
    }
    this.#qrBusy = false;
    if (this.#qrPair) {
      this.#qrPair = undefined;
      this.#d.changed();
    }
  }

  dispose(): void {
    this.stopQrPair();
    clearInterval(this.#warm);
    this.#stopHelper();
    for (const id of [...this.#sessions.keys()]) this.#endSession(id);
  }

  // ---- the capture helper ----

  #startHelper(): void {
    if (this.#restart) clearTimeout(this.#restart);
    this.#restart = null;
    let p: ChildProcess;
    this.#direct = this.#d.direct?.() ?? this.#direct;
    if (!this.#direct.on) {
      this.#fail(t('Reefora Drop may not read this PC\'s mouse and keyboard yet. Press Set up once (it asks for your password one time; apps you run can then read the keyboard too).'));
      return;
    }
    try {
      p = this.#d.spawnCapture();
    } catch (e) {
      this.#fail(e instanceof Error ? e.message : String(e));
      return;
    }
    this.#helper = p;
    this.#helperReady = false;
    this.#error = undefined;
    this.#helperBuf = '';
    this.#sidesSent = '';
    p.stdout!.setEncoding('utf8');
    p.stdout!.on('data', (c: string) => {
      this.#helperBuf += c;
      let i: number;
      while ((i = this.#helperBuf.indexOf('\n')) >= 0) {
        const line = this.#helperBuf.slice(0, i);
        this.#helperBuf = this.#helperBuf.slice(i + 1);
        this.#onLine(line);
      }
    });
    p.on('exit', () => {
      if (this.#helper !== p) return;
      this.#helper = null;
      this.#running = false;
      if (this.#driving) this.#leave();
      const s = this.#d.settings();
      // come back on its own after a crash; a helper that never got going would only fail again
      if (!this.#helperReady) {
        if (s.on) this.#error ??= t('The mouse and keyboard reader stopped.');
      } else if (s.on) this.#restart = setTimeout(() => this.#startHelper(), RESTART_MS);
      this.#d.changed();
    });
    p.on('error', (e) => this.#fail(e.message));
  }

  #stopHelper(): void {
    if (this.#restart) clearTimeout(this.#restart);
    this.#restart = null;
    const p = this.#helper;
    this.#helper = null;
    this.#running = false;
    if (this.#driving) this.#leave();
    if (p) {
      p.stdin?.write('q\n');
      setTimeout(() => p.kill(), 1000);
    }
  }

  #sendSides(): void {
    const set = this.#d.settings();
    const sides = [...new Set(set.targets.filter((t) => t.side !== 'off').map((t) => t.side))].join(',');
    // the edges only after the shortcut, unless asked for always: the PC's pointer is followed from
    // its motion, which can drift
    const lines = `barriers ${sides}\nedges ${set.edges ? 'always' : 'armed'}\nhotkey ${set.hotkey ?? 'superz'}\n`;
    if (!this.#helper || lines === this.#sidesSent) return;
    this.#sidesSent = lines;
    this.#helper.stdin?.write(lines);
  }

  #fail(msg: string): void {
    this.#error = msg;
    this.#d.changed();
  }

  #onLine(line: string): void {
    const c = line.charCodeAt(0);
    const a = line.slice(2).split(' ');
    switch (c) {
      case 109: // m
        this.#onMotion(Number(a[0]), Number(a[1]));
        break;
      case 98: // b
        this.#onButton(Number(a[0]), a[1] === '1');
        break;
      case 107: // k
        this.#onKey(Number(a[0]), a[1] === '1');
        break;
      case 115: // s: touchpad scroll, pixels
        this.#onWheel(Number(a[0]) / SMOOTH_PX_PER_STEP, Number(a[1]) / SMOOTH_PX_PER_STEP);
        break;
      case 100: // d: wheel, 120 per notch
        this.#onWheel(Number(a[0]) / 120, Number(a[1]) / 120);
        break;
      case 97: // a ID X Y
        void this.#onActivated(SIDE_IDS[a[0]!], Number(a[1]), Number(a[2]));
        break;
      case 104: // h: the shortcut while a phone has the pointer
        if (this.#driving) this.#goHome(null);
        break;
      case 99: // c COMBO: the recorded shortcut ("-": too few keys)
        this.#recording?.done(a[0] && a[0] !== '-' ? a[0] : null);
        break;
      case 119: // w 1|0: the edges are armed
        this.#armed = a[0] === '1';
        this.#d.changed();
        break;
      case 120: // x
        this.#armed = false;
        if (this.#driving) this.#leave();
        break;
      case 122: // z zones
        this.#onZones(line.slice(2));
        break;
      case 114: // r
        this.#running = true;
        this.#helperReady = true;
        this.#error = undefined;
        this.#sendSides();
        this.#prewarm();
        this.#d.changed();
        break;
      case 101: // e
        this.#fail(line.slice(2));
        break;
      default:
        break;
    }
  }

  #onZones(spec: string): void {
    const zones = spec
      .split(';')
      .map((z) => z.split(' ').map(Number))
      .filter((z) => z.length === 4 && z.every(Number.isFinite)) as [number, number, number, number][];
    if (zones.length === 0) return;
    this.#desk = {
      left: Math.min(...zones.map((z) => z[2])),
      top: Math.min(...zones.map((z) => z[3])),
      right: Math.max(...zones.map((z) => z[2] + z[0])),
      bottom: Math.max(...zones.map((z) => z[3] + z[1])),
    };
  }

  // ---- crossing ----

  async #onActivated(side: KvmSide | undefined, x: number, y: number): Promise<void> {
    const t = this.#d.settings().targets.find((tt) => tt.side === side);
    if (!t || this.#starting) {
      this.#helper?.stdin?.write(`release ${x} ${y}\n`);
      return;
    }
    this.#starting = true;
    try {
      const s = await this.#session(t);
      [this.#x, this.#y] = entryPoint(t.side, this.#desk, x, y, s.w, s.h);
      this.#driving = s;
      this.#mods = 0;
      s.lastUsed = Date.now();
      this.#send(s, { t: 'show', on: true });
      this.#move(s);
      this.#error = undefined;
    } catch (e) {
      this.#error = e instanceof Error ? e.message : String(e);
      this.#helper?.stdin?.write(`release ${x} ${y}\n`);
    } finally {
      this.#starting = false;
      this.#d.changed();
    }
  }

  /** Starts each phone's session ahead, so the first crossing does not wait for it. */
  #prewarm(): void {
    this.#warmedAt = Date.now();
    for (const t of this.#d.settings().targets) if (t.side !== 'off') void this.#session(t).catch(() => undefined);
  }

  #opening = new Map<string, Promise<Session>>();

  /** One session per phone; two calls at once share the start. */
  #session(target: KvmTarget): Promise<Session> {
    const going = this.#opening.get(target.deviceId);
    if (going) return going;
    const p = this.#openSession(target).finally(() => this.#opening.delete(target.deviceId));
    this.#opening.set(target.deviceId, p);
    return p;
  }

  async #openSession(target: KvmTarget): Promise<Session> {
    const have = this.#sessions.get(target.deviceId);
    const standIn = have && have.asked === 'adb' && have.target.mode === 'a11y';
    if (have && (target.mode !== 'adb' || (have.injector && !have.injector.dead) || (standIn && (have === this.#driving || Date.now() - have.opened < 60_000)))) return have;
    if (have) this.#endSession(target.deviceId);
    // adb: its cable or wireless debugging first; without either, Accessibility stands in when it is on
    let serial: string | null = null;
    if (target.mode === 'adb') {
      const host = await this.#d.lanHost(target.deviceId).catch(() => null);
      serial = target.serial || (host ? await this.#d.adb.connect(host).catch(() => null) : null);
    }
    const asked = target.mode;
    if (asked === 'adb' && !serial) target = { ...target, mode: 'a11y' };
    const key = LaneDrive.newKey();
    const r = await this.#d.appSend(target.deviceId, { kind: 'kvm-start', key: key.toString('base64'), mode: target.mode });
    const b = (r.body ?? {}) as Record<string, unknown>;
    if (r.status === 403) throw new Error(t('Allow this PC on the phone first: Reefora Drop on the phone › Remote › "A PC\'s mouse and keyboard".'));
    if (r.status !== 200 || typeof b.port !== 'number') throw new Error(t('The phone did not answer. Update Reefora Drop on the phone.'));
    const s: Session = {
      target,
      asked,
      opened: Date.now(),
      lane: null,
      injector: null,
      w: Number(b.w) || 1080,
      h: Number(b.h) || 2400,
      density: Number(b.density) || 2.75,
      inject: b.inject === true,
      lastUsed: Date.now(),
      fbEvents: [],
      fbBusy: false,
      fbMoved: false,
      movedAt: 0,
      moveTimer: null,
    };
    if (asked === 'adb' && target.mode === 'a11y' && !s.inject) {
      void this.#d.appSend(target.deviceId, { kind: 'kvm-stop' }).catch(() => undefined);
      throw new Error(t('No USB cable or wireless debugging to this phone. Plug it in, turn on Wireless debugging, or turn on "Reefora Drop: PC mouse and keyboard" in its Accessibility settings.'));
    }
    if (target.mode === 'a11y' && !s.inject && b.a11yStopped === true)
      throw new Error(t('Android on the phone stopped "Reefora Drop: PC mouse and keyboard" although it is switched on. On the phone, turn it off and on again in Accessibility; on Xiaomi, also allow Autostart for Reefora Drop.'));
    if (target.mode === 'a11y' && !s.inject) throw new Error(t('Turn on "Reefora Drop: PC mouse and keyboard" in the phone\'s Accessibility settings, or use Wireless debugging.'));
    if (target.mode === 'adb') s.injector = await this.#d.adb.injector(serial!);
    const host = await this.#d.lanHost(target.deviceId).catch(() => null);
    if (host) {
      const opts: LaneOptions = {
        host,
        port: b.port as number,
        key,
        onInfo: (i: LaneInfo) => {
          s.w = i.w;
          s.h = i.h;
          if (typeof i.density === 'number') s.density = i.density;
          if (typeof i.inject === 'boolean') s.inject = i.inject;
        },
        onDead: () => {
          // not in use: start afresh at the next crossing (the phone may be back by then)
          if (this.#driving !== s) {
            if (this.#sessions.get(target.deviceId) === s) this.#endSession(target.deviceId);
            return;
          }
          // UDP blocked or the phone left the Wi-Fi: the rest goes as app messages
          const left = s.lane?.pending() ?? [];
          s.lane = null;
          s.fbEvents.push(...left);
          this.#flushFallback(s);
        },
      };
      s.lane = new LaneDrive(opts);
    }
    this.#sessions.set(target.deviceId, s);
    return s;
  }

  #endSession(id: string): void {
    const s = this.#sessions.get(id);
    if (!s) return;
    this.#sessions.delete(id);
    if (this.#driving === s) this.#driving = null;
    if (s.moveTimer) clearTimeout(s.moveTimer);
    s.lane?.close();
    s.injector?.stop();
    void this.#d.appSend(id, { kind: 'kvm-stop' }).catch(() => undefined);
  }

  #warmedAt = 0;

  /** Phones still in use keep their session ready; others close after WARM_MS idle. */
  #coolDown(): void {
    const now = Date.now();
    const live = new Set(this.#d.settings().targets.filter((t) => t.side !== 'off').map((t) => t.deviceId));
    for (const [id, s] of this.#sessions) if (s !== this.#driving && !live.has(id) && now - s.lastUsed > WARM_MS) this.#endSession(id);
    if (this.#running && now - this.#warmedAt > 60_000) this.#prewarm();
  }

  /** Give the pointer back to the PC at (x, y) (null: where the helper last had it). */
  #goHome(at: [number, number] | null): void {
    this.#helper?.stdin?.write(at ? `release ${at[0].toFixed(1)} ${at[1].toFixed(1)}\n` : 'release\n');
    this.#leave();
  }

  #leave(): void {
    const s = this.#driving;
    if (!s) return;
    this.#driving = null;
    // let go of anything still held on the phone
    for (const k of this.#keysDown) this.#key(s, k, false);
    this.#keysDown.clear();
    this.#mods = 0;
    if (s.target.mode === 'adb') for (const b of [1, 2, 3]) s.injector?.write(`b ${b} 0 ${this.#x.toFixed(1)} ${this.#y.toFixed(1)}`);
    this.#send(s, { t: 'show', on: false });
    s.lastUsed = Date.now();
    this.#d.changed();
  }

  // ---- input while driving ----

  #onMotion(dx: number, dy: number): void {
    const s = this.#driving;
    if (!s) return;
    const now = performance.now();
    const dt = this.#lastMotion ? now - this.#lastMotion : 16;
    this.#lastMotion = now;
    const set = this.#d.settings();
    const k = set.speed * s.density * accelGain(set.accel, dx, dy, dt);
    if (s.injector?.dead) {
      // adb went away (cable out, adb restarted): come home instead of typing into nothing
      this.#error = t('Wireless debugging ended.');
      this.#goHome(null);
      return;
    }
    const r = step(s.target.side, this.#desk, this.#x, this.#y, dx * k, dy * k, s.w, s.h);
    if ('home' in r) {
      this.#goHome(r.home);
      return;
    }
    this.#x = r.x;
    this.#y = r.y;
    this.#move(s);
  }

  /** Sends the pointer now, or at most MOVE_MS after the last time (always the latest position). */
  #move(s: Session): void {
    if (s.moveTimer) return;
    const wait = s.movedAt + MOVE_MS - performance.now();
    if (wait > 0) {
      s.moveTimer = setTimeout(() => {
        s.moveTimer = null;
        if (this.#driving === s) this.#moveNow(s);
      }, wait);
      return;
    }
    this.#moveNow(s);
  }

  #moveNow(s: Session): void {
    s.movedAt = performance.now();
    if (s.lane) s.lane.move(this.#x, this.#y);
    else {
      s.fbMoved = true;
      this.#flushFallback(s);
    }
    if (s.target.mode === 'adb') s.injector?.write(`m ${this.#x.toFixed(1)} ${this.#y.toFixed(1)}`);
  }

  #onButton(code: number, down: boolean): void {
    const s = this.#driving;
    if (!s) return;
    if (code === 275) return this.#key(s, KEY_BACK, down); // side button: Back
    const b = BTN[code];
    if (!b) return;
    if (s.target.mode === 'adb') {
      if (b === 3 && this.#d.settings().rightClick === 'back') return this.#key(s, KEY_BACK, down);
      s.injector?.write(`b ${b} ${down ? 1 : 0} ${this.#x.toFixed(1)} ${this.#y.toFixed(1)}`);
    } else this.#send(s, { t: 'btn', b, d: down, x: this.#x, y: this.#y });
  }

  #onWheel(dx: number, dy: number): void {
    const s = this.#driving;
    if (!s) return;
    this.#wheel.dx += dx;
    this.#wheel.dy += dy;
    if (this.#wheel.timer) return;
    this.#wheel.timer = setTimeout(() => {
      this.#wheel.timer = null;
      const { dx: wx, dy: wy } = this.#wheel;
      this.#wheel.dx = 0;
      this.#wheel.dy = 0;
      if (this.#driving !== s || (wx === 0 && wy === 0)) return;
      if (s.target.mode === 'adb') s.injector?.write(`w ${wx.toFixed(3)} ${wy.toFixed(3)} ${this.#x.toFixed(1)} ${this.#y.toFixed(1)}`);
      else this.#send(s, { t: 'wheel', dx: wx, dy: wy, x: this.#x, y: this.#y });
    }, 16);
  }

  #onKey(code: number, down: boolean): void {
    const s = this.#driving;
    if (!s) return;
    if (code === KEY_SCROLL_LOCK) {
      if (down) this.#goHome(null);
      return;
    }
    const bit = MODS[code];
    if (bit) this.#mods = down ? this.#mods | bit : this.#mods & ~bit;
    if (code === KEY_CAPS && down) this.#caps = !this.#caps;
    this.#key(s, code, down);
  }

  #key(s: Session, code: number, down: boolean): void {
    if (down) this.#keysDown.add(code);
    else this.#keysDown.delete(code);
    const m = this.#mods | (this.#caps ? 16 : 0);
    if (s.target.mode === 'adb') s.injector?.write(`k ${code} ${down ? 1 : 0} ${m}`);
    else this.#send(s, { t: 'key', k: code, d: down, m });
  }

  #send(s: Session, e: KvmEvent): void {
    if (s.lane) s.lane.event(e);
    else {
      s.fbEvents.push(e);
      this.#flushFallback(s);
    }
  }

  /** The fallback path: one `kvm` app message at a time, with the latest position and every event since. */
  #flushFallback(s: Session): void {
    if (s.fbBusy || s.lane) return;
    s.fbBusy = true;
    s.fbMoved = false;
    const events = s.fbEvents.splice(0, 200);
    void this.#d
      .appSend(s.target.deviceId, { kind: 'kvm', x: this.#x, y: this.#y, events })
      .then((r) => {
        const b = (r.body ?? {}) as Record<string, unknown>;
        if (typeof b.w === 'number' && typeof b.h === 'number') {
          s.w = b.w;
          s.h = b.h;
        }
      })
      .catch(() => undefined)
      .finally(() => {
        s.fbBusy = false;
        if (s.fbEvents.length > 0 || s.fbMoved) this.#flushFallback(s);
      });
  }
}
