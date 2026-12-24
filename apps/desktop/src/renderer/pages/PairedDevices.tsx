import { useEffect, useState } from 'react';
import type { AppState, LinkMode } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { DeviceCard } from '../components/DeviceCard.tsx';
import { mark, t } from '../i18n.ts';
import { isPairLink as isPair, meshLink, pairLinkName } from '../links.ts';
import { Mesh } from './Mesh.tsx';

/** Unified Devices & Mesh page: paired devices, USB phone setup, and full Mesh / Hub management. */
export function PairedDevices({ state, run }: { state: AppState; run: Run }) {
  // A pair link (a PC's Connection page) pairs directly; a join link fills the Mesh tab's join box.
  const [tab, setTab] = useState<'devices' | 'mesh'>(() => (state.joinLink && !isPair(state.joinLink) ? 'mesh' : 'devices'));
  const [confirming, setConfirming] = useState<string | null>(null);
  const [skipped, setSkipped] = useState<string | null>(null);
  useEffect(() => {
    if (state.joinLink && !isPair(state.joinLink)) setTab('mesh');
    else if (state.joinLink) setTab('devices');
  }, [state.joinLink]);
  const pairLink = isPair(state.joinLink) && state.joinLink !== skipped ? state.joinLink! : null;
  const pairName = pairLinkName(pairLink);
  // Scanning is the consent: a pair QR pairs at once, a mesh invite joins the mesh.
  const scan = () =>
    void run(async () => {
      const code = await window.meshdrop.scanQr!();
      if (!code) return;
      const link = meshLink(code);
      if (!link) throw new Error(t('That QR code is not a Reefora Drop QR.'));
      const r = await window.meshdrop.join(link);
      if (r === 'paired') return t('Paired with {name}', { name: pairLinkName(link) || t('this PC') });
      return r === 'member' ? t('Joined the mesh') : t('Invite accepted; finishing when the hub is reachable');
    });
  const trusted = state.devices.filter((d) => d.trusted);
  const unpair = (id: string, alias: string) => {
    if (confirming !== id) {
      setConfirming(id);
      setTimeout(() => setConfirming((c) => (c === id ? null : c)), 4000);
      return;
    }
    setConfirming(null);
    void run(() => window.meshdrop.unpair(id), t('Unpaired {name}. To pair again: Send → Add a device → Pair (on both devices).', { name: alias }));
  };

  return (
    <section className="modern-stack">
      <div className="rcard cam-topbar">
        <div className="segmented" role="tablist">
          <button type="button" role="tab" aria-selected={tab === 'devices'} className={tab === 'devices' ? 'active' : ''} onClick={() => setTab('devices')}>
            {t('Paired devices')} ({trusted.length})
          </button>
          <button type="button" role="tab" aria-selected={tab === 'mesh'} className={tab === 'mesh' ? 'active' : ''} onClick={() => setTab('mesh')}>
            {t('Mesh')}
          </button>
        </div>
        <span className={`chip ${state.hub.role !== 'none' && state.hub.online ? 'ok' : ''}`}>
          {state.hub.role === 'none' ? t('Not in a mesh') : state.hub.role === 'hub' ? t('Hub') : t('Member')}
        </span>
      </div>

      {tab === 'devices' && (
        <>
          {window.meshdrop.scanQr && !pairLink && (
            <div className="rcard pair-scan">
              <div className="grow">
                <h2>{t('Connect to a PC')}</h2>
                <p className="muted rcard-sub">{t("Scan the QR code on the PC's Connection page. This pairs them, or joins its mesh.")}</p>
              </div>
              <button className="primary" onClick={scan}>
                {t('Scan QR')}
              </button>
            </div>
          )}
          {pairLink && (
            <div className="rcard pair-ask">
              <p className="pair-ask-title">{t('Pair with {name}?', { name: pairName || t('this PC') })}</p>
              <p className="muted">{t('You opened its pairing QR code. Paired, the two can send files, share the clipboard, and use calls and messages. It does not add this phone to a mesh.')}</p>
              <div className="row">
                <button
                  className="primary"
                  onClick={() =>
                    void run(async () => {
                      await window.meshdrop.join(pairLink);
                    }, t('Paired with {name}', { name: pairName || t('this PC') }))
                  }
                >
                  {t('Pair')}
                </button>
                <button onClick={() => setSkipped(pairLink)}>{t('Not now')}</button>
              </div>
            </div>
          )}
          <div className="rcard">
            <div className="rcard-head">
              <div>
                <h2>{t('Paired devices')}</h2>
                <p className="muted rcard-sub">{t('Unpair a device to stop trusting it, or to pair it again from scratch (for example after reinstalling Reefora Drop on it).')}</p>
              </div>
            </div>
            {trusted.length === 0 ? (
              <p className="muted">{t('No paired devices yet. Pair one on the Send page (Add a device).')}</p>
            ) : (
              <ul className="list paired">
                {trusted.map((d) => (
                  <li key={d.deviceId} data-paired={d.deviceId}>
                    <DeviceCard d={d} checked={false} />
                    <div className="paired-actions">
                      {state.settings.bluetooth && <Connection id={d.deviceId} alias={d.alias} state={state} run={run} />}
                      {d.role === 'paired' ? (
                        <button className={confirming === d.deviceId ? 'danger' : ''} onClick={() => unpair(d.deviceId, d.alias)}>
                          {confirming === d.deviceId ? t('Tap again to unpair') : t('Unpair')}
                        </button>
                      ) : (
                        <span className="muted">{state.hub.role === 'hub' ? t('In your mesh: remove it under Mesh') : t('In your mesh: removed on the hub PC')}</span>
                      )}
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </div>
          {window.meshdrop.setupPhones && <PhoneSetup run={run} />}
        </>
      )}

      {tab === 'mesh' && <Mesh state={state} run={run} />}
    </section>
  );
}

const MODES: [LinkMode, string][] = [
  ['auto', mark('Auto')],
  ['wifi', mark('Wi-Fi only')],
  ['bt', mark('Bluetooth only')],
];

function Connection({ id, alias, state, run }: { id: string; alias: string; state: AppState; run: Run }) {
  const s = state.settings;
  const mode: LinkMode = s.allBluetooth ? 'bt' : (s.deviceLinks[id] ?? 'auto');
  const choose = (m: LinkMode) => {
    const next = { ...s.deviceLinks };
    if (m === 'auto') delete next[id];
    else next[id] = m;
    void run(() => window.meshdrop.setSettings({ deviceLinks: next }));
  };
  return (
    <label className="paired-link" title={s.allBluetooth ? t('Everything goes over Bluetooth (Settings → No Wi-Fi)') : undefined}>
      <span className="muted">{t('Connection')}</span>
      <select aria-label={t('Connection for {name}', { name: alias })} value={mode} disabled={s.allBluetooth} onChange={(e) => choose(e.target.value as LinkMode)}>
        {MODES.map(([m, label]) => (
          <option key={m} value={m}>
            {t(label)}
          </option>
        ))}
      </select>
    </label>
  );
}

type SetupResult = Awaited<ReturnType<NonNullable<typeof window.meshdrop.setupPhones>>>;

const WHY: Record<Exclude<SetupResult[number]['status'], 'done'>, string> = {
  unauthorized: mark('On the phone, tap Allow on "Allow USB debugging?", then press the button again.'),
  'not-installed': mark('Install Reefora Drop on it first (Reefora Hub, or the APK).'),
  offline: mark('The phone is not answering: unplug it and plug it in again.'),
  failed: mark('Could not talk to the phone.'),
};

function PhoneSetup({ run }: { run: Run }) {
  const [res, setRes] = useState<SetupResult | null>(null);
  const [busy, setBusy] = useState(false);
  return (
    <div className="rcard">
      <div className="rcard-head">
        <div>
          <h2>{t('Set up a phone (USB)')}</h2>
          <p className="muted rcard-sub">
            {t('Some phones (Xiaomi above all) stop apps in the background. Plug the phone into this PC with USB debugging on (Settings → Developer options), then press the button: Reefora Drop is allowed to run in the background, start by itself and use the camera, microphone and notifications, with no questions later. Nothing else on the phone changes; you can turn USB debugging off afterwards.')}
          </p>
        </div>
        <button
          className="primary"
          disabled={busy}
          onClick={() =>
            void run(async () => {
              setBusy(true);
              try {
                const r = await window.meshdrop.setupPhones!();
                setRes(r);
                if (r.length === 0) throw new Error(t('No phone found. Plug it in with USB debugging on, and allow this PC on the phone.'));
              } finally {
                setBusy(false);
              }
            })
          }
        >
          {busy ? t('Setting up…') : t('Set up plugged-in phones')}
        </button>
      </div>
      {res && res.length > 0 && (
        <ul className="list">
          {res.map((p) => (
            <li key={p.serial}>
              <strong>{p.model}</strong>{' '}
              {p.status === 'done' ? (
                <span className="ok-text">
                  {t('ready: {done} of {total} settings applied (the rest do not apply to this phone)', { done: p.steps.filter((s) => s.ok).length, total: p.steps.length })}
                </span>
              ) : (
                <span className="error-text">{t(WHY[p.status])}</span>
              )}
              {p.hint && <div className="muted">{p.hint}</div>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
