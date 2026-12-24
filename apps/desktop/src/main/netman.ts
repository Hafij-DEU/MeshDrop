// M14 No Wi-Fi on the PC, through NetworkManager (nmcli):
// - the tether guard: on a phone's hotspot that MeshDrop joined, the PC never routes internet or DNS
//   through the phone (no mobile data), runtime only — networks the user picked are left alone;
// - hosting a hotspot (a phone with no Wi-Fi joins it) and joining a phone's local-only hotspot.
// The work runs in Rust (meshdrop-helper netman) when the helper is there; the code below is the
// fallback, and what the tests drive with a fake runner.
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { randomBytes, randomInt } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir, userInfo } from 'node:os';
import { dirname, join } from 'node:path';
import { createInterface } from 'node:readline';

/** Runs a command and resolves with its stdout (rejects with stderr in the message on a non-zero exit). */
export type Run = (cmd: string, args: string[]) => Promise<string>;

export const run: Run = (cmd, args) =>
  new Promise((res, rej) => {
    execFile(cmd, args, { timeout: 60_000, env: { ...process.env, LC_ALL: 'C' } }, (err, stdout, stderr) => {
      if (err) rej(new Error(String(stderr).trim() || err.message));
      else res(String(stdout));
    });
  });

/** The profile `nmcli device wifi hotspot` makes when this PC hosts. */
export const HOTSPOT_PROFILE = 'MeshDrop hotspot';
/** The profile made to join a phone's hotspot (one at a time, replaced on each join). */
export const JOIN_PROFILE = 'MeshDrop join';
/** NetworkManager's shared mode gives the hosting PC this address. */
export const HOTSPOT_HOST_IP = '10.42.0.1';

export interface NmDevice {
  device: string;
  type: string;
  /** NetworkManager's device state number (100 = connected). */
  state: number;
  connection: string;
  /** GENERAL.METERED as printed: 'yes', 'no', 'yes (guessed)', 'no (guessed)', 'unknown'. */
  metered: string;
  driver: string;
}

export const DEVICE_SHOW_ARGS = ['-t', '-m', 'multiline', '-f', 'GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,GENERAL.METERED,GENERAL.DRIVER', 'device', 'show'];

/** Parses `nmcli -t -m multiline -f GENERAL.… device show`. */
export function parseDevices(text: string): NmDevice[] {
  const out: NmDevice[] = [];
  let d: NmDevice | null = null;
  for (const line of text.split('\n')) {
    const i = line.indexOf(':');
    if (i < 0) continue;
    const key = line.slice(0, i).trim();
    const v = line.slice(i + 1).trim();
    if (key === 'GENERAL.DEVICE') {
      d = { device: v, type: '', state: 0, connection: '', metered: '', driver: '' };
      out.push(d);
    } else if (d) {
      if (key === 'GENERAL.TYPE') d.type = v;
      else if (key === 'GENERAL.STATE') d.state = Number.parseInt(v, 10) || 0;
      else if (key === 'GENERAL.CONNECTION') d.connection = v === '--' ? '' : v;
      else if (key === 'GENERAL.METERED') d.metered = v;
      else if (key === 'GENERAL.DRIVER') d.driver = v;
    }
  }
  return out;
}

/**
 * A link the guard keeps from carrying the PC's internet: only the phone hotspot MeshDrop joined.
 * A hotspot, USB or Bluetooth tether the user connected to on their own is their call.
 */
export function isPhoneLink(d: NmDevice): boolean {
  return d.connection === JOIN_PROFILE;
}

const NO_ROUTE = ['ipv4.never-default', 'yes', 'ipv6.never-default', 'yes', 'ipv4.ignore-auto-dns', 'yes', 'ipv6.ignore-auto-dns', 'yes'];

/** No default route and no DNS through `dev`, for as long as it stays connected (the profile is not changed). */
export const guardArgs = (dev: string): string[] => ['device', 'modify', dev, ...NO_ROUTE];
/** Back to what the profile says. */
export const reapplyArgs = (dev: string): string[] => ['device', 'reapply', dev];

/** A new SSID and WPA2 password for a hotspot this PC hosts. */
export function newHotspot(): { ssid: string; psk: string } {
  const abc = 'abcdefghjkmnpqrstuvwxyz23456789';
  let psk = '';
  for (let i = 0; i < 12; i++) psk += abc[randomInt(abc.length)];
  return { ssid: `MeshDrop-${randomBytes(2).toString('hex').toUpperCase()}`, psk };
}

/** Virtual AP interface name used for concurrent STA + AP (keeps router Wi-Fi connected). */
export const VIRTUAL_AP_IFACE = 'meshdrop-ap0';

