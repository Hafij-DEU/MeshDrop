import { adbSerialOf } from '../components/DeviceDeck.tsx';
import { notifyWirelessDebugging } from '../debugging.ts';
import { useEffect, useState, type CSSProperties } from 'react';
import type { AppState, DeviceView, GDriveStateView, PhoneMediaAction, PhoneMediaView, Settings as S } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { HubBanner } from '../components/HubBanner.tsx';
import { NewStamp, PageStamp } from '../components/ReleaseNotes.tsx';
import { WirelessDebuggingCard } from '../components/Kvm.tsx';
import { Glyph, GoogleDriveLogo, PageIcon, Switch, useSettings } from '../components/Kit.tsx';
import { Peer } from '../components/Peer.tsx';
import { fmtBytes, formatDriveUploadResult } from '../format.ts';
import { mark, t } from '../i18n.ts';
import type { PageId } from '../registry.ts';
import { Devices } from './Devices.tsx';
import { summarizeDrive, type DriveSubTab } from './GoogleDrive.tsx';

const WINDOWS = /Windows NT/.test(navigator.userAgent);
const PHONE_ICON = 'M7 2h10v20H7zM11 18h2';
const PC_ICON = 'M2 4h20v13H2zM8 21h8M12 17v4';

/** Where a tile leads: a tab, a More page, or an action. */
type Go = (to: { tab: 'Send' | 'Received' } | { sub: string }) => void;

interface Tile {
  id: string;
  title: string;
  hint: string;
  icon: string;
  hue: number;
  onOpen: () => void;
}

