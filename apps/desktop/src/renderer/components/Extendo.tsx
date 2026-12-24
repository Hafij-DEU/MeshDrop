// MeshDrop second-screen setup, phone mirroring and shortcut help.
import { useEffect, useState, type CSSProperties } from 'react';
import type { AppState, ExtendoOpts, SecondScreenDecision, SecondScreenStatus } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { Switch } from './Kit.tsx';
import { mark, t } from '../i18n.ts';

const FPS = [30, 60, 90, 120] as const;
const SCALES = [1, 1.25, 1.5, 1.75, 2] as const;
const MIRROR_RES: [string, string][] = [
  ['native', mark('Full')],
  ['1920x1080', '1080p'],
  ['1280x720', '720p'],
];

type KeyRow = [string, string];
interface KeyGroup {
  title: string;
  icon: string;
  colors: [string, string];
  rows: KeyRow[];
}
interface KeyPart {
  title: string;
  hint: string;
  groups: KeyGroup[];
}

/** Every key and gesture, in parts (where you press it) and groups (what it does). */
const KEYS: KeyPart[] = [
  {
    title: mark('On this PC'),
    hint: mark('Keys that work anywhere on the PC while Extendo runs'),
    groups: [
      {
        title: mark('Second screen'),
        icon: 'M2 4h13v10H2zM17 7h5v12h-9v-3',
        colors: ['#84cc16', '#22c55e'],
        rows: [
          ['Ctrl+Alt+E', mark('Switch the tablet between Extend and Mirror')],
          ['Ctrl+Alt+X', mark('Disconnect the tablet')],
        ],
      },
      {
        title: mark('Files and addresses'),
        icon: 'M3 6h6l2 2h10v11H3z',
        colors: ['#0ea5e9', '#3b82f6'],
        rows: [
          [mark('Drop files'), mark('Drop files on the window to send them to the tablet')],
          [mark('Click address'), mark('Click a Wi-Fi address to copy it')],
        ],
      },
    ],
  },
  {
    title: mark('On the tablet'),
    hint: mark('Touch, pen and keyboard on the second screen'),
    groups: [
      {
        title: mark('Trackpad'),
        icon: 'M4 4h16v16H4zM12 14v6',
        colors: ['#8b5cf6', '#6366f1'],
        rows: [
          [mark('Tap'), mark('Trackpad: left-click')],
          [mark('2-finger tap'), mark('Trackpad: right-click')],
          [mark('3-finger tap'), mark('Trackpad: middle-click')],
          [mark('2-finger drag'), mark('Trackpad: scroll')],
          [mark('Press & hold'), mark('Trackpad: drag')],
        ],
      },
      {
        title: mark('Touch, pen and keyboard'),
        icon: 'M12 19l7-7 3 3-7 7-3-3zM18 13l-1.5-7.5L2 2l3.5 14.5L13 18l5-5z',
        colors: ['#ec4899', '#f43f5e'],
        rows: [
          [mark('Touchscreen mode'), mark('Touch the PC directly; pinch and swipe work on GNOME')],
          [mark('Stylus / mouse'), mark('Points directly; stylus button = right-click')],
          [mark('Tablet keyboard'), mark('Types directly on the PC')],
          [mark('‹ Edge handle'), mark('Open toolbar: keyboard, Ctrl/Alt/Shift/Super, copy, paste, files')],
        ],
      },
    ],
  },
  {
    title: mark('In a phone mirror window'),
    hint: mark('Keys for a phone screen shown on the PC'),
    groups: [
      {
        title: mark('Phone buttons'),
        icon: 'M7 2h10v20H7zM11 18h2',
        colors: ['#3b82f6', '#6366f1'],
        rows: [
          ['Alt+H · ' + 'middle-click', mark('Home')],
          ['Alt+B · ' + 'right-click', mark('Back')],
          ['Alt+S', mark('Recent apps')],
          ['Alt+M', mark('Menu')],
          ['Alt+↑ / Alt+↓', mark('Volume up / down')],
        ],
      },
      {
        title: mark('Screen and power'),
        icon: 'M12 3v8M6.3 7.3a8 8 0 1 0 11.4 0',
        colors: ['#f59e0b', '#f97316'],
        rows: [
          ['Alt+P', mark('Power button (lock / wake)')],
          ['Alt+O', mark('Turn phone screen off (mirroring keeps going)')],
          ['Alt+Shift+O', mark('Turn phone screen back on')],
          [mark('Right-click (screen off)'), mark('Wake the phone')],
          ['Alt+R', mark('Rotate the phone screen')],
        ],
      },
      {
        title: mark('Notifications'),
        icon: 'M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.94 1.94 0 0 0 3.4 0',
        colors: ['#ef4444', '#f97316'],
        rows: [
          ['Alt+N', mark('Open notifications')],
          ['Alt+Shift+N', mark('Close notifications')],
        ],
      },
      {
        title: mark('The window'),
        icon: 'M3 5h18v14H3zM3 9h18',
        colors: ['#14b8a6', '#22c55e'],
        rows: [
          ['Alt+F', mark('Fullscreen')],
          ['Alt+G', mark('Pixel-perfect size (1:1)')],
          ['Alt+W', mark('Fit window, remove black bars')],
          ['Alt+← / Alt+→', mark('Rotate only the mirror window')],
          ['Alt+Z / Alt+Shift+Z', mark('Freeze / unfreeze the picture')],
          [mark('Ctrl+drag'), mark('Pinch to zoom and rotate')],
          ['Alt+I', mark('Show frame rate in the log')],
        ],
      },
      {
        title: mark('Clipboard and files'),
        icon: 'M8 4h8v4H8zM6 6H4v15h16V6h-2',
        colors: ['#6366f1', '#a855f7'],
        rows: [
          ['Alt+C / Alt+X', mark('Copy / cut on the phone')],
          ['Alt+V', mark('Paste the PC clipboard on the phone')],
          ['Alt+Shift+V', mark('Type the PC clipboard as text')],
          [mark('Drag .apk'), mark('Install the app on the phone')],
          [mark('Drag any file'), mark('Copy it to the phone Download folder')],
        ],
      },
    ],
  },
];

