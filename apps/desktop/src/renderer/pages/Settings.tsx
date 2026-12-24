import { ReleaseNotesButton } from '../components/ReleaseNotes.tsx';
// The settings, one page per subject (General, Appearance, Received files, Clipboard, Notifications,
// Network, No Wi-Fi), each made of titled groups of rows that save at once.
import { useEffect, useState } from 'react';
import type { AppState, PhoneAppsView, Settings as S } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { QrShareSwitch } from './QrShare.tsx';
import { mark, t } from '../i18n.ts';
import { PALETTES, THEMES, onThemeChange, palette, setPalette, setThemeChoice, themeChoice, type Palette } from '../theme.ts';
import { Group, Row, SaveField, SectionedPage, SettingSwitch, Switch, introsHidden, showAllIntros, useSettings } from '../components/Kit.tsx';
import { Peer } from '../components/Peer.tsx';
import { DEFAULT_BINDING, keysLabel, LanguageSelect, PermissionRows, showSetup } from '../components/Permissions.tsx';

/** Windows: MeshDrop holds the shortcut itself (GNOME keeps it in its settings on Linux). */
const WINDOWS = /Windows NT/.test(navigator.userAgent);

type PageProps = { state: AppState; run: Run };

/** Appearance: kept on this device, applied at once. */
function Theme() {
  const [choice, setChoice] = useState(themeChoice);
  useEffect(() => onThemeChange(() => setChoice(themeChoice())), []);
  return (
    <div className="segmented" role="radiogroup" aria-label={t('Theme')}>
      {THEMES.map(([v, label]) => (
        <button
          key={v}
          role="radio"
          aria-checked={choice === v}
          className={choice === v ? 'active' : ''}
          onClick={() => {
            setThemeChoice(v);
            setChoice(v);
          }}
        >
          {t(label)}
        </button>
      ))}
    </div>
  );
}

const PALETTE_NAME: Record<Palette, string> = {
  system: mark('System (PC)'),
  aurora: mark('Aurora'),
  ocean: mark('Ocean'),
  sunset: mark('Sunset'),
  forest: mark('Forest'),
  candy: mark('Candy'),
  neon: mark('Neon'),
  graphite: mark('Graphite'),
};

/** Colours: one swatch per palette, kept on this device, applied at once. */
function Colours() {
  const [choice, setChoice] = useState(palette);
  return (
    <div className="swatches" role="radiogroup" aria-label={t('Colours')}>
      {PALETTES.map((p) => (
        <button
          key={p}
          role="radio"
          aria-checked={choice === p}
          className={`swatch${choice === p ? ' active' : ''}`}
          data-palette={p}
          onClick={() => {
            setPalette(p);
            setChoice(p);
          }}
        >
          <span className="swatch-chip" aria-hidden="true" />
          {t(PALETTE_NAME[p])}
        </button>
      ))}
    </div>
  );
}

/** How to connect without a router: Bluetooth, a phone's hotspot, or USB/Bluetooth tethering. */
function NoWifiHelp({ android }: { android: boolean }) {
  return (
    <details className="help">
      <summary>{t('How to connect with no Wi-Fi router')}</summary>
      <ul>
        <li>
          <b>{t('Bluetooth')}</b>:{' '}
          {android
            ? t("pair the devices once in the phone's Bluetooth settings. Paired Reefora Drop devices then connect by themselves when they share no network. Files, clipboard, remote control, media keys, notifications and sound work over Bluetooth; the camera needs Wi-Fi. Choose Auto, Wi-Fi only or Bluetooth only per device under Paired devices.")
            : t("pair the devices once in the system's Bluetooth settings. Paired Reefora Drop devices then connect by themselves when they share no network. Files, clipboard, remote control, media keys, notifications and sound work over Bluetooth; the camera needs Wi-Fi. Choose Auto, Wi-Fi only or Bluetooth only per device under Paired devices.")}
        </li>
        <li>
          <b>{t('Phone hotspot')}</b>:{' '}
          {t('start a hotspot on a phone and join it from the other devices. Reefora Drop finds them as on any network; if it does not, add the device by its address (Send → Add a device).')}
        </li>
        <li>
          <b>{t('USB tethering')}</b>:{' '}
          {t('plug the phone into the PC and turn on Settings → Network → Hotspot & tethering → USB tethering.')}{' '}
          <b>{t('Bluetooth tethering')}</b>{' '}
          {t('works the same way over a paired phone. Both give a small network between the phone and the PC.')}
        </li>
        {!android && (
          <li>
            {t(
              'With "never use the phone\'s mobile data" on, this PC keeps its internet and DNS off a phone\'s hotspot that Reefora Drop joined: Reefora Drop works over it, nothing else does. A hotspot or tether you join yourself works as usual.',
            )}
          </li>
        )}
      </ul>
    </details>
  );
}

