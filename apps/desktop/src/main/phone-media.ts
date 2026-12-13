import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import type { PhoneMediaAction, PhoneMediaView } from '../shared/api.ts';

const exec = promisify(execFile);
const actions = {
  Next: [32, 'next'], Previous: [16, 'previous'],
  Play: [4 | 512, 'play'], Pause: [2 | 512, 'pause'],
  PlayPause: [512 | 4 | 2, 'play-pause'], Stop: [1, 'stop'],
} satisfies Record<PhoneMediaAction, readonly [number, string]>;

/**
 * Android media key codes. `cmd media_session dispatch` fails on newer Android ("packageName may not
 * be empty"); a media key event reaches the same active player everywhere.
 */
const KEYCODES: Record<string, number> = { play: 126, pause: 127, 'play-pause': 85, next: 87, previous: 88, stop: 86 };

export interface PhoneSession {
  serial: string;
  model: string;
  package: string;
  status: 'Playing' | 'Paused';
  title: string;
  artist: string;
  album: string;
  actions: number;
}

/** Marks the playing-audio part of the poll's output (after the media sessions). */
export const AUDIO_MARK = '@@MESHDROP_AUDIO@@';

/**
 * One adb shell call: the media sessions, then "pid PID PACKAGE" for each app whose media sound is
 * playing now (`dumpsys audio`). Some players (modded YouTube while showing a video) play with their
 * session left stopped and inactive; the second part still shows them.
 */
export const POLL_SCRIPT = `dumpsys media_session; echo ${AUDIO_MARK}; for p in $(dumpsys audio | grep 'state:started' | grep -E 'usage=USAGE_(MEDIA|GAME)' | sed -n 's/.*u\\/pid:[0-9]*\\/\\([0-9]*\\) .*/\\1/p'); do echo "pid $p $(tr '\\0' ' ' < /proc/$p/cmdline | cut -d' ' -f1)"; done`;

/** "com.example.my_app" -> "My App" (the last part of the name that says something). */
function appName(pkg: string): string {
  const skip = new Set(['com', 'org', 'net', 'io', 'app', 'apps', 'android', 'google', 'mobile', 'client', 'morphe', 'vanced', 'revanced']);
  const part = pkg.split('.').filter((p) => !skip.has(p)).pop() ?? pkg;
  return part.replace(/[_-]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase()).replace(/^Youtube/, 'YouTube');
}