/** Hero spotlight card for the active/selected paired device (inspired by TwinDesk Overview, MeshDrop theme). */
function DeviceSpotlight({ state, run, go, compact = false }: { state: AppState; run: Run; go: Go; compact?: boolean }) {
  const android = state.platform === 'android';
  // On Android, the PC is often role === 'hub' — include it so the PC always appears alongside phones/tablets!
  const trusted = state.devices
    .filter((d) => d.trusted && d.role !== 'localsend' && d.role !== 'addon' && (android || d.role !== 'hub'))
    .sort((a, b) => Number(a.reach === 'offline') - Number(b.reach === 'offline'));
  const onlineFirst = trusted.find((d) => d.reach !== 'offline') ?? trusted[0];
  const [pickedId, setPickedId] = useState<string | undefined>(() => onlineFirst?.deviceId);
  const [ringingId, setRingingId] = useState<string | null>(null);
  const ringing = ringingId !== null;
  const [mirrorAudioPc, setMirrorAudioPc] = useState<boolean>(() => {
    try {
      const raw = localStorage.getItem('md.desk.audio');
      return raw === null ? true : JSON.parse(raw) !== false;
    } catch {
      return true;
    }
  });
  const toggleMirrorAudio = () => {
    const next = !mirrorAudioPc;
    setMirrorAudioPc(next);
    try {
      localStorage.setItem('md.desk.audio', JSON.stringify(next));
    } catch {
      /* ignore */
    }
  };
  const [mirrorScreenOff, setMirrorScreenOff] = useState<boolean>(() => {
    try {
      const raw = localStorage.getItem('md.desk.screenOff');
      return raw === null ? false : JSON.parse(raw) === true;
    } catch {
      return false;
    }
  });
  const toggleMirrorScreenOff = () => {
    const next = !mirrorScreenOff;
    setMirrorScreenOff(next);
    try {
      localStorage.setItem('md.desk.screenOff', JSON.stringify(next));
    } catch {
      /* ignore */
    }
  };

  const active = trusted.find((d) => d.deviceId === pickedId) ?? onlineFirst;
  if (!active) {
    if (!android) return null;
    return (
      <div className="rcard spot-card phone-connect-cta">
        <div className="phone-link-diagram" aria-hidden="true">
          <div className="phone-link-node">
            <Glyph d={PHONE_ICON} />
            <span><Peer text={state.self.alias} /></span>
          </div>
          <div className="phone-link-line idle">
            <span>{t('Not paired')}</span>
          </div>
          <div className="phone-link-node muted">
            <Glyph d={PC_ICON} />
            <span>{t('Your PC')}</span>
          </div>
        </div>
        <button type="button" className="primary phone-cta-btn" onClick={() => go({ sub: 'Devices' })}>
          {t('Scan & Connect')}
        </button>
      </div>
    );
  }

  const st = state.deviceStatus?.[active.deviceId];
  const isPc = active.deviceType === 'desktop' || active.deviceType === 'headless';
  const away = active.reach === 'offline';
  const reach = away ? t('Away') : active.reach === 'bt' ? t('Bluetooth') : active.reach === 'lan' ? t('Wi-Fi') : t('Online');
  const adb = (state.kvm?.adb ?? []).find((x) => x.state === 'device');
  const batPct = st?.battery ? Math.max(0, Math.min(100, st.battery.level)) : undefined;

  const toggleRingFor = (deviceId: string) => {
    const next = ringingId !== deviceId;
    setRingingId(next ? deviceId : null);
    if (next) setTimeout(() => setRingingId((cur) => (cur === deviceId ? null : cur)), 30_000);
    void run(() => window.meshdrop.appSend(deviceId, next ? { kind: 'ring' } : { kind: 'ring', on: false }));
  };

  const sendFilesTo = (deviceId: string) =>
    void run(async () => {
      const paths = await window.meshdrop.pickFiles();
      if (paths.length) await window.meshdrop.send([deviceId], paths.map((path) => ({ kind: 'file' as const, path })));
    });

  // Compact modern phone list: shows ALL paired devices (PC + Tab + phones) in slim single-row tiles
  if (compact) {
    return (
      <div className="rcard phone-devs-card">
        <div className="phone-devs-list">
          {trusted.map((d) => {
            const dst = state.deviceStatus?.[d.deviceId];
            const dPc = d.deviceType === 'desktop' || d.deviceType === 'headless' || d.role === 'hub';
            const dAway = d.reach === 'offline';
            const dReach = dAway ? t('Away') : d.reach === 'bt' ? t('Bluetooth') : d.reach === 'lan' ? t('Wi-Fi') : t('Online');
            const dBat = dst?.battery ? Math.max(0, Math.min(100, dst.battery.level)) : undefined;
            const dRinging = ringingId === d.deviceId;
            return (
              <div key={d.deviceId} className={`phone-dev-row${dAway ? ' away' : ''}`}>
                <span className="phone-dev-ico" aria-hidden="true">
                  <Glyph d={dPc ? PC_ICON : PHONE_ICON} />
                </span>
                <div className="phone-dev-info">
                  <div className="phone-dev-top">
                    <span className="phone-dev-name"><Peer text={d.alias} /></span>
                  </div>
                  <div className="phone-dev-meta">
                    <span className={`status-dot${dAway ? '' : ' on'}`} aria-hidden="true" />
                    <span>{dReach}</span>
                    {dBat !== undefined && (
                      <>
                        <span>· {dBat}%{dst?.battery?.charging ? ' ⚡' : ''}</span>
                        <span className="phone-dev-bat" aria-hidden="true">
                          <span style={{ width: `${dBat}%` }} className={dBat <= 20 ? 'low' : ''} />
                        </span>
                      </>
                    )}
                  </div>
                </div>
                <div className="phone-dev-acts">
                  <button
                    type="button"
                    className="primary phone-dev-btn"
                    disabled={dAway}
                    onClick={() => sendFilesTo(d.deviceId)}
                  >
                    {t('Send')}
                  </button>
                  <button
                    type="button"
                    className={`phone-dev-ring${dRinging ? ' danger' : ''}`}
                    disabled={dAway && !dRinging}
                    aria-label={dRinging ? t('Stop') : t('Ring')}
                    title={dRinging ? t('Stop') : t('Ring')}
                    onClick={() => toggleRingFor(d.deviceId)}
                  >
                    <Glyph d="M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 0 1-3.46 0" />
                  </button>
                </div>
              </div>
            );
          })}
        </div>
        <div className="phone-devs-foot">
          <button type="button" className="phone-devs-link" onClick={() => go({ sub: 'Devices' })}>
            + {t('Connect another device')}
          </button>
          {state.guest && (
            <button type="button" className="phone-devs-link" onClick={() => go({ sub: 'Guests' })}>
              🌐 {t('Share with another PC')}
            </button>
          )}
        </div>
      </div>
    );
  }

  const toggleRing = () => toggleRingFor(active.deviceId);
  const sendFiles = () => sendFilesTo(active.deviceId);

  return (
    <div className="rcard spot-card">
      {trusted.length > 1 && (
        <div className="spot-tabs" role="radiogroup" aria-label={t('Your devices')}>
          {trusted.map((d) => (
            <button
              key={d.deviceId}
              type="button"
              role="radio"
              aria-checked={d.deviceId === active.deviceId}
              className={`cam-phone-pill${d.deviceId === active.deviceId ? ' selected' : ''}${d.reach === 'offline' ? ' offline' : ''}`}
              onClick={() => {
                setPickedId(d.deviceId);
                setRingingId(null);
              }}
            >
              <span className={`status-dot${d.reach === 'offline' ? '' : ' on'}`} aria-hidden="true" />
              <Peer text={d.alias} />
            </button>
          ))}
        </div>
      )}

      <div className="spot-grid">
        <div className="spot-left">
          <div className="spot-hero-row">
            <span className="spot-device-ico" aria-hidden="true">
              <Glyph d={isPc ? PC_ICON : PHONE_ICON} />
            </span>
            <div className="spot-info">
              <h2>
                <Peer text={active.alias} />
              </h2>
              <p className="muted spot-sub">
                <span className={`status-dot${away ? '' : ' on'}`} aria-hidden="true" /> {reach}
                {batPct !== undefined && ` · ${batPct}%${st?.battery?.charging ? ' ⚡' : ''}`}
              </p>
              {batPct !== undefined && (
                <div className="spot-bat" aria-label={`${batPct}%`}>
                  <div className="spot-bat-bar">
                    <span style={{ width: `${batPct}%` }} className={batPct <= 20 ? 'low' : ''} />
                  </div>
                </div>
              )}
            </div>
          </div>

          <div className="row wrap spot-actions">
            {!android && !WINDOWS && window.meshdrop.deskLaunch && !isPc && (
              <>
                <button
                  type="button"
                  className="primary"
                  onClick={() =>
                    adb
                      ? void run(() =>
                          window.meshdrop.deskLaunch!({
                            serial: adb.serial,
                            mode: 'mirror',
                            fps: 60,
                            bitrate: 16,
                            audio: mirrorAudioPc,
                            turnScreenOff: mirrorScreenOff,
                            stayAwake: true,
                          }),
                        )
                      : go({ sub: 'Android Desk' })
                  }
                >
                  {t('Show screen')}
                </button>
                <button
                  type="button"
                  title={t('Choose whether mirrored phone sound plays on this PC or stays on the phone')}
                  onClick={toggleMirrorAudio}
                >
                  {mirrorAudioPc ? t('Sound: PC') : t('Sound: Phone')}
                </button>
                <button
                  type="button"
                  className={mirrorScreenOff ? 'primary' : ''}
                  title={t('Turn off the phone’s physical display while mirroring or opening apps')}
                  onClick={toggleMirrorScreenOff}
                >
                  {mirrorScreenOff ? t('Screen: Off') : t('Screen: On')}
                </button>
              </>
            )}
            <button type="button" className={android || isPc ? 'primary' : ''} disabled={away} onClick={sendFiles}>
              {t('Send files')}
            </button>
            <button type="button" className={ringing ? 'danger' : ''} disabled={away && !ringing} onClick={toggleRing}>
              {ringing ? t('Stop') : t('Ring')}
            </button>
          </div>
        </div>

        {!compact && (
          <dl className="spot-specs">
            <div>
              <dt>{t('Link')}</dt>
              <dd>{reach}</dd>
            </div>
            {st?.battery && (
              <div>
                <dt>{t('Battery')}</dt>
                <dd>
                  {st.battery.level}%{st.battery.charging ? ' ⚡' : ''}
                </dd>
              </div>
            )}
            {st?.storage && (
              <div>
                <dt>{t('Storage')}</dt>
                <dd>{t('{size} free', { size: fmtBytes(st.storage.free) })}</dd>
              </div>
            )}
            {st?.signal && (
              <div>
                <dt>{t('Signal')}</dt>
                <dd>
                  {st.signal.level}/4{st.signal.type ? ` ${st.signal.type}` : ''}
                </dd>
              </div>
            )}
            {!android && state.kvm && !isPc && (
              <div>
                <dt>ADB</dt>
                <dd>{adb ? t('Ready') : t('Off')}</dd>
              </div>
            )}
          </dl>
        )}
      </div>
    </div>
  );
}