/** M14: host a hotspot (devices linked over Bluetooth get its password) or join one, where this device can. */
function Hotspot({ state, run }: { state: AppState; run: Run }) {
  const [ssid, setSsid] = useState('');
  const [psk, setPsk] = useState('');
  const [ask, setAsk] = useState<{ network: string; go: () => Promise<void> } | null>(null);
  const nw = state.noWifi;
  const api = window.meshdrop;
  if (!nw || !api.hotspotStart || !api.hotspotJoin || !api.hotspotStop) return null;
  const { hotspotStart, hotspotJoin, hotspotStop } = api;
  // the Wi-Fi is on a network: say so and go on only when the user agrees
  const leaving = (go: (leave: boolean) => Promise<void>) => async () => {
    try {
      await go(false);
    } catch (e) {
      const m = /wifi-busy:(.*)$/.exec(e instanceof Error ? e.message : String(e));
      if (m) setAsk({ network: m[1]!, go: () => go(true) });
      else await run(() => Promise.reject(e));
    }
  };
  const h = nw.hotspot;
  const offer = nw.offer;
  return (
    <>
      {nw.guarded && nw.guarded.length > 0 && <p className="muted">{t("Not using the phone's mobile data on: {list}.", { list: nw.guarded.join(', ') })}</p>}
      {ask && (
        <div className="sync-folder">
          <p>{t('This device\'s Wi-Fi is on "{network}". It leaves that network until the hotspot is stopped.', { network: ask.network })}</p>
          <div className="row">
            <button className="primary" onClick={() => { const go = ask.go; setAsk(null); void run(go); }}>{t('Continue')}</button>
            <button onClick={() => setAsk(null)}>{t('Cancel')}</button>
          </div>
        </div>
      )}
      {h?.role === 'host' && (
        <div className="sync-folder">
          <p>
            {t('Hotspot')} <b>{h.ssid}</b> {t('is on. Password:')} <b>{h.psk}</b>
          </p>
          {h.qrSvg && <img className="qr" src={`data:image/svg+xml;base64,${btoa(h.qrSvg)}`} alt={t('Wi-Fi QR code')} width={180} height={180} />}
          <p className="muted">{t('Devices linked over Bluetooth got the password and join on their own. Others scan the code or type it.')}</p>
          <button onClick={() => void run(hotspotStop)}>{t('Stop hotspot')}</button>
        </div>
      )}
      {h?.role === 'joined' && (
        <div className="row space">
          <span>{t('On hotspot')} <b>{h.ssid}</b>.</span>
          <button onClick={() => void run(hotspotStop)}>{t('Leave')}</button>
        </div>
      )}
      {!h && offer && (
        <div className="sync-folder">
          <p>
            {offer.alias ?? t('A device')} {t('shares hotspot')} <b>{offer.ssid}</b>.
          </p>
          {offer.error && <p className="error-text">{offer.error}</p>}
          <div className="row">
            <button className="primary" disabled={offer.joining} onClick={() => void leaving((leave) => hotspotJoin(offer.ssid, offer.psk, offer.hosts, leave))()}>
              {offer.joining ? t('Joining…') : t('Join')}
            </button>
            <button onClick={() => void run(hotspotStop)}>{t('Dismiss')}</button>
          </div>
        </div>
      )}
      {!h && (
        <>
          <div className="row">
            <button onClick={() => void leaving((leave) => hotspotStart(leave))()}>{t('Start a hotspot here')}</button>
          </div>
          <div className="row">
            <input placeholder={t('Hotspot name')} value={ssid} maxLength={32} onChange={(e) => setSsid(e.target.value)} />
            <input placeholder={t('Password')} type="password" value={psk} maxLength={63} onChange={(e) => setPsk(e.target.value)} />
            <button disabled={ssid === '' || psk.length < 8} onClick={() => void leaving((leave) => hotspotJoin(ssid, psk, [], leave))()}>
              {t('Join hotspot')}
            </button>
          </div>
        </>
      )}
    </>
  );
}

