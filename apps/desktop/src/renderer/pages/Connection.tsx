// Connection: add a new device in one of three ways, from one place.
//   Any device: one QR code. A phone camera opens it as a web page (no app needed); on Android the page's
//     "Open in the MeshDrop app" button pairs the app with this PC directly (no mesh).
//   App: the pair link alone, for the MeshDrop app's own scanner.
//   Mesh: the mesh invite, for a device that should join the whole mesh at once.
// Below: the devices connected each way, and "Add to mesh" for a paired device.
import { useEffect, useState } from 'react';
import type { AppState, DeviceView } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { t } from '../i18n.ts';

type Way = 'any' | 'app' | 'mesh';

interface Code {
  url: string;
  appUri: string;
  qrSvg: string;
  appQrSvg: string;
  expiresAt: number;
}

const WAYS: { id: Way; title: string; sub: string; icon: string }[] = [
  {
    id: 'any',
    title: 'Any device',
    sub: 'One QR: a web page, or the app',
    icon: 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h-3zM18 18h3v3h-3zM14 18h2M18 14h3',
  },
  { id: 'app', title: 'Reefora Drop app', sub: 'Paired with this PC, no mesh', icon: 'M7 2h10a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2zM11 18h2' },
  { id: 'mesh', title: 'Mesh', sub: 'Joins all your devices at once', icon: 'M12 5a2 2 0 1 0 0-.01M5 19a2 2 0 1 0 0-.01M19 19a2 2 0 1 0 0-.01M12 7l-6 10M12 7l6 10M7 19h10' },
];

function Ico({ d }: { d: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={d} />
    </svg>
  );
}

