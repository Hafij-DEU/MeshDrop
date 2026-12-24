// Everything MeshDrop needs from the system, in one list with a status chip and a button each: on a
// phone the keep-alive steps, notification access, the mouse-and-keyboard service and photo access;
// on a PC the mouse-and-keyboard access, start at login and the clipboard shortcut. Shown once, on the
// first start (Setup), and kept under General → Permissions.
import { useState } from 'react';
import type { AppState } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { LANGS, langChoice, mark, setLangChoice, t, type Lang, type LangChoice } from '../i18n.ts';
import { Chip, Row, Switch, useSettings } from './Kit.tsx';

const WINDOWS = /Windows NT/.test(navigator.userAgent);
export const DEFAULT_BINDING = '<Primary><Alt>c';
/** A GTK accelerator as people read it: <Primary><Alt>c is Ctrl+Alt+C. */
export const keysLabel = (b: string): string =>
  b.replace(/<(Primary|Control|Ctrl)>/gi, 'Ctrl+').replace(/<Alt>/gi, 'Alt+').replace(/<Shift>/gi, 'Shift+').replace(/<(Super|Meta)>/gi, 'Super+').replace(/\+([a-z])$/, (_, k: string) => '+' + k.toUpperCase());
const SETUP_KEY = 'md.setupDone';

/** True until the first-start setup was finished or skipped on this device. */
export function setupPending(): boolean {
  try {
    if (new URLSearchParams(location.search).has('test')) return false;
    return !localStorage.getItem(SETUP_KEY) && !localStorage.getItem('md.keepAliveShown');
  } catch {
    return false;
  }
}
function setupDone(): void {
  try {
    localStorage.setItem(SETUP_KEY, '1');
  } catch {
    /* no storage: shown again next start */
  }
}
/** Shows the first-start setup again (General); App listens for this event. */
export const SETUP_EVENT = 'md-setup';
export function showSetup(): void {
  window.dispatchEvent(new Event(SETUP_EVENT));
}

/** How many of the permissions still need the user (for the dot on General). */
export function permissionsMissing(state: AppState): number {
  if (state.platform === 'android') {
    let n = (state.keepAlive?.steps ?? []).filter((s) => !s.done).length;
    if (state.notifyAccess === false) n++;
    return n;
  }
  return state.kvm && state.kvm.direct === false ? 1 : 0;
}

export function LanguageSelect() {
  const [choice, setChoice] = useState(langChoice);
  return (
    <select
      aria-label={mark('Language')}
      value={choice}
      onChange={(e) => {
        const v = e.target.value as LangChoice;
        setChoice(v);
        void setLangChoice(v);
      }}
    >
      <option value="system">{t('System')}</option>
      {(Object.keys(LANGS) as Lang[]).map((l) => (
        <option key={l} value={l} lang={l}>
          {LANGS[l]}
        </option>
      ))}
    </select>
  );
}

