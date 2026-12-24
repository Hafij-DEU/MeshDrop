import { useEffect, useRef, useState, type PointerEvent as RPointerEvent } from 'react';
import type { AppState, DeskWindowView, DeviceView, RemoteEvent } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { KvmPc, KvmPhone } from '../components/Kvm.tsx';
import { WebcamPc, WebcamPhone } from '../components/Webcam.tsx';
import { SoundView } from '../components/Sound.tsx';
import { AndroidDeskView } from '../components/AndroidDesk.tsx';
import { ExtendoView } from '../components/Extendo.tsx';
import type { SecondScreenStatus } from '../../shared/api.ts';
import { DeviceDeck } from '../components/DeviceDeck.tsx';
import { Glyph } from '../components/Kit.tsx';
import { Peer } from '../components/Peer.tsx';
import { mark, t } from '../i18n.ts';

const SPEED = 1.6;
const SPEED_KEY = 'md.pointerSpeed';
const TAP_MS = 220;
const TAP_SLOP = 8;
const NOTE_PREVIEW = 3;
const BELL_ICON = 'M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.94 1.94 0 0 0 3.4 0';

const ERRORS: Record<string, string> = {
  'remote-off': mark('That PC does not allow this device yet: on the PC, open More → Remote and tick this device under "Devices that may control this PC".'),
  'input-unavailable': mark('The PC cannot take input right now.'),
  unsupported: mark('That PC cannot do this yet: sound, camera and microphone need Reefora Drop on Linux for now.'),
  'not-playing': mark('The PC hears no Bluetooth audio from this phone now.'),
};

/** What an app message answered, as an error to show (undefined: it worked). */

function problem(r: { status: number; body: unknown } | undefined): string | undefined {
  if (!r) return undefined;
  if (r.status === 200) return undefined;
  const b = (r.body ?? {}) as { error?: string; reason?: string };
  if (b.reason) return b.reason;
  return (b.error && ERRORS[b.error] && t(ERRORS[b.error]!)) || t('The device said no ({code}).', { code: b.error ?? r.status });
}

/**
 * Sends input events to one device, one request at a time: while a request is out, moves and scrolls
 * add up, so a slow link never builds a queue.
 */
function useSender(target: string | null, onError: (e: string) => void) {
  const queue = useRef<RemoteEvent[]>([]);
  const busy = useRef(false);
  const sentTo = useRef(target);
  if (sentTo.current !== target) {
    if (sentTo.current) queue.current = []; // input meant for one PC never lands on another
    sentTo.current = target;
  }
  const flush = async () => {
    if (busy.current || !target || queue.current.length === 0) return;
    busy.current = true;
    const events = queue.current;
    queue.current = [];
    try {
      const err = problem(await window.meshdrop.appSend(target, { kind: 'input', events }));
      if (err) onError(err);
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e));
    } finally {
      busy.current = false;
      if (queue.current.length) void flush();
    }
  };
  return (e: RemoteEvent) => {
    const last = queue.current[queue.current.length - 1];
    if (e.t === 'move' && last?.t === 'move') {
      last.dx += e.dx;
      last.dy += e.dy;
    } else if (e.t === 'scroll' && last?.t === 'scroll') {
      last.dx += e.dx;
      last.dy += e.dy;
    } else if (e.t === 'laser' && last?.t === 'laser') {
      queue.current[queue.current.length - 1] = e;
    } else queue.current.push(e);
    void flush();
  };
}

/** The touchpad's pointer speed, kept per device. */
function savedSpeed(): number {
  try {
    const v = Number(localStorage.getItem(SPEED_KEY));
    return v >= 0.5 && v <= 5 ? v : SPEED;
  } catch {
    return SPEED;
  }
}

