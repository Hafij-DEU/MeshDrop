// Android Desk and second-screen status, managed by MeshDrop.
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { delimiter, join } from 'node:path';
import { tmpdir } from 'node:os';
import { promisify } from 'node:util';
import { app, nativeImage, nativeTheme, Notification } from 'electron';
import type { DeskLaunchOpts, DeskWindowView, EngineStatusView, PhoneQuickState } from '../shared/api.ts';
import { DeskSession } from './desk-session.ts';
import { extendoStop, secondScreenStatus } from './second-screen.ts';
import { legacyAfterClose, legacyBeforeLaunch, legacyReleaseAll } from './legacyawake.ts';

const execAsync = promisify(execFile);
const WIN = process.platform === 'win32';

function findBundled(dirName: 'android-desk', binName: string): { bin: string; dir?: string } | undefined {
  if (WIN) return undefined;
  const roots = [join(process.resourcesPath, 'engines', dirName), join(app.getAppPath(), 'build', 'engines', dirName)];
  for (const dir of roots) {
    const p = join(dir, binName);
    if (existsSync(p)) return { bin: p, dir };
  }
  const dirs = (process.env.PATH ?? '').split(delimiter).filter(Boolean);
  const sys = [...dirs, '/usr/bin', '/usr/local/bin', `/usr/lib/${dirName}`].map((d) => join(d, binName)).find((p) => existsSync(p));
  return sys ? { bin: sys } : undefined;
}

/** The Rust helper (meshdrop-helper android-desk): Android Desk's adb side. Without it, the code below. */
let deskHelper: string | undefined;
export function setDeskHelper(path: string | undefined): void {
  deskHelper = path && existsSync(path) ? path : undefined;
}

/** Android Desk's windows are in one helper process (desk.rs); without the helper, in the code below. */
let session: DeskSession | undefined;
function deskSession(): DeskSession | undefined {
  if (!deskHelper || (session && !session.over)) return session;
  const toolbar = findBundled('android-desk', 'meshdrop-scrcpy');
  const plain = findBundled('android-desk', 'scrcpy');
  return session = new DeskSession(deskHelper, {
    toolbar: toolbar?.bin,
    engine: (toolbar ?? plain)?.bin,
    plain: plain?.bin,
    dex: iconDumper(),
    icons: iconDir(),
    hold: join(app.getPath('userData'), 'awake-hold'),
    dark: nativeTheme.shouldUseDarkColors,
  }, scrcpyEnv((toolbar ?? plain)?.dir), showDeskToolbarError);
}

/** A phone command (meshdrop-helper phone ...); `input` goes to its stdin. */
const phoneOp = <T>(args: string[], timeout: number, input?: string): Promise<T> => viaHelper<T>(args, timeout, undefined, 'phone', input);

async function viaHelper<T>(args: string[], timeout: number, env?: NodeJS.ProcessEnv, group = 'android-desk', input?: string): Promise<T> {
  try {
    const run = execAsync(deskHelper!, [group, ...args], { timeout, maxBuffer: 8 * 1024 * 1024, ...(env ? { env } : {}) });
    run.child.stdin?.on('error', () => {}); // it ended without reading
    run.child.stdin?.end(input);
    const { stdout } = await run;
    return JSON.parse(stdout) as T;
  } catch (e) {
    const stderr = (e as { stderr?: string }).stderr?.trim().split('\n').pop()?.replace(/^meshdrop-helper: /, '');
    throw new Error(stderr || (e instanceof Error ? e.message : String(e)));
  }
}

function prettyPkg(pkg: string): string {
  const known: Record<string, string> = {
    'com.android.settings': 'Settings',
    'com.android.chrome': 'Chrome',
    'com.whatsapp': 'WhatsApp',
    'org.telegram.messenger': 'Telegram',
    'com.google.android.youtube': 'YouTube',
    'com.spotify.music': 'Spotify',
    'com.instagram.android': 'Instagram',
    'com.facebook.katana': 'Facebook',
    'com.google.android.gm': 'Gmail',
    'com.google.android.apps.maps': 'Maps',
    'com.google.android.apps.photos': 'Photos',
    'com.google.android.apps.docs': 'Google Drive',
    'com.google.android.calendar': 'Calendar',
    'com.google.android.deskclock': 'Clock',
    'com.google.android.calculator': 'Calculator',
    'com.google.android.apps.messaging': 'Messages',
    'com.android.vending': 'Play Store',
    'com.brave.browser': 'Brave',
    'org.mozilla.firefox': 'Firefox',
    'com.discord': 'Discord',
    'com.zhiliaoapp.musically': 'TikTok',
    'com.netflix.mediaclient': 'Netflix',
    'com.twitter.android': 'X',
    'com.reddit.frontpage': 'Reddit',
  };
  if (known[pkg]) return known[pkg]!;
  const parts = pkg.split('.').filter((p) => !['com', 'org', 'net', 'io', 'android', 'app', 'apps', 'google', 'mobile', 'client'].includes(p));
  const raw = parts[parts.length - 1] ?? pkg;
  return raw.replace(/[_-]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
}

export interface DeskApp {
  pkg: string;
  label: string;
  system: boolean;
}

/** Android package names only (they reach adb and scrcpy as arguments). */
const PKG = /^[A-Za-z][\w]*(\.[A-Za-z_][\w]*)+$/;

function scrcpyEnv(dir?: string): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env };
  if (dir) {
    const server = join(dir, 'scrcpy-server');
    if (existsSync(server)) env.SCRCPY_SERVER_PATH = server;
  }
  return env;
}

/** `scrcpy --list-apps` lines: "* Label   pkg" (system) or "- Label   pkg" (user). */
export function parseListApps(out: string): DeskApp[] {
  const seen = new Set<string>();
  const list: DeskApp[] = [];
  for (const line of out.split('\n')) {
    const m = /^\s*([*-])\s+(.*?)\s+(\S+)\s*$/.exec(line);
    if (!m || !PKG.test(m[3]!) || seen.has(m[3]!)) continue;
    seen.add(m[3]!);
    list.push({ pkg: m[3]!, label: m[2]!.trim() || prettyPkg(m[3]!), system: m[1] === '*' });
  }
  return list.sort((a, b) => a.label.localeCompare(b.label));
}