function left(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

export function Connection({ state, run, onOpen }: { state: AppState; run: Run; onOpen: (page: 'Devices' | 'Guests') => void }) {
  const [way, setWay] = useState<Way>(() => (localStorage.getItem('md.conn.way') as Way | null) ?? 'any');
  const [code, setCode] = useState<Code | null>(null);
  const [invite, setInvite] = useState<{ uri: string; qrSvg: string; expiresAt: number } | null>(null);
  const [now, setNow] = useState(Date.now());
  const [busy, setBusy] = useState(false);
  const inMesh = state.hub.role === 'hub' || state.hub.role === 'member';

  const pick = (w: Way) => {
    setWay(w);
    try {
      localStorage.setItem('md.conn.way', w);
    } catch {
      /* no storage */
    }
  };

  const newCode = async () => {
    if (!window.meshdrop.connectStart) return;
    setBusy(true);
    try {
      const c = await run(() => window.meshdrop.connectStart!());
      if (c) setCode(c);
    } finally {
      setBusy(false);
    }
  };
  const newInvite = async () => {
    const r = await run(() => window.meshdrop.createInvite(true));
    if (r) setInvite(r);
  };

  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      clearInterval(id);
      void window.meshdrop.connectEnd?.().catch(() => undefined);
    };
  }, []);

  // A code that ran out is replaced only on request (a QR changing by itself confuses whoever is scanning).
  const codeLeft = code ? code.expiresAt - now : 0;
  const inviteLeft = invite ? invite.expiresAt - now : 0;

  const devices = state.devices.filter((d) => d.trusted);
  const paired = devices.filter((d) => d.role === 'paired');
  const members = devices.filter((d) => d.role === 'hub' || d.role === 'member');
  const guest = state.guest;

  const showQr = way === 'mesh' ? invite && inviteLeft > 0 : code && codeLeft > 0;
  const svg = way === 'any' ? code?.qrSvg : way === 'app' ? code?.appQrSvg : invite?.qrSvg;

  return (
    <section className="modern-stack conn">
      <div className="conn-ways" role="tablist" aria-label={t('How to connect')}>
        {WAYS.map((w) => (
          <button key={w.id} role="tab" aria-selected={way === w.id} className={`conn-way${way === w.id ? ' on' : ''}`} onClick={() => pick(w.id)}>
            <span className="conn-way-ico">
              <Ico d={w.icon} />
            </span>
            <span className="conn-way-text">
              <strong>{t(w.title)}</strong>
              <span>{t(w.sub)}</span>
            </span>
          </button>
        ))}
      </div>

      <div className="rcard conn-main">
        <div className="conn-qr">
          {showQr && svg ? (
            <>
              <div className="conn-qr-img" dangerouslySetInnerHTML={{ __html: svg }} />
              <p className="conn-qr-time muted">{t('Works for {time}', { time: left(way === 'mesh' ? inviteLeft : codeLeft) })}</p>
              <button className="link" disabled={busy} onClick={() => void (way === 'mesh' ? newInvite() : newCode())}>
                {t('New code')}
              </button>
            </>
          ) : way === 'mesh' && !inMesh ? (
            <div className="conn-qr-empty">
              <p className="conn-empty-title">{t('No mesh yet')}</p>
              <p className="muted">{t('Make this PC the hub of a mesh first. Devices paired here stay paired.')}</p>
              <button className="primary" onClick={() => onOpen('Devices')}>
                {t('Set up a mesh')}
              </button>
            </div>
          ) : (
            <div className="conn-qr-empty">
              <span className="conn-qr-ghost">
                <Ico d={WAYS[0]!.icon} />
              </span>
              <button
                className="primary"
                disabled={busy || (way !== 'mesh' && !window.meshdrop.connectStart) || (way !== 'mesh' && guest?.available === false)}
                onClick={() => void (way === 'mesh' ? newInvite() : newCode())}
              >
                {(way === 'mesh' ? invite : code) ? t('New code') : t('Show the QR code')}
              </button>
              {way !== 'mesh' && guest?.available === false && <p className="muted">{t('The web page server could not start: its port is in use.')}</p>}
            </div>
          )}
        </div>

        <div className="conn-steps">
          {way === 'any' && (
            <>
              <p className="conn-steps-title">{t('One QR code for any phone or tablet')}</p>
              <ol>
                <li>
                  <strong>{t('Scan it with the camera.')}</strong> {t('The page opens in the browser: send and get files and text right away, nothing to install.')}
                </li>
                <li>
                  <strong>{t('Have the Reefora Drop app?')}</strong> {t('Tap "Open in the Reefora Drop app" on that page: the app pairs with this PC for good.')}
                </li>
                <li>
                  <strong>{t('Want it in your mesh?')}</strong> {t('Add it from the list below, one click, any time later.')}
                </li>
              </ol>
              {code && codeLeft > 0 && (
                <p className="conn-addr muted">
                  {t('Address')}: <code>{code.url.split('#')[0]}</code>
                </p>
              )}
            </>
          )}
          {way === 'app' && (
            <>
              <p className="conn-steps-title">{t('Pair the Reefora Drop app directly')}</p>
              <ol>
                <li>{t('Open Reefora Drop on the phone and tap Scan (or use the camera: it opens the app).')}</li>
                <li>{t('Check the name it shows, then tap Pair.')}</li>
                <li>{t('Paired devices send files, share the clipboard, and use calls, messages and the phone tools. They are not in your mesh until you add them.')}</li>
              </ol>
              <p className="muted conn-note">{t('The code works once, for 10 minutes.')}</p>
            </>
          )}
          {way === 'mesh' && (
            <>
              <p className="conn-steps-title">{t('Join your mesh')}</p>
              <ol>
                <li>{t('Scan it with the Reefora Drop app on each new device (up to 20 devices, 15 minutes).')}</li>
                <li>{t('Each one joins the whole mesh: it reaches all your devices, also through the hub when away from home.')}</li>
              </ol>
              <p className="muted conn-note">{t('A device already paired here? Use Add to mesh below instead: no scanning.')}</p>
            </>
          )}
        </div>
      </div>

      <div className="conn-lists">
        <div className="rcard">
          <div className="rcard-head">
            <h2>{t('Paired with this PC')}</h2>
            <span className="conn-count">{paired.length}</span>
          </div>
          {paired.length === 0 ? (
            <p className="muted">{t('Devices paired with the app show here.')}</p>
          ) : (
            <ul className="conn-list">
              {paired.map((d) => (
                <Row key={d.deviceId} d={d}>
                  {inMesh ? (
                    <button className="primary" onClick={() => void run(() => window.meshdrop.meshAdd!(d.deviceId), t('{name} is joining your mesh', { name: d.alias }))} disabled={!window.meshdrop.meshAdd || d.reach === 'offline'}>
                      {t('Add to mesh')}
                    </button>
                  ) : (
                    <span className="muted conn-hint">{t('No mesh yet')}</span>
                  )}
                </Row>
              ))}
            </ul>
          )}
        </div>
        <div className="rcard">
          <div className="rcard-head">
            <h2>{t('In your mesh')}</h2>
            <span className="conn-count">{members.length}</span>
          </div>
          {members.length === 0 ? (
            <p className="muted">{inMesh ? t('No other devices in the mesh yet.') : t('This PC is not in a mesh.')}</p>
          ) : (
            <ul className="conn-list">
              {members.map((d) => (
                <Row key={d.deviceId} d={d}>
                  <span className="conn-chip">{d.role === 'hub' ? t('Hub') : t('Member')}</span>
                </Row>
              ))}
            </ul>
          )}
        </div>
        <div className="rcard">
          <div className="rcard-head">
            <h2>{t('Web page')}</h2>
            <span className={`conn-chip${guest?.claimed ? ' on' : ''}`}>{guest?.active ? (guest.claimed ? t('Open in a browser') : t('Waiting for a scan')) : t('Off')}</span>
          </div>
          <p className="muted">
            {guest?.active
              ? t('{n} sends waiting for you. Files you share go to the browser that opened the page.', { n: guest.offers.length })
              : t('A browser connects for a while, without the app. Show the QR code above to start.')}
          </p>
          <button onClick={() => onOpen('Guests')}>{t('Open Guests')}</button>
        </div>
      </div>
    </section>
  );
}

function Row({ d, children }: { d: DeviceView; children: React.ReactNode }) {
  const on = d.reach !== 'offline';
  return (
    <li className="conn-row">
      <span className={`conn-dot${on ? ' on' : ''}`} aria-hidden="true" />
      <span className="conn-row-text">
        <strong>{d.alias}</strong>
        <span className="muted">{on ? (d.reach === 'hub' ? t('Through the hub') : d.reach === 'bt' ? t('Bluetooth') : t('Same network')) : t('Away')}</span>
      </span>
      {children}
    </li>
  );
}