/** Persistent SSID and WPA2 password so phones remember the hotspot and reconnect automatically. */
export function savedHotspot(storePath = join(homedir(), '.config', 'meshdrop', 'hotspot.json')): { ssid: string; psk: string } {
  try {
    if (existsSync(storePath)) {
      const parsed = JSON.parse(readFileSync(storePath, 'utf8')) as { ssid?: unknown; psk?: unknown };
      if (validHotspot(parsed.ssid, parsed.psk)) return { ssid: parsed.ssid, psk: parsed.psk as string };
    }
  } catch { /* fall through and create */ }
  const h = newHotspot();
  try {
    mkdirSync(dirname(storePath), { recursive: true });
    writeFileSync(storePath, JSON.stringify(h, null, 2), { mode: 0o600 });
  } catch { /* non-fatal */ }
  return h;
}

export const hotspotArgs = (ifname: string, ssid: string, psk: string, band: 'a' | 'bg' = 'bg', channel?: number): string[] => [
  'device', 'wifi', 'hotspot', 'ifname', ifname, 'con-name', HOTSPOT_PROFILE,
  'ssid', ssid, 'band', band, ...(channel ? ['channel', String(channel)] : []), 'password', psk,
];

/**
 * A private (this user only), non-autoconnect profile for a phone's hotspot that, with `noData`, never
 * takes the default route or DNS. The password is not on the command line: `up` reads it from a passwd-file.
 */
export const joinAddArgs = (ssid: string, user: string, noData = true): string[] => [
  'connection', 'add', 'type', 'wifi', 'con-name', JOIN_PROFILE, 'ifname', '*', 'ssid', ssid,
  'wifi-sec.key-mgmt', 'wpa-psk', 'wifi-sec.psk-flags', '0',
  'connection.autoconnect', 'no', 'connection.permissions', `user:${user}`, ...(noData ? NO_ROUTE : []),
];
export const joinUpArgs = (passwdFile: string): string[] => ['connection', 'up', 'id', JOIN_PROFILE, 'passwd-file', passwdFile];

/** A hotspot's SSID and password: SSID is 1–32 bytes, a WPA2 password 8–63 printable ASCII. */
export function validHotspot(ssid: unknown, psk: unknown): ssid is string {
  return typeof ssid === 'string' && ssid.length > 0 && Buffer.byteLength(ssid) <= 32 && !/[\0\n\r]/.test(ssid) &&
    typeof psk === 'string' && /^[\x20-\x7e]{8,63}$/.test(psk);
}