/** Dedicated Google Drive section on Home: live upload/sync progress, quota bar, and quick actions. */
function GoogleDriveHomeCard({
  gd,
  run,
  onRefreshGd,
  onOpenDrive,
}: {
  gd: GDriveStateView | null;
  run: Run;
  onRefreshGd?: () => Promise<void>;
  onOpenDrive?: (tab?: DriveSubTab) => void;
}) {
  if (!window.meshdrop.gdriveState) {
    const hasAndroidToken = Boolean(localStorage.getItem('md.gdrive.token')?.trim());
    return (
      <div className="rcard gdrive-home-card">
        <div className="gdrive-home-head">
          <div className="gdrive-home-id">
            <span className="gdrive-home-ico" aria-hidden="true">
              <GoogleDriveLogo />
            </span>
            <div>
              <div className="gdrive-home-title-row">
                <h2>Google Drive</h2>
                <span className={`gdrive-home-pill${hasAndroidToken ? ' ok' : ''}`}>
                  {hasAndroidToken ? 'Connected' : 'Sign in'}
                </span>
              </div>
              <p className="muted gdrive-home-sub">
                {hasAndroidToken ? 'Browse your Online Drive' : 'Sign in with Google to browse your 5 TB Drive'}
              </p>
            </div>
          </div>
          <div className="row" style={{ gap: 6 }}>
            <button type="button" className="primary" onClick={() => onOpenDrive?.('browse')}>
              {hasAndroidToken ? 'Open Drive' : 'Sign in'}
            </button>
          </div>
        </div>
      </div>
    );
  }
  const s = summarizeDrive(gd);
  const quotaPct = s.quotaLimitBytes > 0 ? Math.min(100, (s.quotaUsageBytes / s.quotaLimitBytes) * 100) : 0;
  const primaryTab: DriveSubTab =
    s.activeUploads > 0 || s.pausedUploads > 0
      ? 'uploads'
      : s.activeDownloads > 0 || s.pausedDownloads > 0
        ? 'downloads'
        : 'browse';

  const quickUploadFolder = () =>
    void run(async () => {
      const folder = await window.meshdrop.pickFolder();
      if (!folder || !window.meshdrop.gdriveUploadFolder) return;
      const res = await window.meshdrop.gdriveUploadFolder(folder, 'root', false, 'My Drive');
      if (!res.queued && !res.deferred) return;
      await onRefreshGd?.();
      onOpenDrive?.('uploads');
      if (res.deferred) return 'Waiting for Drive. MeshDrop will retry automatically.';
      return `Queued ${res.queued} file(s) for fast upload`;
    });

  const quickUploadFiles = () =>
    void run(async () => {
      const paths = await window.meshdrop.pickFiles();
      if (!paths.length || !window.meshdrop.gdriveUploadFiles) return;
      const result = await window.meshdrop.gdriveUploadFiles(paths, 'root', false, 'My Drive');
      if (result.queued) {
        await onRefreshGd?.();
        onOpenDrive?.('uploads');
      }
      return formatDriveUploadResult(result, paths);
    });

  const quickConnect = () =>
    void run(async () => {
      await window.meshdrop.gdriveAuthStart?.();
      return 'Opened Google Sign-In in your browser';
    });

  return (
    <div className={`rcard gdrive-home-card${s.isSyncing ? ' gdrive-syncing' : ''}`}>
      <div className="gdrive-home-head">
        <div className="gdrive-home-id">
          <span className="gdrive-home-ico" aria-hidden="true">
            <GoogleDriveLogo />
          </span>
          <div>
            <div className="gdrive-home-title-row">
              <h2>Google Drive</h2>
              <span className={`gdrive-home-pill${s.isSyncing ? ' gdrive-syncing' : s.hasPaused ? ' paused' : s.authenticated ? ' ok' : ''}`}>
                {s.isSyncing
                  ? `Syncing · ${s.pct.toFixed(1)}%`
                  : s.hasPaused
                    ? `Paused · ${s.pct.toFixed(1)}%`
                    : s.authenticated
                      ? 'Connected'
                      : 'Not connected'}
              </span>
            </div>
            <p className="muted gdrive-home-sub">
              {s.authenticated ? (
                <>
                  {s.email || 'Google Drive'}
                  {s.quotaLimitBytes > 0 ? ` · ${fmtBytes(s.quotaUsageBytes)} / ${fmtBytes(s.quotaLimitBytes)}` : ''}
                  {s.liveRulesCount > 0 ? ` · ${s.liveRulesCount} Live Sync folder${s.liveRulesCount === 1 ? '' : 's'}` : ''}
                </>
              ) : (
                'Connect Google Drive for fast folder uploads, reboot-safe downloads & Live Sync'
              )}
            </p>
          </div>
        </div>
        <button type="button" className="link" onClick={() => onOpenDrive?.(primaryTab)}>
          Open Google Drive ›
        </button>
      </div>

      {(s.isSyncing || s.hasPaused) && (
        <div className={`gdrive-home-sync${s.hasPaused ? ' paused' : ''}`}>
          <div className="row space" style={{ flexWrap: 'wrap', gap: 8 }}>
            <div>
              <strong>
                {s.isSyncing
                  ? s.activeUploads > 0 && s.activeDownloads > 0
                    ? `Uploading ${s.activeUploads} & downloading ${s.activeDownloads}`
                    : s.activeUploads > 0
                      ? `Uploading ${s.activeUploads} file${s.activeUploads === 1 ? '' : 's'}`
                      : `Downloading ${s.activeDownloads} file${s.activeDownloads === 1 ? '' : 's'}`
                  : `Paused (${s.ongoingCount} transfer${s.ongoingCount === 1 ? '' : 's'})`}
              </strong>
              <div className="muted" style={{ fontSize: 12 }}>
                <strong>{s.pct.toFixed(1)}%</strong> · {fmtBytes(s.doneBytes)} / {fmtBytes(s.totalBytes)}
                {s.speedBps > 0 ? ` · ${fmtBytes(s.speedBps)}/s` : ''}
                {s.eta ? ` · ${s.eta}` : ''}
                {s.activeBatchNames.length > 0 ? ` · ${s.activeBatchNames.slice(0, 3).join(', ')}` : ''}
              </div>
            </div>
            <div className="row" style={{ gap: 6, flexWrap: 'wrap' }}>
              {s.isSyncing && window.meshdrop.gdrivePauseAll && (
                <button
                  type="button"
                  onClick={() =>
                    void run(async () => {
                      await window.meshdrop.gdrivePauseAll!();
                      await onRefreshGd?.();
                    }, 'Paused Drive transfers')
                  }
                >
                  Pause All
                </button>
              )}
              {s.hasPaused && window.meshdrop.gdriveResumeAll && (
                <button
                  type="button"
                  className="primary"
                  onClick={() =>
                    void run(async () => {
                      await window.meshdrop.gdriveResumeAll!();
                      await onRefreshGd?.();
                    }, 'Resumed Drive transfers')
                  }
                >
                  Resume All
                </button>
              )}
              <button type="button" onClick={() => onOpenDrive?.(primaryTab)}>
                {s.activeDownloads > 0 && s.activeUploads === 0 ? 'View Downloads' : 'View Uploads'}
              </button>
            </div>
          </div>
          <div className="gdrive-home-bar" aria-label={`${s.pct.toFixed(1)}%`}>
            <span className={s.hasPaused ? 'paused' : ''} style={{ width: `${Math.max(2, s.pct)}%` }} />
          </div>
        </div>
      )}

      {s.authenticated && s.quotaLimitBytes > 0 && !s.isSyncing && !s.hasPaused && (
        <div className="gdrive-home-quota">
          <div className="gdrive-home-quota-bar" aria-label={`${quotaPct.toFixed(1)}% used`}>
            <span style={{ width: `${Math.max(1, quotaPct)}%` }} />
          </div>
        </div>
      )}

      <div className="gdrive-home-actions">
        {s.authenticated ? (
          <>
            <button type="button" className="primary" onClick={() => onOpenDrive?.('browse')}>
              Online Drive
            </button>
            <button type="button" onClick={quickUploadFolder}>
              Upload Folder
            </button>
            <button type="button" onClick={quickUploadFiles}>
              Upload Files
            </button>
            <button type="button" onClick={() => onOpenDrive?.('live')}>
              Live Sync{s.liveRulesCount > 0 ? ` (${s.liveRulesCount})` : ''}
            </button>
          </>
        ) : (
          <button type="button" className="primary" onClick={quickConnect}>
            Connect Google Drive
          </button>
        )}
      </div>
    </div>
  );
}

