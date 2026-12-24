// Electron entry: the main window, the clipboard picker and the tray over one app controller.
// Security: isolated, sandboxed renderers that can only call the DesktopApi (every argument
// type-checked here); no navigation, no new windows.
import { app, BrowserWindow, clipboard, dialog, globalShortcut, ipcMain, Menu, nativeImage, Notification, shell, Tray, type IpcMainInvokeEvent } from 'electron';
import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { cpSync, existsSync, mkdirSync, statSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { createInterface } from 'node:readline';
import { basename, delimiter, isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import { configDir } from '@meshdrop/core/src/paths.ts';
import type { EngineOptions } from '@meshdrop/core/src/engine.ts';
import type { AppState, DeskLaunchOpts, GDriveUploadProgress, LinkCreateInput, ReachInput, ReceivedRecord, SendItemInput, Settings } from '../shared/api.ts';
import { AppController, type Platform } from './controller.ts';
import { setDeskHelper, deskApps, deskClose, deskGroupClose, deskGroupOpen, deskIcons, deskKey, deskLaunch, deskOrient, deskStopAll, deskThemeSync, disposeEngines, engineStatus, phoneCalls, phoneDial, phoneQuickSetting, phoneQuickState, phoneSendSms, phoneSms } from './engines.ts';
import { coreAsync, rustCoreAvailable } from '@meshdrop/core/src/rust-engine.ts';
import { autostartDir, gnomeShortcutCommands, installNautilusScript, parseStrList, READ_KEYBINDINGS, sendArgs, setAutostart, validBinding } from './desktop.ts';
import { HistoryStore } from './history.ts';
import { Laser, mediaPlatform, pcApps, remotePlatform } from './remote.ts';
import { gtkToAccelerator, parseFileNameW, printWin, savedShortcut, saveShortcut, winRemotePlatform, writeClipboardFilesWin } from './windows.ts';
import { setupPhones } from './phonesetup.ts';
import { pcAppFor, phoneAppsView } from './phone-app.ts';
import { onReplaced } from './selfupdate.ts';
import { HANDOFF_PORT, startHandoffServer } from './handoff.ts';
import { SettingsStore, defaultSettings } from './settings.ts';
import { bluezPlatform } from './bluetooth.ts';
import { GDriveManager } from './gdrive.ts';
import { CLIP_HELPER_ENV, ClipReader, runClipHelper } from './cliphelper.ts';
import { NetMan, run as nmRun } from './netman.ts';
import { loadAddons } from './addons.ts';
import { loadLangFile, setLangTable, t } from './i18n.ts';
import { extendoAction, extendoMonitors, extendoStart, extendoStop, secondScreenPair } from './second-screen.ts';
import { startWirelessAdbReconnect } from './wifi-adb.ts';
import { DebuggingPrompts } from './debugging-prompts.ts';
import { PhoneMedia, setPhoneSessionsHelper } from './phone-media.ts';
import { phoneKeyringSet, phoneLoginAutoSelectSet, phoneLoginCreate, phoneLoginForget, phoneLoginStatus } from './phone-login.ts';

const execFileP = promisify(execFile);
const TEST = process.env.MESHDROP_TEST === '1';
const WIN = process.platform === 'win32';
const APP_ID = 'io.github.hafijbge.meshdrop';
const HOME = process.env.MESHDROP_HOME ?? configDir();
const ICONS = join(__dirname, '../icons');
/** Set in the clipboard helper this app starts for itself on Linux (its Chromium profile dir). */
const CLIP_HELPER = process.env[CLIP_HELPER_ENV];
/** Linux: clipboard reads go through a helper process, so a slow clipboard owner never stalls this thread. */
const clipReader = process.platform === 'linux' && !CLIP_HELPER ? new ClipReader(ClipReader.self(join(HOME, 'clip-helper'))) : null;

// A stray rejected background promise is logged, not left to Node's default (which would end the app).
process.on('unhandledRejection', (e) => console.error('meshdrop: unhandled rejection:', e));

let win: BrowserWindow | null = null;
let picker: BrowserWindow | null = null;
let tray: Tray | null = null;
let controller: AppController | null = null;
let gdrive: GDriveManager | null = null;
let settings: SettingsStore | null = null;
let quitting = false;
let stopWirelessAdb: (() => void) | undefined;
let phoneMusicBridge: ChildProcess | undefined;
const phoneMedia = new PhoneMedia((session) => {
  phoneMusicBridge?.stdin?.write(JSON.stringify({ session }) + '\n');
});

/** MeshDrop's Rust desktop helper (camera sink, phone media player, wireless ADB discovery). */
function nativeHelper(): string {
  return join(app.isPackaged ? process.resourcesPath : join(app.getAppPath(), 'build'), 'meshdrop-helper');
}

function syncPhoneMusic(enabled: boolean): void {
  if (TEST || (process.platform !== 'linux' && !WIN)) return;
  if (!enabled) {
    phoneMedia.setEnabled(false);
    phoneMusicBridge?.stdin?.end();
    phoneMusicBridge?.kill();
    phoneMusicBridge = undefined;
    return;
  }
  if (process.platform === 'linux' && !phoneMusicBridge) {
    const root = app.isPackaged ? process.resourcesPath : join(app.getAppPath(), 'build');
    const helper = join(root, 'meshdrop-phone-media.py');
    // the Rust helper (meshdrop-helper phone-media) replaced the Python script; the script stays as a fallback
    const native = nativeHelper();
    if (existsSync(native) || existsSync(helper)) {
      const child = existsSync(native)
        ? spawn(native, ['phone-media'], { stdio: ['pipe', 'pipe', 'ignore'] })
        : spawn('python3', [helper], { stdio: ['pipe', 'pipe', 'ignore'] });
      phoneMusicBridge = child;
      const clear = () => { if (phoneMusicBridge === child) phoneMusicBridge = undefined; };
      child.on('error', clear);
      child.stdin.on('error', () => {});
      child.once('close', clear);
      createInterface({ input: child.stdout }).on('line', (line) => {
        if (phoneMusicBridge !== child) return;
        try {
          const { id, action } = JSON.parse(line) as { id: unknown; action: unknown };
          if (typeof id !== 'number' || !Number.isSafeInteger(id)) return;
          const reply = (ok: boolean) => { child.stdin.write(JSON.stringify({ id, ok }) + '\n'); };
          void phoneMedia.control(action).then(() => reply(true), () => reply(false));
        } catch {
          // A malformed line from the local bridge has no effect.
        }
      });
    }
  }
  phoneMedia.setEnabled(true);
}
const debuggingPrompts = new DebuggingPrompts(join(HOME, 'debugging-prompts.json'),
  async (id, reason) => ctl().appSend(id, { kind: 'desk-debugging-request', reason }));
/** MESHDROP_TEST only: what the next file picker returns (set by e2e through app.evaluate). */
let picked: string[] | null = null;

/** The command that starts this app (autostart, keyboard shortcut). */
function launchCommand(): string | string[] {
  return app.isPackaged ? process.execPath : [process.execPath, app.getAppPath()];
}

function makeWindow(opts: Electron.BrowserWindowConstructorOptions, hash?: string): BrowserWindow {
  const themedTitleBar = !hash && (process.platform === 'linux' || WIN);
  const w = new BrowserWindow({
    ...opts,
    ...(themedTitleBar ? {
      titleBarStyle: 'hidden',
      titleBarOverlay: { height: 36, color: '#ffffff', symbolColor: '#1e1b2e' },
    } as const : {}),
    show: false,
    icon: join(ICONS, 'icon.png'),
    autoHideMenuBar: true,
    webPreferences: {
      preload: join(__dirname, 'preload.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
    },
  });
  w.webContents.setWindowOpenHandler(({ url }) => {
    if (/^https:\/\//.test(url)) void shell.openExternal(url);
    return { action: 'deny' };
  });
  w.webContents.on('will-navigate', (e) => e.preventDefault());
  if (!TEST)
    w.once('ready-to-show', () => {
      // the main window opens maximized; the clipboard picker keeps its small size
      if (!hash && w.isMaximizable()) w.maximize();
      w.show();
    });
  // under MESHDROP_TEST the window says so (?test=1): the first-start setup screen stays away in e2e
  const query = { ...(TEST ? { test: '1' } : {}), ...(themedTitleBar ? { titlebar: '1' } : {}) };
  void w.loadFile(join(__dirname, '../renderer/index.html'), { ...(hash ? { hash } : {}), query });
  return w;
}

function showMain(): void {
  if (win && !win.isDestroyed()) {
    if (!TEST) win.show();
    win.focus();
    return;
  }
  win = makeWindow({ width: 980, height: 680, minWidth: 720, minHeight: 520, title: 'Reefora Drop' });
  win.on('close', (e) => {
    // Closed to the tray: the window hides and MeshDrop keeps receiving.
    if (!quitting && tray && settings?.get().closeToTray) {
      e.preventDefault();
      win?.hide();
    }
  });
  win.on('closed', () => {
    win = null;
  });
}

/** The small always-on-top clipboard sender (GNOME/Wayland lets only a focused window read the clipboard). */
function showPicker(): void {
  if (picker && !picker.isDestroyed()) {
    if (!TEST) picker.show();
    picker.focus();
    return;
  }
  picker = makeWindow({ width: 380, height: 460, title: t('Send clipboard'), alwaysOnTop: true, resizable: false, minimizable: false, maximizable: false, skipTaskbar: true }, 'picker');
  picker.on('closed', () => {
    picker = null;
  });
}

function quit(): void {
  quitting = true;
  app.quit();
}

function rebuildTray(): void {
  if (!tray) return;
  let st: AppState | null = null;
  try {
    st = controller?.state() ?? null;
  } catch {
    /* still starting */
  }
  const receiving = controller?.receiving ?? true;
  tray.setContextMenu(
    Menu.buildFromTemplate([
      { label: t('Open Reefora Drop'), click: showMain },
      { label: t('Send clipboard…'), click: showPicker },
      { type: 'separator' },
      {
        label: receiving ? t('Pause receiving') : t('Resume receiving'),
        enabled: st?.mode === 'serving' && st.error === undefined,
        click: () => void controller?.setReceiving(!receiving).finally(rebuildTray),
      },
      ...(st?.settings.kvm && st.settings.kvm.targets.some((x) => x.side !== 'off')
        ? [
            {
              label: t('Share my mouse and keyboard with phones'),
              type: 'checkbox' as const,
              checked: st.settings.kvm.on,
              click: () => {
                const kvm = st?.settings.kvm;
                if (kvm) void controller?.setSettings({ kvm: { ...kvm, on: !kvm.on } }).catch(() => undefined).finally(rebuildTray);
              },
            },
          ]
        : []),
      { type: 'separator' },
      { label: t('Quit'), click: quit },
    ]),
  );
}

function createTray(): void {
  try {
    tray = new Tray(nativeImage.createFromPath(join(ICONS, 'tray.png')));
    tray.setToolTip('Reefora Drop');
    tray.on('click', showMain);
    rebuildTray();
  } catch {
    tray = null; // no tray on this desktop: closing the window quits
  }
}

const IMAGE_EXT = /\.(png|jpe?g|webp|gif|bmp)$/i;
const MAX_THUMB_SOURCE = 60 * 1024 * 1024;

/**
 * An image: scaled down here. Anything else (videos): the freedesktop thumbnail cache the file
 * manager fills (~/.cache/thumbnails), else what the OS gives (macOS/Windows), else null.
 */
async function thumbnailOf(p: string): Promise<string | null> {
  const small = (img: Electron.NativeImage) => (img.isEmpty() ? null : img.resize({ width: Math.min(192, img.getSize().width), quality: 'good' }).toDataURL());
  if (IMAGE_EXT.test(p) && statSync(p).size <= MAX_THUMB_SOURCE) return small(nativeImage.createFromPath(p));
  const md5 = createHash('md5').update(pathToFileURL(p).href).digest('hex');
  const cache = join(process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'thumbnails');
  for (const size of ['large', 'normal', 'x-large']) {
    const t = join(cache, size, `${md5}.png`);
    if (existsSync(t)) return small(nativeImage.createFromPath(t));
  }
  if (process.platform === 'linux') return null;
  return small(await nativeImage.createThumbnailFromPath(p, { width: 192, height: 192 }));
}

/** Notifications that can still be clicked: one that nothing refers to is cleaned up, and a click on it is lost. */
const shown = new Set<Notification>();
const MAX_SHOWN = 100;

function showNote(o: Electron.NotificationConstructorOptions, onClick: () => void): Notification {
  const n = new Notification({ icon: join(ICONS, 'icon.png'), ...o });
  shown.add(n);
  for (const old of shown) {
    if (shown.size <= MAX_SHOWN) break;
    shown.delete(old);
  }
  n.on('click', () => {
    shown.delete(n);
    onClick();
  });
  n.on('close', () => shown.delete(n));
  n.show();
  return n;
}

const platform: Platform = {
  notify(title, body, onClick) {
    if (!Notification.isSupported()) return;
    showNote({ title, body }, onClick ?? showMain); // a plain notification opens Reefora Drop ("open Reefora Drop to accept")
  },
  notifyCall(title, body, onClick) {
    if (!Notification.isSupported()) return () => {};
    // critical and never: a banner that goes away after some seconds is too short for a call
    const n = showNote({ title, body, urgency: 'critical', timeoutType: 'never' }, onClick ?? showMain);
    return () => n.close();
  },
  openPhoneApp(label) {
    const to = pcAppFor(label, WIN ? [] : pcApps(), ctl().state().settings.phoneBrowsers);
    if (!to) return showMain();
    const web = pcAppFor(label, []) as { url: string };
    const inBrowser = () => void shell.openExternal(web.url);
    if (!('id' in to)) return inBrowser();
    const child = spawn('gtk-launch', to.url ? [to.id, to.url] : [to.id], { detached: true, stdio: 'ignore' });
    child.on('error', inBrowser);
    child.unref();
  },
  // Linux: through the helper's X11 clipboard (cliphelper.ts), since GNOME Wayland drops a write
  // from MeshDrop while its window is not focused; in-process if the helper cannot do it.
  writeClipboard: (text) => {
    if (clipReader?.usable) void clipReader.writeText(text).catch(() => clipboard.writeText(text));
    else clipboard.writeText(text);
  },
  readClipboard: () => (clipReader?.usable ? clipReader.text() : clipboard.readText()),
  readClipboardFiles: async () => {
    if (WIN) {
      // Explorer's Copy: FileNameW names the first file (Electron cannot read the full CF_HDROP list)
      return parseFileNameW(clipboard.readBuffer('FileNameW')).filter((p) => {
        try {
          return statSync(p).isFile();
        } catch {
          return false;
        }
      });
    }
    // availableFormats() does not list these on Linux, but readBuffer finds them (empty when absent).
    for (const f of ['x-special/gnome-copied-files', 'text/uri-list']) {
      const out: string[] = [];
      const buf = clipReader?.usable ? await clipReader.buffer(f) : clipboard.readBuffer(f);
      for (const line of buf.toString('utf8').split(/\r?\n/)) {
        if (!line.startsWith('file://')) continue;
        try {
          const p = fileURLToPath(line.trim());
          if (statSync(p).isFile()) out.push(p);
        } catch {
          /* not a local file */
        }
      }
      if (out.length > 0) return out;
    }
    return [];
  },
  readClipboardImage: async () => {
    if (clipReader?.usable) {
      const key = await clipReader.image();
      return key === null ? null : { key, png: () => clipReader.png(key) };
    }
    if (!clipboard.availableFormats().some((f) => f.startsWith('image/'))) return null;
    const img = clipboard.readImage();
    if (img.isEmpty()) return null;
    return { key: createHash('sha1').update(img.toBitmap()).digest('hex'), png: () => img.toPNG() };
  },
  writeClipboardFiles: async (paths) => {
    if (clipReader?.usable) {
      try {
        if (paths.length === 1 && IMAGE_EXT.test(paths[0]!) && (await clipReader.writeImage(paths[0]!)) === true) return;
        await clipReader.writeBuffer('x-special/gnome-copied-files', Buffer.from(['copy', ...paths.map((p) => pathToFileURL(p).href)].join('\n')));
        return;
      } catch {
        /* the helper failed: write in-process below */
      }
    }
    if (paths.length === 1 && IMAGE_EXT.test(paths[0]!)) {
      const img = nativeImage.createFromPath(paths[0]!);
      if (!img.isEmpty()) {
        clipboard.writeImage(img);
        return;
      }
    }
    if (WIN) return writeClipboardFilesWin(paths);
    // What GNOME Files (and most Linux file managers) paste as files.
    clipboard.writeBuffer('x-special/gnome-copied-files', Buffer.from(['copy', ...paths.map((p) => pathToFileURL(p).href)].join('\n')));
  },
  async openPath(p) {
    const err = await shell.openPath(p);
    if (err) throw new Error(err);
  },
  revealPath: (p) => shell.showItemInFolder(p),
  thumbnail: thumbnailOf,
  ...(WIN
    ? winRemotePlatform({
        // packaged: resources/meshdrop-input.ps1; from the source tree: build/
        script: app.isPackaged ? join(process.resourcesPath, 'meshdrop-input.ps1') : join(__dirname, '../../build/meshdrop-input.ps1'),
        inbox: () => ctl().state().settings.inbox,
        openUrl: (u) => shell.openExternal(u),
        openPath: async (p) => {
          const err = await shell.openPath(p);
          if (err) throw new Error(err);
        },
        laser: (() => {
          const l = new Laser();
          return (x: number, y: number, on: boolean) => l.show(x, y, on);
        })(),
      })
    : remotePlatform({
        home: HOME,
        // packaged: resources/meshdrop-input.py; from the source tree: build/
        script: app.isPackaged ? join(process.resourcesPath, 'meshdrop-input.py') : join(__dirname, '../../build/meshdrop-input.py'),
        helper: nativeHelper(),
        inbox: () => ctl().state().settings.inbox,
        openUrl: (u) => shell.openExternal(u),
      })),
  // sound, camera and microphone go through PipeWire: Linux only for now (absent: the UI says so)
  ...(WIN ? {} : mediaPlatform(nativeHelper())),
  // shared keyboard and mouse: reads /dev/input (Linux; packaged: resources/meshdrop-evdev.py)
  ...(WIN || TEST ? {} : { kvmCaptureScript: app.isPackaged ? join(process.resourcesPath, 'meshdrop-evdev.py') : join(__dirname, '../../build/meshdrop-evdev.py'), kvmCaptureHelper: nativeHelper(), nativeHelper: nativeHelper() }),
  openWindow: (url) => {
    // the watch-party player: an ordinary web page in its own window (no app powers)
    const w = new BrowserWindow({ width: 1280, height: 800, title: t('Watch party'), autoHideMenuBar: true, webPreferences: { contextIsolation: true, sandbox: true, nodeIntegration: false } });
    w.webContents.setWindowOpenHandler(({ url: u }) => {
      if (/^https:\/\//.test(u)) void shell.openExternal(u);
      return { action: 'deny' };
    });
    void w.loadURL(url);
  },
  extensionDir: async () => {
    // copied into Documents (where App Hub keeps it up to date too): a snap browser (Brave, Opera)
    // can read it there, not under /opt
    const src = app.isPackaged ? join(process.resourcesPath, 'browser-extension') : join(__dirname, '../../../browser-extension');
    const dest = join(app.getPath('documents'), 'MeshDrop Browser Extension');
    cpSync(src, dest, { recursive: true, force: true });
    return dest;
  },
  print: async (p) => {
    // received files are absolute paths in the inbox (never an option to lp)
    if (WIN) return isAbsolute(p) ? printWin(p) : Promise.reject(new Error('bad path'));
    if (!p.startsWith('/')) throw new Error('bad path');
    await execFileP('lp', [p], { timeout: 30_000 });
  },
};

// ---- IPC: argument checks -------------------------------------------------------------------------

class ArgError extends Error {}
const str = (x: unknown, max = 4096): string => {
  if (typeof x !== 'string' || x.length > max) throw new ArgError('invalid argument');
  return x;
};
const int = (x: unknown): number => {
  if (!Number.isInteger(x)) throw new ArgError('invalid argument');
  return x as number;
};
const strs = (x: unknown, max = 256): string[] => {
  if (!Array.isArray(x) || x.length > max) throw new ArgError('invalid argument');
  return x.map((s) => str(s));
};
const targets = (x: unknown): string[] | 'all' => (x === 'all' ? 'all' : strs(x));
const items = (x: unknown): SendItemInput[] => {
  if (!Array.isArray(x) || x.length === 0 || x.length > 10_000) throw new ArgError('invalid argument');
  return x.map((it: unknown): SendItemInput => {
    const o = (typeof it === 'object' && it !== null ? it : {}) as Record<string, unknown>;
    if (o.kind === 'text') return { kind: 'text', text: str(o.text, 1024 * 1024) };
    if (o.kind === 'file' || o.kind === 'dir') return { kind: o.kind, path: str(o.path) };
    throw new ArgError('invalid argument');
  });
};
const sendOpts = (x: unknown): { burn?: boolean; print?: boolean; at?: number } => {
  if (x === undefined || x === null) return {};
  if (typeof x !== 'object' || Array.isArray(x)) throw new ArgError('invalid options');
  const o = x as Record<string, unknown>;
  if (o.at !== undefined && (typeof o.at !== 'number' || !Number.isFinite(o.at))) throw new ArgError('invalid time');
  return { ...(o.burn === true ? { burn: true } : {}), ...(o.print === true ? { print: true } : {}), ...(typeof o.at === 'number' ? { at: o.at } : {}) };
};
const SETTING_TYPES: Record<keyof Settings, 'string' | 'number' | 'boolean' | 'string[]' | 'links' | 'kvm' | null> = {
  alias: 'string', inbox: 'string', port: 'number', discovery: 'boolean', autostart: 'boolean',
  startHidden: 'boolean', closeToTray: 'boolean', clipboardReceive: 'boolean', clipboardSync: 'boolean', notifications: 'boolean',
  guestMinutes: 'number', remoteFrom: 'string[]', openLinks: 'boolean', shareFiles: 'boolean', phoneNotifications: 'boolean', phoneBrowsers: 'links', notifyTo: null, rustEngine: null,
  printFromDevices: 'boolean', sortInbox: 'boolean', sendReceipts: 'boolean', countDevice: 'boolean', cleanupDays: 'number',
  bluetooth: 'boolean', allBluetooth: 'boolean', deviceLinks: 'links', tetherNoData: 'boolean', btSoundKbps: 'number', audioTransport: 'string', audioQos: 'boolean', kvm: 'kvm',
  webcam: 'kvm', phoneMic: 'kvm', phoneMusic: 'boolean',
};
const settingsPatch = (x: unknown): Partial<Settings> => {
  if (typeof x !== 'object' || x === null || Array.isArray(x)) throw new ArgError('invalid argument');
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(x)) {
    const t = SETTING_TYPES[k as keyof Settings];
    if (t === 'string[]') {
      out[k] = strs(v, 64);
      continue;
    }
    if (t === 'kvm') {
      if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new ArgError(`invalid setting ${k}`);
      out[k] = JSON.parse(JSON.stringify(v)) as unknown; // a plain copy; the settings store checks every field
      continue;
    }
    if (t === 'links') {
      if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new ArgError(`invalid setting ${k}`);
      out[k] = { ...v }; // ids and modes are checked by the settings store
      continue;
    }
    if (t === undefined || t === null || typeof v !== t) throw new ArgError(`invalid setting ${k}`);
    out[k] = v;
  }
  return out as Partial<Settings>;
};

const linkInput = (x: unknown): LinkCreateInput => {
  if (typeof x !== 'object' || x === null || Array.isArray(x)) throw new ArgError('invalid argument');
  const o = x as Record<string, unknown>;
  const days = o.days;
  if (typeof days !== 'number' || !Number.isFinite(days) || days < 1 / 24 || days > 30) throw new ArgError('invalid link length');
  const max = o.maxDownloads;
  if (max !== undefined && (typeof max !== 'number' || !Number.isInteger(max) || max < 1 || max > 1000)) throw new ArgError('invalid download limit');
  return {
    files: strs(o.files, 1000), days, allowUploads: o.allowUploads === true, autoAccept: o.allowUploads === true && o.autoAccept === true,
    ...(o.text !== undefined ? { text: str(o.text, 65536) } : {}),
    ...(o.password !== undefined && o.password !== '' ? { password: str(o.password, 1024) } : {}),
    ...(max !== undefined ? { maxDownloads: max as number } : {}),
  };
};

const reachInput = (x: unknown): ReachInput => {
  if (typeof x !== 'object' || x === null || Array.isArray(x)) throw new ArgError('invalid argument');
  const o = x as Record<string, unknown>;
  if (!['off', 'tailscale', 'cloudflare', 'port-forward'].includes(o.mode as string)) throw new ArgError('invalid mode');
  return {
    mode: o.mode as ReachInput['mode'],
    ...(o.cloudflareHost !== undefined ? { cloudflareHost: str(o.cloudflareHost, 253) } : {}),
    ...(o.duckdnsDomain !== undefined ? { duckdnsDomain: str(o.duckdnsDomain, 80) } : {}),
    ...(o.duckdnsToken !== undefined && o.duckdnsToken !== '' ? { duckdnsToken: str(o.duckdnsToken, 64) } : {}),
    ...(o.mapping === 'manual' || o.mapping === 'auto' ? { mapping: o.mapping } : {}),
  };
};

/** Windows: the "send clipboard" shortcut, held by this process (replaces the one held before). */
function registerWinShortcut(binding: string, strict: boolean): void {
  const accel = gtkToAccelerator(binding);
  globalShortcut.unregisterAll();
  if (!globalShortcut.register(accel, showPicker) && strict) throw new Error(`${accel} is already used by another app. Try another shortcut.`);
}

function ctl(): AppController {
  if (!controller) throw new Error('Reefora Drop is still starting');
  return controller;
}

/** Android Desk and Second screen options are handled in the main process. */

/** Android Desk launch options from the renderer, checked field by field. */
function deskOpts(o: unknown): DeskLaunchOpts {
  const v = (o ?? {}) as Record<string, unknown>;
  const s = (x: unknown, n: number): string | undefined => (typeof x === 'string' ? x.slice(0, n) : undefined);
  const mode = v.mode === 'desktop' || v.mode === 'mirror' || v.mode === 'app' || v.mode === 'group' ? v.mode : 'mirror';
  const num = (x: unknown): number | undefined => (typeof x === 'number' && Number.isFinite(x) ? x : undefined);
  const out: DeskLaunchOpts = { serial: str(v.serial, 80), mode };
  const pkg = s(v.pkg, 200), label = s(v.label, 80), resolution = s(v.resolution, 20), appSize = s(v.appSize, 20), fps = num(v.fps), bitrate = num(v.bitrate);
  if (pkg) out.pkg = pkg;
  const deviceLabel = s(v.deviceLabel, 80)?.replace(/[\x00-\x1f\x7f]/g, ' ').trim();
  if (deviceLabel) out.deviceLabel = deviceLabel;
  if (label) out.label = label;
  if (resolution) out.resolution = resolution;
  if (appSize) out.appSize = appSize;
  if (fps) out.fps = fps;
  if (bitrate) out.bitrate = bitrate;
  out.audio = v.audio === true;
  out.turnScreenOff = v.turnScreenOff === true;
  out.stayAwake = v.stayAwake === true;
  out.keepAppOnClose = v.keepAppOnClose === true;
  if (v.videoCodec === 'auto' || v.videoCodec === 'h264' || v.videoCodec === 'h265') out.videoCodec = v.videoCodec;
  if (v.displayQuality === 'auto' || v.displayQuality === '720p' || v.displayQuality === '1080p') out.displayQuality = v.displayQuality;
  return out;
}

/** The window an IPC call came from (dialogs attach to it). */
const owner = (e: IpcMainInvokeEvent): BrowserWindow => BrowserWindow.fromWebContents(e.sender)!;

function wireIpc(): void {
  const handle = (name: string, fn: (e: IpcMainInvokeEvent, ...args: unknown[]) => unknown) => {
    ipcMain.handle(`meshdrop:${name}`, (e: IpcMainInvokeEvent, ...args: unknown[]) => {
      const ours = [win, picker].some((w) => w && !w.isDestroyed() && e.sender === w.webContents);
      if (!ours) throw new Error('unknown sender');
      return fn(e, ...args);
    });
  };
  handle('getState', (_e) => ctl().state());
  handle('phoneLoginStatus', () => phoneLoginStatus());
  handle('phoneLoginAutoSelectSet', (event, enabled) => {
    if (event.sender !== win?.webContents || TEST || typeof enabled !== 'boolean') throw new ArgError('Open Phone sign-in in the main window.');
    return phoneLoginAutoSelectSet(enabled);
  });
  handle('phoneKeyringSet', (event, enabled) => {
    if (event.sender !== win?.webContents || TEST || typeof enabled !== 'boolean') throw new ArgError('Open Phone sign-in in the main window.');
    return phoneKeyringSet(enabled);
  });
  handle('phoneLoginCreate', (event) => {
    if (event.sender !== win?.webContents || TEST) throw new Error('Open Phone sign-in in the main window.');
    return phoneLoginCreate();
  });
  handle('phoneLoginForget', (event) => {
    if (event.sender !== win?.webContents || TEST) throw new Error('Open Phone sign-in in the main window.');
    return phoneLoginForget();
  });
  handle('systemAccentColor', async () => {
    const GNOME_MAP: Record<string, { light: string; dark: string; c1: string; c2: string; c3: string }> = {
      red: { light: '#dc2626', dark: '#f87171', c1: '#ef4444', c2: '#dc2626', c3: '#f97316' },
      orange: { light: '#e95420', dark: '#fb923c', c1: '#f97316', c2: '#e95420', c3: '#f59e0b' },
      blue: { light: '#2563eb', dark: '#60a5fa', c1: '#3b82f6', c2: '#2563eb', c3: '#06b6d4' },
      teal: { light: '#0d9488', dark: '#2dd4bf', c1: '#14b8a6', c2: '#0d9488', c3: '#06b6d4' },
      green: { light: '#16a34a', dark: '#4ade80', c1: '#22c55e', c2: '#16a34a', c3: '#10b981' },
      yellow: { light: '#ca8a04', dark: '#facc15', c1: '#eab308', c2: '#ca8a04', c3: '#f59e0b' },
      bark: { light: '#78716c', dark: '#a8a29e', c1: '#78716c', c2: '#57534e', c3: '#a8a29e' },
      sage: { light: '#4d7c0f', dark: '#a3e635', c1: '#65a30d', c2: '#4d7c0f', c3: '#16a34a' },
      olive: { light: '#65a30d', dark: '#bef264', c1: '#84cc16', c2: '#65a30d', c3: '#4d7c0f' },
      viridian: { light: '#059669', dark: '#34d399', c1: '#10b981', c2: '#059669', c3: '#0d9488' },
      prussiangreen: { light: '#0f766e', dark: '#2dd4bf', c1: '#14b8a6', c2: '#0f766e', c3: '#0e7490' },
      purple: { light: '#7c3aed', dark: '#a78bfa', c1: '#8b5cf6', c2: '#7c3aed', c3: '#a855f7' },
      magenta: { light: '#db2777', dark: '#f472b6', c1: '#ec4899', c2: '#db2777', c3: '#a855f7' },
      pink: { light: '#db2777', dark: '#f472b6', c1: '#ec4899', c2: '#db2777', c3: '#f43f5e' },
      slate: { light: '#475569', dark: '#94a3b8', c1: '#64748b', c2: '#475569', c3: '#334155' },
    };
    if (process.platform === 'linux') {
      try {
        const { execFileSync } = await import('node:child_process');
        let raw = '';
        try {
          raw = execFileSync('gsettings', ['get', 'org.gnome.desktop.interface', 'accent-color'], { encoding: 'utf8', timeout: 1000 }).trim().replace(/^'|'$/g, '').toLowerCase();
        } catch {
          raw = '';
        }
        if (!raw || !GNOME_MAP[raw]) {
          try {
            const gtk = execFileSync('gsettings', ['get', 'org.gnome.desktop.interface', 'gtk-theme'], { encoding: 'utf8', timeout: 1000 }).trim().replace(/^'|'$/g, '').toLowerCase();
            const m = gtk.match(/yaru-([a-z]+)/);
            if (m && GNOME_MAP[m[1]]) raw = m[1];
          } catch {
            // ignore
          }
        }
        const entry = GNOME_MAP[raw] ?? GNOME_MAP.orange;
        return { name: raw || 'orange', ...entry };
      } catch {
        return null;
      }
    }
    try {
      const { systemPreferences } = await import('electron');
      if (typeof systemPreferences.getAccentColor === 'function') {
        const hex = systemPreferences.getAccentColor().slice(0, 6);
        if (/^[0-9a-f]{6}$/i.test(hex)) {
          const c = `#${hex}`;
          return { name: 'system', light: c, dark: c, c1: c, c2: c, c3: c };
        }
      }
    } catch {
      // ignore
    }
    return null;
  });
  handle('setTitleBarColors', (event, color, symbolColor) => {
    if (event.sender !== win?.webContents || (process.platform !== 'linux' && !WIN)) return;
    const hex = (value: unknown): string => {
      if (typeof value !== 'string' || !/^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i.test(value)) {
        throw new ArgError('Invalid title bar colors');
      }
      return value.length === 4 ? '#' + value.slice(1).replace(/./g, (digit) => digit.repeat(2)) : value;
    };
    win.setTitleBarOverlay({ color: hex(color), symbolColor: hex(symbolColor) });
  });
  handle('setLang', (_e, table) => {
    setLangTable(table);
    rebuildTray();
  });
  handle('pickFiles', async (e) => {
    if (TEST && picked) {
      const p = picked;
      picked = null;
      return p;
    }
    const r = await dialog.showOpenDialog(owner(e), { properties: ['openFile', 'multiSelections'] });
    return r.canceled ? [] : r.filePaths;
  });
  handle('pickFolder', async (e) => {
    const r = await dialog.showOpenDialog(owner(e), { properties: ['openDirectory'] });
    return r.canceled ? null : (r.filePaths[0] ?? null);
  });
  handle('pickSavePath', async (e, name) => {
    const r = await dialog.showSaveDialog(owner(e), { defaultPath: str(name, 255) });
    return r.canceled ? null : (r.filePath ?? null);
  });
  handle('pickOpenPath', async (e) => {
    const r = await dialog.showOpenDialog(owner(e), { properties: ['openFile'] });
    return r.canceled ? null : (r.filePaths[0] ?? null);
  });
  handle('send', (_e, t, i, o) => ctl().send(targets(t), items(i), sendOpts(o)));
  handle('scheduleCancel', (_e, id) => ctl().scheduleCancel(str(id, 64)));
  handle('roomStart', (_e, m, t) => ctl().roomStart(int(m), str(t, 80)));
  handle('roomEnd', () => ctl().roomEnd());
  handle('roomPost', (_e, ps) => ctl().roomPost(strs(ps, 100)));
  handle('roomSave', (_e, id) => ctl().roomSave(str(id, 32)));
  handle('saveBlob', (_e, name, b64) => {
    // a voice note recorded in the window: saved under the config folder, then sent like any file
    const n = str(name, 100).replace(/[^A-Za-z0-9._ -]/g, '_');
    if (!/^[A-Za-z0-9][A-Za-z0-9._ -]*$/.test(n)) throw new ArgError('invalid name');
    const data = Buffer.from(str(b64, 40 * 1024 * 1024), 'base64');
    const dir = join(HOME, 'voice-notes');
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    const p = join(dir, n);
    writeFileSync(p, data, { mode: 0o600 });
    return p;
  });
  handle('sendClipboard', (_e, t) => ctl().sendClipboard(targets(t)));
  handle('resumeOutbox', (_e) => ctl().resumeOutbox());
  handle('removeOutbox', (_e, id) => ctl().removeOutbox(str(id, 128)));
  handle('pairProbe', (_e, h, p) => ctl().pairProbe(str(h, 255), int(p)));
  handle('appSend', (_e, id, msg) => {
    if (typeof msg !== 'object' || msg === null || Array.isArray(msg) || JSON.stringify(msg).length > 200_000) throw new ArgError('invalid message');
    return ctl().appSend(str(id, 64), msg as Record<string, unknown>);
  });
  handle('ringStop', () => ctl().ringStop());
  handle('kvmPair', (_e, hp, code) => ctl().kvmPair(str(hp, 80), str(code, 6)));
  handle('kvmQrStart', () => ctl().kvmQrStart());
  handle('kvmQrStop', () => ctl().kvmQrStop());
  handle('kvmAdbRefresh', () => ctl().kvmAdbRefresh());
  handle('requestDebuggingFeature', (_e, feature) => {
    if (feature !== 'desk' && feature !== 'mirror' && feature !== 'keyboard') throw new ArgError('unknown debugging feature');
    debuggingPrompts.request(feature);
  });
  handle('kvmRelease', () => ctl().kvmRelease());
  handle('kvmDirect', (_e, on) => ctl().kvmDirect(on === true));
  handle('kvmRecordHotkey', () => ctl().kvmRecordHotkey());
  handle('handoffSend', (_e, id) => ctl().handoffSend(str(id, 64)).then(() => undefined));
  handle('handoffExtension', () => ctl().handoffExtension());
  handle('watchCreate', (_e, n) => ctl().watchCreate(str(n, 60)));
  handle('watchResolve', (_e, c) => ctl().watchResolve(str(c, 10)));
  handle('watchOpen', (_e, u) => ctl().watchOpen(str(u, 2048)));
  handle('watchEnd', (_e, c) => ctl().watchEnd(str(c, 6)));
  handle('watchPlayLocal', (_e, c, p) => ctl().watchPlayLocal(str(c, 6), str(p)));
  handle('setupPhones', () => setupPhones('adb', nativeHelper()));
  handle('installTimestamp', () => {
    if (!app.isPackaged) return null;
    try {
      const file = statSync(join(process.resourcesPath, 'app.asar'));
      return process.platform === 'win32' ? Math.max(file.birthtimeMs, file.ctimeMs) : file.ctimeMs;
    } catch {
      return null;
    }
  });
  handle('phoneMediaState', () => phoneMedia.view());
  handle('phoneMediaViews', () => phoneMedia.views());
  handle('phoneMediaControl', (_e, action, serial) => phoneMedia.control(action, serial === undefined ? undefined : str(serial, 80)));
  // Android Desk's adb side in Rust (meshdrop-helper android-desk); the TypeScript path without it
  if (!WIN && !TEST) {
    setDeskHelper(nativeHelper());
    setPhoneSessionsHelper(nativeHelper());
  }
  handle('deskApps', (_e, serial) => deskApps(str(serial, 80)));
  handle('deskIcons', (_e, serial, pkgs, fetch) => deskIcons(str(serial, 80), Array.isArray(pkgs) ? pkgs.filter((p): p is string => typeof p === 'string').slice(0, 600) : [], fetch !== false));
  handle('deskLaunch', (_e, opts) => deskLaunch(deskOpts(opts)));
  handle('deskGroupOpen', (_e, opts) => {
    const o = deskOpts(opts);
    if (!o.pkg) throw new ArgError('no app');
    return deskGroupOpen({ ...o, pkg: o.pkg });
  });
  handle('deskGroupClose', (_e, id, pkg) => deskGroupClose(Number(id), str(pkg, 200)));
  handle('deskClose', (_e, id) => deskClose(Number(id)));
  handle('deskOrient', (_e, id, orient) => deskOrient(Number(id), orient === 'portrait' ? 'portrait' : 'landscape'));
  handle('deskStopAll', () => deskStopAll());
  handle('deskThemeSync', (_e, serial, enabled) => {
    if (enabled !== undefined && typeof enabled !== 'boolean') throw new ArgError('invalid theme setting');
    return deskThemeSync(str(serial, 80), enabled);
  });
  handle('deskKey', (_e, serial, kc, display) => deskKey(str(serial, 80), Number(kc), display === undefined ? undefined : Number(display)));
  // "mesh:<deviceId>": the phone has no adb, so MeshDrop on it answers (its SMS / Phone permission)
  const viaMesh = (s: string): string | null => (s.startsWith('mesh:') ? s.slice(5) : null);
  handle('phoneCalls', async (_e, serial) => {
    const s = str(serial, 200);
    const id = viaMesh(s);
    return id ? ((await ctl().phoneMesh(id, { op: 'calls' })).items ?? []) : phoneCalls(s);
  });
  handle('phoneDial', async (_e, serial, num) => {
    const s = str(serial, 200);
    const id = viaMesh(s);
    if (id) await ctl().phoneMesh(id, { op: 'dial', to: str(num, 40) });
    else await phoneDial(s, str(num, 40));
  });
  handle('phoneSms', async (_e, serial) => {
    const s = str(serial, 200);
    const id = viaMesh(s);
    return id ? ((await ctl().phoneMesh(id, { op: 'sms' })).items ?? []) : phoneSms(s);
  });
  handle('phoneSendSms', async (_e, serial, addr, body) => {
    const s = str(serial, 200);
    const id = viaMesh(s);
    if (id) await ctl().phoneMesh(id, { op: 'sendSms', to: str(addr, 40), text: str(body, 2000) });
    else await phoneSendSms(s, str(addr, 40), str(body, 2000));
  });
  handle('phoneQuickState', (_e, serial) => phoneQuickState(str(serial, 80)));
  handle('phoneQuickSetting', async (_e, serial, action) => {
    const target = str(serial, 80);
    if (action === 'shot') {
      const { stdout } = await execFileP('adb', ['-s', target, 'exec-out', 'screencap', '-p'], {
        encoding: 'buffer', timeout: 20_000, maxBuffer: 24 * 1024 * 1024,
      });
      const screenshot = nativeImage.createFromBuffer(stdout);
      if (screenshot.isEmpty()) throw new Error('Android did not return a screenshot.');
      clipboard.writeImage(screenshot);
      return;
    }
    return phoneQuickSetting(target, str(action, 32));
  });
  handle('extendoMonitors', () => extendoMonitors());
  handle('extendoStart', (_e, opts) => extendoStart(HOME, (opts ?? {}) as Parameters<typeof extendoStart>[1]));
  handle('secondScreenPair', (_e, id, decision) => {
    if (decision !== 'allow-once' && decision !== 'always-allow' && decision !== 'deny') {
      throw new Error('Invalid second-screen pairing decision.');
    }
    secondScreenPair(str(id, 128), decision);
  });
  handle('extendoStop', () => extendoStop());
  handle('extendoAction', (_e, a) => extendoAction(a === 'disconnect' ? 'disconnect' : 'toggle-mode'));
  handle('engineStatus', () => engineStatus());
  handle('streamStop', (_e, id) => ctl().streamStop(str(id, 64)));
  handle('streamStart', (_e, id, kind) => {
    if (kind !== 'sound') throw new ArgError('unknown stream');
    return ctl().streamStart(str(id, 64), 'sound');
  });
  handle('streamAsk', (_e, id, kind, on, camera) => {
    if (kind !== 'camera' && kind !== 'mic' && kind !== 'sound') throw new ArgError('unknown stream');
    return ctl().streamAsk(str(id, 64), kind, on === true, camera === 'back' ? 'back' : 'front');
  });
  handle('hotspotStart', (_e, leave) => ctl().hotspotStart(leave === true));
  handle('hotspotJoin', (_e, ssid, psk, hosts, leave) =>
    ctl().hotspotJoin(str(ssid, 64), str(psk, 64), Array.isArray(hosts) ? hosts.slice(0, 4).map((h) => str(h, 64)) : [], leave === true));
  handle('hotspotStop', () => ctl().hotspotStop());
  handle('noteDismiss', (_e, k) => ctl().noteDismiss(k === undefined ? undefined : str(k, 300)));
  handle('addByAddress', (_e, h, p, a, id) => ctl().addByAddress(str(h, 255), int(p), str(a, 64), id === undefined ? undefined : str(id, 128)));
  handle('scanSubnet', (_e) => ctl().scanSubnet());
  handle('hubInit', (_e, u) => ctl().hubInit(strs(u, 16)));
  handle('setHubUrls', (_e, u) => ctl().setHubUrls(strs(u, 16)));
  handle('relaysSet', (_e, rs) => {
    if (!Array.isArray(rs) || rs.length > 8) throw new Error('bad relay list');
    return ctl().relaysSet(rs.map((r: unknown) => ({ deviceId: str((r as { deviceId?: unknown })?.deviceId, 64), urls: strs((r as { urls?: unknown })?.urls, 4) })));
  });
  handle('createInvite', async (_e, group) => {
    const r = await ctl().createInvite(group === true);
    // MESHDROP_TEST only: a short countdown so e2e can watch an invite expire (the core invite keeps its 5 min).
    const ttl = TEST ? Number(process.env.MESHDROP_TEST_INVITE_TTL_MS) : NaN;
    return Number.isFinite(ttl) && ttl > 0 ? { ...r, expiresAt: Date.now() + ttl } : r;
  });
  handle('join', (_e, u) => ctl().join(str(u)));
  handle('revoke', (_e, id) => ctl().revoke(str(id, 64)));
  handle('exportRecovery', (_e, p, pw) => ctl().exportRecovery(str(p), str(pw, 1024)));
  handle('importRecovery', (_e, p, pw) => ctl().importRecovery(str(p), str(pw, 1024)));
  handle('setSettings', async (_e, p) => {
    const before = ctl().state().settings;
    const s = await ctl().setSettings(settingsPatch(p));
    if (s.phoneMusic !== before.phoneMusic) syncPhoneMusic(s.phoneMusic !== false);
    if (s.autostart !== before.autostart) {
      // Windows: the Run key of this user (Task Manager → Startup apps lists it)
      if (WIN && !TEST) app.setLoginItemSettings({ openAtLogin: s.autostart, args: ['--hidden'] });
      else setAutostart(s.autostart, launchCommand(), TEST ? join(HOME, 'autostart') : autostartDir());
    }
    rebuildTray();
    return s;
  });
  handle('phoneApps', () => phoneAppsView(WIN ? [] : pcApps()));
  handle('guestStart', (_e) => ctl().guestStart());
  handle('connectStart', (_e) => ctl().connectStart());
  handle('connectEnd', (_e) => ctl().connectEnd());
  handle('meshAdd', (_e, id) => ctl().meshAdd(str(id)));
  handle('fsCall', (_e, id, m) => {
    const o = (typeof m === 'object' && m !== null ? m : {}) as Record<string, unknown>;
    return ctl().fsCall(str(id), { op: str(o.op, 16), ...(o.path !== undefined ? { path: str(o.path) } : {}), ...(o.to !== undefined ? { to: str(o.to) } : {}) });
  });
  handle('fsGet', (_e, id, p) => ctl().fsGet(str(id), str(p)));
  handle('fsPut', (_e, id, d, ps) => ctl().fsPut(str(id), str(d), strs(ps)));
  handle('fsOpenApp', async (_e, id) => {
    // Harbor Files when it is installed, else the desktop's file manager (GVfs opens dav://)
    const url = await ctl().fsDavUrl(id === undefined || id === null ? undefined : str(id));
    const harbor = ['/usr/bin/harbor-files', '/usr/local/bin/harbor-files'].find((p) => existsSync(p));
    const child = harbor ? spawn(harbor, [url], { detached: true, stdio: 'ignore' }) : spawn('gio', ['open', url], { detached: true, stdio: 'ignore' });
    child.on('error', () => void shell.openExternal(url));
    child.unref();
    return harbor ? 'harbor' : 'files';
  });
  handle('fsDavUrl', (_e, id) => ctl().fsDavUrl(id === undefined || id === null ? undefined : str(id)));
  handle('guestEnd', (_e) => ctl().guestEnd());
  handle('guestShare', (_e, p) => ctl().guestShare(strs(p, 1000)));
  handle('guestUnshare', (_e, id) => ctl().guestUnshare(str(id, 64)));
  handle('guestAccept', (_e, id) => ctl().guestAccept(str(id, 64)));
  handle('guestReject', (_e, id) => ctl().guestReject(str(id, 64)));
  handle('linkCreate', (_e, x) => ctl().linkCreate(linkInput(x)));
  handle('linkRevoke', (_e, id) => ctl().linkRevoke(str(id, 64)));
  handle('reachDetect', (_e) => ctl().reachDetect());
  handle('reachSet', (_e, x) => ctl().reachSet(reachInput(x)));
  handle('syncPut', (_e, n, f, p, prev) => ctl().syncPut(str(n, 64), str(f), strs(p, 64), prev === undefined || prev === null ? undefined : str(prev, 64)));
  handle('syncRemove', (_e, n) => ctl().syncRemove(str(n, 64)));
  handle('syncNow', (_e, n) => ctl().syncNow(n === undefined || n === null ? undefined : str(n, 64)));
  handle('openSyncFolder', (_e, n) => ctl().openSyncFolder(str(n, 64)));
  handle('openInbox', (_e) => ctl().openInbox());
  handle('reveal', (_e, p) => ctl().reveal(str(p)));
  handle('unpair', (_e, id) => ctl().unpair(str(id, 64)));
  handle('receivedPin', (_e, at, from, on) => ctl().receivedPin(Number(at), str(from, 128), on === true));
  handle('receivedDelete', (_e, at, from, files) => ctl().receivedDelete(Number(at), str(from, 128), files === true));
  handle('receivedClear', (_e) => ctl().receivedClear());
  handle('takeSharedItems', (_e) => ctl().takeSharedItems());
  handle('openFile', (_e, p) => ctl().openFile(str(p)));
  handle('thumb', (_e, p) => ctl().thumb(str(p)));
  handle('registerClipboardShortcut', async (_e, b) => {
    const binding = str(b, 64);
    if (!validBinding(binding)) throw new Error('That is not a valid shortcut (example: <Primary><Alt>c).');
    if (TEST) throw new Error('not in tests');
    if (WIN) {
      // no desktop settings to write to: MeshDrop holds the shortcut itself while it runs
      registerWinShortcut(binding, true);
      saveShortcut(HOME, binding);
      return;
    }
    const { stdout } = await execFileP(READ_KEYBINDINGS[0]!, READ_KEYBINDINGS.slice(1));
    for (const [cmd, ...args] of gnomeShortcutCommands(binding, launchCommand(), parseStrList(stdout))) await execFileP(cmd!, args);
  });
  handle('openConfigFolder', (_e) => ctl().openConfigFolder());

  const gd = () => {
    if (!gdrive) throw new Error('Google Drive engine is still starting');
    return gdrive;
  };
  handle('gdriveState', (_e, mode) => gd().getPublicState(
    mode === 'summary' || (typeof mode === 'number' && Number.isSafeInteger(mode)) ? mode : undefined,
  ));
  handle('gdriveSaveConfig', (_e, p, mode) => {
    if (typeof p !== 'object' || p === null || Array.isArray(p)) throw new ArgError('invalid config');
    return gd().saveConfig(p as Record<string, never>, mode === 'summary' ? mode : undefined);
  });
  // Resolves with the new Drive state once the browser sign-in has finished.
  handle('gdriveAuthStart', (_e, full, email) => gd().signIn(async (url) => {
    // Some browsers (a snap Brave already running in the background) take the link but show no
    // window: the link is also on the clipboard to paste into any browser.
    clipboard.writeText(url);
    if (Notification.isSupported()) {
      new Notification({ title: 'Google Drive sign-in', body: 'Opening Google sign-in in your browser. No page? Paste the copied link into any browser.' }).show();
    }
    await shell.openExternal(url);
  }, undefined, { full: typeof full === 'boolean' ? full : undefined, email: email ? str(email, 256) : undefined }));
  handle('gdriveSetOwnKeys', (_e, id, secret) => gd().setOwnKeys(str(id, 256), str(secret, 256)));
  handle('gdriveRequestAccess', (_e, note) => gd().requestAccess(str(note, 300)));
  handle('gdriveCheckAccess', () => gd().checkAccess());
  handle('gdriveLogout', () => gd().logout());
  handle('gdriveRefreshAbout', () => gd().refreshAbout());
  handle('gdriveList', (_e, parentId, search, foldersOnly) =>
    gd().listFiles(str(parentId, 256), search === undefined || search === null ? undefined : str(search, 256), foldersOnly === true));
  handle('gdriveCreateFolder', (_e, name, parentId) => gd().findOrCreateFolder(str(name, 256), str(parentId, 256)));
  handle('gdriveTrash', (_e, id) => gd().trashFile(str(id, 256)));
  const trackDriveUpload = async <T>(
    event: IpcMainInvokeEvent,
    label: string,
    work: (publish: (progress: GDriveUploadProgress) => void) => Promise<T>,
  ): Promise<T> => {
    const id = randomUUID();
    const publish = (progress: GDriveUploadProgress | null) => {
      if (!event.sender.isDestroyed()) event.sender.send('meshdrop:gdriveUploadProgress', { id, label, progress });
    };
    try {
      return await work(publish);
    } finally {
      publish(null);
    }
  };
  const confirmDriveUpload = (destination: string, deleteLocalAfter: boolean): Parameters<GDriveManager['uploadFolder']>[4] =>
    async (plan) => {
      const allAvailable = plan.alreadyOnDrive === plan.files;
      const detail = [
        `${plan.files.toLocaleString()} local files checked.`,
        `${plan.queued.toLocaleString()} files ready to upload.`,
        ...(plan.alreadyOnDrive ? [`Already available on Google Drive: ${plan.alreadyOnDrive.toLocaleString()} file(s).`] : []),
        ...(plan.conflicts ? [`${plan.conflicts.toLocaleString()} files will be skipped because of a name conflict, an existing queue entry, or a missing source.`] : []),
        ...(plan.examples.length ? ['', 'Examples ready to upload:', ...plan.examples] : []),
        ...(plan.queued > 0 && deleteLocalAfter ? ['Newly uploaded local files are eligible for removal after checksum verification.'] : []),
      ].join('\n');
      const options = {
        type: allAvailable ? 'info' as const : 'warning' as const,
        title: allAvailable ? 'Already available' : 'Review Google Drive upload',
        message: allAvailable ? 'Already available on Google Drive: “' + plan.folder + '”' : '“' + plan.folder + '” → ' + destination,
        detail,
        buttons: plan.queued > 0 ? ['Cancel', 'Upload missing files'] : ['OK'],
        defaultId: 0,
        cancelId: 0,
        noLink: true,
      };
      const result = win ? await dialog.showMessageBox(win, options) : await dialog.showMessageBox(options);
      return result.response === 1;
    };
  handle('gdriveUploadFolder', (event, localDir, parentId, del, folderName) => {
    const destination = folderName ? str(folderName, 256) : 'My Drive';
    const path = str(localDir);
    const parent = str(parentId, 256);
    return trackDriveUpload(event, basename(path) || path, (publish) =>
      gd().uploadFolder(path, parent, del === true, destination, confirmDriveUpload(destination, del === true), publish));
  });
  handle('gdriveUploadRemaining', async (event, id, name) => {
    const batch = str(id, 128);
    const label = str(name, 256);
    try {
      await gd().requireUploadSource(batch);
    } catch (error) {
      const warning = {
        type: 'warning' as const,
        title: 'Upload source unavailable',
        message: error instanceof Error ? error.message : String(error),
        buttons: ['OK'],
      };
      if (win) await dialog.showMessageBox(win, warning);
      else await dialog.showMessageBox(warning);
      return { queued: 0, batchId: batch };
    }
    const options = {
      type: 'question' as const, title: 'Upload remaining files',
      message: 'Continue “' + label + '” in its original Google Drive folder?',
      detail: 'Reefora Drop checks for matching files first and waits for the connection if Drive is unavailable.',
      buttons: ['Cancel', 'Upload remaining'], defaultId: 0, cancelId: 0, noLink: true,
    };
    const answer = win ? await dialog.showMessageBox(win, options) : await dialog.showMessageBox(options);
    if (answer.response !== 1) return { queued: 0, batchId: batch };
    return trackDriveUpload(event, label, (publish) => gd().uploadRemaining(batch, publish));
  });
  handle('gdriveUploadFiles', (event, paths, parentId, del, folderName) => {
    if (!Array.isArray(paths)) throw new ArgError('invalid file selection');
    const selection = paths.map((path) => str(path));
    const label = selection.length === 1 ? basename(selection[0]!) : `${selection.length} selected files`;
    const parent = str(parentId, 256);
    const destination = folderName ? str(folderName, 256) : 'My Drive';
    return trackDriveUpload(event, label, (publish) =>
      gd().uploadSelectedFiles(selection, parent, del === true, destination, publish));
  });
  handle('gdriveDownloadFile', (_e, fileId, fileName, totalBytes, destDir) => {
    const dest = destDir ? str(destDir) : settings?.get().inbox || join(homedir(), 'Downloads');
    return gd().queueFileDownload(str(fileId, 256), str(fileName, 256), Number(totalBytes ?? 0), dest);
  });
  handle('gdriveDownloadFolder', (_e, folderId, folderName, destDir) => {
    const dest = destDir ? str(destDir) : settings?.get().inbox || join(homedir(), 'Downloads');
    return gd().downloadFolder(str(folderId, 256), str(folderName, 256), dest);
  });
  handle('gdrivePause', (_e, id) => gd().pauseTransfer(str(id, 128)));
  handle('gdriveResume', (_e, id) => gd().resumeTransfer(str(id, 128)));
  handle('gdriveRemoveTransfer', (_e, id) => gd().removeTransfer(str(id, 128)));
  handle('gdrivePauseBatch', (_e, batchId) => gd().pauseBatch(str(batchId, 128)));
  handle('gdriveResumeBatch', (_e, batchId) => gd().resumeBatch(str(batchId, 128)));
  handle('gdriveCancelBatch', (_e, batchId) => gd().cancelBatch(str(batchId, 128)));
  handle('gdriveCheckUploadSources', async (_e, ids) => {
    if (!Array.isArray(ids) || ids.length > 1000) throw new ArgError('invalid upload selection');
    const results = await Promise.all(ids.map(async (value) => {
      const id = str(value, 128);
      try {
        await gd().requireUploadSource(id);
        return [];
      } catch (error) {
        return [[id, error instanceof Error ? error.message : String(error)]];
      }
    }));
    return Object.fromEntries(results.flat());
  });
  handle('gdriveRemoveUploadBatch', async (_e, batchId, name) => {
    const id = str(batchId, 128);
    const label = str(name, 256);
    const warning = {
      type: 'warning' as const, title: 'Remove upload permanently',
      message: 'Remove “' + label + '” from Reefora Drop?',
      detail: 'Reefora Drop will cancel any remaining transfers and forget this upload. Local files and files already on Google Drive will be kept.',
      buttons: ['Cancel', 'Remove upload'], defaultId: 0, cancelId: 0, noLink: true,
    };
    const answer = win ? await dialog.showMessageBox(win, warning) : await dialog.showMessageBox(warning);
    return answer.response === 1 ? gd().removeUploadBatch(id) : null;
  });
  handle('gdriveSetBatchPriority', (_e, batchId, priority) => gd().setBatchPriority(str(batchId, 128), Number(priority ?? 0)));
  handle('gdriveVerifyFolder', (_e, localDir, driveFolderId, driveFolderName) =>
    gd().verifyFolder(str(localDir), str(driveFolderId, 256), driveFolderName ? str(driveFolderName, 256) : 'Google Drive'));
  handle('gdriveUploadMissing', (_e, localDir, driveFolderId, driveFolderName, relPaths) =>
    gd().uploadMissingFiles(
      str(localDir),
      str(driveFolderId, 256),
      str(driveFolderName, 256),
      Array.isArray(relPaths) ? relPaths.map((p) => str(p, 1024)) : [],
    ));
  handle('gdrivePauseAll', () => gd().pauseAllTransfers());
  handle('gdriveResumeAll', () => gd().resumeAllTransfers());
  handle('gdriveCancelAll', () => gd().cancelAllTransfers());
  handle('gdriveClearCompleted', (_e, direction, batchId) =>
    gd().clearCompleted(
      direction === 'upload' || direction === 'download' ? direction : undefined,
      batchId ? str(batchId, 128) : undefined,
    ));
  handle('gdriveLiveAdd', (event, localPath, folderId, folderName, del, syncMode, protection) => {
    const path = str(localPath);
    const destination = str(folderId, 256);
    const name = str(folderName, 256);
    const mode = syncMode === 'mirror' || syncMode === 'update-keep-deleted' || syncMode === 'keep-all-numbered'
      ? syncMode
      : 'update-keep-deleted';
    const level = protection === 'strict' || protection === 'normal' || protection === 'relaxed'
      ? protection
      : 'normal';
    return trackDriveUpload(event, basename(path), (publish) =>
      gd().addLiveRule(path, destination, name, del === true, publish, mode, level));
  });
  handle('gdriveLiveRemove', (_e, id) => gd().removeLiveRule(str(id, 128)));
  handle('gdriveLiveSyncNow', (event, id) =>
    trackDriveUpload(event, 'Live Sync', (publish) => gd().runLiveSync(str(id, 128), publish)));
  handle('gdriveLiveConfirmDelete', (_e, id, confirmTrash) =>
    gd().resolveLiveDeleteWarning(str(id, 128), confirmTrash === true));
  handle('gdriveLiveRelink', (event, id, newLocalPath) =>
    trackDriveUpload(event, 'Re-link Live Sync', (publish) =>
      gd().relinkLiveRule(str(id, 128), str(newLocalPath), publish)));
  handle('gdriveLiveSetProtection', (_e, id, level) =>
    gd().setLiveRuleProtection(
      str(id, 128),
      level === 'strict' || level === 'normal' || level === 'relaxed' ? level : 'normal',
    ));
  handle('gdriveSwitchAccount', (_e, email) => gd().switchAccount(str(email, 256)));
  handle('gdriveRemoveAccount', (_e, email) => gd().removeAccount(str(email, 256)));
  handle('gdriveMountStart', () => gd().startMount());
  handle('gdriveMountStop', () => gd().stopMount());
}

async function startController(): Promise<void> {
  const history = new HistoryStore(join(HOME, 'desktop-history.json'));
  // MESHDROP_GUEST_PORT moves the LAN guest server off 53320 (e2e uses 0: any free port).
  const guestPort = process.env.MESHDROP_GUEST_PORT !== undefined ? Number(process.env.MESHDROP_GUEST_PORT) : undefined;
  const engineOptions: EngineOptions = guestPort !== undefined && Number.isInteger(guestPort) && guestPort >= 0 && guestPort <= 65535 ? { guest: { port: guestPort } } : {};
  // MESHDROP_INGRESS_PORT moves the hub's tunnel ingress off 53319 (e2e: 0, next to a real hub).
  const ingress = process.env.MESHDROP_INGRESS_PORT !== undefined ? Number(process.env.MESHDROP_INGRESS_PORT) : undefined;
  if (ingress !== undefined && Number.isInteger(ingress) && ingress >= 0 && ingress <= 65535) engineOptions.hub = { ingressPort: ingress };
  // Add-ons (separate packages: other apps' share protocols). Tests load only the folder they name.
  const addonDir = process.env.MESHDROP_ADDON_DIR;
  if (process.platform === 'linux' && (addonDir || !TEST)) {
    const { transports } = loadAddons({ ...(addonDir ? { dir: addonDir } : {}), log: (m) => console.log(`[meshdrop] ${m}`) });
    if (transports.length > 0) engineOptions.addons = transports;
  }
  // M14: Bluetooth links through BlueZ (Linux; e2e tests run without a radio)
  const bt = WIN || TEST ? undefined : bluezPlatform({ script: app.isPackaged ? join(process.resourcesPath, 'meshdrop-bt.py') : join(__dirname, '../../build/meshdrop-bt.py'), helper: nativeHelper() });
  // M14: hotspots and the tether guard through NetworkManager (Linux desktops)
  const net = process.platform === 'linux' && !TEST ? (onChange: () => void) => new NetMan(nmRun, onChange, undefined, nativeHelper()) : undefined;
  controller = new AppController({ home: HOME, settings: settings!, history, platform, engineOptions, ...(bt ? { bt } : {}), ...(net ? { net } : {}) });
  if (TEST) {
    // Test-only hooks, reachable from Playwright's app.evaluate (main process), never from the page.
    (globalThis as { __meshdropTest?: unknown }).__meshdropTest = {
      setPicked: (p: string[]) => {
        picked = p;
      },
      addNearby: (host: string, port: number) => controller!.addNearby(host, port),
      seedHistory: (r: ReceivedRecord) => {
        history.addReceived(r);
        controller?.refresh();
      },
    };
  }
  controller.on('state', (s: AppState) => {
    debuggingPrompts.observe(s);
    for (const w of [win, picker]) if (w && !w.isDestroyed()) w.webContents.send('meshdrop:state', s);
  });
  await controller.start();
  if (!TEST) countThisDevice();
  // Device files for Harbor Files / the file manager: a saved dav:// location works from the start
  void controller.fsDavUrl().catch(() => undefined);
  // the browser extension's door (127.0.0.1 only); tests use their own ports, so not under MESHDROP_TEST
  if (!process.env.MESHDROP_TEST || process.env.MESHDROP_HANDOFF_PORT) {
    const c = controller;
    void startHandoffServer(
      {
        state: (s) => c.handoffState(s),
        nextCommand: (ms) => c.handoffNextCommand(ms),
        devices: () => c.handoffDevices(),
        send: (to, s) => c.handoffSend(to, s).catch(() => false),
      },
      Number(process.env.MESHDROP_HANDOFF_PORT ?? HANDOFF_PORT),
    );
  }
}

/** Once a day, unless the person turned it off: one more device uses the app (core-rs/src/counter.rs, PRIVACY.md). */
function countThisDevice(): void {
  if (!rustCoreAvailable()) return;
  const tick = (): void => {
    if (!settings!.get().countDevice) return;
    void coreAsync('countDevice', { app: 'reefora-drop', version: app.getVersion(), os: WIN ? 'windows' : 'linux', file: join(HOME, 'count.json') }).catch(() => undefined);
  };
  setTimeout(tick, 60_000);
  setInterval(tick, 3_600_000);
}

// One MeshDrop per config home: the Chromium profile lives beside it, and so does the instance lock.
if (!CLIP_HELPER) app.setPath('userData', join(HOME, 'electron'));
// Windows: notifications and the taskbar group under the id the installer gave the Start menu shortcut
if (WIN) app.setAppUserModelId(APP_ID);
if (CLIP_HELPER) {
  runClipHelper(CLIP_HELPER); // clipboard reads only: no window, tray or instance lock (cliphelper.ts)
} else if (!app.requestSingleInstanceLock()) {
  app.exit(0); // the running instance got our argv through 'second-instance'
} else {
  app.on('second-instance', (_e, argv) => {
    if (argv.includes('--send-clipboard')) showPicker();
    else {
      const files = sendArgs(argv);
      if (files.length > 0) controller?.addShared(files);
      showMain();
    }
  });

  void app.whenReady().then(async () => {
    const over: Partial<Settings> = {};
    if (process.env.MESHDROP_INBOX) over.inbox = process.env.MESHDROP_INBOX;
    settings = new SettingsStore(join(HOME, 'desktop-settings.json'), defaultSettings(over));
    loadLangFile(join(HOME, 'lang.json'));
    if (process.env.MESHDROP_PORT !== undefined) settings.set({ port: Number(process.env.MESHDROP_PORT) });
    wireIpc();
    createTray();
    const clip = process.argv.includes('--send-clipboard');
    const hidden = process.argv.includes('--hidden') || settings.get().startHidden;
    if (!clip && (!hidden || !tray)) showMain();
    try {
      try {
        gdrive = new GDriveManager(HOME, (folder, message) => {
          if (settings?.get().notifications) platform.notify('Google Drive Live Sync', `${folder} · ${message}`);
        }, nativeHelper());
        if (!TEST) void gdrive.start().catch((error: unknown) => console.error('Could not start Google Drive:', error));
      } catch (error) {
        console.error('Could not load the Google Drive queue:', error);
        if (!TEST) dialog.showErrorBox('Google Drive queue unavailable', 'Reefora Drop could not open its saved Google Drive queue.');
      }
      await startController();
      syncPhoneMusic(settings?.get().phoneMusic !== false);
      if (!TEST && process.platform === 'linux') {
        const root = app.isPackaged ? process.resourcesPath : join(app.getAppPath(), 'build');
        const refreshAdb = async () => {
          const c = controller;
          if (!c) return;
          await c.kvmAdbRefresh();
          if (controller === c && !quitting) debuggingPrompts.start(c.state());
        };
        stopWirelessAdb = startWirelessAdbReconnect(join(root, 'meshdrop-adb-discovery.py'), () => {
          void refreshAdb().catch(() => undefined);
        }, nativeHelper());
        void refreshAdb().catch(() => undefined);
      }
    } catch (x) {
      const msg = x instanceof Error ? x.message : String(x);
      console.error(`Reefora Drop could not start: ${x instanceof Error ? (x.stack ?? msg) : msg}`);
      if (!TEST) dialog.showErrorBox('Reefora Drop could not start', msg);
    }
    rebuildTray();
    if (clip) showPicker();
    const files = sendArgs(process.argv);
    if (files.length > 0) controller?.addShared(files);
    if (app.isPackaged && !TEST) {
      // updated underneath us: come back as the new version (hidden if the window was hidden)
      onReplaced(join(process.resourcesPath, 'app.asar'), () => {
        const shown = !!win && !win.isDestroyed() && win.isVisible();
        app.relaunch({ args: [...process.argv.slice(1).filter((a) => a !== '--hidden'), ...(shown ? [] : ['--hidden'])] });
        quit();
      });
    }
    if (WIN && !TEST) {
      const binding = savedShortcut(HOME);
      try {
        if (binding) registerWinShortcut(binding, false);
      } catch {
        // a shortcut saved by an older build that no longer parses: Settings can set a new one
      }
    }
    if (app.isPackaged && !TEST && process.platform === 'linux') {
      try {
        installNautilusScript(launchCommand());
      } catch {
        // no Files integration: everything else works
      }
    }
  });

  app.on('window-all-closed', () => {
    if (!tray || !settings?.get().closeToTray) quit();
  });
  // systemd/session logout: stop like Quit does (sends kept for auto-resume, listen.pid removed).
  for (const sig of ['SIGTERM', 'SIGINT'] as const) process.on(sig, quit);
  app.on('before-quit', () => {
    quitting = true;
  });
  app.on('will-quit', (e) => {
    gdrive?.stop();
    // Killed, not asked: a helper stuck in a clipboard read never sees its stdin close, and would
    // outlive the app holding the fds it inherited (a launcher waiting on them waits forever).
    stopWirelessAdb?.();
    syncPhoneMusic(false);
    debuggingPrompts.stop();
    const enginesClosed = disposeEngines();
    clipReader?.close();
    if (!controller) return;
    e.preventDefault();
    const c = controller;
    controller = null;
    // Sends in flight end 'cancelled' and stay in the outbox (auto-resumed next time). A second
    // app.quit() after preventDefault() here is ignored by Electron: exit once stopped.
    // A stop stuck on a slow helper (nmcli waits up to 60 s) must not hang the quit: 5 s, then exit.
    void Promise.race([Promise.allSettled([c.stop(), enginesClosed]), new Promise((r) => setTimeout(r, 5000).unref())]).finally(() => app.exit(0));
  });
}