/** One finger moves and taps (left click); two fingers scroll, a two-finger tap is a right click. */
function Touchpad({ send, speed }: { send: (e: RemoteEvent) => void; speed: number }) {
  const pts = useRef(new Map<number, { x: number; y: number }>());
  const start = useRef({ t: 0, moved: 0, max: 0 });
  const down = (e: RPointerEvent<HTMLDivElement>) => {
    e.currentTarget.setPointerCapture(e.pointerId);
    if (pts.current.size === 0) start.current = { t: Date.now(), moved: 0, max: 0 };
    pts.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
    start.current.max = Math.max(start.current.max, pts.current.size);
  };
  const move = (e: RPointerEvent<HTMLDivElement>) => {
    const p = pts.current.get(e.pointerId);
    if (!p) return;
    const dx = e.clientX - p.x;
    const dy = e.clientY - p.y;
    p.x = e.clientX;
    p.y = e.clientY;
    start.current.moved += Math.abs(dx) + Math.abs(dy);
    if (pts.current.size >= 2) send({ t: 'scroll', dx: dx / 4, dy: -dy / 4 });
    else send({ t: 'move', dx: dx * speed, dy: dy * speed });
  };
  const up = (e: RPointerEvent<HTMLDivElement>) => {
    pts.current.delete(e.pointerId);
    if (pts.current.size > 0) return;
    const s = start.current;
    if (Date.now() - s.t < TAP_MS && s.moved < TAP_SLOP) send({ t: 'click', b: s.max >= 2 ? 'right' : 'left' });
  };
  return (
    <div className="touchpad" aria-label={t('Touchpad')} onPointerDown={down} onPointerMove={move} onPointerUp={up} onPointerCancel={up}>
      <span className="muted">{t('Move with one finger · tap to click · two fingers to scroll, tap for right click')}</span>
    </div>
  );
}

/** Typing goes to the device as it is typed; deleting sends Backspace. */
function Keyboard({ send }: { send: (e: RemoteEvent) => void }) {
  const [v, setV] = useState('');
  const key = (k: string, mods?: string[]) => send(mods ? { t: 'key', k, mods } : { t: 'key', k });
  const KEYS: [string, string, string[]?][] = [[mark('Esc'), 'Escape'], [mark('Tab'), 'Tab'], ['⌫', 'BackSpace'], ['↵', 'Return'], ['←', 'Left'], ['↑', 'Up'], ['↓', 'Down'], ['→', 'Right'], [mark('Super'), 'Super'], [mark('Copy'), 'c', ['Control']], [mark('Paste'), 'v', ['Control']]];
  return (
    <div>
      <input
        aria-label={t('Type on the device')}
        placeholder={t('Type here: it appears on the device')}
        value={v}
        autoCapitalize="off"
        autoCorrect="off"
        onChange={(e) => {
          const n = e.target.value;
          if (n.startsWith(v)) send({ t: 'text', s: n.slice(v.length) });
          else if (v.startsWith(n)) for (let i = 0; i < v.length - n.length; i++) key('BackSpace');
          else send({ t: 'text', s: n });
          setV(n.length > 200 ? '' : n);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') key('Return');
          else if (e.key === 'Backspace' && v === '') key('BackSpace');
        }}
      />
      <div className="row wrap">
        {KEYS.map(([label, k, mods]) => (
          <button key={k + label} onClick={() => key(k, mods)}>
            {t(label)}
          </button>
        ))}
      </div>
    </div>
  );
}

function Media({ send }: { send: (e: RemoteEvent) => void }) {
  const B: [string, string, string][] = [['⏮', 'AudioPrev', mark('Prev')], ['⏯', 'AudioPlay', mark('Play')], ['⏭', 'AudioNext', mark('Next')], ['🔉', 'AudioLowerVolume', mark('Volume down')], ['🔇', 'AudioMute', mark('Mute')], ['🔊', 'AudioRaiseVolume', mark('Volume up')]];
  return (
    <div className="row wrap media-keys">
      {B.map(([l, k, name]) => (
        <button key={k} aria-label={t(name)} onClick={() => send({ t: 'key', k })}>
          {l}
        </button>
      ))}
    </div>
  );
}

/** Next/previous slide, start/end the show, and a laser dot that follows the finger. */
function Presenter({ send }: { send: (e: RemoteEvent) => void }) {
  const at = (e: RPointerEvent<HTMLDivElement>, on: boolean) => {
    const r = e.currentTarget.getBoundingClientRect();
    send({ t: 'laser', x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height, on });
  };
  const [held, setHeld] = useState(false);
  return (
    <div>
      <div className="row presenter">
        <button className="big" onClick={() => send({ t: 'key', k: 'Left' })}>
          {t('‹ Previous')}
        </button>
        <button className="big primary" onClick={() => send({ t: 'key', k: 'Right' })}>
          {t('Next ›')}
        </button>
      </div>
      <div className="row">
        <button onClick={() => send({ t: 'key', k: 'F5' })}>{t('Start show')}</button>
        <button onClick={() => send({ t: 'key', k: 'Escape' })}>{t('End show')}</button>
      </div>
      <div
        className="laserpad"
        aria-label={t('Laser pointer')}
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          setHeld(true);
          at(e, true);
        }}
        onPointerMove={(e) => held && at(e, true)}
        onPointerUp={(e) => {
          setHeld(false);
          at(e, false);
        }}
      >
        <span className="muted">{t('Hold here: a red dot follows your finger on the PC screen')}</span>
      </div>
    </div>
  );
}