function PhoneMusic({ state, run, enabled }: { state: AppState; run: Run; enabled: boolean }) {
  const api = window.meshdrop;
  const [sessions, setSessions] = useState<(PhoneMediaView & { serial: string })[]>([]);
  useEffect(() => {
    if (!enabled || !api.phoneMediaViews) return;
    let live = true;
    const refresh = () => void api.phoneMediaViews!().then(
      (next) => { if (live) setSessions(next); },
      () => { if (live) setSessions([]); },
    );
    refresh();
    const timer = window.setInterval(refresh, 2000);
    return () => { live = false; window.clearInterval(timer); };
  }, [api, enabled]);
  if (!enabled || !api.phoneMediaControl) return null;
  const needsDebugging = state.devices.filter((device) =>
    device.trusted && device.reach !== 'offline' && (device.deviceType === 'mobile' || device.deviceType === 'tablet')
    && !adbSerialOf(state, device));
  const control = (action: PhoneMediaAction, serial: string) => void run(async () => {
    await api.phoneMediaControl!(action, serial);
    if (api.phoneMediaViews) setSessions(await api.phoneMediaViews());
  });
  return (
    <section className="rcard">
      <div className="rcard-head row">
        <h2>Phone music</h2>
        <NewStamp feature="phoneMusic" />
        <PageStamp page="Home" />
      </div>
      {sessions.length ? sessions.map((media) => (
        <div key={media.serial} className="row space" style={{ flexWrap: 'wrap', gap: 8 }}>
          <div>
            <strong>{media.title}</strong>
            <div className="muted">{[media.artist, media.device].filter(Boolean).join(' · ')}</div>
          </div>
          <div className="row" style={{ gap: 6 }}>
            <button type="button" aria-label="Previous track" disabled={!media.canPrevious} onClick={() => control('Previous', media.serial)}>Previous</button>
            <button type="button" className="primary" disabled={!media.canToggle} onClick={() => control('PlayPause', media.serial)}>{media.status === 'Playing' ? 'Pause' : 'Play'}</button>
            <button type="button" aria-label="Next track" disabled={!media.canNext} onClick={() => control('Next', media.serial)}>Next</button>
          </div>
        </div>
      )) : <p className="muted">Play something on a phone or tablet connected with USB or Wi-Fi debugging.</p>}
      {needsDebugging.length > 0 && (
        <div className="row">
          {needsDebugging.map((device) => (
            <button key={device.deviceId} type="button" onClick={() => void run(
              () => notifyWirelessDebugging(device.deviceId, device.alias),
              t('Wireless debugging prompt sent to {name}.', { name: device.alias }),
            )}>{t('Turn on Wireless debugging for {name}', { name: device.alias })}</button>
          ))}
        </div>
      )}
    </section>
  );
}

