// Shared keyboard and mouse: on the PC, which phone sits past which screen edge and how it is driven;
// on the phone, which PCs may drive it and what Android needs for that.
import { useEffect, useRef, useState, type KeyboardEvent as RKeyboardEvent } from 'react';
import type { AppState, DeviceView, KvmAccel, KvmSettings, KvmSide, KvmTarget } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { Glyph, Switch } from './Kit.tsx';
import { Peer } from './Peer.tsx';
import { mark, t } from '../i18n.ts';

const EDGE_CHOICES: [Exclude<KvmSide, 'off'>, string][] = [
  ['left', mark('Left')],
  ['right', mark('Right')],
  ['top', mark('Top')],
  ['bottom', mark('Bottom')],
];
const ACCEL_CHOICES: [KvmAccel, string][] = [
  ['off', mark('Off')],
  ['low', mark('Low')],
  ['medium', mark('Medium')],
  ['high', mark('High')],
];
const PHONE_ICON = 'M7 2h10v20H7zM11 18h2';
const QR_ICON = 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h-3zM18 18h3v3h-3zM18 14h3M14 18v3';
const KEYBOARD_ICON = 'M2 6h20v12H2zM6 10h.01M10 10h.01M14 10h.01M18 10h.01M8 14h8';

/** Browser KeyboardEvent.code -> Linux evdev keycode (matches KvmKeys.java). */
const DOM_TO_EVDEV: Record<string, number> = {
  Escape: 1, Digit1: 2, Digit2: 3, Digit3: 4, Digit4: 5, Digit5: 6, Digit6: 7, Digit7: 8, Digit8: 9, Digit9: 10, Digit0: 11,
  Minus: 12, Equal: 13, Backspace: 14, Tab: 15,
  KeyQ: 16, KeyW: 17, KeyE: 18, KeyR: 19, KeyT: 20, KeyY: 21, KeyU: 22, KeyI: 23, KeyO: 24, KeyP: 25,
  BracketLeft: 26, BracketRight: 27, Enter: 28,
  KeyA: 30, KeyS: 31, KeyD: 32, KeyF: 33, KeyG: 34, KeyH: 35, KeyJ: 36, KeyK: 37, KeyL: 38,
  Semicolon: 39, Quote: 40, Backquote: 41, Backslash: 43,
  KeyZ: 44, KeyX: 45, KeyC: 46, KeyV: 47, KeyB: 48, KeyN: 49, KeyM: 50,
  Comma: 51, Period: 52, Slash: 53, Space: 57,
  Home: 102, ArrowUp: 103, PageUp: 104, ArrowLeft: 105, ArrowRight: 106, End: 107, ArrowDown: 108, PageDown: 109, Insert: 110, Delete: 111,
};