/** About: who made MeshDrop and where to find them. */
export function About() {
  const [nativeInfo, setNativeInfo] = useState<{ engine?: string; arch?: string; threads?: number } | null>(null);
  useEffect(() => {
    const fn = (window.meshdrop as { nativeEngineInfo?: () => Promise<string> }).nativeEngineInfo;
    if (!fn) return;
    void fn().then(
      (raw) => {
        try {
          setNativeInfo(JSON.parse(raw));
        } catch {
          /* ignore */
        }
      },
      () => undefined,
    );
  }, []);
  const link = (href: string, text: string) => (
    <a className="about-link" href={href} target="_blank" rel="noreferrer">{text}</a>
  );
  return (
    <>
      <div className="about-hero">
        <span className="logo" aria-hidden="true" />
        <div>
          <p className="about-name">Reefora Drop</p>
          <p className="muted">{t('Developed by Md. Hafijur Rahman')}</p>
        </div>
        <span className="about-version">{__APP_VERSION__}</span>
      </div>
      <Group>
        <Row label={mark('What’s new')} hint={t('The last releases and what changed')}>
          <ReleaseNotesButton />
        </Row>
        {nativeInfo?.engine && (
          <Row label={mark('Engine')} hint={nativeInfo.engine === 'rust' ? `Rust (${nativeInfo.arch ?? 'aarch64'}, ${nativeInfo.threads ?? 1} threads · SHA-256/MD5/UDP)` : nativeInfo.engine} />
        )}
        <Row label={mark('Licence')} hint="GPL-3.0">
          {link('https://github.com/Hafij-DEU/MeshDrop/blob/main/LICENSE', t('Open'))}
        </Row>
        <Row label={mark('Source code')} hint="github.com/Hafij-DEU/MeshDrop">
          {link('https://github.com/Hafij-DEU/MeshDrop', t('Open'))}
        </Row>
        <Row label={mark('Privacy')} hint="PRIVACY.md">
          {link('https://github.com/Hafij-DEU/MeshDrop/blob/main/PRIVACY.md', t('Open'))}
        </Row>
        <Row
          label={mark('Third-party software')}
          hint={t('Third-party software: Electron, React, ws, qrcode (MIT/ISC), ZXing and AndroidX (Apache-2.0). Speaks the LocalSend protocol (MIT) to talk to LocalSend apps.')}
        >
          {link('https://github.com/Hafij-DEU/MeshDrop/blob/main/THIRD_PARTY_NOTICES.md', t('Full notices'))}
        </Row>
      </Group>
      <p className="muted about-note">{t('This app was generated with AI. Developer support may not be available.')}</p>
    </>
  );
}


