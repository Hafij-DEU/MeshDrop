// "Set up a phone (USB)": what apps/android/scripts/keep-alive-adb.sh does, from the PC app. A phone
// plugged in with USB debugging on gets every keep-alive setting and the permissions MeshDrop would ask
// for, through adb (the phone's shell user may change them; an app cannot change them for itself).
import { execFile } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { promisify } from 'node:util';

const run = promisify(execFile);
const PKG = 'io.github.hafijbge.meshdrop';

/** The command that installs adb here: Windows, then the Linux family from /etc/os-release (Debian/Ubuntu by default). */
function adbInstallHint(): string {
  if (process.platform === 'win32') return 'winget install Google.PlatformTools';
  let os = '';
  try {
    os = readFileSync('/etc/os-release', 'utf8');
  } catch {
    // no os-release: keep the Debian/Ubuntu hint
  }
  const like = (id: string) => new RegExp(`^ID(_LIKE)?="?[^\\n]*\\b${id}\\b`, 'm').test(os);
  if (like('fedora') || like('rhel')) return 'sudo dnf install android-tools';
  if (like('arch')) return 'sudo pacman -S android-tools';
  if (like('suse')) return 'sudo zypper install android-tools';
  return 'sudo apt install adb';
}

export interface PhoneSetupResult {
  serial: string;
  model: string;
  /** 'done': all steps ran (some may be skipped on this phone); otherwise why nothing was done. */
  status: 'done' | 'unauthorized' | 'not-installed' | 'offline' | 'failed';
  steps: { label: string; ok: boolean }[];
  /** What the user still does by hand on this phone (Xiaomi's battery saver screen). */
  hint?: string;
}

const STEPS: [string, string[]][] = [
  ['Never paused by Doze', ['dumpsys', 'deviceidle', 'whitelist', `+${PKG}`]],
  ['May run in the background', ['cmd', 'appops', 'set', PKG, 'RUN_ANY_IN_BACKGROUND', 'allow']],
  ['May run in the background (old check)', ['cmd', 'appops', 'set', PKG, 'RUN_IN_BACKGROUND', 'allow']],
  ['App standby: always active', ['am', 'set-standby-bucket', PKG, 'active']],
  ['Xiaomi/HyperOS: autostart', ['cmd', 'appops', 'set', PKG, '10008', 'allow']],
  ['Xiaomi/HyperOS: start in background', ['cmd', 'appops', 'set', PKG, '10021', 'allow']],
  ['Notifications to the PC', ['cmd', 'notification', 'allow_listener', `${PKG}/${PKG}.NotifyListener`]],
  ...['CAMERA', 'RECORD_AUDIO', 'POST_NOTIFICATIONS', 'READ_MEDIA_IMAGES', 'READ_MEDIA_VIDEO'].map(
    (p): [string, string[]] => [`Permission: ${p.toLowerCase().replace(/_/g, ' ')}`, ['pm', 'grant', PKG, `android.permission.${p}`]],
  ),
  ['Links from the PC open in the background', ['cmd', 'appops', 'set', PKG, 'SYSTEM_ALERT_WINDOW', 'allow']],
];

/** The phones adb sees: serial, state ('device' | 'unauthorized' | 'offline' …) and model. */
export async function adbDevices(adb = 'adb'): Promise<{ serial: string; state: string; model: string }[]> {
  let out: string;
  try {
    out = (await run(adb, ['devices', '-l'], { timeout: 15_000 })).stdout;
  } catch (e) {
    const code = (e as NodeJS.ErrnoException).code;
    throw new Error(code === 'ENOENT' ? `adb is not installed on this PC. Install it once with: ${adbInstallHint()}` : 'adb did not answer.');
  }
  return out
    .split('\n')
    .slice(1)
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const [serial = '', state = ''] = l.split(/\s+/);
      const model = /model:(\S+)/.exec(l)?.[1]?.replace(/_/g, ' ') ?? serial;
      return { serial, state, model };
    })
    .sort((a, b) => {
      const aReady = a.state === 'device' ? 0 : 1;
      const bReady = b.state === 'device' ? 0 : 1;
      if (aReady !== bReady) return aReady - bReady;
      const aWifi = a.serial.includes(':') || a.serial.includes('_adb-tls-connect') ? 1 : 0;
      const bWifi = b.serial.includes(':') || b.serial.includes('_adb-tls-connect') ? 1 : 0;
      return aWifi - bWifi;
    });
}

const shell = async (adb: string, serial: string, args: string[]) => {
  const r = await run(adb, ['-s', serial, 'shell', ...args], { timeout: 20_000 });
  // `cmd`/`pm` print errors on stdout and still exit 0 on some phones
  if (/^(Error|Exception|java\.|Security exception|Unknown)/m.test(r.stdout + r.stderr)) throw new Error((r.stdout + r.stderr).trim());
  return r.stdout;
};

/**
 * Sets up every phone plugged in (USB or wireless debugging). With `helper` (meshdrop-helper) the
 * work runs in Rust (`phone-setup run`); the code below is the fallback.
 */
export async function setupPhones(adb = 'adb', helper?: string): Promise<PhoneSetupResult[]> {
  if (adb === 'adb' && helper && existsSync(helper)) {
    try {
      return JSON.parse((await run(helper, ['phone-setup', 'run'], { timeout: 600_000, maxBuffer: 4 * 1024 * 1024 })).stdout) as PhoneSetupResult[];
    } catch (e) {
      const msg = String((e as { stderr?: string }).stderr ?? '').trim().split('\n').pop()?.replace(/^meshdrop-helper: /, '');
      throw new Error(msg || 'adb did not answer.');
    }
  }
  const out: PhoneSetupResult[] = [];
  for (const d of await adbDevices(adb)) {
    const r: PhoneSetupResult = { serial: d.serial, model: d.model, status: 'done', steps: [] };
    out.push(r);
    if (d.state === 'unauthorized') {
      r.status = 'unauthorized';
      continue;
    }
    if (d.state !== 'device') {
      r.status = 'offline';
      continue;
    }
    try {
      if (!(await shell(adb, d.serial, ['pm', 'path', PKG])).includes('package:')) {
        r.status = 'not-installed';
        continue;
      }
    } catch {
      r.status = 'failed';
      continue;
    }
    for (const [label, args] of STEPS) {
      try {
        await shell(adb, d.serial, args);
        r.steps.push({ label, ok: true });
      } catch {
        r.steps.push({ label, ok: false }); // not on this phone (e.g. a Xiaomi step elsewhere), or an older Reefora Drop
      }
    }
    try {
      if (/xiaomi|redmi|poco/i.test(await shell(adb, d.serial, ['getprop', 'ro.product.manufacturer']))) r.hint = 'On the phone: Settings > Apps > Reefora Drop > Battery saver > No restrictions.';
    } catch {
      /* unknown maker */
    }
  }
  return out;
}