/** The phone's launcher apps with their real names (scrcpy --list-apps), else package names from pm. */
async function readDeskApps(serial: string): Promise<DeskApp[]> {
  const hit = findBundled('android-desk', 'meshdrop-scrcpy') ?? findBundled('android-desk', 'scrcpy');
  if (deskHelper) return viaHelper<DeskApp[]>(['apps', serial, ...(hit ? [hit.bin] : [])], 40_000, scrcpyEnv(hit?.dir));
  if (hit) {
    try {
      const { stdout } = await execAsync(hit.bin, ['-s', serial, '--list-apps'], { timeout: 25_000, env: scrcpyEnv(hit.dir), maxBuffer: 4 * 1024 * 1024 });
      const list = parseListApps(stdout);
      if (list.length) return list;
    } catch {
      /* old scrcpy or no server: package names below */
    }
  }
  const { stdout } = await execAsync('adb', ['-s', serial, 'shell', 'pm', 'list', 'packages', '-3'], { timeout: 10_000 });
  const set = new Set<string>();
  for (const line of stdout.split('\n')) {
    const m = /^package:(\S+)/.exec(line.trim());
    if (m && PKG.test(m[1]!)) set.add(m[1]!);
  }
  return [...set].map((pkg) => ({ pkg, label: prettyPkg(pkg), system: false })).sort((a, b) => a.label.localeCompare(b.label));
}

/** Same cache as the Android Desk app, so icons fetched by either show in both. */
/** ~/.cache (XDG), where the Android Desk app keeps its icon cache too. */
const cacheRoot = (): string => process.env.XDG_CACHE_HOME || join(app.getPath('home'), '.cache');
const iconDir = (): string => join(cacheRoot(), 'android-desk', 'icons');
const DEX_REMOTE = '/data/local/tmp/android-desk-icons.dex';
const iconDumper = (): string | undefined => findBundled('android-desk', 'icon_dumper.dex')?.bin ?? [join(cacheRoot(), 'android-desk', 'icon_dumper.dex')].find((p) => existsSync(p));
const dexPushed = new Set<string>();

/** The icon dumper's stream: "ADICONS1", then (u16 name length, name, u32 png length, png)…, u16 0. */
export function parseIconStream(data: Buffer): [string, Buffer][] {
  let pos = data.indexOf('ADICONS1');
  if (pos < 0) return [];
  pos += 8;
  const out: [string, Buffer][] = [];
  while (pos + 2 <= data.length) {
    const n = data.readUInt16BE(pos);
    pos += 2;
    if (n === 0 || n > 512 || pos + n + 4 > data.length) break;
    const pkg = data.subarray(pos, pos + n).toString('utf8');
    pos += n;
    const len = data.readUInt32BE(pos);
    pos += 4;
    if (len === 0 || len > 262_144 || pos + len > data.length) break;
    const png = data.subarray(pos, pos + len);
    pos += len;
    if (PKG.test(pkg) && png.subarray(0, 4).toString('latin1') === '\x89PNG') out.push([pkg, Buffer.from(png)]);
  }
  return out;
}

/** App icons as data URLs: from the cache, and the missing ones from the phone (icon dumper over adb). */
export async function deskIcons(serial: string, pkgs: string[], fetchMissing = true): Promise<Record<string, string>> {
  const dir = iconDir();
  const result: Record<string, string> = {};
  const missing: string[] = [];
  for (const pkg of pkgs.filter((p) => PKG.test(p)).slice(0, 600)) {
    const file = join(dir, `${pkg}.png`);
    if (existsSync(file)) result[pkg] = `data:image/png;base64,${readFileSync(file).toString('base64')}`;
    else missing.push(pkg);
  }
  const dex = iconDumper();
  if (!fetchMissing || !missing.length || !dex) return result;
  if (deskHelper) {
    const files = await viaHelper<Record<string, string>>(['icons', serial, dir, dex, ...missing], 60_000 + missing.length * 1000);
    for (const [pkg, file] of Object.entries(files)) {
      if (PKG.test(pkg) && existsSync(file)) result[pkg] = `data:image/png;base64,${readFileSync(file).toString('base64')}`;
    }
    return result;
  }
  if (!dexPushed.has(serial)) {
    await execAsync('adb', ['-s', serial, 'push', dex, DEX_REMOTE], { timeout: 20_000 });
    dexPushed.add(serial);
  }
  mkdirSync(dir, { recursive: true });
  for (let i = 0; i < missing.length; i += 40) {
    const batch = missing.slice(i, i + 40);
    const out = await new Promise<Buffer>((resolve) => {
      execFile('adb', ['-s', serial, 'exec-out', `CLASSPATH=${DEX_REMOTE} app_process / IconDumper ${batch.join(' ')}`], { encoding: 'buffer', timeout: 30_000, maxBuffer: 32 * 1024 * 1024 }, (_e, stdout) => resolve(stdout ?? Buffer.alloc(0)));
    });
    for (const [pkg, png] of parseIconStream(out)) {
      writeFileSync(join(dir, `${pkg}.png`), png);
      result[pkg] = `data:image/png;base64,${png.toString('base64')}`;
    }
  }
  return result;
}

interface DeskProc {
  view: DeskWindowView;
  child: ChildProcess;
  opts: DeskLaunchOpts;
  moving?: boolean;
  toolbarDir?: string;
  toolbarIcons?: Set<string>;
  toolbarIconQueue?: Promise<void>;
}
const desks = new Map<number, DeskProc>();
let nextDesk = 1;

const deskCatalog = new Map<string, DeskApp[]>();
const catalogRequests = new Map<string, Promise<DeskApp[]>>();

export function deskApps(serial: string): Promise<DeskApp[]> {
  const inHelper = deskSession();
  if (inHelper) return inHelper.call('apps', { serial });
  const pending = catalogRequests.get(serial);
  if (pending) return pending;
  const request = readDeskApps(serial).then((apps) => {
    deskCatalog.set(serial, apps);
    for (const desk of desks.values()) {
      if (desk.view.serial === serial) writeDeskDock(desk);
    }
    return apps;
  }).finally(() => catalogRequests.delete(serial));
  catalogRequests.set(serial, request);
  return request;
}

function dockLabel(app: DeskApp): string {
  const label = app.label.normalize('NFKD').replace(/\p{M}/gu, '').replace(/[^ -~]/g, ' ').replace(/ +/g, ' ').trim();
  return (label || prettyPkg(app.pkg)).slice(0, 80);
}

// SDL reads fixed-size RGBA icons from the private directory for this window.
function writeDeskIcon(directory: string, pkg: string): boolean {
  const path = join(directory, pkg + '.rgba');
  if (existsSync(path)) return true;
  const cached = join(iconDir(), pkg + '.png');
  if (!existsSync(cached)) return false;
  const icon = nativeImage.createFromPath(cached);
  if (icon.isEmpty()) return false;
  const pixels = icon.resize({ width: 32, height: 32 }).toBitmap();
  if (pixels.length !== 32 * 32 * 4) return false;
  // Chromium's Linux bitmaps store premultiplied BGRA.
  for (let i = 0; i < pixels.length; i += 4) {
    const blue = pixels[i]!;
    const alpha = pixels[i + 3]!;
    if (!alpha) continue;
    pixels[i] = Math.min(255, Math.round(pixels[i + 2]! * 255 / alpha));
    pixels[i + 1] = Math.min(255, Math.round(pixels[i + 1]! * 255 / alpha));
    pixels[i + 2] = Math.min(255, Math.round(blue * 255 / alpha));
  }
  writeFileSync(path, pixels, { mode: 0o600 });
  return true;
}