/** General: permissions, this device, start-up, the clipboard shortcut, advanced. */
export function GeneralPage({ state, run }: PageProps) {
  const android = state.platform === 'android';
  const [value, set] = useSettings(state, run);
  const [binding, setBinding] = useState(DEFAULT_BINDING);
  const [confirm, setConfirm] = useState(false);
  // a PC's permissions are only the mouse-and-keyboard access (start-up and the shortcut have their groups here)
  const perms = android || !!(state.kvm && window.meshdrop.kvmDirect);
  const trusted = state.devices.filter((d) => d.trusted && d.role !== 'localsend');
  const allowRemote = (id: string, on: boolean) =>
    set({ remoteFrom: on ? [...value.remoteFrom.filter((x) => x !== id), id] : value.remoteFrom.filter((x) => x !== id) });
  const sections = [
    ...(perms ? [mark('Permissions')] : []),
    mark('This device'),
    ...(android ? [] : [mark('Start-up'), mark('Keyboard shortcut'), mark('Devices that may control this PC')]),
    mark('Advanced'),
  ];
  return (
    <SectionedPage sections={sections}>
      {perms && (
        <Group title={mark('Permissions')} hint={t('What Reefora Drop needs from the system. Anything amber still needs you.')}>
          <PermissionRows state={state} run={run} inSettings />
        </Group>
      )}
      <Group title={mark('This device')}>
        <Row label={mark('Device name')} hint={t('How your other devices see this one')}>
          <SaveField label={mark('Device name')} value={value.alias} maxLength={64} onSave={(v) => v.trim() && set({ alias: v.trim() })} />
        </Row>
        <Row label={mark('Port')} hint={t('Other devices connect to this number. Change it only if another app uses it.')}>
          <SaveField label={mark('Port')} type="number" min={0} max={65535} value={value.port} onSave={(v) => set({ port: Number(v) })} className="narrow" />
        </Row>
      </Group>
      {!android && (
        <Group title={mark('Start-up')}>
          <SettingSwitch k="autostart" label={mark('Start Reefora Drop when I log in')} hint={t('So your devices can always reach this PC')} value={value} set={set} />
          <SettingSwitch k="startHidden" label={mark('Start in the tray (no window)')} value={value} set={set} />
          <SettingSwitch k="closeToTray" label={mark('Keep running in the tray when the window is closed')} hint={t('Closing the window does not stop receiving')} value={value} set={set} />
        </Group>
      )}
      {!android && (
        <Group title={mark('Keyboard shortcut')}>
          <Row
            label={mark('Keyboard shortcut')}
            hint={WINDOWS ? t('A shortcut that opens a small window to send what is on your clipboard (while Reefora Drop runs, also in the tray).') : t('Adds a GNOME shortcut that opens a small window to send what is on your clipboard.')}
            stack
          >
            <span className="row">
              <input aria-label={t('Shortcut')} value={binding} onChange={(e) => setBinding(e.target.value)} />
              <button onClick={() => setConfirm(true)}>{t('Set up keyboard shortcut')}</button>
            </span>
          </Row>
        </Group>
      )}
      {!android && (
        <Group
          title={mark('Devices that may control this PC')}
          hint={`${t('They can move the pointer, type, press media keys, lock, sleep or shut down this PC, and open apps.')}${WINDOWS ? t(' Windows does not ask first; windows of apps run as administrator ignore it.') : t(' The first time, GNOME asks you to allow remote interaction.')}`}
        >
          {state.inputError && <p className="error-text sgroup-pad">{state.inputError}</p>}
          {trusted.length === 0 ? (
            <div className="sgroup-pad muted">{t('No paired device yet.')}</div>
          ) : (
            trusted.map((d) => (
              <label key={d.deviceId} className="srow srow-click">
                <span className="srow-text">
                  <span className="srow-label">
                    <Peer text={d.alias} />
                  </span>
                </span>
                <span className="srow-ctrl">
                  <Switch checked={value.remoteFrom.includes(d.deviceId)} label={d.alias} onChange={(on) => allowRemote(d.deviceId, on)} />
                </span>
              </label>
            ))
          )}
          <SettingSwitch k="openLinks" label={mark('Open links my devices send with "Open on device"')} value={value} set={set} />
        </Group>
      )}
      <Group title={mark('Advanced')}>
        <SettingSwitch k="countDevice" label={mark('Count this device')} hint={t('Once a day, tells the developer that one more device uses Reefora Drop. It sends the version, the system and a code that changes every month, no name and no files.')} value={value} set={set} />
        <Row label={mark('Show the setup again')} hint={t('The first-start screen with every permission')}>
          <button onClick={showSetup}>{t('Show')}</button>
        </Row>
        {!android && (
          <Row label={mark('Open config folder')} hint={t('Keys, paired devices and settings of this device')}>
            <button onClick={() => void run(() => window.meshdrop.openConfigFolder())}>{t('Open')}</button>
          </Row>
        )}
      </Group>
      {confirm && (
        <div className="modal-backdrop">
          <div role="dialog" aria-modal="true" aria-labelledby="sc-title" className="modal">
            <h2 id="sc-title">{t('Add this shortcut?')}</h2>
            <p>
              {WINDOWS ? t('Reefora Drop will open “Send clipboard” when you press ') : t('GNOME will run “Reefora Drop: send clipboard” when you press ')}<code>{keysLabel(binding)}</code>.{WINDOWS ? t(' It replaces the one set before.') : t(' Your other custom shortcuts stay as they are.')}
            </p>
            <div className="row">
              <button onClick={() => setConfirm(false)}>{t('Cancel')}</button>
              <button
                className="primary"
                onClick={() => {
                  setConfirm(false);
                  void run(() => window.meshdrop.registerClipboardShortcut(binding), t('Shortcut added'));
                }}
              >
                {t('Add shortcut')}
              </button>
            </div>
          </div>
        </div>
      )}
    </SectionedPage>
  );
}

