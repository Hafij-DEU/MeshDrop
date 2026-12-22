// Android Desk's windows in the Rust helper (native/helper/src/desk.rs), with a made-up phone (adb) and a
// made-up scrcpy that says what it is told to.
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { DeskSession } from '../src/main/desk-session.ts';

const bin = resolve(import.meta.dirname, '../build/meshdrop-helper');
// a red 2×2 PNG
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==', 'base64');

describe.skipIf(process.platform !== 'linux' || !existsSync(bin))('Android Desk windows in the helper', () => {
  let dir = '';
  let desk: DeskSession;
  const problems: string[] = [];
  const script = (name: string, body: string) => {
    writeFileSync(join(dir, name), `#!/bin/bash\nD='${dir}'\n${body}`);
    chmodSync(join(dir, name), 0o755);
  };
  const read = (name: string) => (existsSync(join(dir, name)) ? readFileSync(join(dir, name), 'utf8') : '');
  const adb = () => read('adb.log').split('\n');
  const until = async (what: () => unknown) => {
    for (let i = 0; i < 160 && !what(); i++) await new Promise((r) => setTimeout(r, 50));
    expect(what(), what.toString()).toBeTruthy();
  };
  /** What the toolbar of the window on display `n` asks. */
  const press = (n: number, line: string) => writeFileSync(join(dir, `say-${n}`), `MESHDROP_TOOLBAR ${line}\n`);
  const dock = (n: number) => { try { return readFileSync(read(`dock-${n}`).trim(), 'utf8').trim().split('\n'); } catch { return []; } };
  const start = () => new DeskSession(bin, { toolbar: join(dir, 'toolbar'), engine: join(dir, 'toolbar'), plain: join(dir, 'plain'), icons: join(dir, 'icons'), hold: join(dir, 'hold'), dark: true },
    { ...process.env, PATH: `${dir}:${process.env.PATH}`, TMPDIR: join(dir, 'tmp') }, (e) => problems.push(e.message));

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'mdrop-desk-'));
    problems.length = 0;
    for (const d of ['icons', 'tmp']) mkdirSync(join(dir, d));
    writeFileSync(join(dir, 'icons/com.a.one.png'), PNG);
    writeFileSync(join(dir, 'n'), '0');
    writeFileSync(join(dir, 'sdk'), '34');
    writeFileSync(join(dir, 'night'), 'no');
    script('toolbar', `
      if [[ "$*" == *--list-apps* ]]; then echo ' - One   com.a.one'; echo ' * Two   com.a.two'; exit; fi
      echo "$*" >> $D/scrcpy.log
      [[ "$*" == *bad.app* ]] && { echo 'ERROR: no such app' >&2; exit 1; }
      n=$(($(<$D/n)+1)); echo $n > $D/n
      echo "$MESHDROP_TOOLBAR_APPS" > $D/dock-$n; echo "$MESHDROP_TOOLBAR $MESHDROP_TOOLBAR_ORIENT $MESHDROP_TOOLBAR_THEME $MESHDROP_TOOLBAR_DEVICE" > $D/env-$n
      echo "[server] INFO: New display: 1280x800/180 (id=$n)"
      while sleep 0.05; do [ -e $D/say-$n ] && { cat $D/say-$n; rm $D/say-$n; }; done`);
    script('plain', 'echo "$*" >> $D/plain.log; exec sleep 30');
    script('adb', `
      echo "$*" >> $D/adb.log; shift 3
      case "$*" in
        'getprop ro.build.version.sdk') cat $D/sdk;;
        *resolve-activity*) echo "priority=0"; echo "\${!#}/.Main";;
        'settings get system screen_off_timeout') echo 30000;;
        'settings get '*) echo null;;
        'dumpsys power') echo "  mWakefulness=$(cat $D/power 2>/dev/null || echo Awake)";;
        'cmd uimode night') echo "Night mode: $(<$D/night)";;
        'cmd uimode night '*) echo "\${!#}" > $D/night; echo "Night mode: \${!#}";;
      esac`);
    desk = start();
  });
  afterEach(async () => {
    await desk.quit();
    rmSync(dir, { recursive: true, force: true });
  });

  const opts = { serial: 'USB1', mode: 'app', pkg: 'com.a.one', label: 'One', deviceLabel: 'Pho\u0301ne ☎', audio: true };

  it('opens an app, turns it, and moves it in and out of a group', async () => {
    const id = await desk.call<number>('launch', { opts });
    await until(() => desk.windows[0]?.displayId === 1);
    expect(desk.windows).toEqual([{ id, serial: 'USB1', kind: 'app', label: 'One', audio: true, pkg: 'com.a.one', displayId: 1, orient: 'landscape' }]);
    expect(read('scrcpy.log')).toContain('--start-app=+com.a.one');
    expect(read('env-1').trim()).toBe('app landscape dark Phone');
    // turned: the app goes to a new window, as it is, and the sound with it
    press(1, 'portrait');
    await until(() => desk.windows.length === 1 && desk.windows[0]!.displayId === 2);
    expect(desk.windows[0]).toMatchObject({ orient: 'portrait', audio: true, pkg: 'com.a.one' });
    expect(read('scrcpy.log').split('\n')[1]).toMatch(/--new-display=800x1280\/180 --start-app=com\.a\.one /);
    // into a group, which gets a second app
    press(2, 'join');
    await until(() => desk.windows.length === 1 && desk.windows[0]!.kind === 'group' && desk.windows[0]!.displayId === 3);
    const group = desk.windows[0]!.id;
    await until(() => dock(3).length === 3);
    expect(dock(3)).toEqual(['ready\tdark', '2\tcom.a.one\tOne', '0\tcom.a.two\tTwo']);
    expect(readFileSync(join(read('dock-3').trim(), '../com.a.one.rgba'))).toHaveLength(32 * 32 * 4);
    press(3, 'open com.a.two');
    await until(() => desk.windows[0]?.active === 'com.a.two');
    expect(desk.windows[0]).toMatchObject({ id: group, apps: ['com.a.one', 'com.a.two'], label: 'App Group' });
    expect(adb()).toContain('-s USB1 shell am start --display 3 -f 0x10200000 -n com.a.two/.Main');
    expect(await desk.call('group', { opts: { ...opts, pkg: 'com.a.one' } })).toBe(group);
    press(3, 'back');
    await until(() => adb().includes('-s USB1 shell input -d 3 keyevent 4'));
    // out again: the group keeps the other
    press(3, 'standalone');
    await until(() => desk.windows.length === 2 && desk.windows[0]!.active === 'com.a.two');
    expect(desk.windows.map((w) => [w.kind, w.apps, w.audio])).toEqual([['group', ['com.a.two'], true], ['app', undefined, false]]);
    await desk.call('groupClose', { window: group, pkg: 'com.a.two' });
    expect(adb()).toContain('-s USB1 shell am force-stop --user current com.a.two');
    expect(desk.windows[0]).toMatchObject({ id: group, apps: [] });
    await desk.call('closeAll');
    expect(desk.windows).toEqual([]);
    await until(() => readdirSync(join(dir, 'tmp')).length === 0); // the docks' folders are gone
    expect(problems).toEqual([]);
  });

  it('one mirror a phone, the first window has the sound, and says what is wrong', async () => {
    const mirror = await desk.call<number>('launch', { opts: { serial: 'USB1', mode: 'mirror', audio: true } });
    expect(await desk.call('launch', { opts: { serial: 'USB1', mode: 'mirror' } })).toBe(mirror);
    await desk.call('launch', { opts });
    expect(desk.windows.map((w) => [w.kind, w.audio])).toEqual([['mirror', true], ['app', false]]);
    press(1, 'home');
    await until(() => adb().includes('-s USB1 shell input keyevent 3'));
    await expect(desk.call('launch', { opts: { ...opts, pkg: 'com.bad.app' } })).rejects.toThrow('ERROR: no such app');
    await expect(desk.call('launch', { opts: { ...opts, pkg: 'x; reboot' } })).rejects.toThrow('Unknown app.');
    await expect(desk.call('launch', { opts: { ...opts, serial: '$(x)' } })).rejects.toThrow('Unknown phone.');
    await expect(desk.call('orient', { window: 99, orient: 'portrait' })).rejects.toThrow('That window is closed.');
    expect(desk.windows).toHaveLength(2);
  });

  it('keeps an older phone awake while it has a window, and gives its settings back', async () => {
    writeFileSync(join(dir, 'sdk'), '31');
    const id = await desk.call<number>('launch', { opts: { ...opts, stayAwake: true, turnScreenOff: true } });
    expect(JSON.parse(read('hold/USB1.json'))).toEqual({ serial: 'USB1', saved: [['system', 'screen_off_timeout', '30000'], ['secure', 'lock_screen_lock_after_timeout', 'null']] });
    expect(adb()).toContain('-s USB1 shell settings put system screen_off_timeout 2147483647');
    writeFileSync(join(dir, 'power'), 'Asleep');
    await until(() => read('plain.log').includes('--turn-screen-off'));
    writeFileSync(join(dir, 'power'), 'Awake');
    await desk.call('close', { window: id });
    expect(existsSync(join(dir, 'hold/USB1.json'))).toBe(false);
    expect(adb().filter((l) => /put|delete/.test(l)).slice(-2)).toEqual(['-s USB1 shell settings put system screen_off_timeout 30000', '-s USB1 shell settings delete secure lock_screen_lock_after_timeout']);
    // the app goes away without a word: the same
    await desk.call('launch', { opts: { ...opts, stayAwake: true } });
    expect(existsSync(join(dir, 'hold/USB1.json'))).toBe(true);
    await desk.quit();
    expect(existsSync(join(dir, 'hold/USB1.json'))).toBe(false);
  });

  it("links a phone's theme to the PC's", async () => {
    expect(await desk.call('theme', { serial: 'USB1' })).toBe(false);
    expect(await desk.call('theme', { serial: 'USB1', enabled: true })).toBe(true);
    expect(read('night').trim()).toBe('yes');
    desk.dark(false);
    await until(() => read('night').trim() === 'no');
    desk.dark(true);
    await until(() => read('night').trim() === 'yes');
    expect(await desk.call('theme', { serial: 'USB1', enabled: false })).toBe(false);
    expect(read('night').trim()).toBe('no');
    // changed on the phone meanwhile: it stays so
    await desk.call('theme', { serial: 'USB1', enabled: true });
    writeFileSync(join(dir, 'night'), 'auto');
    await desk.quit();
    expect(read('night').trim()).toBe('auto');
  });
});