function writeDeskDock(desk: DeskProc, failed = false): void {
  if (!desk.toolbarDir) return;
  const directory = desk.toolbarDir;
  const catalog = deskCatalog.get(desk.view.serial);
  const byPackage = new Map(catalog?.map((a) => [a.pkg, a]));
  const grouped = new Set(desk.view.apps ?? []);
  const apps = [...new Set([...grouped, ...byPackage.keys()])];
  const status = catalog ? 'ready' : failed ? 'unavailable' : 'loading';
  const lines = apps.filter((pkg) => pkg.length <= 200).map((pkg) => {
    const label = dockLabel(byPackage.get(pkg) ?? {
      pkg, label: pkg === desk.opts.pkg ? desk.opts.label || prettyPkg(pkg) : prettyPkg(pkg), system: false,
    });
    return [pkg === desk.view.active ? 2 : grouped.has(pkg) ? 1 : 0, pkg, label].join('\t');
  });
  const path = join(directory, 'apps');
  const theme = nativeTheme.shouldUseDarkColors ? 'dark' : 'light';
  writeFileSync(path + '.new', [[status, theme].join('\t'), ...lines, ''].join('\n'), { mode: 0o600 });
  renameSync(path + '.new', path);
}

async function prepareDockIcons(desk: DeskProc, packages: string[]): Promise<void> {
  const directory = desk.toolbarDir;
  if (!directory) return;
  const attempted = desk.toolbarIcons ??= new Set<string>();
  const pending = packages.filter((pkg) => pkg.length <= 200 && PKG.test(pkg)
    && !attempted.has(pkg) && !existsSync(join(directory, pkg + '.rgba')));
  if (!pending.length) return;
  const missing = pending.filter((pkg) => !writeDeskIcon(directory, pkg));
  if (missing.length !== pending.length) writeDeskDock(desk);
  if (!missing.length) return;
  for (const pkg of missing) attempted.add(pkg);
  const icons = await deskIcons(desk.view.serial, missing);
  if (desks.get(desk.view.id) !== desk) return;
  const available = Object.keys(icons);
  if (!available.length) return;
  for (const pkg of available) writeDeskIcon(directory, pkg);
  writeDeskDock(desk);
}

function requestDockIcons(desk: DeskProc, packages: string[]): void {
  desk.toolbarIconQueue = (desk.toolbarIconQueue ?? Promise.resolve()).then(async () => {
    if (desks.get(desk.view.id) === desk) await prepareDockIcons(desk, packages);
  }).catch((error: unknown) => console.debug('Android Desk app icons:', error));
}

/** One window's virtual display id, from scrcpy's log ("… on display 48…" / "New display: … (id=48)"). */
export function displayIdFrom(log: string): number | undefined {
  const m = /on display (\d+)/.exec(log) ?? /New display[^\n]*\(id=(\d+)\)/.exec(log) ?? /display id[:= ]+(\d+)/i.exec(log);
  return m ? Number(m[1]) : undefined;
}

/** "1280x800/180" turned portrait (taller than wide) or landscape; the dpi stays. */
export function orientSize(size: string, orient: 'portrait' | 'landscape'): string {
  const m = /^(\d{3,4})x(\d{3,4})(\/\d{2,3})?$/.exec(size);
  if (!m) return size;
  const [a, b] = [Number(m[1]), Number(m[2])];
  const [long, short] = [Math.max(a, b), Math.min(a, b)];
  return `${orient === 'portrait' ? `${short}x${long}` : `${long}x${short}`}${m[3] ?? ''}`;
}

/**
 * Launches a phone desktop, the phone's screen, one app in its own window, or an App Group window.
 * `replaces`: the window this one takes over from (deskOrient): its sound passes on, and the app is
 * moved over as it is instead of started afresh.
 */