/** Direct PC-keyboard typing into a paired phone (no mouse edge-switching required). */
function PhoneKeyboardCard({ phones, run }: { phones: DeviceView[]; run: Run }) {
  const online = phones.find((p) => p.reach !== 'offline') ?? phones[0];
  const [pickedId, setPickedId] = useState<string | undefined>(() => online?.deviceId);
  const activeId = phones.some((p) => p.deviceId === pickedId) ? pickedId : online?.deviceId;
  const phone = phones.find((p) => p.deviceId === activeId);
  const [draft, setDraft] = useState('');
  const queue = useRef<{ t: 'key'; k: number; d: boolean; m: number }[]>([]);
  const busy = useRef(false);
  const targetRef = useRef(activeId);
  if (targetRef.current !== activeId) {
    queue.current = [];
    targetRef.current = activeId;
  }

  const flush = async () => {
    const id = targetRef.current;
    if (busy.current || !id || queue.current.length === 0) return;
    busy.current = true;
    const events = queue.current.splice(0, 64);
    try {
      const r = await window.meshdrop.appSend(id, { kind: 'kvm', x: 0, y: 0, events });
      if (r.status >= 400) {
        const b = (r.body ?? {}) as { error?: string; reason?: string };
        void run(() => Promise.reject(new Error(b.reason ?? b.error ?? t('The phone did not accept keyboard input.'))));
      }
    } catch (e) {
      void run(() => Promise.reject(e instanceof Error ? e : new Error(String(e))));
    } finally {
      busy.current = false;
      if (queue.current.length > 0) void flush();
    }
  };

  const tapKey = (k: number, m = 0) => {
    if (!phone || phone.reach === 'offline') return;
    queue.current.push({ t: 'key', k, d: true, m }, { t: 'key', k, d: false, m });
    void flush();
  };

  const onKeyDown = (e: RKeyboardEvent<HTMLInputElement>) => {
    const code = DOM_TO_EVDEV[e.code];
    if (!code) return;
    const mods = (e.shiftKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.altKey ? 4 : 0) | (e.metaKey ? 8 : 0);
    // keep the input clean for special/modifier keys; printable chars also show briefly in the box
    if (e.ctrlKey || e.altKey || e.metaKey || code === 1 || code === 15 || code === 28 || code >= 102) e.preventDefault();
    tapKey(code, mods);
    if (code === 28) setDraft('');
  };

  const disabled = !phone || phone.reach === 'offline';

  return (
    <div className="rcard">
      <div className="rcard-head">
        <div className="row">
          <span className="kvm-kbd-ico" aria-hidden="true">
            <Glyph d={KEYBOARD_ICON} />
          </span>
          <div>
            <h2>{t('Type on a phone with this PC keyboard')}</h2>
            <p className="muted rcard-sub">{t('Tap a text box on your phone, then type here—every key goes straight to the phone.')}</p>
          </div>
        </div>
      </div>

      {phones.length === 0 ? (
        <p className="muted">{t('Pair a phone first.')}</p>
      ) : (
        <div className="kvm-type-body">
          <div className="cam-phone-pills" role="radiogroup" aria-label={t('Phone')}>
            {phones.map((p) => {
              const selected = p.deviceId === activeId;
              const offline = p.reach === 'offline';
              return (
                <button
                  key={p.deviceId}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  className={`cam-phone-pill${selected ? ' selected' : ''}${offline ? ' offline' : ''}`}
                  onClick={() => setPickedId(p.deviceId)}
                >
                  <span className={`status-dot${offline ? '' : ' on'}`} aria-hidden="true" />
                  <Peer text={p.alias} />
                </button>
              );
            })}
          </div>

          <input
            className="kvm-type-input"
            disabled={disabled}
            aria-label={t('Type on a phone with this PC keyboard')}
            placeholder={
              phone
                ? disabled
                  ? t('{name} is away right now.', { name: phone.alias })
                  : t('Click here and type on {name}…', { name: phone.alias })
                : t('Pair a phone first.')
            }
            value={draft}
            onChange={(e) => setDraft(e.target.value.length > 120 ? '' : e.target.value)}
            onKeyDown={onKeyDown}
          />

          <div className="row wrap">
            <button type="button" disabled={disabled} onClick={() => tapKey(1)}>
              {t('Back')}
            </button>
            <button type="button" disabled={disabled} onClick={() => tapKey(125)}>
              {t('Home')}
            </button>
            <button type="button" disabled={disabled} onClick={() => tapKey(28)}>
              {t('Enter')}
            </button>
            <button type="button" disabled={disabled} onClick={() => tapKey(14)}>
              {t('Backspace')}
            </button>
            <button type="button" disabled={disabled} onClick={() => tapKey(30, 2)}>
              {t('Select all')}
            </button>
            <button type="button" disabled={disabled} onClick={() => tapKey(47, 2)}>
              {t('Paste')}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/** Names of evdev key codes for a recorded shortcut. */
const KEY_NAMES: Record<number, string> = {
  1: 'Esc', 14: 'Backspace', 15: 'Tab', 28: 'Enter', 41: '`', 57: 'Space', 58: 'Caps Lock', 12: '-', 13: '=', 26: '[', 27: ']', 39: ';', 40: "'", 43: '\\', 51: ',', 52: '.', 53: '/',
  102: 'Home', 103: 'Up', 104: 'Page Up', 105: 'Left', 106: 'Right', 107: 'End', 108: 'Down', 109: 'Page Down', 110: 'Insert', 111: 'Delete', 119: 'Pause', 70: 'Scroll Lock', 87: 'F11', 88: 'F12',
};
'QWERTYUIOP'.split('').forEach((c, i) => (KEY_NAMES[16 + i] = c));
'ASDFGHJKL'.split('').forEach((c, i) => (KEY_NAMES[30 + i] = c));
'ZXCVBNM'.split('').forEach((c, i) => (KEY_NAMES[44 + i] = c));
'1234567890'.split('').forEach((c, i) => (KEY_NAMES[2 + i] = c));
for (let i = 0; i < 10; i++) KEY_NAMES[59 + i] = `F${i + 1}`;

/** combo:super+44 -> Super+Z */
function comboLabel(spec: string): string {
  const mods: Record<string, string> = { ctrl: 'Ctrl', shift: 'Shift', alt: 'Alt', super: 'Super' };
  return spec
    .replace(/^combo:/, '')
    .split('+')
    .map((p) => mods[p] ?? KEY_NAMES[Number(p)] ?? `#${p}`)
    .join('+');
}

/** The PC: Keyboard and mouse page. */
export function KvmPc({ state, run, phones }: { state: AppState; run: Run; phones: DeviceView[] }) {
  const k = state.settings.kvm;
  const view = state.kvm;
  const [recording, setRecording] = useState(false);
  if (!k || !view) return null;
  const save = (patch: Partial<KvmSettings>) => run(() => window.meshdrop.setSettings({ kvm: { ...k, ...patch } }));
  const target = (id: string): KvmTarget => k.targets.find((x) => x.deviceId === id) ?? { deviceId: id, side: 'off', mode: 'a11y' };
  const setTarget = (id: string, patch: Partial<KvmTarget>) => {
    const next = { ...target(id), ...patch };
    // one phone per edge: a phone moved onto a taken edge takes it over
    const others = k.targets.filter((x) => x.deviceId !== id).map((x) => (next.side !== 'off' && x.side === next.side ? { ...x, side: 'off' as const } : x));
    return save({ targets: [...others, next].filter((x) => x.side !== 'off' || x.mode === 'adb') });
  };
  // a newly ticked phone takes the first edge no other phone uses
  const freeSide = (id: string): KvmSide =>
    (['right', 'left', 'top', 'bottom'] as KvmSide[]).find((e) => !k.targets.some((x) => x.deviceId !== id && x.side === e)) ?? 'right';
  const anyAdb = k.targets.some((x) => x.mode === 'adb' && x.side !== 'off');
  const driving = view.driving ? phones.find((d) => d.deviceId === view.driving)?.alias ?? t('a phone') : undefined;
  const statusText = !k.on
    ? t('Off: your mouse and keyboard stay on this PC.')
    : driving
      ? t('Now using {name}.', { name: driving })
      : view.running
        ? view.armed
          ? t('Now push the pointer toward a phone.')
          : k.edges
            ? t('Ready: push the pointer toward a phone.')
            : t('Ready: press the shortcut, then push the pointer toward a phone.')
        : t('Starting…');

  return (
    <div className="kvm-stack">
      <div className={`rcard kvm-hero${k.on ? ' active' : ''}`}>
        <div className="kvm-hero-top">
          <div className="kvm-hero-text">
            <div className="row">
              <h2>{t('Share my mouse and keyboard with phones')}</h2>
              <span className={`chip ${k.on ? (view.error ? 'warn' : 'ok') : ''}`}>{k.on ? (driving ? t('Active') : view.running ? t('On') : t('Starting…')) : t('Off')}</span>
            </div>
            <p className="muted rcard-sub">{statusText}</p>
          </div>
          <div className="row">
            {k.on && driving && (
              <button className="primary" onClick={() => void run(() => window.meshdrop.kvmRelease())}>
                {t('Bring it back')}
              </button>
            )}
            <Switch checked={k.on} label={t('Share my mouse and keyboard with phones')} onChange={(on) => void save({ on })} />
          </div>
        </div>
        {k.on && view.error && (
          <div className="banner warn row space kvm-banner" role="alert">
            <span>{view.error}</span>
            {!view.running &&
              (view.direct === false ? (
                <button className="primary" onClick={() => void run(() => window.meshdrop.kvmDirect(true))}>
                  {t('Set up once')}
                </button>
              ) : (
                <button onClick={() => void save({})}>{t('Try again')}</button>
              ))}
          </div>
        )}
        {k.on && view.directRule && (
          <div className="kvm-rule-row">
            <span className="muted">{t('Set up once is done: Reefora Drop and apps you run can read the keyboard.')}</span>
            <button className="link" onClick={() => void run(() => window.meshdrop.kvmDirect(false))}>
              {t('Undo set up')}
            </button>
          </div>
        )}
      </div>

      <PhoneKeyboardCard phones={phones} run={run} />

      <div className="rcard">
        <div className="rcard-head">
          <div>
            <h2>{t('Which phones')}</h2>
            <p className="muted rcard-sub">{t('Tick each phone to use, and pick where it sits next to this screen.')}</p>
          </div>
        </div>
        {phones.length === 0 ? (
          <p className="muted">{t('Pair a phone first.')}</p>
        ) : (
          <div className="kvm-phones">
            {phones.map((d) => {
              const tg = target(d.deviceId);
              const enabled = tg.side !== 'off';
              return (
                <div key={d.deviceId} className={`kvm-phone-card${enabled ? ' on' : ''}`}>
                  <div className="kvm-phone-head">
                    <span className="kvm-phone-ico" aria-hidden="true">
                      <Glyph d={PHONE_ICON} />
                    </span>
                    <span className="kvm-phone-title">
                      <strong>
                        <Peer text={d.alias} />
                      </strong>
                      <span className="muted">{enabled ? t(EDGE_CHOICES.find(([s]) => s === tg.side)?.[1] ?? 'Right') : t('Not used')}</span>
                    </span>
                    <Switch
                      checked={enabled}
                      label={t('Use {name}', { name: d.alias })}
                      onChange={(on) => void setTarget(d.deviceId, { side: on ? freeSide(d.deviceId) : 'off' })}
                    />
                  </div>
                  <div className="kvm-phone-controls">
                    <div className="kvm-ctrl-group">
                      <span className="kvm-ctrl-label">{t('Where the phone is')}</span>
                      <div className="segmented kvm-seg" role="group" aria-label={t('Where the phone is')}>
                        {EDGE_CHOICES.map(([side, label]) => (
                          <button
                            key={side}
                            type="button"
                            disabled={!enabled}
                            className={tg.side === side ? 'active' : ''}
                            aria-pressed={tg.side === side}
                            onClick={() => void setTarget(d.deviceId, { side })}
                          >
                            {t(label)}
                          </button>
                        ))}
                      </div>
                    </div>
                    <div className="kvm-ctrl-group">
                      <span className="kvm-ctrl-label">{t('How the phone is driven')}</span>
                      <div className="segmented kvm-seg" role="group" aria-label={t('How the phone is driven')}>
                        <button
                          type="button"
                          className={tg.mode === 'a11y' ? 'active' : ''}
                          aria-pressed={tg.mode === 'a11y'}
                          onClick={() => void setTarget(d.deviceId, { mode: 'a11y' })}
                        >
                          {t('Normal (Accessibility)')}
                        </button>
                        <button
                          type="button"
                          className={tg.mode === 'adb' ? 'active' : ''}
                          aria-pressed={tg.mode === 'adb'}
                          onClick={() => void setTarget(d.deviceId, { mode: 'adb' })}
                        >
                          {t('Wireless debugging (real mouse)')}
                        </button>
                      </div>
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      <div className="rcard kvm-opts">
        <div className="rcard-head">
          <h2>{t('Switching and pointer')}</h2>
        </div>
        <div className="sgroup-card kvm-sgroup">
          <div className="srow">
            <span className="srow-text">
              <span className="srow-label">{t('Shortcut')}</span>
              <span className="srow-hint">
                {recording
                  ? t('Press your new shortcut now: two or three keys together, then let them go.')
                  : t("Press the shortcut, then move the pointer toward the side where a phone sits: this PC's mouse, touchpad and keyboard go to that phone. Push the pointer back past the phone's edge to come home; nothing switches until the next shortcut.")}
              </span>
            </span>
            <span className="srow-ctrl row">
              <select aria-label={t('Shortcut')} value={k.hotkey ?? 'superz'} onChange={(e) => void save({ hotkey: e.target.value as NonNullable<KvmSettings['hotkey']> })}>
                {k.hotkey?.startsWith('combo:') && <option value={k.hotkey}>{comboLabel(k.hotkey)}</option>}
                <option value="superz">{t('Super (Windows key) + Z')}</option>
                <option value="ctrlshift">{t('Ctrl+Shift, pressed and let go together')}</option>
                <option value="shifts">{t('Both Shift keys together')}</option>
                <option value="ctrl2">{t('Ctrl twice quickly')}</option>
              </select>
              <button
                disabled={recording || !view.running}
                onClick={() => {
                  setRecording(true);
                  void run(() => window.meshdrop.kvmRecordHotkey()).finally(() => setRecording(false));
                }}
              >
                {t('Change')}
              </button>
            </span>
          </div>

          <label className="srow srow-click">
            <span className="srow-text">
              <span className="srow-label">{t('Switch by pushing past the edge without the shortcut')}</span>
              <span className="srow-hint">{t('Off by default: Ubuntu does not tell apps where the pointer is, so Reefora Drop guesses, and a guess that drifts can switch while you are only clicking.')}</span>
            </span>
            <span className="srow-ctrl">
              <Switch checked={k.edges === true} label={t('Switch by pushing past the edge without the shortcut')} onChange={(on) => void save({ edges: on })} />
            </span>
          </label>

          <div className="srow">
            <span className="srow-text">
              <span className="srow-label">{t('Pointer speed on the phone')}</span>
            </span>
            <span className="srow-ctrl row kvm-slider-ctrl">
              <input type="range" aria-label={t('Pointer speed on the phone')} min={0.25} max={8} step={0.25} value={k.speed} onChange={(e) => void save({ speed: Number(e.target.value) })} />
              <span className="kvm-speed-pill">{k.speed.toFixed(2)}×</span>
            </span>
          </div>

          <div className="srow">
            <span className="srow-text">
              <span className="srow-label">{t('Pointer acceleration')}</span>
              <span className="srow-hint">{t('Quick moves go further, slow ones stay precise. Changes apply at once, even while you use the phone.')}</span>
            </span>
            <span className="srow-ctrl">
              <div className="segmented" role="radiogroup" aria-label={t('Pointer acceleration')}>
                {ACCEL_CHOICES.map(([val, label]) => (
                  <button
                    key={val}
                    type="button"
                    role="radio"
                    aria-checked={(k.accel ?? 'medium') === val}
                    className={(k.accel ?? 'medium') === val ? 'active' : ''}
                    onClick={() => void save({ accel: val })}
                  >
                    {t(label)}
                  </button>
                ))}
              </div>
            </span>
          </div>

          {anyAdb && (
            <div className="srow">
              <span className="srow-text">
                <span className="srow-label">{t('Right click')}</span>
              </span>
              <span className="srow-ctrl">
                <div className="segmented" role="radiogroup" aria-label={t('Right click')}>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={k.rightClick === 'back'}
                    className={k.rightClick === 'back' ? 'active' : ''}
                    onClick={() => void save({ rightClick: 'back' })}
                  >
                    {t('Back, like a phone')}
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={k.rightClick === 'click'}
                    className={k.rightClick === 'click' ? 'active' : ''}
                    onClick={() => void save({ rightClick: 'click' })}
                  >
                    {t('Right click, like a PC')}
                  </button>
                </div>
              </span>
            </div>
          )}
        </div>

        <details className="help kvm-help">
          <summary>{t('How Normal and Wireless debugging differ')}</summary>
          <p className="muted">
            {t('Normal works on every phone: turn on "Reefora Drop: PC mouse and keyboard" in its Accessibility settings. Clicks become taps, the wheel scrolls, and typing goes into the field you tap.')}
          </p>
          <p className="muted">
            {t('Wireless debugging is a real mouse and keyboard (hover, right click, live drags, every key), but the phone needs Developer options and pairing once; after a phone restart, turn wireless debugging on again.')}
          </p>
        </details>
      </div>
    </div>
  );
}

/** Home (PC): Wireless debugging pairing with QR code scanning and manual IP:port + code entry. */
export function WirelessDebuggingCard({ state, run }: { state: AppState; run: Run }) {
  const view = state.kvm;
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<'qr' | 'manual'>('qr');
  const [hostPort, setHostPort] = useState('');
  const [code, setCode] = useState('');

  useEffect(() => {
    if (!open && view?.qrPair?.state === 'waiting') void window.meshdrop.kvmQrStop?.();
  }, [open, view?.qrPair?.state]);

  if (!view || state.platform === 'android') return null;
  const qr = view.qrPair;

  const startQr = () => void run(() => window.meshdrop.kvmQrStart!());
  const stopQr = () => void run(() => window.meshdrop.kvmQrStop!());

  return (
    <div className="rcard wdbg-card">
      <div className="rcard-head">
        <div className="row">
          <span className="wdbg-ico" aria-hidden="true">
            <Glyph d={QR_ICON} />
          </span>
          <div>
            <h2>{t('Wireless debugging')}</h2>
            <p className="muted rcard-sub">
              {view.adb.length === 0
                ? t('Pair a phone with a QR code or pairing code for real mouse and keyboard.')
                : t('Found: {list}', { list: view.adb.map((a) => `${a.model ?? a.serial} (${a.state === 'device' ? t('ready') : a.state})`).join(', ') })}
            </p>
          </div>
        </div>
        <div className="row">
          <button onClick={() => void run(() => window.meshdrop.kvmAdbRefresh())}>{t('Look again')}</button>
          <button
            className={open ? '' : 'primary'}
            onClick={() => {
              const next = !open;
              setOpen(next);
              if (next && mode === 'qr' && window.meshdrop.kvmQrStart) startQr();
            }}
          >
            {open ? t('Close') : t('Pair phone')}
          </button>
        </div>
      </div>

      {open && (
        <div className="wdbg-body">
          <div className="segmented" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={mode === 'qr'}
              className={mode === 'qr' ? 'active' : ''}
              onClick={() => {
                setMode('qr');
                if (window.meshdrop.kvmQrStart && qr?.state !== 'waiting') startQr();
              }}
            >
              {t('Scan QR code')}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === 'manual'}
              className={mode === 'manual' ? 'active' : ''}
              onClick={() => {
                setMode('manual');
                if (qr?.state === 'waiting') stopQr();
              }}
            >
              {t('Enter code manually')}
            </button>
          </div>

          {mode === 'qr' && (
            <div className="wdbg-qr">
              <p className="muted">{t('On the phone: Settings › Developer options › Wireless debugging › Pair device with QR code.')}</p>
              {qr?.state === 'waiting' && qr.svg && (
                <div className="wdbg-qr-box">
                  <img className="qr" src={`data:image/svg+xml;base64,${btoa(qr.svg)}`} alt={t('Wireless debugging QR code')} width={180} height={180} />
                  <span className="muted">{t('Waiting for phone to scan…')}</span>
                  <div className="row">
                    <button onClick={startQr}>{t('New QR code')}</button>
                    <button onClick={stopQr}>{t('Cancel')}</button>
                  </div>
                </div>
              )}
              {qr?.state === 'paired' && (
                <div className="row space wdbg-status ok">
                  <span>{t('Phone paired and ready.')}</span>
                  <button onClick={startQr}>{t('Pair another')}</button>
                </div>
              )}
              {qr?.state === 'error' && (
                <div className="row space wdbg-status err">
                  <span className="error-text">{qr.message ?? t('Pairing failed.')}</span>
                  <button className="primary" onClick={startQr}>
                    {t('Try again')}
                  </button>
                </div>
              )}
              {!qr && (
                <button className="primary" onClick={startQr}>
                  {t('Show QR code')}
                </button>
              )}
            </div>
          )}

          {mode === 'manual' && (
            <div className="wdbg-manual">
              <p className="muted">{t('On the phone: Settings › Developer options › Wireless debugging › Pair device with pairing code. Enter what it shows here.')}</p>
              <div className="row wrap">
                <input placeholder={t('IP address:port')} value={hostPort} onChange={(e) => setHostPort(e.target.value.trim())} />
                <input placeholder={t('6-digit code')} inputMode="numeric" maxLength={6} value={code} onChange={(e) => setCode(e.target.value.replace(/\D/g, ''))} />
                <button
                  className="primary"
                  disabled={!hostPort || code.length !== 6}
                  onClick={() =>
                    void run(async () => {
                      await window.meshdrop.kvmPair(hostPort, code);
                      setCode('');
                    }, t('Phone paired and ready.'))
                  }
                >
                  {t('Pair')}
                </button>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** The phone: which PCs may drive it, and the Android switches that needs. */
export function KvmPhone({ state, run, pcs }: { state: AppState; run: Run; pcs: DeviceView[] }) {
  const s = state.settings;
  const p = state.kvmPhone;
  if (!p || pcs.length === 0) return null;
  const allow = (id: string, on: boolean) =>
    run(() => window.meshdrop.setSettings({ remoteFrom: on ? [...s.remoteFrom.filter((x) => x !== id), id] : s.remoteFrom.filter((x) => x !== id) }));
  const some = pcs.some((d) => s.remoteFrom.includes(d.deviceId));
  const by = p.drivenBy ? pcs.find((d) => d.deviceId === p.drivenBy)?.alias : undefined;
  return (
    <>
      <h2>{t("A PC's mouse and keyboard")}</h2>
      <p className="muted">{t("Let a PC use this phone with its mouse, touchpad and keyboard: on the PC, push the pointer past the screen edge you picked for this phone.")}</p>
      {by && <p>{t('{name} is using this phone now.', { name: by })}</p>}
      <ul className="list">
        {pcs.map((d) => (
          <li key={d.deviceId}>
            <label className="toggle">
              <input type="checkbox" checked={s.remoteFrom.includes(d.deviceId)} onChange={(e) => void allow(d.deviceId, e.target.checked)} /> {t('Let {name} control this phone', { name: d.alias })}
            </label>
          </li>
        ))}
      </ul>
      {some && p.a11yStopped && (
        <p className="error-text">
          {t('Android stopped "Reefora Drop: PC mouse and keyboard" although it is switched on. Turn it off and on again in Accessibility. On Xiaomi, also allow Autostart for Reefora Drop.')}
        </p>
      )}
      {some && (
        <div className="row wrap">
          {!p.a11y && (
            <button className="primary" onClick={() => void run(() => window.meshdrop.keepAliveAction!('kvm-accessibility'))}>
              {p.a11yStopped ? t('Open Accessibility') : t('Turn on in Accessibility')}
            </button>
          )}
          {p.a11y && <span className="muted">{t('Accessibility: on.')}</span>}
          {!p.a11y && !p.overlay && (
            <button onClick={() => void run(() => window.meshdrop.keepAliveAction!('kvm-overlay'))}>{t('Show the pointer over other apps')}</button>
          )}
          <button onClick={() => void run(() => window.meshdrop.keepAliveAction!('kvm-developer'))}>{t('Wireless debugging settings')}</button>
        </div>
      )}
    </>
  );
}