/** The text of a Wi-Fi QR code (`WIFI:T:WPA;S:…;P:…;;`), which phone cameras offer to join. */
export function wifiQr(ssid: string, psk: string): string {
  const esc = (s: string) => s.replace(/([\\;,:"])/g, '\\$1');
  return `WIFI:T:WPA;S:${esc(ssid)};P:${esc(psk)};;`;
}

/** What the controller needs of a tether guard (the TypeScript one or the Rust one). */
export interface Guard {
  guarded(): string[];
  setEnabled(on: boolean): Promise<void>;
  stop(): void;
}

/** Runs `meshdrop-helper netman ...` and parses its JSON; the error is the helper's message. */
function helperJson<T>(helper: string, args: string[], input?: string): Promise<T> {
  return new Promise((res, rej) => {
    const c = execFile(helper, ['netman', ...args], { timeout: 180_000 }, (err, stdout, stderr) => {
      if (err) return rej(new Error(String(stderr).trim().split('\n').pop()?.replace(/^meshdrop-helper: /, '').replace(/^Error: /, '') || err.message));
      try {
        res(JSON.parse(String(stdout) || 'null') as T);
      } catch (e) {
        rej(e instanceof Error ? e : new Error(String(e)));
      }
    });
    c.stdin?.on('error', () => undefined);
    c.stdin?.end(input ?? '');
  });
}

/** The tether guard in Rust (`meshdrop-helper netman guard`): runs while on, reports what it guards. */
export class RustTetherGuard implements Guard {
  readonly #helper: string;
  readonly #onChange: () => void;
  #child: ChildProcess | null = null;
  #guarded: string[] = [];

  constructor(helper: string, onChange: () => void = () => undefined) {
    this.#helper = helper;
    this.#onChange = onChange;
  }

  guarded(): string[] {
    return [...this.#guarded];
  }

  async setEnabled(on: boolean): Promise<void> {
    if (on === (this.#child !== null)) return;
    if (on) {
      const c = spawn(this.#helper, ['netman', 'guard'], { stdio: ['pipe', 'pipe', 'ignore'] });
      this.#child = c;
      c.stdin!.on('error', () => undefined);
      c.on('error', () => undefined);
      c.once('exit', () => {
        if (this.#child === c) this.#child = null;
      });
      createInterface({ input: c.stdout! }).on('line', (line) => {
        try {
          const g = (JSON.parse(line) as { guarded?: string[] }).guarded;
          if (!Array.isArray(g) || g.join('\0') === this.#guarded.join('\0')) return;
          this.#guarded = g;
          this.#onChange();
        } catch {
          /* not a status line */
        }
      });
      return;
    }
    // off: the helper puts the guarded links back, then exits
    const c = this.#child!;
    this.#child = null;
    await new Promise<void>((ok) => {
      const t = setTimeout(() => (c.kill(), ok()), 15_000);
      c.once('exit', () => (clearTimeout(t), ok()));
      c.stdin!.end('off\n');
    });
  }

  /** The app quits: the helper stops checking; guarded links stay guarded until they disconnect. */
  stop(): void {
    this.#child?.stdin?.end();
    this.#child = null;
  }
}

/**
 * Keeps the joined hotspot from carrying the PC's internet while `tetherNoData` is on: checks every 10 s,
 * guards each phone link once per connection, and puts them back when the setting is turned off.
 */
export class TetherGuard implements Guard {
  readonly #run: Run;
  readonly #intervalMs: number;
  readonly #onChange: () => void;
  #on = false;
  #timer: NodeJS.Timeout | undefined;
  /** Device -> the connection it was guarded on (a reconnect is a new connection to guard). */
  readonly #guarded = new Map<string, string>();

  constructor(runner: Run, onChange: () => void = () => undefined, intervalMs = 10_000) {
    this.#run = runner;
    this.#onChange = onChange;
    this.#intervalMs = intervalMs;
  }

  /** The devices guarded right now. */
  guarded(): string[] {
    return [...this.#guarded.keys()];
  }

  async setEnabled(on: boolean): Promise<void> {
    if (on === this.#on) return;
    this.#on = on;
    if (on) {
      this.#timer = setInterval(() => void this.tick().catch(() => undefined), this.#intervalMs);
      this.#timer.unref?.();
      await this.tick().catch(() => undefined);
      return;
    }
    if (this.#timer) clearInterval(this.#timer);
    this.#timer = undefined;
    const devs = this.guarded();
    this.#guarded.clear();
    for (const dev of devs) await this.#run('nmcli', reapplyArgs(dev)).catch(() => undefined);
    if (devs.length > 0) this.#onChange();
  }

  /** One check (exported for tests). */
  async tick(): Promise<void> {
    if (!this.#on) return;
    const devices = parseDevices(await this.#run('nmcli', DEVICE_SHOW_ARGS));
    let changed = false;
    for (const [dev, conn] of this.#guarded) {
      if (!devices.some((d) => d.device === dev && d.state === 100 && d.connection === conn)) {
        this.#guarded.delete(dev);
        changed = true;
      }
    }
    for (const d of devices) {
      if (d.state !== 100 || !isPhoneLink(d) || this.#guarded.get(d.device) === d.connection) continue;
      try {
        await this.#run('nmcli', guardArgs(d.device));
        this.#guarded.set(d.device, d.connection);
        changed = true;
      } catch {
        // not allowed (no polkit rule) or gone: tried again next time
      }
    }
    if (changed) this.#onChange();
  }

  /** Stops checking (the app quits); guarded links stay guarded until they disconnect. */
  stop(): void {
    this.#on = false;
    if (this.#timer) clearInterval(this.#timer);
    this.#timer = undefined;
  }
}

/** Checks if Harbor's concurrent hostapd hotspot (`/run/harbor-hotspot`) is currently active. */
function readHarborHotspot(): { ssid: string; psk: string } | null {
  const dir = '/run/harbor-hotspot';
  try {
    const iface = readFileSync(join(dir, 'iface'), 'utf8').trim();
    const pid = readFileSync(join(dir, 'hostapd.pid'), 'utf8').trim();
    if (!iface || !pid || !existsSync(`/proc/${pid}`) || !existsSync(`/sys/class/net/${iface}`)) return null;
    const ssid = readFileSync(join(dir, 'ssid'), 'utf8').trim();
    const psk = readFileSync(join(dir, 'password'), 'utf8').trim();
    if (validHotspot(ssid, psk)) return { ssid, psk };
  } catch { /* not active or unreadable */ }
  return null;
}

/** Hosting and joining hotspots, and the tether guard, on one NetworkManager. */
export class NetMan {
  readonly guard: Guard;
  readonly #run: Run;
  readonly #user: string;
  /** The Rust helper doing the work, when there is one (and no test runner was given). */
  readonly #helper: string | undefined;

  constructor(runner: Run = run, onChange: () => void = () => undefined, user = userInfo().username, helper?: string) {
    this.#run = runner;
    this.#user = user;
    this.#helper = helper && runner === run && existsSync(helper) ? helper : undefined;
    this.guard = this.#helper ? new RustTetherGuard(this.#helper, onChange) : new TetherGuard(runner, onChange);
  }

  async #devices(): Promise<NmDevice[]> {
    return parseDevices(await this.#run('nmcli', DEVICE_SHOW_ARGS));
  }

  /** The Wi-Fi device, and the network it is on (empty: not on one, or on a MeshDrop hotspot). */
  async wifi(): Promise<{ device: string; network: string } | null> {
    if (this.#helper) return helperJson(this.#helper, ['wifi']);
    const w = (await this.#devices()).find((d) => d.type === 'wifi');
    if (!w) return null;
    const ours = w.connection === HOTSPOT_PROFILE || w.connection === JOIN_PROFILE;
    return { device: w.device, network: w.state === 100 && !ours ? w.connection : '' };
  }

  /** Starts a hotspot on this PC's Wi-Fi. Reuses Harbor's active concurrent hostapd hotspot
   *  (`/run/harbor-hotspot`) when running, or invokes `~/.local/bin/harbor-hotspot-ctl on` so
   *  router Wi-Fi stays connected and shares internet over `harbor-ap0` (`10.42.10.1`). */
  async host(): Promise<{ ssid: string; psk: string; concurrent?: boolean }> {
    if (this.#helper) return helperJson(this.#helper, ['host']);
    const activeHarbor = readHarborHotspot();
    if (activeHarbor) return { ...activeHarbor, concurrent: true };

    const ctl = join(homedir(), '.local', 'bin', 'harbor-hotspot-ctl');
    const w = await this.wifi();
    if (!w) throw new Error('This PC has no Wi-Fi to host a hotspot.');
    if (w.network && existsSync(ctl)) {
      try {
        await this.#run(ctl, ['on']);
        const started = readHarborHotspot();
        if (started) return { ...started, concurrent: true };
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        if (/setuid root|NoNewPrivs|not authorized/i.test(msg)) {
          throw new Error('Turn on Hotspot from your top-right Quick Settings menu or Reefora Settings, then toggle Direct Wi-Fi on here.');
        }
        throw new Error(`Could not start concurrent hotspot while keeping "${w.network}" connected: ${msg}`);
      }
    }
    const h = savedHotspot();
    if (w.network) {
      throw new Error('Turn on Hotspot from your top-right Quick Settings menu or Reefora Settings so your router Wi-Fi stays connected.');
    }
    await this.#run('nmcli', ['connection', 'delete', 'id', HOTSPOT_PROFILE]).catch(() => undefined);
    await this.#run('nmcli', hotspotArgs(w.device, h.ssid, h.psk));
    return h;
  }

  async join(ssid: string, psk: string, noData = true): Promise<void> {
    if (this.#helper) {
      // the password goes over stdin, never on a command line
      await helperJson(this.#helper, ['join', ssid, this.#user, ...(noData ? [] : ['--data'])], psk + '\n');
      return;
    }
    await this.#run('nmcli', ['connection', 'delete', 'id', JOIN_PROFILE]).catch(() => undefined);
    await this.#run('nmcli', joinAddArgs(ssid, this.#user, noData));
    const dir = mkdtempSync(join(tmpdir(), 'meshdrop-nm-'));
    const file = join(dir, 'secrets');
    try {
      writeFileSync(file, `802-11-wireless-security.psk:${psk}\n`, { mode: 0o600 });
      await this.#run('nmcli', joinUpArgs(file));
    } catch (e) {
      await this.#run('nmcli', ['connection', 'delete', 'id', JOIN_PROFILE]).catch(() => undefined);
      throw e;
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  /** Ends the hotspot this PC hosts or left a joined one; removes any virtual AP interface. */
  async stop(): Promise<void> {
    if (this.#helper) {
      await helperJson(this.#helper, ['stop']).catch(() => undefined);
      return;
    }
    for (const id of [HOTSPOT_PROFILE, JOIN_PROFILE]) await this.#run('nmcli', ['connection', 'delete', 'id', id]).catch(() => undefined);
    const ctl = join(homedir(), '.local', 'bin', 'harbor-hotspot-ctl');
    if (readHarborHotspot() && existsSync(ctl)) {
      await this.#run(ctl, ['off']).catch(() => undefined);
    }
    await this.#run('iw', ['dev', VIRTUAL_AP_IFACE, 'info'])
      .then(() => this.#run('pkexec', ['iw', 'dev', VIRTUAL_AP_IFACE, 'del']).catch(() => undefined))
      .catch(() => undefined);
  }
}