export async function deskLaunch(opts: DeskLaunchOpts, replaces?: number): Promise<number> {
  const inHelper = deskSession();
  if (inHelper) return inHelper.call('launch', { opts });
  if (opts.mode === 'mirror' && replaces === undefined) {
    const existing = [...desks.values()].find((d) => d.view.kind === 'mirror' && d.view.serial === opts.serial);
    if (existing) {
      execAsync('wmctrl', ['-a', `Android Desk · ${opts.deviceLabel || opts.serial} · Mirror`]).catch(() => undefined);
      return existing.view.id;
    }
  }
  if (opts.mode === 'group' && !opts.pkg && replaces === undefined) {
    const existing = [...desks.values()].find((d) => d.view.kind === 'group' && d.view.serial === opts.serial);
    if (existing) return existing.view.id;
  }
  const appWindow = opts.mode === 'group' || (opts.mode === 'app' && !!opts.pkg);
  // the toolbar (Back, Home, Recents) comes with every window but the desktop one; a mirror gets the rail only
  const toolbar = opts.mode !== 'desktop' ? findBundled('android-desk', 'meshdrop-scrcpy') : undefined;
  const hit = toolbar ?? findBundled('android-desk', 'meshdrop-scrcpy') ?? findBundled('android-desk', 'scrcpy');
  if (!hit) throw new Error('Built-in mirroring engine (scrcpy) is not available.');
  if (!/^[\w.:[\]-]{1,80}$/.test(opts.serial)) throw new Error('Unknown phone.');
  if (opts.pkg !== undefined && (!PKG.test(opts.pkg) || opts.pkg.length > 200)) throw new Error('Unknown app.');
  const spec = (s: string | undefined, fallback: string): string => (s && /^\d{3,4}x\d{3,4}(\/\d{2,3})?$/.test(s) ? s : fallback);
  // only the first window of a phone takes its sound (Android captures audio once)
  const audio = !!opts.audio && ![...desks.entries()].some(([id, d]) => id !== replaces && d.view.serial === opts.serial && d.view.audio);
  const label = opts.label?.slice(0, 80) || (opts.pkg ? prettyPkg(opts.pkg) : '');
  const titlePrefix = `Android Desk · ${opts.deviceLabel || opts.serial}`;
  const args: string[] = ['-s', opts.serial, '--shortcut-mod=lalt,lsuper'];
  let title: string;
  if (opts.mode === 'desktop') {
    const res = spec(opts.resolution && opts.resolution !== 'native' ? opts.resolution : undefined, '1920x1080');
    title = `${titlePrefix} · Desktop`;
    args.push(`--new-display=${res.includes('/') ? res : `${res}/160`}`);
    if (opts.keepAppOnClose) args.push('--no-vd-destroy-content');
  } else if (appWindow) {
    let size = spec(opts.appSize, '1280x800/180');
    const isVideoApp = !!opts.pkg && /youtube|revanced|morphe|netflix|twitch|primevideo|disney|tiktok|vimeo|vlc|mxtech|plex|jellyfin|bilibili|hotstar|jiocinema/i.test(opts.pkg);
    const mSize = /^(\d+)x(\d+)/.exec(size);
    const portrait = !!mSize && Number(mSize[1]) < Number(mSize[2]);
    if (opts.displayQuality === '720p' || ((!opts.displayQuality || opts.displayQuality === 'auto') && isVideoApp)) {
      size = portrait ? '720x1280/160' : '1280x720/160';
    } else if (opts.displayQuality === '1080p') {
      size = portrait ? '1080x1920/180' : '1920x1080/160';
    }
    title = `${titlePrefix} · ${opts.mode === 'group' ? 'App Group' : label}`;
    // "+" restarts the app; moving it to a turned window keeps it as it is
    args.push(`--new-display=${size.includes('/') ? size : `${size}/160`}`);
    if (opts.pkg) args.push(`--start-app=${replaces === undefined ? '+' : ''}${opts.pkg}`);
    if (toolbar) args.push('--no-vd-system-decorations');
    if (opts.keepAppOnClose) args.push('--no-vd-destroy-content');
  } else {
    title = `${titlePrefix} · Mirror`;
    if (opts.resolution && opts.resolution !== 'native') args.push(`--max-size=${Number(opts.resolution.split('x')[0]) || 1920}`);
  }
  const wireless = opts.serial.includes(':') || opts.serial.includes('_adb-tls-connect');
  const hotspot = wireless && opts.serial.startsWith('10.42.');
  args.push(`--window-title=${title}`);
  if (opts.turnScreenOff) args.push('--turn-screen-off');
  if (!audio) args.push('--no-audio');
  else if (hotspot) args.push('--audio-codec=opus', '--audio-buffer=80', '--audio-bit-rate=96K');
  else if (wireless) args.push('--audio-codec=opus', '--audio-buffer=120', '--audio-bit-rate=64K');
  else args.push('--audio-codec=opus', '--audio-buffer=50', '--audio-bit-rate=128K');
  if (opts.stayAwake) args.push('--stay-awake');
  // Auto defaults to H.264 because MediaTek/mid-range H.265 virtual-display encoding stalls both video and audio;
  // users can still force H.265 manually from the top-bar switch.
  const codec = opts.videoCodec === 'h265' ? 'h265' : 'h264';
  args.push(`--video-codec=${codec}`);
  if (opts.fps) {
    const capFps = !wireless || hotspot ? 60 : 30;
    const fps = Math.min(capFps, Math.max(15, Math.round(opts.fps)));
    args.push(`--max-fps=${fps}`);
  } else {
    args.push(!wireless || hotspot ? '--max-fps=60' : '--max-fps=30');
  }
  if (opts.bitrate) {
    const capMbps = !wireless ? 12 : hotspot ? 8 : 4;
    const mbps = Math.min(capMbps, Math.max(2, Math.round(opts.bitrate)));
    args.push(`--video-bit-rate=${mbps}M`);
  } else {
    args.push(!wireless ? '--video-bit-rate=8M' : hotspot ? '--video-bit-rate=8M' : '--video-bit-rate=4M');
  }

  const id = nextDesk++;
  const view: DeskWindowView = {
    id,
    serial: opts.serial,
    kind: opts.mode === 'group' ? 'group' : opts.mode === 'app' && opts.pkg ? 'app' : opts.mode === 'desktop' ? 'desktop' : 'mirror',
    label: opts.mode === 'group' ? 'App Group' : label,
    audio,
    ...(opts.pkg ? { pkg: opts.pkg } : {}),
    ...(opts.mode === 'group' ? { apps: opts.pkg ? [opts.pkg] : [], active: opts.pkg } : {}),
  };
  if (appWindow) {
    const m = /^(\d+)x(\d+)/.exec(spec(opts.appSize, '1280x800/180'));
    view.orient = m && Number(m[1]) < Number(m[2]) ? 'portrait' : 'landscape';
  }
  const env = scrcpyEnv(hit.dir);
  // Android 12 and older: wake + unlock first, and keep the phone awake on battery too
  const plain = findBundled('android-desk', 'scrcpy');
  await legacyBeforeLaunch(opts.serial, !!opts.stayAwake, !!opts.turnScreenOff, plain ? { bin: plain.bin, env: scrcpyEnv(plain.dir) } : undefined)
    .catch(() => undefined);
  const toolbarDir = toolbar && appWindow ? mkdtempSync(join(tmpdir(), 'meshdrop-desk-')) : undefined;
  if (toolbarDir) env.MESHDROP_TOOLBAR_APPS = join(toolbarDir, 'apps');
  if (toolbar) {
    env.MESHDROP_TOOLBAR = appWindow ? opts.mode : 'mirror';
    env.MESHDROP_TOOLBAR_ORIENT = view.orient ?? 'landscape';
    env.MESHDROP_TOOLBAR_DEVICE = dockLabel({ pkg: opts.serial, label: opts.deviceLabel || opts.serial, system: false });
    env.MESHDROP_TOOLBAR_THEME = nativeTheme.shouldUseDarkColors ? 'dark' : 'light';
  }

  await new Promise<void>((resolve, reject) => {
    const child = spawn(hit.bin, args, { stdio: ['ignore', 'pipe', 'pipe'], env });
    let log = '';
    const onData = (d: Buffer) => {
      if (log.length < 8000) log += d.toString('utf8');
      if (view.displayId === undefined) {
        const n = displayIdFrom(log);
        if (n !== undefined) view.displayId = n;
      }
    };
    let stdoutLine = '';
    child.stdout?.on('data', (data: Buffer) => {
      onData(data);
      if (!toolbar) return;
      stdoutLine += data.toString('utf8');
      const lines = stdoutLine.split('\n');
      stdoutLine = (lines.pop() ?? '').slice(-4200);
      for (const line of lines) {
        const desk = desks.get(id);
        const iconRequest = /^MESHDROP_TOOLBAR icons (.{1,4100})$/.exec(line.trim())?.[1];
        if (desk && iconRequest) {
          requestDockIcons(desk, iconRequest.split(' ').slice(0, 20));
          continue;
        }
        const command = /^MESHDROP_TOOLBAR (back|home|recents|apps|portrait|landscape|standalone|join|open|close)(?: ([\w.]+))?$/.exec(line.trim());
        if (command) void useDeskToolbar(id, command[1]!, command[2]).catch(showDeskToolbarError);
      }
    });
    child.stderr?.on('data', onData);
    let settled = false;
    const finish = (err?: Error) => {
      if (settled) return;
      settled = true;
      if (err) reject(err);
      else resolve();
    };
    const cleanDock = () => {
      if (toolbarDir) rmSync(toolbarDir, { recursive: true, force: true });
    };
    child.once('error', (error) => {
      cleanDock();
      finish(error);
    });
    child.once('spawn', () => {
      const desk = { view, child, opts, toolbarDir };
      desks.set(id, desk);
      if (toolbarDir) {
        writeDeskDock(desk);
        requestDockIcons(desk, view.apps ?? []);
        if (view.kind === 'group' && !deskCatalog.has(opts.serial)) void deskApps(opts.serial).catch(() => {
          if (desks.get(id) === desk) writeDeskDock(desk, true);
        });
      }
      const okTimer = setTimeout(() => finish(), 1200);
      child.once('exit', (code) => {
        clearTimeout(okTimer);
        desks.delete(id);
        cleanDock();
        syncLegacyAwake();
        if (!settled && code) {
          const msg = log.trim().split('\n').filter((l) => /ERROR|error/.test(l)).slice(-2).join(' ') || `scrcpy exited (${code})`;
          finish(new Error(msg));
        } else finish();
      });
    });
  });
  return id;
}