function PcActions({ target, run }: { target: string; run: Run }) {
  const [apps, setApps] = useState<{ id: string; name: string }[] | null>(null);
  const [q, setQ] = useState('');
  const [confirm, setConfirm] = useState<string | null>(null);
  const act = (a: string, app?: string) =>
    run(async () => {
      const err = problem(await window.meshdrop.appSend(target, { kind: 'action', a, ...(app ? { app } : {}) }));
      if (err) throw new Error(err);
    }, t('Done'));
  const LABEL: Record<string, string> = { lock: mark('Lock'), sleep: mark('Sleep'), shutdown: mark('Shut down'), restart: mark('Restart') };
  return (
    <div>
      <div className="row wrap">
        {Object.entries(LABEL).map(([a, l]) => (
          <button key={a} onClick={() => (a === 'shutdown' || a === 'restart' ? setConfirm(a) : void act(a))}>
            {t(l)}
          </button>
        ))}
      </div>
      {confirm && (
        <div className="row">
          <span>{t('{action} the PC now?', { action: t(LABEL[confirm]!) })}</span>
          <button className="danger" onClick={() => (setConfirm(null), void act(confirm))}>
            {t(LABEL[confirm]!)}
          </button>
          <button onClick={() => setConfirm(null)}>{t('Cancel')}</button>
        </div>
      )}
      {apps === null ? (
        <button
          onClick={() =>
            void run(async () => {
              const r = await window.meshdrop.appSend(target, { kind: 'apps' });
              const err = problem(r);
              if (err) throw new Error(err);
              setApps((r.body as { apps: { id: string; name: string }[] }).apps);
            })
          }
        >
          {t('Open an app…')}
        </button>
      ) : (
        <div>
          <input aria-label={t('Find an app')} placeholder={t('Find an app')} value={q} onChange={(e) => setQ(e.target.value)} />
          <ul className="list apps">
            {apps
              .filter((a) => a.name.toLowerCase().includes(q.toLowerCase()))
              .slice(0, 30)
              .map((a) => (
                <li key={a.id}>
                  <button className="link" onClick={() => void act('open', a.id)}>
                    {a.name}
                  </button>
                </li>
              ))}
          </ul>
        </div>
      )}
    </div>
  );
}

const PANELS = ['Touchpad', 'Keyboard', 'Media', 'Presenter', 'PC'] as const;
const PANEL_NAME: Record<(typeof PANELS)[number], string> = {
  Touchpad: mark('Touchpad'),
  Keyboard: mark('Keyboard'),
  Media: mark('Media'),
  Presenter: mark('Presenter'),
  PC: mark('PC'),
};

