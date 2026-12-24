import { execFile } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { promisify } from 'node:util';
import QRCode from 'qrcode';

const run = promisify(execFile);
const helper = '/opt/MeshDrop/resources/phone-login/meshdrop-phone-login';

function available(): boolean {
  if (process.platform !== 'linux' || !['/usr/bin/pkexec', '/etc/pam.d/gdm-password', helper].every(existsSync)) return false;
  try { return /^ID=ubuntu$/m.test(readFileSync('/etc/os-release', 'utf8')); } catch { return false; }
}

export function phoneLoginStatus(): { paired: boolean; available: boolean; keyring: boolean; autoSelect: boolean } {
  let paired = false;
  let keyring = false;
  let autoSelect = false;
  try {
    const status = JSON.parse(readFileSync('/run/meshdrop-phone-login/status.json', 'utf8'));
    paired = status.paired === true;
    keyring = status.keyring === true;
    autoSelect = status.autoSelect === true;
  } catch { /* The boot service is disabled until pairing. */ }
  return { paired, keyring, autoSelect, available: available() };
}

async function admin(action: 'enroll' | 'forget' | 'keyring-on' | 'keyring-off' | 'auto-select-on' | 'auto-select-off'): Promise<{ code?: string }> {
  if (!available()) throw new Error('Install Reefora Drop’s Ubuntu package with GNOME to use phone sign-in.');
  const { stdout } = await run('/usr/bin/pkexec', [helper, action], {
    timeout: 120_000, maxBuffer: 16_384,
  });
  return JSON.parse(stdout);
}

export async function phoneLoginCreate(): Promise<{ qrSvg: string; expiresAt: number }> {
  const { code } = await admin('enroll');
  if (!code || !/^[A-Za-z0-9_-]{43}$/.test(code)) throw new Error('Could not create a phone sign-in pairing code.');
  return { qrSvg: await QRCode.toString('meshdrop-ubuntu-login:' + code, { type: 'svg', margin: 2 }), expiresAt: Date.now() + 180_000 };
}

export async function phoneLoginForget(): Promise<void> {
  await admin('forget');
}

export async function phoneLoginAutoSelectSet(enabled: boolean): Promise<void> {
  await admin(enabled ? 'auto-select-on' : 'auto-select-off');
}

export async function phoneKeyringSet(enabled: boolean): Promise<void> {
  await admin(enabled ? 'keyring-on' : 'keyring-off');
}