/** Appearance: language, theme, colours, the pictures on the pages. */
export function AppearancePage() {
  const [hidden, setHidden] = useState(introsHidden);
  const [tabletDock, setTabletDock] = useState<'auto' | 'always' | 'off'>(
    () => (localStorage.getItem('md.tablet.dock') as 'auto' | 'always' | 'off' | null) ?? 'auto',
  );
  const [settingsFab, setSettingsFab] = useState<boolean>(
    () => localStorage.getItem('md.settings.fab') !== 'off',
  );
  const pickTabletDock = (v: 'auto' | 'always' | 'off') => {
    setTabletDock(v);
    localStorage.setItem('md.tablet.dock', v);
    window.dispatchEvent(new Event('md-tablet-dock'));
  };
  const toggleSettingsFab = (on: boolean) => {
    setSettingsFab(on);
    localStorage.setItem('md.settings.fab', on ? 'on' : 'off');
    window.dispatchEvent(new Event('md-tablet-dock'));
  };
  return (
    <>
      <Group title={mark('Appearance')}>
        <Row label={mark('Language')} hint={t('Names stay in their own language')}>
          <LanguageSelect />
        </Row>
        <Row label={mark('Theme')} stack>
          <Theme />
        </Row>
        <Row label={mark('Colours')} hint={t('The accent and the gradients of the app')} stack>
          <Colours />
        </Row>
        <Row
          label={mark('Tablet bottom bar')}
          hint={t('Show the floating bottom bar on larger screens alongside the permanent sidebar')}
          stack
        >
          <div className="segmented" role="radiogroup" aria-label={t('Tablet bottom bar')}>
            {(
              [
                ['auto', mark('Portrait only')],
                ['always', mark('Always')],
                ['off', mark('Off')],
              ] as const
            ).map(([v, lbl]) => (
              <button key={v} type="button" role="radio" aria-checked={tabletDock === v} className={tabletDock === v ? 'active' : ''} onClick={() => pickTabletDock(v)}>
                {t(lbl)}
              </button>
            ))}
          </div>
        </Row>
        <Row
          label={mark('Floating settings button')}
          hint={t('Show a quick Settings button at the bottom-right corner on phone and tablet')}
        >
          <input type="checkbox" checked={settingsFab} onChange={(e) => toggleSettingsFab(e.target.checked)} />
        </Row>
        <Row label={mark('Feature pictures')} hint={hidden ? t('{n} dismissed', { n: hidden }) : t('The pictures at the top of the pages')}>
          <button
            disabled={!hidden}
            onClick={() => {
              showAllIntros();
              setHidden(0);
            }}
          >
            {t('Show all again')}
          </button>
        </Row>
      </Group>
    </>
  );
}

/** Received files: where they go, sorting, receipts, printing, clean-up. */
export function FilesPage({ state, run }: PageProps) {
  const android = state.platform === 'android';
  const [value, set] = useSettings(state, run);
  return (
    <>
      <Group title={mark('Where files go')}>
        {android ? (
          <Row label={mark('Save received files in')}>
            <code>Download/MeshDrop</code>
          </Row>
        ) : (
          <Row label={mark('Save received files in')} hint={value.inbox} stack>
            <span className="row">
              <SaveField label={mark('Inbox folder')} className="grow" value={value.inbox} onSave={(v) => set({ inbox: v })} />
              <button
                onClick={() =>
                  void run(async () => {
                    const p = await window.meshdrop.pickFolder();
                    if (p) set({ inbox: p });
                  })
                }
              >
                {t('Choose…')}
              </button>
              <button onClick={() => void run(() => window.meshdrop.openInbox())}>{t('Open')}</button>
            </span>
          </Row>
        )}
        {!android && (
          <SettingSwitch k="sortInbox" label={mark('Smart inbox: put received files in Images, Videos, Audio, Documents, Archives or Other')} value={value} set={set} />
        )}
        {!android && (
          <Row label={mark('Delete received files after')} hint={t('Pinned items stay')}>
            <select aria-label={t('Clean-up')} value={value.cleanupDays} onChange={(e) => set({ cleanupDays: Number(e.target.value) })}>
              {[...new Set([0, 7, 30, 90, 365, value.cleanupDays])].sort((a, b) => a - b).map((d) => (
                <option key={d} value={d}>
                  {d === 0 ? t('never') : t('{n} days', { n: d })}
                </option>
              ))}
            </select>
          </Row>
        )}
      </Group>
      <Group title={mark('When something arrives')}>
        <SettingSwitch k="sendReceipts" label={mark('Read receipts: tell the sender when I open what it sent')} value={value} set={set} />
        <SettingSwitch k="shareFiles" label={mark('Let my devices open my files')} hint={android ? t('Your paired PCs can open this phone’s storage (Device files)') : t('Your paired devices can open your Home folder and drives (Device files)')} value={value} set={set} />
        {!android && <SettingSwitch k="printFromDevices" label={mark('Print files my devices send with "Print on PC"')} value={value} set={set} />}
      </Group>
    </>
  );
}