/** The launcher activity of an app ("pkg/.Activity"). */
async function launcherOf(serial: string, pkg: string): Promise<string> {
  if (deskHelper) return (await viaHelper<{ component: string }>(['launcher', serial, pkg], 8000)).component;
  const { stdout } = await execAsync('adb', ['-s', serial, 'shell', 'cmd', 'package', 'resolve-activity', '--brief', '-c', 'android.intent.category.LAUNCHER', pkg], { timeout: 6000 });
  const comp = stdout.trim().split('\n').pop()?.trim() ?? '';
  if (!/^[\w.]+\/[\w.$]+$/.test(comp)) throw new Error('That app has no window to open.');
  return comp;
}

const groupOpens = new Map<string, Promise<number>>();

/** Reuse one group per phone, even when several apps are opened in quick succession. */
export function deskGroupOpen(opts: DeskLaunchOpts & { pkg: string }, replaces?: number): Promise<number> {
  const inHelper = deskSession();
  if (inHelper) return inHelper.call('group', { opts });
  const prior = groupOpens.get(opts.serial);
  const next = (prior ? prior.catch(() => undefined) : Promise.resolve())
    .then(() => openGroupedApp(opts, replaces))
    .finally(() => {
      if (groupOpens.get(opts.serial) === next) groupOpens.delete(opts.serial);
    });
  groupOpens.set(opts.serial, next);
  return next;
}

async function openGroupedApp(opts: DeskLaunchOpts & { pkg: string }, replaces?: number): Promise<number> {
  if (!PKG.test(opts.pkg) || opts.pkg.length > 200) throw new Error('Unknown app.');
  const group = [...desks.values()].find((d) => d.view.kind === 'group' && d.view.serial === opts.serial);
  if (!group) return deskLaunch({ ...opts, mode: 'group' }, replaces);
  const displayId = await waitForDeskDisplay(group.view.id);
  const comp = await launcherOf(opts.serial, opts.pkg);
  if (deskHelper) await viaHelper(['open', opts.serial, String(displayId), comp], 10_000);
  else await execAsync('adb', ['-s', opts.serial, 'shell', 'am', 'start', '--display', String(displayId), '-f', '0x10200000', '-n', comp], { timeout: 8000 });
  const apps = group.view.apps ?? [];
  group.view.apps = apps.includes(opts.pkg) ? apps : [...apps, opts.pkg];
  group.view.active = opts.pkg;
  writeDeskDock(group);
  requestDockIcons(group, [opts.pkg]);
  return group.view.id;
}

async function stopDeskPackage(serial: string, pkg: string): Promise<void> {
  if (deskHelper) return void (await viaHelper(['stop', serial, pkg], 8000));
  await execAsync('adb', ['-s', serial, 'shell', 'am', 'force-stop', '--user', 'current', pkg], { timeout: 6000 });
}

/** App Group: closes one app of the group (its task on the group's display). */
export async function deskGroupClose(id: number, pkg: string): Promise<void> {
  if (session) return session.call('groupClose', { window: id, pkg });
  const g = desks.get(id);
  if (!g || !PKG.test(pkg)) return;
  if (g.view.kind === 'app' && g.view.pkg === pkg) {
    await stopDeskPackage(g.view.serial, pkg);
    deskClose(id);
    return;
  }
  if (g.view.kind !== 'group' || !g.view.apps?.includes(pkg)) return;
  await stopDeskPackage(g.view.serial, pkg);
  if (desks.get(id) !== g) return;
  g.view.apps = g.view.apps.filter((p) => p !== pkg);
  if (g.view.active === pkg) {
    g.view.active = undefined;
    const next = g.view.apps.at(-1);
    if (next) {
      try {
        await deskGroupOpen({ serial: g.view.serial, mode: 'group', pkg: next });
      } catch (error) {
        writeDeskDock(g);
        throw error;
      }
    }
  }
  writeDeskDock(g);
}

/**
 * Turns an app window portrait or landscape. A virtual display keeps its size, so the app moves to a
 * new window of the turned size (Android carries the running app over, as it is) and the old one closes.
 */
async function waitForDeskDisplay(id: number): Promise<number> {
  for (let i = 0; i < 40; i++) {
    const current = desks.get(id);
    if (!current) throw new Error('That Android Desk window closed while starting.');
    if (current.view.displayId !== undefined) return current.view.displayId;
    await new Promise((resolve) => setTimeout(resolve, 150));
  }
  throw new Error('The phone did not report the new display.');
}

async function requireNewDeskDisplay(id: number): Promise<void> {
  try {
    await waitForDeskDisplay(id);
  } catch (error) {
    deskClose(id);
    throw error;
  }
}

