// Modern bidirectional Sound page (PC & Android): pick any paired device, then toggle
// Phone sound → PC or PC sound → Phone from either side.
import { useState } from 'react';
import type { AppState, DeviceView } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { Glyph, Switch } from './Kit.tsx';
import { Peer } from './Peer.tsx';
import { t } from '../i18n.ts';

const WINDOWS = /Windows NT/.test(navigator.userAgent);
const PHONE_ICON = 'M7 2h10v20H7zM11 18h2';
const PC_ICON = 'M2 4h20v13H2zM8 21h8M12 17v4';
const ARROW_ICON = 'M5 12h14M13 6l6 6-6 6';
const BT_ICON = 'M7 7l10 10-5 4V3l5 4L7 17';

type Ask = (deviceId: string, kind: 'camera' | 'mic' | 'sound', on: boolean, camera?: 'front' | 'back') => Promise<void>;

export function SoundView({ state, run, peers }: { state: AppState; run: Run; peers: DeviceView[] }) {
  const android = state.platform === 'android';
  const online = peers.find((p) => p.reach !== 'offline') ?? peers[0];
  const [pickedId, setPickedId] = useState<string | undefined>(() => online?.deviceId);
  const activeId = peers.some((p) => p.deviceId === pickedId) ? pickedId : online?.deviceId;
  const peer = peers.find((p) => p.deviceId === activeId);
  const away = !peer || peer.reach === 'offline';

  const ask: Ask | undefined = (window.meshdrop as unknown as { streamAsk?: Ask }).streamAsk?.bind(window.meshdrop);
  const streams = state.streams ?? [];
  const casting = state.casting ?? {};

  // Live state for the selected peer in both directions
  const phoneToPcStream = !android && peer ? streams.find((s) => s.peer === peer.deviceId && (s.kind === 'sound' || s.kind === 'bt-audio')) : undefined;
  const pcToPhoneStream = !android && peer ? streams.find((s) => s.peer === peer.deviceId && (s.kind === 'sound-out' || s.kind === 'audio')) : undefined;

  const phoneToPcOn = android ? !!peer && casting.soundTo === peer.deviceId : !!phoneToPcStream;
  const pcToPhoneOn = android ? !!peer && casting.audioFrom === peer.deviceId : !!pcToPhoneStream;
  const btAudioOn = android && !!peer && casting.a2dpTo === peer.deviceId;
  const showBtAudio = android && !!peer && (peer.reach === 'bt' || btAudioOn);

  const canPhoneToPc = phoneToPcOn || (!away && (android ? !!window.meshdrop.streamStart : !WINDOWS && !!ask));
  const canPcToPhone = pcToPhoneOn || (!away && (android ? !!window.meshdrop.streamStart : !WINDOWS && !!window.meshdrop.streamStart));

  const togglePhoneToPc = (want: boolean) => {
    if (!peer) return;
    if (android) {
      void run(() => (want ? window.meshdrop.streamStart!(peer.deviceId, 'sound') : window.meshdrop.streamStop('sound')));
    } else if (want) {
      if (ask) void run(() => ask(peer.deviceId, 'sound', true));
    } else if (phoneToPcStream) {
      void run(() => window.meshdrop.streamStop(phoneToPcStream.id));
    }
  };

  const togglePcToPhone = (want: boolean) => {
    if (!peer) return;
    if (android) {
      void run(() => (want ? window.meshdrop.streamStart!(peer.deviceId, 'audio') : window.meshdrop.streamStop('audio')));
    } else if (want) {
      if (window.meshdrop.streamStart) void run(() => window.meshdrop.streamStart!(peer.deviceId, 'sound'));
    } else if (pcToPhoneStream) {
      void run(() => window.meshdrop.streamStop(pcToPhoneStream.id));
    }
  };

  const toggleBtAudio = (want: boolean) => {
    if (!peer) return;
    void run(async () => {
      if (!want) {
        await window.meshdrop.appSend(peer.deviceId, { kind: 'bt-audio-stop' });
        return;
      }
      const r = await window.meshdrop.appSend(peer.deviceId, { kind: 'bt-audio-start' }).catch(() => undefined);
      if (!r || r.status >= 300) await window.meshdrop.keepAliveAction!('audio-output');
    });
  };

  return (
    <div className="sound-stack">
      {!android && WINDOWS && (
        <div className="banner warn" role="alert">
          {t('That PC cannot do this yet: sound, camera and microphone need Reefora Drop on Linux for now.')}
        </div>
      )}
      {!android && state.btScanning && (
        <div className="banner warn" role="alert">
          {t('This PC is searching for Bluetooth devices, so sound over Bluetooth breaks up. Close the Bluetooth settings window on this PC (the search stops with it).')}
        </div>
      )}

      {/* Device picker pills */}
      <div className="rcard">
        <div className="rcard-head">
          <div>
            <h2>{android ? t('PC') : t('Phone')}</h2>
            <p className="muted rcard-sub">{t('Choose a device to stream sound in either direction.')}</p>
          </div>
        </div>
        {peers.length === 0 ? (
          <p className="muted">{t('No paired device yet.')}</p>
        ) : (
          <div className="cam-phone-pills" role="radiogroup" aria-label={android ? t('PC') : t('Phone')}>
            {peers.map((p) => {
              const selected = p.deviceId === activeId;
              const offline = p.reach === 'offline';
              const busy = android
                ? casting.soundTo === p.deviceId || casting.audioFrom === p.deviceId || casting.a2dpTo === p.deviceId
                : streams.some((s) => s.peer === p.deviceId && (s.kind === 'sound' || s.kind === 'sound-out' || s.kind === 'audio' || s.kind === 'bt-audio'));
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
                  {busy && <span className="cam-live-dot" aria-hidden="true" />}
                </button>
              );
            })}
          </div>
        )}
        {!android && (
          <div className="row space" style={{ marginTop: 10, paddingTop: 10, borderTop: '1px solid var(--border)', gap: 8 }}>
            <div>
              <div style={{ fontWeight: 600, fontSize: 12.5 }}>{t('Wi-Fi Voice Priority (QoS / DSCP 46)')}</div>
              <div className="muted" style={{ fontSize: 11.5 }}>
                {t('Prioritizes audio packets on your PC Wi-Fi card and router without changing router settings.')}
              </div>
            </div>
            <Switch
              checked={state.settings.audioQos !== false}
              label={t('Wi-Fi Voice Priority (QoS)')}
              onChange={(audioQos) => void run(() => window.meshdrop.setSettings({ audioQos }))}
            />
          </div>
        )}
      </div>

      {/* Bidirectional route cards */}
      <div className="sound-routes">
        <div className={`rcard sound-card${phoneToPcOn ? ' active' : ''}`}>
          <div className="sound-card-head">
            <div className="sound-flow" aria-hidden="true">
              <span className="sound-node phone">
                <Glyph d={PHONE_ICON} />
              </span>
              <Glyph d={ARROW_ICON} className="sound-arrow" />
              <span className="sound-node pc">
                <Glyph d={PC_ICON} />
              </span>
            </div>
            <Switch
              checked={phoneToPcOn}
              disabled={!canPhoneToPc}
              label={t('Phone sound')}
              onChange={togglePhoneToPc}
            />
          </div>
          <div className="sound-card-body">
            <div className="row">
              <h3>{t('Phone sound to PC')}</h3>
              {phoneToPcOn && (
                <span className="cam-live-pill">
                  <span className="cam-live-dot" aria-hidden="true" />
                  {t('Live')}
                  {phoneToPcStream?.kbps !== undefined ? ` · ${phoneToPcStream.kbps} kbps` : ''}
                </span>
              )}
            </div>
            <p className="muted">
              {peer
                ? android
                  ? t("Play this phone's audio through {name}'s speakers.", { name: peer.alias })
                  : t("Hear {name}'s audio through this PC's speakers.", { name: peer.alias })
                : t('Pair a phone first.')}
            </p>
          </div>
          <div className="sound-card-foot">
            <button type="button" className={phoneToPcOn ? '' : 'primary'} disabled={!canPhoneToPc} onClick={() => togglePhoneToPc(!phoneToPcOn)}>
              {phoneToPcOn ? t('Stop') : t('Start')}
            </button>
          </div>
        </div>

        <div className={`rcard sound-card${pcToPhoneOn ? ' active' : ''}`}>
          <div className="sound-card-head">
            <div className="sound-flow" aria-hidden="true">
              <span className="sound-node pc">
                <Glyph d={PC_ICON} />
              </span>
              <Glyph d={ARROW_ICON} className="sound-arrow" />
              <span className="sound-node phone">
                <Glyph d={PHONE_ICON} />
              </span>
            </div>
            <Switch
              checked={pcToPhoneOn}
              disabled={!canPcToPhone}
              label={t('PC sound')}
              onChange={togglePcToPhone}
            />
          </div>
          <div className="sound-card-body">
            <div className="row">
              <h3>{t('PC sound to phone')}</h3>
              {pcToPhoneOn && (
                <span className="cam-live-pill">
                  <span className="cam-live-dot" aria-hidden="true" />
                  {t('Live')}
                  {pcToPhoneStream?.kbps !== undefined ? ` · ${pcToPhoneStream.kbps} kbps` : ''}
                </span>
              )}
            </div>
            <p className="muted">
              {peer
                ? android
                  ? t("Hear {name}'s audio on this phone.", { name: peer.alias })
                  : t("Play this PC's audio on {name}.", { name: peer.alias })
                : t('Pair a phone first.')}
            </p>
          </div>
          <div className="sound-card-foot" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 10 }}>
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 6 }}>
              {([
                { id: 'classic', title: 'TCP', desc: 'Opus · Zero drops' },
                { id: 'udp-opus', title: 'UDP', desc: '20ms Opus · Balanced' },
                { id: 'adpcm', title: 'ADPCM', desc: '384 kbps · 0 ms codec' },
                { id: 'ultra', title: 'Ultra 5ms', desc: 'SonoBus-style · Lowest lag' },
              ] as const).map((opt) => {
                const cur = state.settings.audioTransport === 'pcm' ? 'adpcm' : (state.settings.audioTransport ?? 'classic');
                const active = cur === opt.id;
                return (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => void run(async () => {
                      await window.meshdrop.setSettings({ audioTransport: opt.id });
                      if (peer && !away) {
                        await window.meshdrop.appSend(peer.deviceId, { kind: 'audio-transport', mode: opt.id }).catch(() => undefined);
                      }
                      if (android && pcToPhoneOn && peer) {
                        await window.meshdrop.streamStart!(peer.deviceId, 'audio');
                      }
                    })}
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      alignItems: 'flex-start',
                      gap: 2,
                      padding: '7px 8px',
                      borderRadius: 10,
                      textAlign: 'left',
                      background: active ? 'color-mix(in srgb, var(--accent) 14%, transparent)' : 'transparent',
                      border: active ? '1.5px solid var(--accent)' : '1px solid var(--border)',
                      color: active ? 'var(--accent)' : 'inherit',
                    }}
                  >
                    <strong style={{ fontSize: 12 }}>{t(opt.title)}</strong>
                    <span className="muted" style={{ fontSize: 10, lineHeight: 1.2 }}>{t(opt.desc)}</span>
                  </button>
                );
              })}
            </div>
            <div>
              <button type="button" className={pcToPhoneOn ? '' : 'primary'} disabled={!canPcToPhone} onClick={() => togglePcToPhone(!pcToPhoneOn)}>
                {pcToPhoneOn ? t('Stop') : t('Start')}
              </button>
            </div>
          </div>
        </div>
      </div>

      {/* Android Bluetooth audio + quick audio output controls */}
      {showBtAudio && (
        <div className={`rcard sound-bt${btAudioOn ? ' active' : ''}`}>
          <div className="rcard-head">
            <div className="row">
              <span className="sound-node bt" aria-hidden="true">
                <Glyph d={BT_ICON} />
              </span>
              <div>
                <h2>{t('Bluetooth audio')}</h2>
                <p className="muted rcard-sub">{t('Stream phone sound over Bluetooth (A2DP) like earbuds.')}</p>
              </div>
            </div>
            <Switch checked={btAudioOn} label={t('Bluetooth audio')} onChange={toggleBtAudio} />
          </div>
        </div>
      )}

      {android && (
        <div className="row wrap">
          <button onClick={() => void run(() => window.meshdrop.keepAliveAction!('audio-output'))}>{t('Change audio output')}</button>
          <button onClick={() => void run(() => window.meshdrop.keepAliveAction!('bluetooth-settings'))}>{t('Bluetooth settings')}</button>
        </div>
      )}
    </div>
  );
}