/** Clipboard: the shared clipboard (the page's switch) and putting received text on the clipboard. */
export function ClipboardPage({ value, set }: { value: S; set: (p: Partial<S>) => void }) {
  return (
    <Group title={mark('Clipboard')}>
      <SettingSwitch k="clipboardSync" label={mark('Shared clipboard: text I copy goes to my online devices')} hint={t('Copy on one device, paste on the other')} value={value} set={set} />
      <SettingSwitch k="clipboardReceive" label={mark('Put received clipboard text on my clipboard')} hint={t('When a device sends its clipboard to this one')} value={value} set={set} />
    </Group>
  );
}

/** Notifications: MeshDrop's own (the page's switch), and where the phone's ones are. */
export function NotificationsPage({ state, value, set, go }: { state: AppState; value: S; set: (p: Partial<S>) => void; go: (page: 'Remote') => void }) {
  const notes = (state.phoneNotes ?? []).length;
  const [phone, setPhone] = useState<PhoneAppsView>({ apps: [], browsers: [] });
  useEffect(() => void window.meshdrop.phoneApps?.().then(setPhone, () => {}), []);
  const picked = value.phoneBrowsers ?? {};
  const pick = (app: string, browser: string) => {
    const { [app]: _, ...rest } = picked;
    set({ phoneBrowsers: browser ? { ...rest, [app]: browser } : rest });
  };
  return (
    <>
      <Group title={mark('Reefora Drop')}>
        <SettingSwitch k="notifications" label={mark('Show notifications')} hint={t('When files arrive or a device asks for something')} value={value} set={set} />
      </Group>
      <Group title={mark('Notifications from your phone')}>
        {state.platform !== 'android' && (
          <SettingSwitch k="phoneNotifications" label={mark('Show notifications from my phones')} value={value} set={set} />
        )}
        <Row
          label={mark('Notifications from your phone')}
          hint={notes ? (notes === 1 ? t('1 notification from your phone') : t('{n} notifications from your phone', { n: notes })) : t('They show under Remote, where you can answer or dismiss them')}
        >
          <button onClick={() => go('Remote')}>{t('Open')}</button>
        </Row>
      </Group>
      {phone.browsers.length > 0 && (
        <Group title={mark('Open phone apps in')} hint={t('What a click on a notification or call of the app opens on this PC')}>
          {phone.apps.map((a) => (
            <Row key={a.key} label={a.name}>
              <select aria-label={a.name} value={phone.browsers.some((b) => b.id === picked[a.key]) ? picked[a.key] : ''} onChange={(e) => pick(a.key, e.target.value)}>
                <option value="">{a.installed ? t('Automatic: {app}', { app: a.installed }) : t('Automatic: default browser')}</option>
                {phone.browsers.map((b) => (
                  <option key={b.id} value={b.id}>
                    {b.name}
                  </option>
                ))}
              </select>
            </Row>
          ))}
        </Group>
      )}
    </>
  );
}