export async function deskOrient(id: number, orient: 'portrait' | 'landscape'): Promise<number> {
  if (session) return session.call('orient', { window: id, orient });
  const desk = desks.get(id);
  if (!desk || (desk.view.kind !== 'app' && desk.view.kind !== 'group')) throw new Error('That window is closed.');
  const pkg = desk.view.kind === 'group' ? desk.view.active : desk.opts.pkg;
  if (desk.view.orient === orient) return id;
  const appSize = orientSize(desk.opts.appSize && /^\d{3,4}x\d{3,4}/.test(desk.opts.appSize) ? desk.opts.appSize : '1280x800/180', orient);
  const next = await deskLaunch({ ...desk.opts, pkg, appSize }, id);
  await requireNewDeskDisplay(next);
  const replacement = desks.get(next);
  if (replacement && desk.view.apps) {
    replacement.view.apps = [...desk.view.apps];
    writeDeskDock(replacement);
    requestDockIcons(replacement, replacement.view.apps);
  }
  deskClose(id);
  return next;
}

async function useDeskToolbar(id: number, action: string, requested?: string): Promise<void> {
  const desk = desks.get(id);
  if (!desk || desk.moving) return;
  const pkg = desk.view.kind === 'group' ? desk.view.active : desk.opts.pkg;
  const keycodes: Record<string, number> = { back: 4, home: 3, recents: 187 };
  const keycode = keycodes[action];
  if (keycode !== undefined) {
    // a mirror shows the phone's own screen (display 0); app windows have their own display
    await deskKey(desk.view.serial, keycode, desk.view.kind === 'mirror' ? undefined : await waitForDeskDisplay(id));
    return;
  }
  if (action === 'apps' && desk.view.kind === 'group') {
    try {
      await deskApps(desk.view.serial);
    } catch (error) {
      if (desks.get(id) === desk) writeDeskDock(desk, true);
      throw error;
    }
    return;
  }
  desk.moving = true;
  try {
    if (action === 'portrait' || action === 'landscape') {
      await deskOrient(id, action);
    } else if (action === 'open' && desk.view.kind === 'group' && requested && PKG.test(requested)) {
      await deskGroupOpen({ ...desk.opts, pkg: requested });
    } else if (action === 'close') {
      if (desk.view.kind === 'group' && requested) await deskGroupClose(id, requested);
      else if (desk.view.kind === 'app' && pkg) await deskGroupClose(id, pkg);
    } else if (action === 'join' && desk.view.kind === 'app' && pkg) {
      const next = await deskGroupOpen({ ...desk.opts, pkg, mode: 'group' }, id);
      await requireNewDeskDisplay(next);
      deskClose(id);
    } else if (action === 'standalone' && desk.view.kind === 'group' && pkg && (!requested || requested === pkg)) {
      const remaining = (desk.view.apps ?? []).filter((item) => item !== pkg);
      const label = deskCatalog.get(desk.view.serial)?.find((item) => item.pkg === pkg)?.label ?? prettyPkg(pkg);
      const next = await deskLaunch({
        ...desk.opts, pkg, mode: 'app', label,
        audio: !remaining.length && desk.opts.audio,
      }, id);
      await requireNewDeskDisplay(next);
      if (remaining.length) {
        desk.view.apps = remaining;
        desk.view.active = remaining[0];
        writeDeskDock(desk);
        await deskGroupOpen({ ...desk.opts, pkg: remaining[0]! });
      } else {
        deskClose(id);
      }
    }
  } finally {
    desk.moving = false;
  }
}

function showDeskToolbarError(error: unknown): void {
  const body = error instanceof Error ? error.message : String(error);
  if (Notification.isSupported()) new Notification({ title: 'Android Desk', body }).show();
  console.warn('Android Desk toolbar:', body);
}

export function deskWindows(): DeskWindowView[] {
  if (session) return session.windows;
  return [...desks.values()].map((d) => ({ ...d.view, ...(d.view.apps ? { apps: [...d.view.apps] } : {}) }));
}

export function deskClose(id: number): void {
  if (session) return void session.call('close', { window: id }).catch(() => undefined);
  const d = desks.get(id);
  if (!d) return;
  try {
    d.child.kill('SIGTERM');
  } catch {
    /* already exited */
  }
  desks.delete(id);
  syncLegacyAwake();
}

/** Phones with no desk window left get their own screen timeout and lock delay back. */
function syncLegacyAwake(): void {
  void legacyAfterClose([...desks.values()].map((d) => d.view.serial)).catch(() => undefined);
}

export function deskStopAll(): void {
  if (session) return void session.call('closeAll').catch(() => undefined);
  for (const id of [...desks.keys()]) deskClose(id);
}

export async function deskKey(serial: string, keycode: number, displayId?: number): Promise<void> {
  const d = Number.isInteger(displayId) && displayId! >= 0 ? ['-d', String(displayId)] : [];
  if (deskHelper) return void (await viaHelper(['key', serial, String(Math.trunc(keycode)), ...d.slice(1)], 7000));
  await execAsync('adb', ['-s', serial, 'shell', 'input', ...d, 'keyevent', String(Math.trunc(keycode))], { timeout: 5000 });
}

