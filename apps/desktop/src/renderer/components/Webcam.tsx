// Desktop Webcam & Microphone page: central on/off switch, phone picker pills, live camera/mic stage,
// Back/Front lens toggle, Rotate, and Mirror — wired to settings.webcam and settings.phoneMic.
import { useEffect, useRef, useState } from 'react';
import type { AppState, DeviceView, PhoneMicSettings, WebcamSettings } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { Glyph, Switch } from './Kit.tsx';
import { Peer } from './Peer.tsx';
import { t } from '../i18n.ts';

const WINDOWS = /Windows NT/.test(navigator.userAgent);
const CAM_ICON = 'M23 7l-7 5 7 5V7zM1 5h15v14H1z';
const MIC_ICON = 'M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3zM19 10v2a7 7 0 0 1-14 0v-2M12 19v3';
const ROTATE_ICON = 'M21 12a9 9 0 1 1-2.64-6.36L21 8M21 3v5h-5';

const DEFAULT_CAM: WebcamSettings = { on: false, camera: 'back', mirror: false, rotate: 0 };
const DEFAULT_MIC: PhoneMicSettings = { on: false };

export function WebcamPc({ state, run, phones }: { state: AppState; run: Run; phones: DeviceView[] }) {
  const [tab, setTab] = useState<'camera' | 'mic'>('camera');
  const cam = state.settings.webcam ?? DEFAULT_CAM;
  const mic = state.settings.phoneMic ?? DEFAULT_MIC;

  const online = phones.find((p) => p.reach !== 'offline') ?? phones[0];
  const camId = phones.some((p) => p.deviceId === cam.deviceId) ? cam.deviceId : online?.deviceId;
  const micId = phones.some((p) => p.deviceId === mic.deviceId) ? mic.deviceId : online?.deviceId;
  const activeId = tab === 'camera' ? camId : micId;
  const activePhone = phones.find((p) => p.deviceId === activeId);

  const liveCam = (state.streams ?? []).find((s) => s.kind === 'camera');
  const liveMic = (state.streams ?? []).find((s) => s.kind === 'mic');

  const saveCam = (patch: Partial<WebcamSettings>) =>
    run(() => window.meshdrop.setSettings({ webcam: { ...cam, ...(camId && !cam.deviceId ? { deviceId: camId } : {}), ...patch } }));
  const saveMic = (patch: Partial<PhoneMicSettings>) =>
    run(() => window.meshdrop.setSettings({ phoneMic: { ...mic, ...(micId && !mic.deviceId ? { deviceId: micId } : {}), ...patch } }));

  const toggleMain = (on: boolean) => {
    if (tab === 'camera') void saveCam({ on, ...(camId ? { deviceId: camId } : {}) });
    else void saveMic({ on, ...(micId ? { deviceId: micId } : {}) });
  };

  const selectPhone = (deviceId: string) => {
    if (tab === 'camera') void saveCam({ deviceId });
    else void saveMic({ deviceId });
  };

  const nextRotate = (): WebcamSettings['rotate'] => ((cam.rotate + 90) % 360) as WebcamSettings['rotate'];

  const isOn = tab === 'camera' ? cam.on : mic.on;
  const feedErr = tab === 'camera' ? state.feedError?.webcam : state.feedError?.phoneMic;
  const canStart = !WINDOWS && !!activePhone;

  return (
    <div className="cam-stack">
      {WINDOWS && (
        <div className="banner warn" role="alert">
          {t('That PC cannot do this yet: sound, camera and microphone need Reefora Drop on Linux for now.')}
        </div>
      )}

      {/* Top bar: Camera / Microphone tabs on the left, central On/Off switch on the right */}
      <div className={`rcard cam-topbar${isOn ? ' active' : ''}`}>
        <div className="segmented cam-tabs" role="tablist">
          <button type="button" role="tab" aria-selected={tab === 'camera'} className={tab === 'camera' ? 'active' : ''} onClick={() => setTab('camera')}>
            <Glyph d={CAM_ICON} className="cam-tab-ico" />
            <span>{t('Camera')}</span>
            {liveCam && <span className="cam-live-dot" aria-hidden="true" />}
          </button>
          <button type="button" role="tab" aria-selected={tab === 'mic'} className={tab === 'mic' ? 'active' : ''} onClick={() => setTab('mic')}>
            <Glyph d={MIC_ICON} className="cam-tab-ico" />
            <span>{t('Microphone')}</span>
            {liveMic && <span className="cam-live-dot" aria-hidden="true" />}
          </button>
        </div>

        <label className="cam-master">
          <span className="cam-master-label">{tab === 'camera' ? t('Camera') : t('Microphone')}</span>
          <Switch
            checked={isOn}
            disabled={!canStart && !isOn}
            label={tab === 'camera' ? t('Camera') : t('Microphone')}
            onChange={toggleMain}
          />
        </label>
      </div>

      {/* Phone selector pills */}
      <div className="rcard cam-picker">
        <div className="rcard-head">
          <div>
            <h2>{t('Phone')}</h2>
            <p className="muted rcard-sub">{t('Choose which phone provides the feed when turned on.')}</p>
          </div>
        </div>
        {phones.length === 0 ? (
          <p className="muted">{t('Pair a phone first.')}</p>
        ) : (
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
                  onClick={() => selectPhone(p.deviceId)}
                >
                  <span className={`status-dot${offline ? '' : ' on'}`} aria-hidden="true" />
                  <Peer text={p.alias} />
                </button>
              );
            })}
          </div>
        )}
      </div>

      {/* Camera controls + options (compact, no preview box) */}
      {tab === 'camera' && (
        <div className="rcard cam-main-card">
          <div className="cam-controls">
            <div className="cam-ctrl-left">
              <div className="row">
                <span className="cam-ctrl-name">
                  {activePhone ? t('Camera on {name}', { name: activePhone.alias }) : t('Camera')}
                </span>
                {liveCam && (
                  <span className="cam-live-pill">
                    <span className="cam-live-dot" aria-hidden="true" />
                    {t('Live')} · {(liveCam.camera ?? cam.camera) === 'front' ? t('Front') : t('Back')}
                    {cam.rotate !== 0 ? ` · ${cam.rotate}°` : ''}
                    {cam.mirror ? ` · ${t('Mirror')}` : ''}
                  </span>
                )}
              </div>
              <p className="muted rcard-sub">
                {liveCam
                  ? t('Pick "MeshDrop camera" in Zoom, Meet, Brave or OBS.')
                  : activePhone
                    ? cam.on
                      ? t('Connecting to camera on {name}…', { name: activePhone.alias })
                      : t('Press Start to run the camera on {name}', { name: activePhone.alias })
                    : t('Pair a phone first.')}
              </p>
              {feedErr && !liveCam && <p className="error-text cam-err-inline">{feedErr}</p>}
            </div>
            <div className="cam-ctrl-actions">
              <button
                type="button"
                className={cam.on ? '' : 'primary'}
                disabled={!canStart && !cam.on}
                onClick={() => toggleMain(!cam.on)}
              >
                {cam.on ? t('Stop') : t('Start')}
              </button>
              <div className="segmented" role="radiogroup" aria-label={t('Camera')}>
                <button
                  type="button"
                  role="radio"
                  aria-checked={cam.camera === 'back'}
                  className={cam.camera === 'back' ? 'active' : ''}
                  onClick={() => void saveCam({ camera: 'back' })}
                >
                  {t('Back')}
                </button>
                <button
                  type="button"
                  role="radio"
                  aria-checked={cam.camera === 'front'}
                  className={cam.camera === 'front' ? 'active' : ''}
                  onClick={() => void saveCam({ camera: 'front' })}
                >
                  {t('Front')}
                </button>
              </div>
              <button type="button" className="cam-rotate-btn" onClick={() => void saveCam({ rotate: nextRotate() })}>
                <Glyph d={ROTATE_ICON} className="cam-tab-ico" />
                <span>{cam.rotate === 0 ? t('Rotate') : `${cam.rotate}°`}</span>
              </button>
            </div>
          </div>

          <div className="cam-options">
            <label className="srow srow-click">
              <span className="srow-text">
                <span className="srow-label">{t('Mirror')}</span>
                <span className="srow-hint">{t('Flipped left to right, as in a mirror, in the virtual camera.')}</span>
              </span>
              <span className="srow-ctrl">
                <Switch checked={cam.mirror} label={t('Mirror')} onChange={(mirror) => void saveCam({ mirror })} />
              </span>
            </label>
          </div>
          {!WINDOWS && <CameraTest />}
        </div>
      )}

      {/* Microphone controls (compact, no preview box) */}
      {tab === 'mic' && (
        <div className="rcard cam-main-card">
          <div className="cam-controls cam-controls-last">
            <div className="cam-ctrl-left">
              <div className="row">
                <span className="cam-ctrl-name">
                  {activePhone ? t('Microphone on {name}', { name: activePhone.alias }) : t('Microphone')}
                </span>
                {liveMic && (
                  <span className="cam-live-pill">
                    <span className="cam-live-dot" aria-hidden="true" />
                    {t('Live')}
                  </span>
                )}
              </div>
              <p className="muted rcard-sub">
                {liveMic
                  ? t('Pick the Reefora Drop microphone in your call or recording app.')
                  : activePhone
                    ? mic.on
                      ? t('Connecting to microphone on {name}…', { name: activePhone.alias })
                      : t('Press Start to use the microphone on {name}', { name: activePhone.alias })
                    : t('Pair a phone first.')}
              </p>
              {feedErr && !liveMic && <p className="error-text cam-err-inline">{feedErr}</p>}
            </div>
            <div className="cam-ctrl-actions">
              <button
                type="button"
                className={mic.on ? '' : 'primary'}
                disabled={!canStart && !mic.on}
                onClick={() => toggleMain(!mic.on)}
              >
                {mic.on ? t('Stop') : t('Start')}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * Test preview: opens "MeshDrop camera" here, as a call app would, and shows the picture, its size and
 * how many frames a second arrive. No frames for a few seconds says so.
 */
function CameraTest() {
  const [on, setOn] = useState(false);
  // a Back/Front switch or a rotation restarts the virtual camera, which ends the capture: open it again
  const [attempt, setAttempt] = useState(0);
  const [info, setInfo] = useState<{ size: string; fps: number; error?: string }>({ size: '', fps: 0 });
  const video = useRef<HTMLVideoElement>(null);
  useEffect(() => {
    if (!on) return;
    let stream: MediaStream | null = null;
    let stopped = false;
    let frames = 0;
    let handle = 0;
    let idle = 0;
    let seen = false;
    const reopen = () => {
      if (!stopped) setTimeout(() => setAttempt((n) => n + 1), 700);
    };
    const count = () => {
      frames++;
      if (!stopped && video.current) handle = video.current.requestVideoFrameCallback(count);
    };
    const tick = setInterval(() => {
      const v = video.current;
      if (frames > 0) seen = true;
      idle = frames > 0 ? 0 : idle + 1;
      if (seen && idle === 2) reopen();
      setInfo((old) => ({ ...old, fps: frames, size: v && v.videoWidth ? `${v.videoWidth}×${v.videoHeight}` : old.size }));
      frames = 0;
    }, 1000);
    void (async () => {
      try {
        const devices = await navigator.mediaDevices.enumerateDevices();
        const camera = devices.find((d) => d.kind === 'videoinput' && /meshdrop|reefora drop/i.test(d.label));
        if (!camera) throw new Error(t('"MeshDrop camera" was not found on this PC.'));
        stream = await navigator.mediaDevices.getUserMedia({ video: { deviceId: { exact: camera.deviceId } }, audio: false });
        if (stopped || !video.current) return stream.getTracks().forEach((track) => track.stop());
        stream.getVideoTracks()[0]?.addEventListener('ended', reopen);
        video.current.srcObject = stream;
        await video.current.play();
        handle = video.current.requestVideoFrameCallback(count);
      } catch (e) {
        setInfo({ size: '', fps: 0, error: e instanceof Error ? e.message : String(e) });
        // the camera is being started again: try once more in a moment
        if (attempt < 1000) setTimeout(() => !stopped && setAttempt((n) => n + 1), 1500);
      }
    })();
    return () => {
      stopped = true;
      clearInterval(tick);
      video.current?.cancelVideoFrameCallback(handle);
      stream?.getTracks().forEach((track) => track.stop());
      if (video.current) video.current.srcObject = null;
    };
  }, [on, attempt]);
  useEffect(() => {
    if (!on) setInfo({ size: '', fps: 0 });
  }, [on]);
  return (
    <div className="cam-options cam-test">
      <label className="srow srow-click">
        <span className="srow-text">
          <span className="srow-label">{t('Test preview')}</span>
          <span className="srow-hint">{t('See what video calls get from "MeshDrop camera".')}</span>
        </span>
        <span className="srow-ctrl">
          <Switch checked={on} label={t('Test preview')} onChange={setOn} />
        </span>
      </label>
      {on && (
        <div className="cam-test-view">
          <video ref={video} muted playsInline />
          <p className={`muted${info.error || (info.size && info.fps === 0) ? ' cam-test-bad' : ''}`}>
            {info.error ?? (info.size ? `${info.size} · ${t('{fps} frames a second', { fps: String(info.fps) })}${info.fps === 0 ? ` · ${t('no picture is arriving')}` : ''}` : t('Waiting for the camera…'))}
          </p>
        </div>
      )}
    </div>
  );
}

type PcWebcam = { on: boolean; camera: 'front' | 'back'; mirror: boolean; rotate: 0 | 90 | 180 | 270; mine: boolean; live: boolean };

/**
 * On the phone: this phone as a PC's webcam, worked from here with the same controls as the PC's page
 * (Start/Stop, Back/Front, Rotate, Mirror). The PC keeps the settings; this card asks it every 3 s.
 */
export function WebcamPhone({ pcs }: { pcs: DeviceView[] }) {
  const online = pcs.filter((p) => p.reach !== 'offline');
  const [pcId, setPcId] = useState<string>();
  const pc = online.find((p) => p.deviceId === pcId) ?? online[0];
  const [look, setLook] = useState<PcWebcam | null>(null);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const ask = async (set?: Partial<PcWebcam>) => {
    if (!pc) return;
    if (set) setBusy(true);
    try {
      const r = await window.meshdrop.appSend(pc.deviceId, { kind: 'webcam', ...(set ? { set } : {}) });
      if (r.status === 200) {
        setLook(r.body as PcWebcam);
        setError(undefined);
      } else if (r.status === 400 || r.status === 404) {
        setError(t('Update Reefora Drop on {name} to work its webcam from here.', { name: pc.alias }));
      } else if (r.status === 403) {
        setError(t("{name} uses another phone's camera. Stop it on {name} first.", { name: pc.alias }));
      } else setError(t('{name} could not do it.', { name: pc.alias }));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  useEffect(() => {
    setLook(null);
    if (!pc) return;
    void ask();
    const timer = setInterval(() => void ask(), 3000);
    return () => clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pc?.deviceId]);
  if (!pc) return <p className="muted">{t('Turn on a paired PC to use this phone as its webcam.')}</p>;
  const on = !!look?.on && look.mine;
  const rotate = look?.rotate ?? 0;
  return (
    <div className="rcard cam-main-card cam-phone-card">
      {online.length > 1 && (
        <div className="cam-phone-pills" role="radiogroup" aria-label={t('PC')}>
          {online.map((p) => (
            <button key={p.deviceId} type="button" role="radio" aria-checked={p.deviceId === pc.deviceId}
              className={`cam-phone-pill${p.deviceId === pc.deviceId ? ' selected' : ''}`} onClick={() => setPcId(p.deviceId)}>
              <span className="status-dot on" aria-hidden="true" />
              <Peer text={p.alias} />
            </button>
          ))}
        </div>
      )}
      <div className="cam-controls">
        <div className="cam-ctrl-left">
          <div className="row">
            <span className="cam-ctrl-name">{t('Webcam on {name}', { name: pc.alias })}</span>
            {on && look?.live && (
              <span className="cam-live-pill">
                <span className="cam-live-dot" aria-hidden="true" />
                {t('Live')} · {look.camera === 'front' ? t('Front') : t('Back')}
                {rotate !== 0 ? ` · ${rotate}°` : ''}
                {look.mirror ? ` · ${t('Mirror')}` : ''}
              </span>
            )}
          </div>
          <p className="muted rcard-sub">
            {!look ? t('Asking {name}…', { name: pc.alias }) : on ? (look.live ? t('This camera is the webcam on {name}.', { name: pc.alias }) : t('Starting…')) : t('Press Start to use this camera on {name}.', { name: pc.alias })}
          </p>
          {error && <p className="error-text cam-err-inline">{error}</p>}
        </div>
        <div className="cam-ctrl-actions">
          <button type="button" className={on ? '' : 'primary'} disabled={!look || busy} onClick={() => void ask({ on: !on })}>
            {on ? t('Stop') : t('Start')}
          </button>
          <div className="segmented" role="radiogroup" aria-label={t('Camera')}>
            {(['back', 'front'] as const).map((c) => (
              <button key={c} type="button" role="radio" aria-checked={look?.camera === c} className={look?.camera === c ? 'active' : ''}
                disabled={!look || busy} onClick={() => void ask({ camera: c })}>
                {c === 'back' ? t('Back') : t('Front')}
              </button>
            ))}
          </div>
          <button type="button" className="cam-rotate-btn" disabled={!look || busy} onClick={() => void ask({ rotate: (((rotate + 90) % 360) as PcWebcam['rotate']) })}>
            <Glyph d={ROTATE_ICON} className="cam-tab-ico" />
            <span>{rotate === 0 ? t('Rotate') : `${rotate}°`}</span>
          </button>
        </div>
      </div>
      <div className="cam-options">
        <label className="srow srow-click">
          <span className="srow-text">
            <span className="srow-label">{t('Mirror')}</span>
            <span className="srow-hint">{t('Flipped left to right, as in a mirror, in the virtual camera.')}</span>
          </span>
          <span className="srow-ctrl">
            <Switch checked={!!look?.mirror} label={t('Mirror')} onChange={(mirror) => void ask({ mirror })} />
          </span>
        </label>
      </div>
    </div>
  );
}