/** The permission rows (no card around them). */
export function PermissionRows({ state, run, inSettings }: { state: AppState; run: Run; inSettings?: boolean }) {
  const api = window.meshdrop;
  const [value, set] = useSettings(state, run);
  const [shortcut, setShortcut] = useState(false);
  if (state.platform === 'android') {
    const act = (id: string) => () => void run(() => api.keepAliveAction!(id));
    const k = state.kvmPhone;
    return (
      <>
        {(state.keepAlive?.steps ?? []).map((s) => (
          <Row key={s.id} label={s.label} find={`perm:${s.id}`} hint={s.id === 'battery' || s.id === 'battery-saver' ? t('So the phone does not stop Reefora Drop in the background') : undefined}>
            <Chip ok={!!s.done} />
            {!s.done && api.keepAliveAction && <button className="primary" onClick={act(s.id)}>{t('Allow')}</button>}
          </Row>
        ))}
        {state.notifyAccess !== undefined && (
          <Row label={mark('Notification access')} hint={t('Shows this phone’s notifications on your PC')}>
            <Chip ok={state.notifyAccess} />
            {!state.notifyAccess && api.keepAliveAction && <button className="primary" onClick={act('notification-access')}>{t('Allow')}</button>}
          </Row>
        )}
        {state.smsAccess !== undefined && (
          <Row label={mark('SMS')} hint={t('Lets your PC read and send SMS from this phone, without USB debugging')}>
            <Chip ok={state.smsAccess} />
            {!state.smsAccess && api.keepAliveAction && <button className="primary" onClick={act('sms')}>{t('Allow')}</button>}
          </Row>
        )}
        {state.callAccess !== undefined && (
          <Row label={mark('Phone calls')} hint={t('Lets your PC show recent calls and call from this phone, without USB debugging')}>
            <Chip ok={state.callAccess} />
            {!state.callAccess && api.keepAliveAction && <button className="primary" onClick={act('phone')}>{t('Allow')}</button>}
          </Row>
        )}
        {k && (
          <>
            <Row label={mark('Accessibility service')} hint={t('Lets your PC’s mouse and keyboard work this phone')}>
              <Chip ok={k.a11y && !k.a11yStopped} />
              {(!k.a11y || k.a11yStopped) && api.keepAliveAction && <button onClick={act('kvm-accessibility')}>{t('Open')}</button>}
            </Row>
            <Row label={mark('Display over other apps')} hint={t('Draws the PC’s pointer on this phone')}>
              <Chip ok={k.overlay} />
              {!k.overlay && api.keepAliveAction && <button onClick={act('kvm-overlay')}>{t('Open')}</button>}
            </Row>
          </>
        )}
        {state.backup && api.backupPermission && (
          <Row label={mark('Photos and videos')} hint={t('For photo backup to your PC')}>
            <Chip ok={state.backup.permission} />
            {!state.backup.permission && <button onClick={() => void run(() => api.backupPermission!())}>{t('Allow')}</button>}
          </Row>
        )}
      </>
    );
  }
  return (
    <>
      {state.kvm && api.kvmDirect && (
        <Row label={mark('Mouse and keyboard access')} hint={t('Lets this PC’s mouse and keyboard move on to your phones. Asks for your password once.')}>
          <Chip ok={state.kvm.direct !== false} />
          {state.kvm.direct === false && (
            <button className="primary" onClick={() => void run(() => api.kvmDirect!(true))}>
              {t('Set up once')}
            </button>
          )}
        </Row>
      )}
      {!inSettings && (
      <>
      <Row label={mark('Start Reefora Drop when I log in')} hint={t('So your devices can always reach this PC')} asLabel>
        <Switch checked={value.autostart} onChange={(on) => set({ autostart: on })} />
      </Row>
      <Row label={mark('Show notifications')} hint={t('When files arrive or a device asks for something')} asLabel>
        <Switch checked={value.notifications} onChange={(on) => set({ notifications: on })} />
      </Row>
      <Row label={mark('Keyboard shortcut')} hint={<><code>{keysLabel(DEFAULT_BINDING)}</code> {t('sends what is on your clipboard')}</>}>
        {shortcut ? (
          <Chip ok text={t('Added')} />
        ) : (
          <button
            onClick={() =>
              void run(() => api.registerClipboardShortcut(DEFAULT_BINDING), t('Shortcut added')).then((r) => r !== undefined && setShortcut(true))
            }
          >
            {WINDOWS ? t('Turn on') : t('Add')}
          </button>
        )}
      </Row>
      </>
      )}
    </>
  );
}

/** The first-start screen: language, device name and every permission, before the app. */
export function Setup({ state, run, onDone }: { state: AppState; run: Run; onDone: () => void }) {
  const [value, set] = useSettings(state, run);
  const [name, setName] = useState(value.alias);
  const finish = () => {
    if (name.trim() && name !== value.alias) set({ alias: name.trim() });
    setupDone();
    onDone();
  };
  return (
    <div className="setup">
      <div className="setup-box">
        <span className="logo setup-logo" aria-hidden="true" />
        <h1>{t('Set up Reefora Drop')}</h1>
        <p className="muted">{t('Give Reefora Drop what it needs now, so nothing stops it later.')}</p>
        <div className="sgroup-card">
          <Row label={mark('Language')}>
            <LanguageSelect />
          </Row>
          <Row label={mark('Device name')} hint={t('How your other devices see this one')} stack>
            <input aria-label={mark('Device name')} value={name} maxLength={64} onChange={(e) => setName(e.target.value)} />
          </Row>
        </div>
        <h2 className="sgroup-title">{t('Permissions')}</h2>
        <div className="sgroup-card">
          <PermissionRows state={state} run={run} />
        </div>
        <div className="setup-foot">
          <span className="muted">{t('You can change these later in Settings → General.')}</span>
          <button onClick={finish}>{t('Skip for now')}</button>
          <button className="primary" onClick={finish}>
            {t('Done')}
          </button>
        </div>
      </div>
    </div>
  );
}