/** Control another device (a PC) from this one: touchpad, keyboard, media keys, slides, PC actions. */
function Control({ state, run, targets }: { state: AppState; run: Run; targets: DeviceView[] }) {
  // Every paired PC stays listed (a device that is away for a moment keeps its place): picking
  // only reachable ones dropped the chosen PC whenever it blinked offline, and input went nowhere.
  const pick = () => (targets.find((d) => d.reach !== 'offline') ?? targets[0])?.deviceId ?? null;
  const [target, setTarget] = useState<string | null>(pick);
  const [panel, setPanel] = useState<(typeof PANELS)[number]>('Touchpad');
  const [speed, setSpeed] = useState(savedSpeed);
  const changeSpeed = (v: number) => {
    setSpeed(v);
    try {
      localStorage.setItem(SPEED_KEY, String(v));
    } catch {
      // no storage: the speed lasts until the page closes
    }
  };
  const lastErr = useRef(0);
  const send = useSender(target, (e) => {
    if (Date.now() - lastErr.current < 4000) return; // one toast for a burst of failed moves
    lastErr.current = Date.now();
    void run(() => Promise.reject(new Error(e)));
  });
  useEffect(() => {
    if (!target || !targets.some((d) => d.deviceId === target)) {
      const next = pick();
      if (next !== target) setTarget(next);
    }
  });
  if (targets.length === 0) return <p className="muted">{t('No paired PC yet.')}</p>;
  const away = targets.find((d) => d.deviceId === target)?.reach === 'offline';
  return (
    <div className="remote">
      <div className="row">
        <select aria-label={t('Device to control')} value={target ?? ''} onChange={(e) => setTarget(e.target.value)}>
          {targets.map((d) => (
            <option key={d.deviceId} value={d.deviceId}>
              {d.alias}
              {d.reach === 'offline' ? t(' (away)') : ''}
            </option>
          ))}
        </select>
      </div>
      {away && <p className="muted">{t('This PC is away right now: clicks and keys reach it again once it is back.')}</p>}
      <div className="segmented" role="tablist">
        {PANELS.map((p) => (
          <button key={p} role="tab" aria-selected={panel === p} className={panel === p ? 'active' : ''} onClick={() => setPanel(p)}>
            {t(PANEL_NAME[p])}
          </button>
        ))}
      </div>
      {target && panel === 'Touchpad' && (
        <>
          <Touchpad send={send} speed={speed} />
          <label className="row">
            {t('Pointer speed')}
            <input type="range" aria-label={t('Pointer speed')} min={0.5} max={5} step={0.1} value={speed} onChange={(e) => changeSpeed(Number(e.target.value))} />
            <span className="muted">{speed.toFixed(1)}×</span>
          </label>
          <div className="row">
            <button onClick={() => send({ t: 'click', b: 'left' })}>{t('Left click')}</button>
            <button onClick={() => send({ t: 'click', b: 'right' })}>{t('Right click')}</button>
          </div>
        </>
      )}
      {target && panel === 'Keyboard' && <Keyboard send={send} />}
      {target && panel === 'Media' && <Media send={send} />}
      {target && panel === 'Presenter' && <Presenter send={send} />}
      {target && panel === 'PC' && <PcActions key={target} target={target} run={run} />}
    </div>
  );
}

