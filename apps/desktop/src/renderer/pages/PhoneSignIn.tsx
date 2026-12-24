import { useEffect, useState } from 'react';
import type { Run } from '../App.tsx';
import { Group } from '../components/Kit.tsx';
import { NewStamp } from '../components/ReleaseNotes.tsx';
import { t } from '../i18n.ts';

export function PhoneSignIn({ run }: { run: Run }) {
  const api = window.meshdrop;
  const android = !!api.phoneLoginPair;
  const [status, setStatus] = useState<Awaited<ReturnType<NonNullable<typeof api.phoneLoginStatus>>>>();
  const [invite, setInvite] = useState<{ qrSvg: string; expiresAt: number }>();
  const [confirm, setConfirm] = useState(false);

  useEffect(() => {
    let active = true;
    const refresh = () => void api.phoneLoginStatus?.().then((value) => {
      if (!active) return;
      setStatus(value);
      setInvite((old) => value.paired || (old && old.expiresAt <= Date.now()) ? undefined : old);
    }).catch(() => {});
    refresh();
    const timer = setInterval(refresh, 1500);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, [api]);

  const pairOnAndroid = async () => {
    if (!api.scanQr || !api.phoneLoginPair) return;
    const code = await api.scanQr();
    if (code) await api.phoneLoginPair(code);
  };

  return (
    <Group>
      <p>{android
        ? t('Pair with an Ubuntu PC to receive its sign-in notification. Tap it and confirm with your fingerprint.')
        : t('At the Ubuntu sign-in screen, Reefora Drop sends a notification to your paired phone when both devices are on the same network. Approve it on your phone to sign in. If automatic sign-in is off, select your Ubuntu account after approval.')}</p>
      <p className="muted">{t('Your Ubuntu password is always available. A disk-encryption prompt during boot comes first.')}</p>
      {status && !status.available && (
        <p>{android ? t('Phone sign-in requires Android 11 or newer.') : t('Install the Reefora Drop Ubuntu package on a PC using GNOME to set up phone sign-in.')}</p>
      )}
      {status?.available && (
        <div className="row">
          <button type="button" className="primary" disabled={status.paired} onClick={() => void run(async () => {
            if (android) await pairOnAndroid();
            else if (api.phoneLoginCreate) setInvite(await api.phoneLoginCreate());
          })}>
            {status.paired ? t('Phone sign-in paired') : android ? t('Scan pairing code') : t('Pair a phone')}
          </button>
          {status.paired && !confirm && <button type="button" onClick={() => setConfirm(true)}>{t('Remove pairing')}</button>}
          {status.paired && confirm && (
            <>
              <button type="button" onClick={() => setConfirm(false)}>{t('Cancel')}</button>
              <button type="button" onClick={() => void run(async () => {
                await api.phoneLoginForget?.();
                setConfirm(false);
              })}>{t('Remove phone sign-in pairing')}</button>
            </>
          )}
        </div>
      )}
      {status?.paired && !android && api.phoneLoginAutoSelectSet && (
        <div className="sync-folder">
          <label>
            <input
              type="checkbox"
              checked={status.autoSelect}
              onChange={(event) => {
                const enabled = event.currentTarget.checked;
                void run(() => api.phoneLoginAutoSelectSet!(enabled));
              }}
            />
            {t('Sign in automatically after fingerprint approval')}
            <NewStamp feature="phoneSignIn" />
          </label>
          <p className="muted">{t('Applies at the Ubuntu sign-in screen from the next restart, and on the lock screen after you sign in again. You can still select an account and enter your password.')}</p>
        </div>
      )}
      {status?.paired && (
        <div className="sync-folder">
          <strong>{t('Unlock GNOME Keyring too')}</strong>
          <p className="muted">{android
            ? t('Enable this on your Ubuntu PC first, then enter the keyring password here once. This phone keeps an encrypted copy that only the paired PC can decrypt after your fingerprint approval.')
            : t('Optional. Enable this, then finish setup under Phone sign-in on your phone. The same fingerprint approval will sign you in and unlock your saved credentials.')}</p>
          <div className="row">
            {android ? (
              <>
                <button type="button" onClick={() => void run(() => api.phoneKeyringConfigure!())}>
                  {status.keyring ? t('Update keyring password') : t('Set up keyring unlock')}
                </button>
                {status.keyring && <button type="button" onClick={() => void run(() => api.phoneKeyringForget!())}>{t('Remove saved keyring password')}</button>}
              </>
            ) : (
              <button type="button" onClick={() => void run(() => api.phoneKeyringSet!(!status.keyring))}>
                {status.keyring ? t('Turn off keyring unlock') : t('Enable keyring unlock')}
              </button>
            )}
          </div>
        </div>
      )}
      {invite && (
        <div>
          <p>{t('Open Phone sign-in in Reefora Drop on your phone, then scan this code within three minutes.')}</p>
          <img className="qr" width={210} height={210} alt={t('Phone sign-in pairing code')}
            src={`data:image/svg+xml;base64,${btoa(invite.qrSvg)}`} />
        </div>
      )}
    </Group>
  );
}