/** One argument for the phone's shell (adb shell joins its arguments into one command line). */
export const shellQuote = (s: string): string => `'${s.replace(/'/g, `'\\''`)}'`;

function parseContentRows(out: string): Record<string, string>[] {
  const rows: Record<string, string>[] = [];
  for (const line of out.split('\n')) {
    if (!line.startsWith('Row:')) continue;
    const body = line.replace(/^Row:\s*\d+\s*/, '');
    const row: Record<string, string> = {};
    const parts = body.split(/,\s*(?=[a-zA-Z_]+=)/);
    for (const part of parts) {
      const idx = part.indexOf('=');
      if (idx > 0) row[part.slice(0, idx).trim()] = part.slice(idx + 1).trim();
    }
    if (Object.keys(row).length > 0) rows.push(row);
  }
  return rows;
}

/** Reads recent call log entries from an ADB-connected phone. */
export async function phoneCalls(serial: string): Promise<{ number: string; name?: string; date: number; type: number; duration: number }[]> {
  if (deskHelper) return phoneOp(['calls', serial], 9000).catch(() => []) as ReturnType<typeof phoneCalls>;
  try {
    const { stdout } = await execAsync(
      'adb',
      ['-s', serial, 'shell', 'content', 'query', '--uri', 'content://call_log/calls', '--projection', 'number:name:date:type:duration', '--sort', "'date DESC'"],
      { timeout: 8000, maxBuffer: 2 * 1024 * 1024 },
    );
    return parseContentRows(stdout)
      .slice(0, 40)
      .map((r) => ({
        number: r.number ?? '',
        ...(r.name && r.name !== 'NULL' ? { name: r.name } : {}),
        date: Number(r.date) || 0,
        type: Number(r.type) || 0,
        duration: Number(r.duration) || 0,
      }))
      .filter((r) => r.number);
  } catch {
    return [];
  }
}

/** Places a phone call on an ADB-connected phone (falls back to dialer if CALL is restricted). */
export async function phoneDial(serial: string, number: string): Promise<void> {
  if (deskHelper) return void (await phoneOp(['dial', serial, number], 14_000));
  const clean = number.replace(/[^\d+*#]/g, '');
  if (!clean) throw new Error('Enter a phone number.');
  const uri = `tel:${encodeURIComponent(clean)}`;
  try {
    const { stderr } = await execAsync('adb', ['-s', serial, 'shell', 'am', 'start', '-a', 'android.intent.action.CALL', '-d', uri], { timeout: 6000 });
    if (/SecurityException|Permission Denial/i.test(stderr)) {
      await execAsync('adb', ['-s', serial, 'shell', 'am', 'start', '-a', 'android.intent.action.DIAL', '-d', uri], { timeout: 6000 });
    }
  } catch {
    await execAsync('adb', ['-s', serial, 'shell', 'am', 'start', '-a', 'android.intent.action.DIAL', '-d', uri], { timeout: 6000 });
  }
}

/** Reads recent SMS messages from an ADB-connected phone. */
export async function phoneSms(serial: string): Promise<{ address: string; body: string; date: number; type: number }[]> {
  if (deskHelper) return phoneOp(['sms', serial], 9000).catch(() => []) as ReturnType<typeof phoneSms>;
  try {
    const { stdout } = await execAsync(
      'adb',
      ['-s', serial, 'shell', 'content', 'query', '--uri', 'content://sms', '--projection', 'address:body:date:type', '--sort', "'date DESC'"],
      { timeout: 8000, maxBuffer: 4 * 1024 * 1024 },
    );
    return parseContentRows(stdout)
      .slice(0, 60)
      .map((r) => ({
        address: r.address ?? '',
        body: r.body ?? '',
        date: Number(r.date) || 0,
        type: Number(r.type) || 1,
      }))
      .filter((r) => r.address);
  } catch {
    return [];
  }
}

/** Opens the phone's SMS composer pre-filled with recipient and message text via ADB. */
export async function phoneSendSms(serial: string, address: string, body: string): Promise<void> {
  if (deskHelper) return void (await phoneOp(['compose', serial, address], 7000, body));
  const clean = address.replace(/[^\d+*#]/g, '');
  if (!clean) throw new Error('Enter a phone number.');
  await execAsync(
    'adb',
    ['-s', serial, 'shell', 'am', 'start', '-a', 'android.intent.action.SENDTO', '-d', `smsto:${clean}`, '--es', 'sms_body', shellQuote(body)],
    { timeout: 6000 },
  );
}

/** Runs a quick phone setting action over ADB (Wi-Fi, Bluetooth, DND, ringer, brightness, volume, screen). */
export async function phoneQuickSetting(serial: string, action: string): Promise<void> {
  if (deskHelper) return void (await phoneOp(['set', serial, action], 32_000));
  const map: Record<string, string[]> = {
    'wifi-on': ['svc', 'wifi', 'enable'],
    'wifi-off': ['svc', 'wifi', 'disable'],
    'bt-on': ['svc', 'bluetooth', 'enable'],
    'bt-off': ['svc', 'bluetooth', 'disable'],
    'dnd-on': ['cmd', 'notification', 'set_dnd', 'on'],
    'dnd-off': ['cmd', 'notification', 'set_dnd', 'off'],
    'ringer-normal': ['cmd', 'audio', 'set-ringer-mode', 'NORMAL'],
    'ringer-vibrate': ['cmd', 'audio', 'set-ringer-mode', 'VIBRATE'],
    'ringer-silent': ['cmd', 'audio', 'set-ringer-mode', 'SILENT'],
    'bright-low': ['settings', 'put', 'system', 'screen_brightness_mode', '0', ';', 'settings', 'put', 'system', 'screen_brightness', '40'],
    'bright-med': ['settings', 'put', 'system', 'screen_brightness_mode', '0', ';', 'settings', 'put', 'system', 'screen_brightness', '140'],
    'bright-high': ['settings', 'put', 'system', 'screen_brightness_mode', '0', ';', 'settings', 'put', 'system', 'screen_brightness', '245'],
    'bright-auto': ['settings', 'put', 'system', 'screen_brightness_mode', '1'],
    'vol-up': ['input', 'keyevent', '24'],
    'vol-down': ['input', 'keyevent', '25'],
    'vol-mute': ['input', 'keyevent', '164'],
    'power': ['input', 'keyevent', '26'],
  };
  const level = /^bright:(\d{1,5})$/.exec(action);
  const cmd = level ? ['settings', 'put', 'system', 'screen_brightness_mode', '0', ';', 'settings', 'put', 'system', 'screen_brightness', String(Math.min(16383, Number(level[1])))] : map[action];
  if (!cmd) throw new Error(`Unknown quick setting: ${action}`);
  const ringer = /^ringer-(normal|vibrate|silent)$/.exec(action)?.[1] as 'normal' | 'vibrate' | 'silent' | undefined;
  const { stdout, stderr } = await execAsync('adb', ['-s', serial, 'shell', ...cmd], { timeout: 6000 });
  const out = `${stdout}${stderr}`;
  if (ringer && /No shell command implementation|Unknown command/i.test(out)) {
    // Android 12 and older have no `cmd audio`: ask AudioService over binder instead.
    await setRingerOverBinder(serial, ringer);
    return;
  }
  // adb shell exits 0 even when the command on the phone failed: show its error.
  const failed = /No shell command implementation|Unknown command|Exception|Permission denial|not found/i.exec(out);
  if (failed) throw new Error(`The phone refused "${action}": ${out.trim().split('\n')[0]}`);
}

/**
 * IAudioService transaction codes (get/setRingerModeExternal, getRingerModeInternal) by Android SDK level,
 * read from the phone's framework.jar. Only levels whose `cmd audio` lacks set-ringer-mode are listed.
 */
const AUDIO_RINGER_CODES: Record<number, { get: number; getInternal: number; set: number }> = {
  31: { get: 36, getInternal: 37, set: 34 },
  32: { get: 36, getInternal: 37, set: 34 },
};
const RINGER_MODE = { silent: 0, vibrate: 1, normal: 2 } as const;

async function setRingerOverBinder(serial: string, mode: keyof typeof RINGER_MODE): Promise<void> {
  const sh = async (line: string) => (await execAsync('adb', ['-s', serial, 'shell', line], { timeout: 6000 })).stdout.trim();
  const sdk = Number(await sh('getprop ro.build.version.sdk'));
  const codes = AUDIO_RINGER_CODES[sdk];
  if (!codes) throw new Error(`Setting the ringer mode over ADB is not supported on this phone's Android version (SDK ${sdk}).`);
  const parcelInt = (out: string) => {
    const m = /Parcel\(\s*00000000\s+([0-9a-f]{8})/i.exec(out);
    return m?.[1] ? parseInt(m[1], 16) : undefined;
  };
  // Make sure the codes match this build before calling the setter: both getters answer a ringer mode
  // (0..2). (Settings' mode_ringer is written later, so it cannot be compared here.)
  const isMode = (v: number | undefined) => v !== undefined && v >= 0 && v <= 2;
  if (!isMode(parcelInt(await sh(`service call audio ${codes.get}`))) || !isMode(parcelInt(await sh(`service call audio ${codes.getInternal}`)))) {
    throw new Error('This phone\'s Android build does not match the known AudioService layout; the ringer mode was not changed.');
  }
  await sh(`service call audio ${codes.set} i32 ${RINGER_MODE[mode]} s16 com.android.shell`);
  if (parcelInt(await sh(`service call audio ${codes.get}`)) !== RINGER_MODE[mode]) {
    throw new Error('The phone did not change its ringer mode (Do Not Disturb may be blocking it).');
  }
}