/** The home page: spotlight device card, Google Drive status/controls, quick switches, shortcuts, devices, wireless debugging and tools. */
export function Home({
  state,
  run,
  go,
  wide,
  frequent = [],
  gd = null,
  onRefreshGd,
  onOpenDrive,
}: {
  state: AppState;
  run: Run;
  go: Go;
  wide: boolean;
  frequent?: { label: string; icon: string; onOpen: () => void }[];
  gd?: GDriveStateView | null;
  onRefreshGd?: () => Promise<void>;
  onOpenDrive?: (tab?: DriveSubTab) => void;
}) {
  const android = state.platform === 'android';
  const waiting = state.outbox.length;
  const unseen = state.received.length;
  const [qrShare, setQrShare] = useState(false);
  const [wifiDebugOn, setWifiDebugOn] = useState<boolean | null>(null);
  const [wdDismissed, setWdDismissed] = useState(false);
  useEffect(() => {
    void window.meshdrop.qrShareStatus?.().then((s) => setQrShare(s.enabled), () => undefined);
  }, []);
  useEffect(() => {
    if (!android) return;
    const check = () => {
      const fn = (window.meshdrop as { wifiDebugStatus?: () => Promise<boolean> }).wifiDebugStatus;
      if (!fn) return;
      void fn().then((on) => setWifiDebugOn(Boolean(on)), () => undefined);
    };
    check();
    window.addEventListener('focus', check);
    return () => window.removeEventListener('focus', check);
  }, [android]);

  const tiles: Tile[] = [
    { id: 'send', title: t('Send Files'), hint: t('Files, folders, text'), icon: 'M4 12l16-8-6 16-2-7-8-1z', hue: 262, onOpen: () => go({ tab: 'Send' }) },
    { id: 'received', title: t('Receive'), hint: unseen ? (unseen === 1 ? t('1 item') : t('{n} items', { n: unseen })) : t('Your inbox'), icon: 'M12 4v11M7 10l5 5 5-5M5 20h14', hue: 200, onOpen: () => go({ tab: 'Received' }) },
    {
      id: 'clipboard', title: t('Send Clipboard'), hint: t('Copied text, links, to all online devices'), icon: 'M9 4h6v3H9zM7 6H5v14h14V6h-2', hue: 330,
      onOpen: () => void run(() => window.meshdrop.sendClipboard('all'), t('Clipboard sent')),
    },
    { id: 'voice', title: t('Voice Note'), hint: t('Record and send'), icon: 'M12 3a3 3 0 0 1 3 3v6a3 3 0 0 1-6 0V6a3 3 0 0 1 3-3zM5 11a7 7 0 0 0 14 0M12 18v3', hue: 15, onOpen: () => go({ tab: 'Send' }) },
    {
      id: 'continue', title: android ? t('Continue from PC') : t('Continue on Phone'), hint: android ? t('The page your PC browser shows, same spot') : state.handoff?.extension ? t('Open this page on phone, same spot') : t('Set up the browser extension'),
      icon: 'M4 6h10v12H4zM17 9h3v9h-6M14 12h6M17 9l3 3-3 3', hue: 160,
      onOpen: () =>
        android && window.meshdrop.handoffPull
          ? void run(async () => {
              const page = await window.meshdrop.handoffPull!();
              return page ? t('Opening {page}', { page }) : t('Nothing open in the PC browser right now.');
            })
          : go({ sub: 'Continue' }),
    },
    { id: 'remote', title: android ? t('Remote Control') : t('Remote'), hint: android ? t('Touchpad, keys, slides for your PC') : t('Find a device and view or reply to notifications from your phones'), icon: 'M7 3h10v18H7zM12 17h.01M10 7h4M9 11h6', hue: 280, onOpen: () => go({ sub: 'Remote' }) },
    { id: 'find', title: t('Find My Device'), hint: t('Ring a device, even on silent'), icon: 'M12 2a7 7 0 0 1 7 7c0 5-7 13-7 13S5 14 5 9a7 7 0 0 1 7-7zM12 7v4', hue: 0, onOpen: () => go({ sub: 'Remote' }) },
    ...(state.guest ? [{ id: 'guests', title: t('Guests'), hint: t('Share with nearby users'), icon: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21a8 8 0 0 1 16 0', hue: 45, onOpen: () => go({ sub: 'Guests' }) }] : []),
    ...(window.meshdrop.scanDocument
      ? [{
          id: 'scan', title: t('Scan to PDF'), hint: t('Photo of a page, as a PDF'), icon: 'M4 7V4h3M17 4h3v3M20 17v3h-3M7 20H4v-3M8 12h8', hue: 140,
          onOpen: () => go({ tab: 'Send' }),
        }]
      : []),
    ...(state.room ? [{ id: 'room', title: t('Room'), hint: state.room.active ? t('Open · {n} posts', { n: state.room.posts.length }) : t('One QR, a shared board'), icon: 'M3 21V9l9-6 9 6v12zM9 21v-6h6v6', hue: 170, onOpen: () => go({ sub: 'Guests' }) }] : []),
    ...(window.meshdrop.watchCreate
      ? [{ id: 'watch', title: t('Watch Party'), hint: (state.watch ?? []).length ? t('{n} room open', { n: (state.watch ?? []).length }) : t('Watch together with a 6-character code'), icon: 'M3 5h18v12H3zM8 21h8M10 9l5 3-5 3z', hue: 350, onOpen: () => go({ sub: 'Watch party' }) }]
      : []),
    ...(state.sync ? [{ id: 'sync', title: t('Sync & Backup'), hint: state.sync.folders.length === 1 ? t('1 folder synced') : t('{n} folders synced', { n: state.sync.folders.length }), icon: 'M4 12a8 8 0 0 1 14-5.3M20 4v4h-4M20 12a8 8 0 0 1-14 5.3M4 20v-4h4', hue: 190, onOpen: () => go({ sub: 'Sync' }) }] : []),
    ...(qrShare ? [{ id: 'qrshare', title: t('Share to Xiaomi'), hint: t('Swap files with Xiaomi phones (ShareMe)'), icon: 'M4 8h14M14 4l4 4-4 4M20 16H6M10 12l-4 4 4 4', hue: 20, onOpen: () => go({ sub: 'Share to Xiaomi' }) }] : []),
    { id: 'devices', title: t('Devices & Mesh'), hint: android ? t('Paired devices and mesh') : t('Paired devices, mesh hub and USB phone setup'), icon: 'M4 5h10v14H4zM16 9h4v10h-4M8 16h2', hue: 240, onOpen: () => go({ sub: 'Devices' }) },
    ...(android ? [{ id: 'withpc', title: t('With your PC'), hint: t('Second screen, phone on PC, mouse'), icon: 'M2 4h13v10H2zM6 18h5M8.5 14v4M17 7h5v13h-5zM19.5 17h.01', hue: 100, onOpen: () => go({ sub: 'With PC' }) }] : []),
    ...(!android && !WINDOWS && window.meshdrop.extendoStart ? [{ id: 'extendo', title: t('Second screen'), hint: t('Use a phone or tablet as another display'), icon: 'M3 5h12v9H3zM17 8h4v11h-9v-3', hue: 100, onOpen: () => go({ sub: 'Extendo' }) }] : []),
    ...(!android && !WINDOWS && window.meshdrop.deskLaunch ? [{ id: 'androiddesk', title: t('Android Desk & Mirroring'), hint: t('Phone desktop'), icon: 'M2 4h13v10H2zM6 18h5M8.5 14v4M17 7h5v13h-5zM19.5 17h.01', hue: 120, onOpen: () => go({ sub: 'Android Desk' }) }] : []),
    { id: 'transfers', title: t('Transfers'), hint: waiting ? t('{n} waiting', { n: waiting }) : t('History, unfinished sends'), icon: 'M7 4v14M3 14l4 4 4-4M17 20V6M13 10l4-4 4 4', hue: 30, onOpen: () => go({ sub: 'Transfers' }) },
    { id: 'settings', title: t('Settings'), hint: t('Name, notifications, options'), icon: 'M4 7h10M18 7h2M4 17h4M12 17h8M16 5v4M10 15v4', hue: 210, onOpen: () => go({ sub: 'Settings' }) },
  ];

  const tile = (x: Tile) => (
    <button key={x.id} className="tile" data-tile={x.id} style={{ '--h': x.hue } as CSSProperties} onClick={x.onOpen}>
      <span className="tile-icon" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <path d={x.icon} />
        </svg>
      </span>
      <span className="tile-text">
        <span className="tile-title">{x.title}</span>
        <span className="tile-hint">{x.hint}</span>
      </span>
    </button>
  );

  const driveSummary = summarizeDrive(gd);
  const driveAtTop = Boolean(window.meshdrop.gdriveState) && (driveSummary.isSyncing || driveSummary.hasPaused);
  // All Android devices (both small phones and tablets) use the unified modern mobile Home layout;
  // only the navigation shell differs by screen size (bottom dock on phone, sidebar + portrait dock on tablet).
  const phoneCompact = android;

  // Phone-specific quick shortcuts (TwinDesk 4-icon Shortcuts bar, MeshDrop actions & theme)
  const phoneShortcuts: Tile[] = [
    tiles.find((x) => x.id === 'clipboard')!,
    tiles.find((x) => x.id === 'voice')!,
    tiles.find((x) => x.id === 'remote')!,
    tiles.find((x) => x.id === 'continue')!,
  ].filter(Boolean);

  // Phone "Most used tools": live frequent list padded with top Android tools so it is always ready.
  const defaultPhoneTools: { label: string; icon: string; onOpen: () => void }[] = [
    { label: 'Device files', icon: 'M3 6h6l2 2h10v11H3zM12 11v5M9.5 13.5 12 16l2.5-2.5', onOpen: () => go({ sub: 'Device files' }) },
    { label: 'Sync & Backup', icon: 'M4 12a8 8 0 0 1 14-5.3M20 4v4h-4M20 12a8 8 0 0 1-14 5.3M4 20v-4h4', onOpen: () => go({ sub: 'Sync' }) },
    { label: 'With your PC', icon: 'M2 4h13v10H2zM6 18h5M8.5 14v4M17 7h5v13h-5zM19.5 17h.01', onOpen: () => go({ sub: 'With PC' }) },
    { label: 'Devices & Mesh', icon: 'M4 5h10v14H4zM16 9h4v10h-4M8 16h2', onOpen: () => go({ sub: 'Devices' }) },
  ];
  const phoneMostUsed = [
    ...frequent,
    ...defaultPhoneTools.filter((d) => !frequent.some((f) => f.label === d.label)),
  ].slice(0, 4);

  if (phoneCompact) {
    const trustedAll = state.devices.filter((d) => d.trusted && d.role !== 'localsend' && d.role !== 'addon');
    const onlineAll = trustedAll.filter((d) => d.reach !== 'offline').length;
    return (
      <section className={`home phone-home${wide ? ' tablet-home' : ''}`}>
        {wide && (
          <div className="rcard tablet-hero" role="region" aria-label={t('Mesh status')}>
            <div className="tablet-hero-copy">
              <div className="tablet-hero-kicker">
                <span className={`status-dot${onlineAll > 0 ? ' on' : ''}`} aria-hidden="true" />
                {onlineAll > 0
                  ? t('{n} online on your mesh', { n: onlineAll })
                  : t('MeshDrop ready · waiting for nearby devices')}
              </div>
              <h1 className="tablet-hero-title">{state.self.alias}</h1>
              <p className="muted tablet-hero-sub">
                {t('Fast local file transfer, Google Drive, wireless second screen, and remote control across all your devices.')}
              </p>
              <div className="tablet-hero-actions">
                <button type="button" className="primary" onClick={() => go({ tab: 'Send' })}>
                  {t('Send files')}
                </button>
              </div>
            </div>
            <div className="tablet-hero-art" aria-hidden="true">
              <svg viewBox="0 0 180 120" fill="none">
                <circle className="th-ring th-r1" cx="90" cy="60" r="24" />
                <circle className="th-ring th-r2" cx="90" cy="60" r="42" />
                <circle className="th-ring th-r3" cx="90" cy="60" r="56" />
                <line className="th-link" x1="90" y1="60" x2="36" y2="34" />
                <line className="th-link" x1="90" y1="60" x2="146" y2="38" />
                <line className="th-link" x1="90" y1="60" x2="138" y2="92" />
                <line className="th-link" x1="90" y1="60" x2="42" y2="88" />
                <g className="th-node th-n1"><circle cx="36" cy="34" r="9" /><circle cx="36" cy="34" r="3.5" fill="#fff" /></g>
                <g className="th-node th-n2"><circle cx="146" cy="38" r="9" /><circle cx="146" cy="38" r="3.5" fill="#fff" /></g>
                <g className="th-node th-n3"><circle cx="138" cy="92" r="8" /><circle cx="138" cy="92" r="3" fill="#fff" /></g>
                <g className="th-node th-n4"><circle cx="42" cy="88" r="8" /><circle cx="42" cy="88" r="3" fill="#fff" /></g>
                <circle className="th-core" cx="90" cy="60" r="16" />
                <circle cx="85" cy="60" r="2.6" fill="#fff" />
                <circle cx="94" cy="55" r="2.6" fill="#fff" />
                <circle cx="94" cy="65" r="2.6" fill="#fff" />
                <path d="M87 60 L93 56 M87 60 L93 64" stroke="#fff" strokeWidth="1.6" strokeLinecap="round" />
              </svg>
            </div>
          </div>
        )}
        {wifiDebugOn === false && !wdDismissed && (
          <div className="rcard wd-banner" role="region" aria-label={t('Wireless debugging')}>
            <div className="wd-banner-text">
              <strong>{t('Wireless debugging is off')}</strong>
              <span className="muted">{t('Turn it on to mirror this phone and open apps on your PC')}</span>
            </div>
            <button
              type="button"
              className="primary wd-banner-btn"
              onClick={() => void run(() => window.meshdrop.keepAliveAction!('kvm-developer'))}
            >
              {t('Turn on')}
            </button>
            <button
              type="button"
              className="wd-banner-close"
              aria-label={t('Dismiss')}
              onClick={() => setWdDismissed(true)}
            >
              ×
            </button>
          </div>
        )}
        {state.ringing && (
          <div className="banner warn row space" role="alert">
            <span>{t('This device is ringing (Find my device).')}</span>
            <button className="primary" onClick={() => void run(() => window.meshdrop.ringStop())}>
              {t('Stop')}
            </button>
          </div>
        )}
        {(state.phoneNotes ?? []).length > 0 && (
          <button className="home-notes" onClick={() => go({ sub: 'Remote' })}>
            🔔 {(state.phoneNotes ?? []).length === 1 ? t('1 notification from your phone') : t('{n} notifications from your phone', { n: (state.phoneNotes ?? []).length })}
          </button>
        )}

        <div className={wide ? 'tablet-home-grid' : 'phone-home-stack'}>
          {/* 1. Connected device details card (compact: icon, name, link, battery bar, Send & Ring) */}
          <DeviceSpotlight state={state} run={run} go={go} compact />

          {/* 2. Google Drive integration card (shown when Drive bridge is available) */}
          <GoogleDriveHomeCard gd={gd} run={run} onRefreshGd={onRefreshGd} onOpenDrive={onOpenDrive} />
        </div>

        <div className={wide ? 'tablet-home-grid' : 'phone-home-stack'}>
          {/* 3. Shortcuts: Send Clipboard, Voice Note, Remote Control, Continue */}
          <div className="rcard phone-shortcuts-card">
            <div className="rcard-head">
              <h2>{t('Shortcuts')}</h2>
            </div>
            <div className="phone-shortcuts-grid">
              {phoneShortcuts.map((x) => (
                <button
                  key={x.id}
                  type="button"
                  className="phone-shortcut-btn"
                  style={{ '--h': x.hue } as CSSProperties}
                  onClick={x.onOpen}
                >
                  <span className="phone-shortcut-ico" aria-hidden="true">
                    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                      <path d={x.icon} />
                    </svg>
                  </span>
                  <span className="phone-shortcut-label">{x.title}</span>
                </button>
              ))}
            </div>
          </div>

          {/* 4. Most used tools */}
          <div className="rcard phone-most-card">
            <div className="rcard-head">
              <h2>{t('Most used tools')}</h2>
            </div>
            <div className="phone-most-list">
              {phoneMostUsed.map((f) => (
                <button key={f.label} type="button" className="phone-most-row" onClick={f.onOpen}>
                  <span className="phone-most-ico" aria-hidden="true">
                    {f.label === 'Google Drive' ? (
                      <GoogleDriveLogo />
                    ) : (
                      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                        <path d={f.icon} />
                      </svg>
                    )}
                  </span>
                  <span className="phone-most-label">{t(f.label)}</span>
                  <span className="menu-chev" aria-hidden="true">›</span>
                </button>
              ))}
            </div>
          </div>
        </div>
      </section>
    );
  }

  return (
    <section className="home">
      <HubBanner state={state} />
      {!android && <PhoneMusic state={state} run={run} enabled={state.settings.phoneMusic !== false} />}
      {state.ringing && (
        <div className="banner warn row space" role="alert">
          <span>{t('This device is ringing (Find my device).')}</span>
          <button className="primary" onClick={() => void run(() => window.meshdrop.ringStop())}>
            {t('Stop')}
          </button>
        </div>
      )}
      {(state.phoneNotes ?? []).length > 0 && (
        <button className="home-notes" onClick={() => go({ sub: 'Remote' })}>
          🔔 {(state.phoneNotes ?? []).length === 1 ? t('1 notification from your phone') : t('{n} notifications from your phone', { n: (state.phoneNotes ?? []).length })}
        </button>
      )}

      {/* When uploading/downloading/paused, elevate Google Drive upload & sync status to the very top */}
      {driveAtTop && <GoogleDriveHomeCard gd={gd} run={run} onRefreshGd={onRefreshGd} onOpenDrive={onOpenDrive} />}

      {/* Spotlight card for the primary device (with battery bar, health specs & instant controls) */}
      <DeviceSpotlight state={state} run={run} go={go} />

      {/* Dedicated Google Drive portion on Home when idle */}
      {!driveAtTop && <GoogleDriveHomeCard gd={gd} run={run} onRefreshGd={onRefreshGd} onOpenDrive={onOpenDrive} />}

      {/* 2-column controllable dashboard: Quick shortcuts + Live feature controls */}
      <div className="home-dash">
        <div className="rcard">
          <div className="rcard-head">
            <h2>{t('Shortcuts')}</h2>
          </div>
          <div className="home-short-grid">
            {tiles.slice(0, 4).map(tile)}
          </div>
        </div>
        <QuickControls state={state} run={run} go={go} />
      </div>

      {frequent.length > 0 && (
        <nav className="frequent" aria-label={t('Most used')}>
          <span className="frequent-head">{t('Most used')}</span>
          <div className="frequent-row">
            {frequent.map((f) => (
              <button key={f.label} className="frequent-chip" onClick={f.onOpen}>
                {f.label === 'Google Drive' ? (
                  <GoogleDriveLogo />
                ) : (
                  <svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                    <path d={f.icon} />
                  </svg>
                )}
                <span>{t(f.label)}</span>
              </button>
            ))}
          </div>
        </nav>
      )}

      <WirelessDebuggingCard state={state} run={run} />
      {wide && <Devices state={state} run={run} compact />}

      <h2 className="tools-head">{t('More tools')}</h2>
      <div className="tiles tools">{tiles.slice(4).map(tile)}</div>
    </section>
  );
}

/** Controllable live toggles right on Home: Shared clipboard, KVM, Webcam, Bluetooth, Notifications, Discovery. */
function QuickControls({ state, run, go }: { state: AppState; run: Run; go: Go }) {
  const android = state.platform === 'android';
  const [value, set] = useSettings(state, run);
  const phones = state.devices.filter((d) => d.trusted && d.role !== 'localsend' && d.role !== 'hub' && d.deviceType !== 'desktop' && d.deviceType !== 'headless');
  const firstPhone = (phones.find((p) => p.reach !== 'offline') ?? phones[0]) as DeviceView | undefined;

  const items: { id: string; label: string; page: PageId; on: boolean; toggle: (on: boolean) => void }[] = [
    { id: 'clip', label: t('Shared clipboard'), page: 'Clipboard', on: value.clipboardSync, toggle: (on) => set({ clipboardSync: on }) },
    ...(!android && value.kvm && state.kvm
      ? [{ id: 'kvm', label: t('Keyboard and mouse'), page: 'Keyboard and mouse' as PageId, on: value.kvm.on, toggle: (on: boolean) => set({ kvm: { ...value.kvm, on } }) }]
      : []),
    ...(!android && !WINDOWS
      ? [
          {
            id: 'webcam',
            label: t('Webcam'),
            page: 'Webcam' as PageId,
            on: !!value.webcam?.on,
            toggle: (on: boolean) => {
              const cur = value.webcam ?? { on: false, camera: 'back' as const, mirror: false, rotate: 0 as const };
              const deviceId = phones.some((p) => p.deviceId === cur.deviceId) ? cur.deviceId : firstPhone?.deviceId;
              set({ webcam: { ...cur, on, ...(deviceId ? { deviceId } : {}) } });
            },
          },
        ]
      : []),
    { id: 'bt', label: t('Bluetooth'), page: 'No Wi-Fi', on: value.bluetooth, toggle: (on) => set({ bluetooth: on }) },
    { id: 'noti', label: t('Notifications'), page: 'Notifications', on: value.notifications, toggle: (on) => set({ notifications: on }) },
    { id: 'disc', label: t('Finding devices'), page: 'Network', on: value.discovery, toggle: (on) => set({ discovery: on }) },
  ];

  return (
    <div className="rcard">
      <div className="rcard-head">
        <h2>{t('Quick controls')}</h2>
        <button className="link" onClick={() => go({ sub: 'General' })}>
          {t('All settings')} ›
        </button>
      </div>
      <div className="home-ctrl-grid">
        {items.map((x) => (
          <div key={x.id} className={`home-ctrl-item${x.on ? ' on' : ''}`}>
            <button className="quick-open" onClick={() => go({ sub: x.page })} aria-label={x.label}>
              <PageIcon id={x.page} />
              <span>{x.label}</span>
            </button>
            <Switch checked={x.on} label={x.label} onChange={x.toggle} />
          </div>
        ))}
      </div>
    </div>
  );
}