/** Network: finding devices (the page's switch), guest links, add-ons. */
export function NetworkPage({ state, run, value, set }: PageProps & { value: S; set: (p: Partial<S>) => void }) {
  return (
    <>
      <Group title={mark('Finding devices')}>
        <SettingSwitch k="discovery" label={mark('Find devices on this network automatically')} hint={t('Off: add devices by their address (Send → Add a device)')} value={value} set={set} />
      </Group>
      <Group title={mark('Guests')}>
        <Row label={mark('A guest link works for')} hint={t('After that the link stops working')}>
          <select aria-label={t('Guest link length')} value={value.guestMinutes} onChange={(e) => set({ guestMinutes: Number(e.target.value) })}>
            {[...new Set([15, 30, 60, 120, 240, 480, 1440, value.guestMinutes])].sort((a, b) => a - b).map((m) => (
              <option key={m} value={m}>
                {m < 60 ? t('{n} minutes', { n: m }) : m === 60 ? t('1 hour') : t('{n} hours', { n: m / 60 })}
              </option>
            ))}
          </select>
        </Row>
      </Group>
      {state.platform === 'android' && (
        <Group title={mark('Engine')}>
          <SettingSwitch k="rustEngine" label={mark('Use the new Rust engine (experimental)')} hint={t('The engine of the desktop app. Turn it off if something stops working.')} value={value} set={set} />
        </Group>
      )}
      {window.meshdrop.qrShareSetEnabled && (
        <section className="sgroup" data-find="Share to Xiaomi">
          <div className="sgroup-card sgroup-pad">
            <QrShareSwitch run={run} />
          </div>
        </section>
      )}
      {state.platform !== 'android' && <p className="muted">{t('Internet access and relays are on the Mesh page.')}</p>}
    </>
  );
}

/** No Wi-Fi: Bluetooth (the page's switch), hotspots, sound quality over Bluetooth, how-to. */
export function NoWifiPage({ state, run, value, set }: PageProps & { value: S; set: (p: Partial<S>) => void }) {
  const android = state.platform === 'android';
  return (
    <>
      <Group title={mark('Bluetooth')}>
        <SettingSwitch k="bluetooth" label={mark('Use Bluetooth when there is no shared network')} hint={t('Pair the devices once in the system’s Bluetooth settings')} value={value} set={set} />
        <SettingSwitch k="allBluetooth" label={mark('Everything over Bluetooth (even on the same network)')} value={value} set={set} disabled={!value.bluetooth} />
        <Row label={mark('Sound over Bluetooth')} hint={t('Lower: fewer breaks. Higher: better sound.')}>
          <select aria-label={t('Sound over Bluetooth')} value={value.btSoundKbps} onChange={(e) => set({ btSoundKbps: Number(e.target.value) })}>
            {[8, 12, 16, 24, 32].map((k) => (
              <option key={k} value={k}>
                {k === 8 ? t('8 kbit/s (fewest breaks)') : k === 32 ? t('32 kbit/s (best sound)') : t('{n} kbit/s', { n: k })}
              </option>
            ))}
          </select>
        </Row>
        <Row label={mark('Wi-Fi sound transport')} hint={t('Classic keeps the original GStreamer/PipeWire stream. UDP + Opus (AudioRelay-style) prevents Wi-Fi dropouts.')}>
          <select
            aria-label={t('Wi-Fi sound transport')}
            value={value.audioTransport === 'pcm' ? 'adpcm' : (value.audioTransport ?? 'classic')}
            onChange={(e) => set({ audioTransport: e.target.value as 'classic' | 'udp-opus' | 'adpcm' | 'ultra' })}
          >
            <option value="classic">{t('TCP (Opus · Zero drops)')}</option>
            <option value="udp-opus">{t('UDP (20ms Opus + FEC · Balanced)')}</option>
            <option value="adpcm">{t('ADPCM (384 kbps · Zero codec delay)')}</option>
            <option value="ultra">{t('Ultra 5ms (SonoBus-style · Lowest lag)')}</option>
          </select>
        </Row>
      </Group>
      {(!android || state.noWifi) && (
        <Group title={mark('Hotspot')}>
          {!android && (
            <SettingSwitch k="tetherNoData" label={mark("When Reefora Drop joins a phone's hotspot, never use the phone's mobile data")} value={value} set={set} />
          )}
          {state.noWifi && (
            <div className="sgroup-pad">
              <Hotspot state={state} run={run} />
            </div>
          )}
        </Group>
      )}
      <NoWifiHelp android={android} />
    </>
  );
}

/** A settings page's main switch (the one in its head), or none. */
export const MAIN_SWITCH: Partial<Record<string, [keyof S, string]>> = {
  Clipboard: ['clipboardSync', mark('Shared clipboard')],
  Notifications: ['notifications', mark('Show notifications')],
  Network: ['discovery', mark('Find devices on this network automatically')],
  'No Wi-Fi': ['bluetooth', mark('Use Bluetooth when there is no shared network')],
};