export function parsePhoneSession(serial: string, model: string, full: string): PhoneSession | null {
  const [dump = '', audio = ''] = full.split(AUDIO_MARK);
  const preferred = /^\s*Media button session is\s+(\S+?)\//m.exec(dump)?.[1];
  const records = dump.split(/^\s*package=/m).slice(1).flatMap((block): PhoneSession[] => {
    if (!/^\s*active=true\s*$/m.test(block)) return [];
    const state = /^\s*state=PlaybackState\s*\{state=(?:[A-Z_]+\()?([\d]+)\)?\b([^\n]*)/m.exec(block);
    if (!state || !['2', '3', '4', '5', '6', '8'].includes(state[1]!)) return [];
    const description = /^\s*metadata:[^\n]*?description=([^\n]*)/m.exec(block)?.[1] ?? '';
    const [title = '', artist = '', album = ''] = (/(.*), (.*), (.*)/.exec(description)?.slice(1) ?? [description])
      .map((part) => part.trim() === 'null' ? '' : part.trim().slice(0, 250));
    return [{
      serial, model, package: block.split('\n', 1)[0]!.trim(),
      status: state[1] === '2' ? 'Paused' : 'Playing', title, artist, album,
      actions: Number(/\bactions=(\d+)\b/.exec(state[2]!)?.[1] ?? 0),
    }];
  });
  const playing = records.find((item) => item.status === 'Playing' && item.package === preferred) ?? records.find((item) => item.status === 'Playing');
  if (playing) return playing;
  // sound playing without a session that says so: the app's name, and media keys (they reach it as
  // the media-button session) rather than its session's old title
  const sounding = [...audio.matchAll(/^pid \d+ ([A-Za-z][\w.]*)\s*$/gm)].map((m) => m[1]!.split(':')[0]!)
    .find((pkg) => pkg.includes('.') && pkg !== 'io.github.hafijbge.meshdrop');
  if (sounding) {
    // the app's own session (stopped or inactive) still carries the current title
    const block = dump.split(/^\s*package=/m).slice(1).find((x) => x.split('\n', 1)[0]!.trim() === sounding) ?? '';
    const description = /^\s*metadata:[^\n]*?description=([^\n]*)/m.exec(block)?.[1] ?? '';
    const [title = '', artist = '', album = ''] = (/^(.*), (.*), (.*)$/.exec(description)?.slice(1) ?? [description]).map((x) => (x.trim() === 'null' ? '' : x.trim().slice(0, 250)));
    return {
      serial, model, package: sounding, status: 'Playing', title: title || `Playing in ${appName(sounding)}`, artist: artist || appName(sounding), album,
      actions: actions.PlayPause[0] | actions.Next[0] | actions.Previous[0],
    };
  }
  return records.find((item) => item.package === preferred) ?? records[0] ?? null;
}

const adb = async (args: string[]) => (await exec('adb', args, { timeout: 3500, maxBuffer: 2 * 1024 * 1024, windowsHide: true })).stdout;
type Adb = typeof adb;

/** The Rust helper (meshdrop-helper phone-sessions) does the polling; the code below is the fallback. */
let sessionsHelper: string | undefined;
export function setPhoneSessionsHelper(path: string | undefined): void {
  sessionsHelper = path;
}

export class PhoneMedia {
  private session: PhoneSession | null = null;
  private sessions: PhoneSession[] = [];
  private timer?: ReturnType<typeof setTimeout>;
  private enabled = false;
  private pending = false;

  private readonly update: (session: PhoneSession | null) => void;
  private readonly run: Adb;

  constructor(update: (session: PhoneSession | null) => void, run = adb) {
    this.update = update;
    this.run = run;
  }

  view(session = this.session): PhoneMediaView | null {
    if (!session) return null;
    return {
      device: session.model, title: session.title || 'Phone audio', artist: session.artist, status: session.status,
      canPrevious: Boolean(session.actions & actions.Previous[0]),
      canNext: Boolean(session.actions & actions.Next[0]),
      canToggle: Boolean(session.actions & actions.PlayPause[0]),
    };
  }

  views(): (PhoneMediaView & { serial: string })[] {
    return this.sessions.map((session) => ({ ...this.view(session)!, serial: session.serial }));
  }

  setEnabled(enabled: boolean): void {
    this.enabled = enabled;
    if (enabled) {
      if (!this.pending && !this.timer) void this.poll();
      return;
    }
    clearTimeout(this.timer);
    this.timer = undefined;
    this.session = null;
    this.sessions = [];
    this.update(null);
  }

  async control(action: unknown, serial?: string): Promise<void> {
    if (typeof action !== 'string' || !Object.hasOwn(actions, action)) throw new Error('Unknown phone media action.');
    const session = serial ? this.sessions.find((candidate) => candidate.serial === serial) : this.session;
    if (!this.enabled || !session) throw new Error('No phone music player is connected.');
    const [mask, key] = actions[action as PhoneMediaAction];
    if (!(session.actions & mask)) throw new Error('The phone music player does not support this action.');
    const toggle = session.status === 'Playing' ? actions.Pause : actions.Play;
    const command = action === 'PlayPause' && (session.actions & (toggle[0] & ~512)) ? toggle[1] : key;
    await this.run(['-s', session.serial, 'shell', 'input', 'keyevent', String(KEYCODES[command])]);
    await this.poll();
  }

  private async poll(): Promise<void> {
    if (!this.enabled || this.pending) return;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.pending = true;
    try {
      const sessions = await this.readSessions();
      if (!this.enabled) return;
      this.sessions = sessions;
      const next = sessions.find((session) => session.status === 'Playing') ?? sessions[0] ?? null;
      if (this.enabled && JSON.stringify(next) !== JSON.stringify(this.session)) {
        this.session = next;
        this.update(next);
      }
    } finally {
      this.pending = false;
      if (this.enabled) this.timer = setTimeout(() => void this.poll(), 2500).unref();
    }
  }

  private async readSessions(): Promise<PhoneSession[]> {
    if (sessionsHelper) {
      try {
        const { stdout } = await exec(sessionsHelper, ['phone-sessions', this.session?.serial ?? ''], { timeout: 12_000, maxBuffer: 2 * 1024 * 1024, windowsHide: true });
        const list: unknown = JSON.parse(stdout);
        if (Array.isArray(list)) return list as PhoneSession[];
      } catch {
        // the helper failed: the TypeScript path below
      }
    }
    const rows = await this.run(['devices', '-l']).catch(() => '');
    const prior = this.session?.serial;
    const devices = rows.split('\n').flatMap((row) => {
      const [serial, state, ...fields] = row.trim().split(/\s+/);
      const model = fields.find((field) => field.startsWith('model:'))?.slice(6).replaceAll('_', ' ') || 'Android';
      return serial && state === 'device' ? [{ serial, model }] : [];
    }).sort((a, b) => Number(b.serial === prior) - Number(a.serial === prior));
    const result = await Promise.all(devices.map(async ({ serial, model }) => {
      const dump = await this.run(['-s', serial, 'shell', POLL_SCRIPT]).catch(() => '');
      return parsePhoneSession(serial, model, dump);
    }));
    return result.filter((session): session is PhoneSession => session !== null);
  }
}