/** Pill-shaped device toggles: click a device pill to ring it, click again to stop. */
function FindMyDevice({ trusted, run }: { trusted: DeviceView[]; run: Run }) {
  const [ringing, setRinging] = useState<Record<string, boolean>>({});
  const timers = useRef<Record<string, ReturnType<typeof setTimeout>>>({});
  useEffect(
    () => () => {
      for (const id of Object.values(timers.current)) clearTimeout(id);
    },
    [],
  );

  const toggle = (d: DeviceView) => {
    const isRinging = !!ringing[d.deviceId];
    if (timers.current[d.deviceId]) {
      clearTimeout(timers.current[d.deviceId]);
      delete timers.current[d.deviceId];
    }
    if (isRinging) {
      setRinging((prev) => ({ ...prev, [d.deviceId]: false }));
      void run(async () => {
        const err = problem(await window.meshdrop.appSend(d.deviceId, { kind: 'ring', on: false }));
        if (err) throw new Error(err);
      });
    } else {
      setRinging((prev) => ({ ...prev, [d.deviceId]: true }));
      timers.current[d.deviceId] = setTimeout(() => {
        setRinging((prev) => ({ ...prev, [d.deviceId]: false }));
        delete timers.current[d.deviceId];
      }, 30_000);
      void run(async () => {
        const err = problem(await window.meshdrop.appSend(d.deviceId, { kind: 'ring' }));
        if (err) {
          if (timers.current[d.deviceId]) {
            clearTimeout(timers.current[d.deviceId]);
            delete timers.current[d.deviceId];
          }
          setRinging((prev) => ({ ...prev, [d.deviceId]: false }));
          throw new Error(err);
        }
      }, t('Ringing {name}', { name: d.alias }));
    }
  };

  return (
    <div className="rcard">
      <div className="rcard-head">
        <div>
          <h2>{t('Find my device')}</h2>
          <p className="muted rcard-sub">{t('Tap a device to ring it; tap again to stop.')}</p>
        </div>
      </div>
      {trusted.length === 0 ? (
        <p className="muted">{t('No paired device yet.')}</p>
      ) : (
        <div className="find-pills" role="group" aria-label={t('Find my device')}>
          {trusted.map((d) => {
            const on = !!ringing[d.deviceId];
            const offline = d.reach === 'offline';
            return (
              <button
                key={d.deviceId}
                type="button"
                className={`find-pill${on ? ' ringing' : ''}${offline ? ' offline' : ''}`}
                aria-pressed={on}
                disabled={offline && !on}
                onClick={() => toggle(d)}
              >
                <span className="find-pill-ico" aria-hidden="true">
                  <Glyph d={BELL_ICON} />
                </span>
                <span className="find-pill-name">
                  <Peer text={d.alias} />
                </span>
                {on && <span className="find-pill-state">{t('Ringing')}</span>}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

export function Remote({ state, run, noteSettings }: { state: AppState; run: Run; noteSettings: () => void }) {
  const android = state.platform === 'android';
  const trusted = state.devices.filter((d) => d.trusted && d.role !== 'localsend');
  const notes = state.phoneNotes ?? [];
  const [showAllNotes, setShowAllNotes] = useState(false);
  const [replying, setReplying] = useState<{ from: string; key: string; text: string } | null>(null);
  const visibleNotes = showAllNotes ? notes : notes.slice(0, NOTE_PREVIEW);
  const hiddenCount = notes.length - visibleNotes.length;

  return (
    <section className="remote-page">
      {state.ringing && (
        <div className="banner warn row space" role="alert">
          <span>{t('Ringing: another device is looking for this one.')}</span>
          <button className="primary" onClick={() => void run(() => window.meshdrop.ringStop())}>
            {t('Stop')}
          </button>
        </div>
      )}

      {android && (
        <div className="rcard">
          <div className="rcard-head">
            <h2>{t('Control a device')}</h2>
          </div>
          <Control state={state} run={run} targets={trusted.filter((d) => d.deviceType !== 'mobile')} />
        </div>
      )}

      <FindMyDevice trusted={trusted} run={run} />

      {!android && (
        <div className="rcard">
          <div className="rcard-head">
            <div className="row">
              <h2>{t('Phone notifications')}</h2>
              {notes.length > 0 && <span className="rcard-badge">{notes.length}</span>}
            </div>
            <div className="row">
              {notes.length > 0 && (
                <button className="link" onClick={() => void run(() => window.meshdrop.noteDismiss())}>
                  {t('Clear all')}
                </button>
              )}
              <button className="note-action" onClick={noteSettings}>
                {t('Notification settings')}
              </button>
            </div>
          </div>
          {notes.length === 0 ? (
            <p className="muted">{t('No notifications from your phone right now.')}</p>
          ) : (
            <>
              <ul className="note-list">
                {visibleNotes.map((n) => (
                  <li key={`${n.from}:${n.key}`} className="note-card">
                    <div className="note-head">
                      <span className="note-meta">
                        <span className="note-app">{n.app}</span>
                        <span className="muted">{n.fromAlias ?? t('phone')}</span>
                      </span>
                      <span className="row">
                        {n.replyable && (
                          <button className="note-action" onClick={() => setReplying({ from: n.from, key: n.key, text: '' })}>
                            {t('Reply')}
                          </button>
                        )}
                        <button className="note-dismiss" aria-label={t('Dismiss')} onClick={() => void run(() => window.meshdrop.noteDismiss(n.key))}>
                          ×
                        </button>
                      </span>
                    </div>
                    <div className="note-title">{n.title}</div>
                    {n.text && <div className="note-body">{n.text}</div>}
                    {replying?.key === n.key && replying.from === n.from && (
                      <div className="note-reply">
                        <input
                          aria-label={t('Reply')}
                          className="grow"
                          autoFocus
                          value={replying.text}
                          onChange={(e) => setReplying({ ...replying, text: e.target.value })}
                        />
                        <button
                          className="primary"
                          disabled={replying.text.trim() === ''}
                          onClick={() =>
                            void run(async () => {
                              const err = problem(await window.meshdrop.appSend(n.from, { kind: 'reply', key: n.key, text: replying.text }));
                              if (err) throw new Error(err === t('The device said no ({code}).', { code: 'gone' }) ? t('That notification is gone on the phone.') : err);
                              setReplying(null);
                            }, t('Sent'))
                          }
                        >
                          {t('Send')}
                        </button>
                      </div>
                    )}
                  </li>
                ))}
              </ul>
              {(hiddenCount > 0 || (showAllNotes && notes.length > NOTE_PREVIEW)) && (
                <div className="note-footer">
                  <button className="note-more" onClick={() => setShowAllNotes((v) => !v)}>
                    {showAllNotes ? t('Show less') : t('View more ({n})', { n: hiddenCount })}
                  </button>
                </div>
              )}
            </>
          )}
        </div>
      )}

      {android && <AndroidExtras state={state} run={run} trusted={trusted} />}
    </section>
  );
}

/** Phone only: forward notifications to PCs. */
function AndroidExtras({ state, run, trusted }: { state: AppState; run: Run; trusted: DeviceView[] }) {
  const to = state.settings.notifyTo ?? [];
  const pcs = trusted.filter((d) => d.deviceType !== 'mobile');
  return (
    <>
      <h2>{t("Show this phone's notifications on")}</h2>
      <p className="muted">{t('Your PCs show them and can reply to messages (SMS, chats). Android asks once for notification access.')}</p>
      <ul className="list">
        {pcs.map((d) => (
          <li key={d.deviceId}>
            <label className="toggle">
              <input
                type="checkbox"
                checked={to.includes(d.deviceId)}
                onChange={(e) => void run(() => window.meshdrop.setSettings({ notifyTo: e.target.checked ? [...to.filter((x) => x !== d.deviceId), d.deviceId] : to.filter((x) => x !== d.deviceId) }))}
              />{' '}
              <Peer text={d.alias} />
            </label>
          </li>
        ))}
      </ul>
      {state.notifyAccess === false && to.length > 0 && (
        <button className="primary" onClick={() => void run(() => window.meshdrop.keepAliveAction!('notification-access'))}>
          {t('Allow notification access')}
        </button>
      )}
    </>
  );
}

const pcsOf = (state: AppState) => state.devices.filter((d) => d.trusted && d.role !== 'localsend' && d.deviceType !== 'mobile');
const phonesOf = (state: AppState) =>
  // the type is known only while a device announces itself on Wi-Fi, so anything not known to be a PC or server counts
  state.devices.filter((d) => d.trusted && d.role !== 'localsend' && d.role !== 'hub' && d.deviceType !== 'desktop' && d.deviceType !== 'headless');

/** Keyboard and mouse: share this PC's mouse and keyboard with phones (PC), or which PCs may (phone). */
export function KvmPage({ state, run }: { state: AppState; run: Run }) {
  if (state.platform === 'android') return <section><KvmPhone state={state} run={run} pcs={pcsOf(state)} /></section>;
  return (
    <section className="kvm-page">
      {state.settings.kvm && state.kvm ? <KvmPc state={state} run={run} phones={phonesOf(state)} /> : <p className="muted">{t('Keyboard and mouse sharing is not available on this PC.')}</p>}
    </section>
  );
}

/** Webcam: a phone's camera and microphone on the PC (modern central switch + stage), or phone tiles on Android. */
export function WebcamPage({ state, run }: { state: AppState; run: Run }) {
  if (state.platform === 'android') {
    return (
      <section>
        <WebcamPhone pcs={pcsOf(state)} />
        <DeviceDeck state={state} run={run} only={['webcam', 'flip', 'mic']} />
      </section>
    );
  }
  return (
    <section className="webcam-page">
      <WebcamPc state={state} run={run} phones={phonesOf(state)} />
    </section>
  );
}

/** Sound: bidirectional Phone ↔ PC sound streaming, controllable from either device. */
export function SoundPage({ state, run }: { state: AppState; run: Run }) {
  const android = state.platform === 'android';
  return (
    <section className="sound-page">
      <SoundView state={state} run={run} peers={android ? pcsOf(state) : phonesOf(state)} />
    </section>
  );
}

/** Linux PC: built-in Android Desk & Mirroring UI directly inside MeshDrop. */
export function AndroidDeskPage({ state, run, windows, onRefreshStatus, onSetup }: { state: AppState; run: Run; windows?: DeskWindowView[]; onRefreshStatus?: () => void; onSetup?: () => void }) {
  return (
    <section>
      <AndroidDeskView state={state} run={run} windows={windows} onRefreshStatus={onRefreshStatus} onSetup={onSetup} />
    </section>
  );
}

/** MeshDrop's built-in second-screen host controls. */
export function ExtendoPage({
  state,
  run,
  status,
  onChange,
  section = 'second-screen',
}: {
  state: AppState;
  run: Run;
  status: SecondScreenStatus;
  onChange: () => void;
  section?: 'second-screen' | 'mirror';
}) {
  return (
    <section>
      <ExtendoView state={state} run={run} status={status} onChange={onChange} section={section} />
    </section>
  );
}