/** The phone's quick settings now (Wi-Fi, Bluetooth, Do Not Disturb, ringer, brightness), for the switches. */
export async function phoneQuickState(serial: string): Promise<PhoneQuickState> {
  if (deskHelper) return phoneOp<PhoneQuickState>(['state', serial], 13_000);
  const { stdout } = await execAsync(
    'adb',
    ['-s', serial, 'shell', 'settings get global wifi_on; settings get global bluetooth_on; settings get global zen_mode; settings get global mode_ringer; settings get system screen_brightness; settings get system screen_brightness_mode; getprop gsm.sim.state; getprop ro.build.version.sdk'],
    { timeout: 6000 },
  );
  const [wifi, bt, zen, ringer, bright, auto, simState, sdk] = stdout.split('\n').map((l) => l.trim());
  const n = (x: string | undefined): number | undefined => (x && /^\d+$/.test(x) ? Number(x) : undefined);
  let ring = n(ringer);
  const codes = AUDIO_RINGER_CODES[n(sdk) ?? 0];
  if (codes) {
    // The mode the person picked (silent turns on Do Not Disturb and keeps "vibrate" in Settings).
    const { stdout: ext } = await execAsync('adb', ['-s', serial, 'shell', `service call audio ${codes.get}`], { timeout: 6000 }).catch(() => ({ stdout: '' }));
    const m = /Parcel\(\s*00000000\s+([0-9a-f]{8})/i.exec(ext);
    const mode = m?.[1] ? parseInt(m[1], 16) : NaN;
    if (mode >= 0 && mode <= 2) ring = mode;
  }
  return {
    wifi: n(wifi) !== undefined ? n(wifi)! > 0 : undefined,
    bluetooth: n(bt) !== undefined ? n(bt)! > 0 : undefined,
    dnd: n(zen) !== undefined ? n(zen)! > 0 : undefined,
    ringer: ring === 0 ? 'silent' : ring === 1 ? 'vibrate' : ring === 2 ? 'normal' : undefined,
    brightness: n(bright),
    autoBrightness: n(auto) !== undefined ? n(auto) === 1 : undefined,
    // "LOADED,ABSENT" on a dual-SIM phone; empty on a Wi-Fi-only tablet.
    sim: /LOADED|READY/.test(simState ?? ''),
  };
}

export function engineStatus(): EngineStatusView {
  const secondScreen = secondScreenStatus();
  const windows = deskWindows();
  return {
    androidDesk: windows.length > 0,
    deskCount: windows.length,
    windows,
    extendo: secondScreen.running,
    secondScreen,
  };
}

type AndroidNightMode = 'yes' | 'no' | 'auto' | 'custom' | 'custom_schedule' | 'custom_bedtime';
const themeSessions = new Map<string, { before: AndroidNightMode; applied: AndroidNightMode }>();
const themeOperations = new Map<string, Promise<boolean>>();
const pcNightMode = (): AndroidNightMode => nativeTheme.shouldUseDarkColors ? 'yes' : 'no';

async function phoneNightMode(serial: string, set?: AndroidNightMode): Promise<AndroidNightMode> {
  if (deskHelper) return (await phoneOp<{ mode: AndroidNightMode }>(['night', serial, ...(set ? [set] : [])], 8000)).mode;
  const { stdout } = await execAsync('adb', ['-s', serial, 'shell', 'cmd', 'uimode', 'night', ...(set ? [set] : [])], { timeout: 3500 });
  const mode = /Night mode:\s*(yes|no|auto|custom(?:_schedule|_bedtime)?)\s*$/m.exec(stdout)?.[1] as AndroidNightMode | undefined;
  const actual = mode ?? (set ? await phoneNightMode(serial) : undefined);
  if (!actual || (set && actual !== set)) throw new Error('Android rejected the theme change.');
  return actual;
}

/** An explicit session links one Android device's system theme to the PC. */
export async function deskThemeSync(serial: string, enabled?: boolean): Promise<boolean> {
  if (!/^[\w.:[\]-]{1,80}$/.test(serial)) throw new Error('Unknown phone.');
  if (session || (deskHelper && enabled)) return deskSession()!.call('theme', { serial, enabled });
  if (enabled === undefined) return themeSessions.has(serial);
  const prior = themeOperations.get(serial);
  const next = (prior ? prior.catch(() => false) : Promise.resolve(false)).then(async () => {
    const session = themeSessions.get(serial);
    if (!enabled) {
      if (session && await phoneNightMode(serial) === session.applied && session.before !== session.applied) {
        await phoneNightMode(serial, session.before);
      }
      themeSessions.delete(serial);
      return false;
    }
    const mode = pcNightMode();
    if (session?.applied === mode) return true;
    const before = session?.before ?? await phoneNightMode(serial);
    if (session || before !== mode) await phoneNightMode(serial, mode);
    themeSessions.set(serial, { before, applied: mode });
    return true;
  }).finally(() => {
    if (themeOperations.get(serial) === next) themeOperations.delete(serial);
  });
  themeOperations.set(serial, next);
  return next;
}

nativeTheme.on('updated', () => {
  if (session && !session.over) session.dark(nativeTheme.shouldUseDarkColors);
  for (const desk of desks.values()) writeDeskDock(desk);
  for (const serial of themeSessions.keys()) {
    void deskThemeSync(serial, true).catch(showDeskToolbarError);
  }
});

export async function disposeEngines(): Promise<void> {
  const quitting = session?.quit();
  if (!session) deskStopAll();
  extendoStop();
  await quitting;
  await legacyReleaseAll().catch(() => undefined);
  await Promise.allSettled([...new Set([...themeSessions.keys(), ...themeOperations.keys()])]
    .map((serial) => deskThemeSync(serial, false)));
}