function Ico({ d, size = 18 }: { d: string; size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={d} />
    </svg>
  );
}

function load<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw ? { ...(fallback as object), ...(JSON.parse(raw) as object) } as T : fallback;
  } catch {
    return fallback;
  }
}

interface ScreenOpts {
  mode: 'extend' | 'mirror';
  monitor: string;
  fps: number;
  bitrate: number;
  scale: number;
  usb: boolean;
  wifi: boolean;
}
interface MirrorOpts {
  res: string;
  fps: number;
  bitrate: number;
  audio: boolean;
  screenOff: boolean;
  awake: boolean;
}
const SCREEN0: ScreenOpts = { mode: 'extend', monitor: '', fps: 60, bitrate: 16, scale: 1, usb: true, wifi: true };
const MIRROR0: MirrorOpts = { res: 'native', fps: 60, bitrate: 8, audio: true, screenOff: false, awake: true };

type Tab = 'screen' | 'mirror' | 'keys';

export function ExtendoView({ state, run, status, onChange, section = 'second-screen' }: { state: AppState; run: Run; status: SecondScreenStatus; onChange: () => void; section?: 'second-screen' | 'mirror' }) {
  const { running, pairing, code, connected, error } = status;
  const [tab, setTab] = useState<Tab>(() => (section === 'mirror' ? 'mirror' : 'screen'));
  const [o, setO] = useState<ScreenOpts>(() => load('md.ext.screen', SCREEN0));
  const [m, setM] = useState<MirrorOpts>(() => load('md.ext.mirror', MIRROR0));
  const [codec, setCodec] = useState<'auto' | 'h264' | 'h265'>(() => load('md.desk.codec', 'auto'));
  const [applied, setApplied] = useState<string>('');
  const [monitors, setMonitors] = useState<string[]>([]);
  const adb = (state.kvm?.adb ?? []).filter((d) => d.state === 'device');
  const [picked, setPicked] = useState('');
  const serial = adb.some((d) => d.serial === picked) ? picked : (adb[0]?.serial ?? '');
  const phone = adb.find((d) => d.serial === serial);

  const go = (tb: Tab) => {
    setTab(tb);
    localStorage.setItem('md.ext.tab', tb);
  };
  const setScreen = (p: Partial<ScreenOpts>) => {
    const next = { ...o, ...p };
    setO(next);
    localStorage.setItem('md.ext.screen', JSON.stringify(next));
  };
  const setMirror = (p: Partial<MirrorOpts>) => {
    const next = { ...m, ...p };
    setM(next);
    localStorage.setItem('md.ext.mirror', JSON.stringify(next));
  };

  useEffect(() => {
    void window.meshdrop.kvmAdbRefresh?.().catch(() => undefined);
    void window.meshdrop.extendoMonitors?.().then(setMonitors, () => undefined);
  }, []);

  useEffect(() => {
    if (tab === 'mirror') void window.meshdrop.requestDebuggingFeature?.('mirror').catch(() => undefined);
  }, [tab]);

  const opts = (): ExtendoOpts => ({ mode: 'extend', fps: o.fps, bitrate: o.bitrate, scale: o.scale, usb: o.usb, wifi: o.wifi });
  const sig = JSON.stringify(opts());
  // options changed while it runs: they take effect after a restart
  const stale = running && applied !== '' && applied !== sig;
  const start = () =>
    void run(async () => {
      await window.meshdrop.extendoStart!(opts());
      setApplied(sig);
      onChange();
    }, t('Second screen started'));
  const stop = () =>
    void run(async () => {
      await window.meshdrop.extendoStop!();
      setApplied('');
      onChange();
    });
  const answerPairing = (decision: SecondScreenDecision) => {
    if (!pairing || !window.meshdrop.secondScreenPair) return;
    const id = pairing.id;
    void run(async () => {
      await window.meshdrop.secondScreenPair!(id, decision);
      onChange();
    });
  };
  useEffect(() => {
    if (running && !applied) setApplied(sig);
  }, [running]);

  const switchMode = () => {
    setScreen({ mode: o.mode === 'extend' ? 'mirror' : 'extend' });
    if (running) {
      setApplied(JSON.stringify({ ...opts(), mode: o.mode === 'extend' ? 'mirror' : 'extend' }));
      void run(() => window.meshdrop.extendoAction!('toggle-mode'));
    }
  };
  const mirror = () => {
    const deviceLabel = adb.find((d) => d.serial === serial)?.model;
    return void run(
      () =>
        window.meshdrop.deskLaunch!({
          serial,
          ...(deviceLabel ? { deviceLabel } : {}),
          mode: 'mirror',
          resolution: m.res,
          fps: m.fps,
          bitrate: m.bitrate,
          audio: m.audio,
          turnScreenOff: m.screenOff,
          stayAwake: m.awake,
          videoCodec: codec,
        }),
      t('Opening the phone’s screen'),
    );
  };
  const key = (code: number) => void run(() => window.meshdrop.deskKey!(serial, code));

  const modeLabel = o.mode === 'extend' ? t('Extend') : t('Mirror');

  const activeTab: Tab = section === 'second-screen' ? 'screen' : tab === 'keys' ? 'keys' : 'mirror';
  return (
    <div className="ext2">
      {section === 'mirror' && (
        <div className="ext2-tabs" role="tablist" aria-label={t('Phone screen mirroring')}>
          {(
            [
              ['mirror', mark('Phone screen'), 'M7 2h10v20H7zM11 18h2'],
              ['keys', mark('Keys'), 'M3 6h18v12H3zM7 10h.01M11 10h.01M15 10h.01M7 14h10'],
            ] as const
          ).map(([id, label, icon]) => (
            <button key={id} type="button" role="tab" aria-selected={activeTab === id} className={activeTab === id ? 'active' : ''} onClick={() => go(id)}>
              <Ico d={icon} size={16} /> {t(label)}
            </button>
          ))}
        </div>
      )}

      {activeTab === 'screen' && (
        <>
          <div className={`ext2-hero${running ? ' ext2-on' : ''}`} aria-live="polite">
            <div className="ext2-diagram" aria-hidden="true">
              <span className="ext2-dev ext2-pc">
                <Ico d="M2 4h20v13H2zM8 21h8M12 17v4" size={34} />
                <small>{o.monitor || state.self.alias}</small>
              </span>
              <span className="ext2-link">
                <i />
                <i />
                <i />
              </span>
              <span className={`ext2-dev ext2-tab${o.mode === 'mirror' ? ' mirror' : ''}`}>
                <Ico d="M5 3h14v18H5zM11 18h2" size={34} />
                <small>{modeLabel}</small>
              </span>
            </div>
            <div className="ext2-hero-text">
              <p className="ext2-title">{connected ? t('Connected to {device}', { device: connected }) : running ? t('Waiting for a phone or tablet') : t('The second screen is off')}</p>
              <p>
                {running
                  ? t('{mode} · {fps} Hz · {bitrate} Mbit/s', { mode: modeLabel, fps: o.fps, bitrate: o.bitrate })
                  : t('Start here, then open Second screen in Reefora Drop on the phone or tablet.')}
              </p>
              <div className="ext2-hero-btns">
                <button type="button" className={running ? 'ext2-btn-ghost' : 'ext2-btn-main'} disabled={!window.meshdrop.extendoStart} onClick={() => (running ? stop() : start())}>
                  {running ? t('Stop') : t('Start')}
                </button>
                {running && (
                  <>
                    <button type="button" className="ext2-btn-ghost" onClick={switchMode}>
                      {t('Switch to {mode}', { mode: o.mode === 'extend' ? t('Mirror') : t('Extend') })} <kbd>Ctrl+Alt+E</kbd>
                    </button>
                    <button type="button" className="ext2-btn-ghost" onClick={() => void run(() => window.meshdrop.extendoAction!('disconnect'))}>
                      {t('Disconnect the tablet')}
                    </button>
                  </>
                )}
              </div>
            </div>
          </div>

          {error && <p className="sgroup-card" role="alert">{error}</p>}
          {running && code && (
            <section className="sgroup-card ext2-security" aria-labelledby="second-screen-security">
              <h2 id="second-screen-security">{t('Security')}</h2>
              <p>{t("This PC's pairing code")}</p>
              <output className="ext2-pair-code">{code.replace(/^(\d{3})(\d{3})$/, '$1 $2')}</output>
              <p className="muted">{t('Compare this code with the one shown in Reefora Drop on your phone or tablet.')}</p>
              {pairing && (
                <div role="group" aria-label={t('Pairing request')}>
                  <p role="status">{t('{device} wants to connect from {address}.', { device: pairing.name, address: pairing.address })}</p>
                  <div className="ext2-hero-btns">
                    <button type="button" className="ext2-btn-ghost" onClick={() => answerPairing('deny')}>{t('Deny')}</button>
                    <button type="button" className="ext2-btn-ghost" onClick={() => answerPairing('allow-once')}>{t('Allow once')}</button>
                    <button type="button" className="ext2-btn-main" onClick={() => answerPairing('always-allow')}>{t('Always allow')}</button>
                  </div>
                </div>
              )}
            </section>
          )}

          {stale && (
            <div className="ext2-stale" role="status">
              <span>{t('New options take effect after a restart.')}</span>
              <button type="button" className="primary" onClick={start}>
                {t('Restart now')}
              </button>
            </div>
          )}

          <h2 className="dctl-label">{t('Picture')}</h2>
          <div className="sgroup-card ext2-rows">
            <Seg label={t('Text size on the tablet')} hint={t('Bigger makes text easier to read and fits less')} items={SCALES.map((s): [string, string] => [String(s), `${Math.round(s * 100)}%`])} value={String(o.scale)} onChange={(v) => setScreen({ scale: Number(v) })} />
            <Seg label={t('Frame rate')} items={FPS.map((f): [string, string] => [String(f), `${f} Hz`])} value={String(o.fps)} onChange={(v) => setScreen({ fps: Number(v) })} />
            <div className="srow">
              <span className="srow-text">
                <span className="srow-label">{t('Bitrate')}</span>
                <span className="srow-hint">{t('Higher is sharper; lower suits slow Wi-Fi')}</span>
              </span>
              <span className="srow-ctrl ext2-range">
                <input type="range" min={2} max={40} step={2} value={o.bitrate} aria-label={t('Bitrate')} onChange={(e) => setScreen({ bitrate: Number(e.target.value) })} style={{ '--fill': `${((o.bitrate - 2) / 38) * 100}%` } as CSSProperties} />
                <b>{o.bitrate} Mbit/s</b>
              </span>
            </div>
          </div>

          <h2 className="dctl-label">{t('Connection')}</h2>
          <div className="sgroup-card ext2-rows">
            <SwitchRow label={t('USB cable')} hint={t('A tablet plugged in by USB connects by itself (adb)')} checked={o.usb} onChange={(v) => setScreen({ usb: v })} />
            <SwitchRow label={t('Wi-Fi')} hint={t('Tablets on this network can find the PC and connect')} checked={o.wifi} onChange={(v) => setScreen({ wifi: v })} />
          </div>

        </>
      )}

      {activeTab === 'mirror' && (
        <>
          <div className="adesk-phones" role="radiogroup" aria-label={t('Phone')}>
            {adb.map((d) => (
              <button key={d.serial} type="button" role="radio" aria-checked={d.serial === serial} className={`adesk-phone${d.serial === serial ? ' active' : ''}`} onClick={() => setPicked(d.serial)}>
                <Ico d="M7 2h10v20H7zM11 18h2" size={16} />
                <span>{d.model ?? d.serial}</span>
                <span className="adesk-via">
                  {/^[\d.]+:\d+$/.test(d.serial) || /_adb-tls-connect\._tcp|^adb-.*\._tcp/i.test(d.serial) ? t('Wi-Fi') : t('USB')}
                </span>
              </button>
            ))}
            <button type="button" className="adesk-iconbtn" title={t('Look again')} aria-label={t('Look again')} onClick={() => void run(() => window.meshdrop.kvmAdbRefresh())}>
              <Ico d="M4 12a8 8 0 0 1 14-5.3M20 4v4h-4M20 12a8 8 0 0 1-14 5.3M4 20v-4h4" size={16} />
            </button>
          </div>
          {adb.length === 0 ? (
            <div className="dctl-empty">
              <strong>{t('No phone connected')}</strong>
              <span className="muted">{t('Connect a phone by USB or pair Wireless debugging on Home.')}</span>
            </div>
          ) : (
            <div className="ext2-mirror">
              <div className="ext2-mirror-main">
                <span className="ext2-mirror-ico">
                  <Ico d="M7 2h10v20H7zM11 18h2" size={30} />
                </span>
                <span className="ext2-mirror-text">
                  <strong>{phone?.model ?? serial}</strong>
                  <span className="muted">
                    {t('Its screen in a window on this PC; mouse and keyboard work on it')} · {MIRROR_RES.find(([v]) => v === m.res)?.[1] ? t(MIRROR_RES.find(([v]) => v === m.res)![1]) : m.res} · {m.fps} Hz
                  </span>
                </span>
                <button
                  type="button"
                  className={m.screenOff ? 'primary' : ''}
                  title={t('Turn off the phone’s physical screen while mirroring')}
                  onClick={() => setMirror({ screenOff: !m.screenOff })}
                >
                  {m.screenOff ? t('Phone screen: Off') : t('Phone screen: On')}
                </button>
                <button type="button" className="ext2-btn-main" onClick={mirror}>
                  {t('Show its screen')}
                </button>
              </div>
              <div className="ext2-keys-bar" role="toolbar" aria-label={t('Phone buttons')}>
                {(
                  [
                    [4, mark('Back'), 'M15 18l-6-6 6-6'],
                    [3, mark('Home'), 'M3 11l9-8 9 8M5 10v10h14V10'],
                    [187, mark('Recent apps'), 'M5 5h14v14H5z'],
                    [83, mark('Notifications'), 'M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9'],
                    [25, mark('Volume down'), 'M11 5 6 9H2v6h4l5 4V5zM16 12h5'],
                    [24, mark('Volume up'), 'M11 5 6 9H2v6h4l5 4V5zM16 12h6M19 9v6'],
                    [26, mark('Power'), 'M12 3v8M6.3 7.3a8 8 0 1 0 11.4 0'],
                    [120, mark('Screenshot'), 'M3 7V5a2 2 0 0 1 2-2h2M17 3h2a2 2 0 0 1 2 2v2M21 17v2a2 2 0 0 1-2 2h-2M7 21H5a2 2 0 0 1-2-2v-2'],
                  ] as const
                ).map(([code, label, icon]) => (
                  <button key={code} type="button" title={t(label)} aria-label={t(label)} onClick={() => key(code)}>
                    <Ico d={icon} />
                    <small>{t(label)}</small>
                  </button>
                ))}
              </div>
            </div>
          )}
          <h2 className="dctl-label">{t('Mirror options')}</h2>
          <div className="sgroup-card ext2-rows">
            <Seg label={t('Resolution')} items={MIRROR_RES.map(([v, l]): [string, string] => [v, t(l)])} value={m.res} onChange={(v) => setMirror({ res: v })} />
            <Seg label={t('Video codec')} hint={t('Auto uses H.265 over Wi-Fi and H.264 over USB')} items={[['auto', t('Auto')], ['h264', 'H.264'], ['h265', 'H.265']]} value={codec} onChange={(v) => { const c = v as 'auto' | 'h264' | 'h265'; setCodec(c); localStorage.setItem('md.desk.codec', JSON.stringify(c)); }} />
            <Seg label={t('Frame rate')} items={FPS.map((f): [string, string] => [String(f), `${f} Hz`])} value={String(m.fps)} onChange={(v) => setMirror({ fps: Number(v) })} />
            <div className="srow">
              <span className="srow-text">
                <span className="srow-label">{t('Bitrate')}</span>
              </span>
              <span className="srow-ctrl ext2-range">
                <input type="range" min={2} max={24} step={2} value={m.bitrate} aria-label={t('Bitrate')} onChange={(e) => setMirror({ bitrate: Number(e.target.value) })} style={{ '--fill': `${((m.bitrate - 2) / 22) * 100}%` } as CSSProperties} />
                <b>{m.bitrate} Mbit/s</b>
              </span>
            </div>
            <SwitchRow label={t('Play the phone’s sound on this PC')} checked={m.audio} onChange={(v) => setMirror({ audio: v })} />
            <SwitchRow label={t('Turn the phone’s screen off while mirroring')} checked={m.screenOff} onChange={(v) => setMirror({ screenOff: v })} />
            <SwitchRow label={t('Keep the phone awake')} checked={m.awake} onChange={(v) => setMirror({ awake: v })} />
          </div>
        </>
      )}

      {activeTab === 'keys' &&
        KEYS.map((part) => (
          <div key={part.title} className="ext2-part">
            <div className="ext2-part-head">
              <h2 className="dctl-label">{t(part.title)}</h2>
              <span className="muted">{t(part.hint)}</span>
            </div>
            <div className="ext2-groups">
              {part.groups.map((g) => (
                <article key={g.title} className="ext2-group" style={{ '--t1': g.colors[0], '--t2': g.colors[1] } as CSSProperties}>
                  <header>
                    <span className="ext2-group-ico">
                      <Ico d={g.icon} size={16} />
                    </span>
                    <strong>{t(g.title)}</strong>
                  </header>
                  <dl>
                    {g.rows.map(([k, what]) => (
                      <div key={k} className="ext2-key">
                        <dt>
                          {(/^[A-Z][a-z]*\+|^Alt|^Ctrl/.test(k) ? k.split(' · ')[0]!.split(' / ') : [t(k)]).map((part, i, all) => (
                            <span key={part}>
                              {part.split('+').map((c, j) => (
                                <span key={j}>
                                  {j > 0 && <span className="ext2-plus">+</span>}
                                  <kbd>{c}</kbd>
                                </span>
                              ))}
                              {i < all.length - 1 && <span className="ext2-or">/</span>}
                            </span>
                          ))}
                          {k.includes(' · ') && <span className="ext2-alt">{t('or')} {t(k.split(' · ')[1]!)}</span>}
                        </dt>
                        <dd>{t(what)}</dd>
                      </div>
                    ))}
                  </dl>
                </article>
              ))}
            </div>
          </div>
        ))}
    </div>
  );
}

function Seg({ label, hint, items, value, onChange }: { label: string; hint?: string; items: [string, string][]; value: string; onChange: (v: string) => void }) {
  return (
    <div className="srow">
      <span className="srow-text">
        <span className="srow-label">{label}</span>
        {hint && <span className="srow-hint">{hint}</span>}
      </span>
      <span className="srow-ctrl">
        <span className="dctl-seg" role="radiogroup" aria-label={label}>
          {items.map(([v, l]) => (
            <button key={v} type="button" role="radio" aria-checked={v === value} className={v === value ? 'active' : ''} onClick={() => onChange(v)}>
              {l}
            </button>
          ))}
        </span>
      </span>
    </div>
  );
}

function SwitchRow({ label, hint, checked, onChange }: { label: string; hint?: string; checked: boolean; onChange: (on: boolean) => void }) {
  return (
    <label className="srow srow-click">
      <span className="srow-text">
        <span className="srow-label">{label}</span>
        {hint && <span className="srow-hint">{hint}</span>}
      </span>
      <span className="srow-ctrl">
        <Switch checked={checked} label={label} onChange={onChange} />
      </span>
    </label>
  );
}
