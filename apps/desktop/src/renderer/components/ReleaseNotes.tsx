import { useEffect, useRef, useState } from 'react';

const releases = [
  {
    version: '0.13.3-nightly.20261213.6',
    items: [
      ['Rust', 'Control this PC from the phone (remote mouse and keyboard) now runs in Rust instead of Python.'],
      ['Rust', 'Bluetooth links with phones and PCs now run in Rust instead of Python.'],
      ['Rust', 'Shared keyboard and mouse (moving the pointer onto a phone) now runs in Rust instead of Python.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.5',
    items: [
      ['Rust', 'Phone webcam on the PC now runs in Rust instead of GStreamer.'],
      ['Rust', 'Phone music in GNOME media controls now runs in Rust instead of Python.'],
      ['Rust', 'Reconnecting wireless ADB phones now runs in Rust instead of Python.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.4',
    items: [
      ['Nightly', 'Local nightly build from MeshDrop 0.13.2 with every feature. Later nightlies move features to Rust one at a time.'],
    ],
  },
  {
    version: '0.13.2',
    features: ['androidDesk', 'phoneSignIn'],
    items: [
      ['Phone sign-in', 'The locked screen opens by itself after you approve on the phone. No click or key press on the PC.'],
      ['Phone sign-in', 'Signing in automatically after fingerprint approval can be switched on again (it failed with a permission error).'],
      ['Android Desk', 'Android 12 and older phones keep apps running in Android Desk while their screen is off, also on battery.'],
    ],
  },
  {
    version: '0.13.1-native-test.6',
    features: ['phoneSignIn', 'phoneMusic'],
    items: [
      ['Phone sign-in', 'Optionally unlock GNOME Keyring with the same fingerprint approval.'],
      ['Quick settings', 'Controls target the matching Android device. Screenshot copies its image to the PC clipboard.'],
      ['Phone music', 'MeshDrop Home shows separate controls for phones and tablets that have an active playback session.'],
    ],
  },
  {
    version: '0.13.1-native-test.5',
    features: ['phoneSignIn'],
    items: [['Phone sign-in', 'Pair an Android phone for a fingerprint approval when Ubuntu boots. Your password is still available.']],
  },
  {
    version: '0.13.1-native-test.4',
    items: [['Desktop', 'Language and theme controls stay clear of the window title bar.']],
  },
  {
    version: '0.13.1-native-test.3',
    items: [['Desktop', 'The MeshDrop window title bar follows the selected app theme.']],
  },
  {
    version: '0.13.1-native-test.2',
    features: ['androidDesk'],
    items: [['Android Desk', 'The launcher cards, search, app grid and controls follow MeshDrop’s selected light or dark mode.']],
  },
  {
    version: '0.13.1-native-test.1',
    features: ['phoneMusic'],
    items: [
      ['Linux', 'Fusion Desk’s taskbar shows the phone’s current track and can play, pause, or skip over authorized debugging.'],
      ['Windows', 'MeshDrop Home shows the same phone playback controls.'],
    ],
  },
  {
    version: '0.13.0',
    features: ['androidDesk', 'withPc', 'driveUploads'],
    items: [
      ['Android Desk', 'Use App Group or Standalone windows, reconnect authorized Android devices, and match the PC theme.'],
      ['Second screen', 'Pair a tablet using a matching code with the built-in MeshDrop host and receiver.'],
      ['Google Drive', 'Resume incomplete uploads, remove old upload records and manage separate Live Sync destinations.'],
      ['Harbor Files', 'Queue uploads from the mounted Drive and choose Merge or Keep Numbered for folder conflicts.'],
      ['Android', 'Google Drive responses and checksum verification work with the APIs available on older supported Android versions.'],
    ],
  },
  {
    version: '0.12.23-native-test.15',
    items: [['Harbor Files', 'Choose Merge or Keep Numbered when pasting a folder whose name already exists on the mounted Drive.']],
  },
  {
    version: '0.12.23-native-test.14',
    items: [
      ['Google Drive', 'Remove an upload permanently from the queue and see a warning when its source folder is missing.'],
      ['Harbor Files', 'Create folders, copy and move Drive items, or send them to Google Drive Trash from the mounted Drive.'],
    ],
  },
  {
    version: '0.12.23-native-test.13',
    items: [['Google Drive', 'Pasting into the mounted Drive in Harbor Files queues a one-time MeshDrop upload. Cut removes the source after checksum verification.']],
  },
  {
    version: '0.12.23-native-test.12',
    items: [['Desktop', 'Android Desk uses Inter to match MeshDrop’s desktop interface.']],
  },
  {
    version: '0.12.23-native-test.11',
    items: [['Desktop', 'Android Desk loads icons for the whole app grid and keeps the left rail clear of close buttons.']],
  },
  {
    version: '0.12.23-native-test.10',
    items: [
      ['Desktop', 'Android Desk shows the phone name in the title bar and has an icon grid with individual close buttons in the open-app rail.'],
      ['Desktop and Android', 'Android Desk follows the PC theme and can match Android’s system theme on a connected device.'],
    ],
  },
  {
    version: '0.12.23-native-test.9',
    items: [
      ['Desktop', 'Android Desk groups apps in a bottom taskbar and keeps orientation and separate-window controls at the top.'],
      ['Desktop', 'MeshDrop sends a Wireless debugging reminder when a paired phone is detected on Wi-Fi, then a second reminder when a feature needs it.'],
      ['Desktop', 'Cancel the remaining files of an incomplete Drive upload and keep its completed files.'],
      ['Desktop', 'High-contrast New badges highlight updated features.'],
    ],
  },
  {
    version: '0.12.23-native-test.8',
    items: [
      ['Desktop', 'Android Desk puts navigation, App Group, portrait, landscape, and standalone controls in a floating toolbar.'],
      ['Desktop', 'Incomplete Drive folder uploads stay in Uploads. Use Upload remaining to continue in the original destination. Approved preparation retries automatically after an interruption.'],
      ['Desktop and Android', 'Android Desk detects authorized debugging connections and can ask a paired phone to enable or pair debugging.'],
      ['Desktop and Android', 'What’s new shows an update’s changes and the four previous release notes.'],
    ],
  },
  {
    version: '0.12.23-native-test.7',
    items: [['Desktop', 'Create a new Google Drive folder from the Live Sync destination picker.']],
  },
  {
    version: '0.12.23-native-test.6',
    items: [
      ['Desktop', 'Live Sync separately picks the local source and the Google Drive destination.'],
      ['Desktop', 'File uploads, folder uploads, and Live Sync skip checksum matches and report them as already available.'],
      ['Desktop', 'Live Sync shows manual progress and can notify about background activity.'],
    ],
  },
  {
    version: '0.12.23-native-test.5',
    items: [['Desktop', 'Drive transfer settings apply as soon as they change. The settings show running workers, and large uploads use the new chunk size on the next request.']],
  },
  {
    version: '0.12.23-native-test.4',
    items: [['Desktop', 'Folder uploads show the folder name and progress while MeshDrop compares local files with Drive.']],
  },
] as const;

const SEEN_RELEASE = 'md.seenRelease';
const THREE_DAYS = 3 * 24 * 60 * 60 * 1000;
type Feature = 'phoneSignIn' | 'phoneMusic' | 'androidDesk' | 'withPc' | 'driveUploads';

let badgeExpiry: Promise<number> | undefined;
async function getBadgeExpiry(): Promise<number> {
  const now = Date.now();
  const installed = await window.meshdrop.installTimestamp?.().catch(() => null);
  if (typeof installed === 'number' && Number.isFinite(installed) && installed > 0) {
    return Math.min(installed, now) + THREE_DAYS;
  }
  const key = 'md.versionFirstOpened.' + __APP_VERSION__;
  try {
    const first = Number(localStorage.getItem(key));
    if (first > 0 && first <= now) return first + THREE_DAYS;
    localStorage.setItem(key, String(now));
  } catch {
    // A private or restricted web view may lack local storage.
  }
  return now + THREE_DAYS;
}

export function NewStamp({ feature }: { feature: Feature }) {
  const current = releases.findIndex((release) => release.version === __APP_VERSION__.replace('~', '-'));
  const recent = current >= 0 && releases.slice(current, current + 2).some(
    (release) => 'features' in release && (release.features as readonly Feature[]).includes(feature),
  );
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!recent) return;
    let off = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    void (badgeExpiry ??= getBadgeExpiry()).then((expiry) => {
      if (off || expiry <= Date.now()) return;
      setVisible(true);
      timer = setTimeout(() => setVisible(false), expiry - Date.now());
    });
    return () => {
      off = true;
      clearTimeout(timer);
    };
  }, [recent]);
  return recent && visible ? <span className="release-new">New</span> : null;
}

export function ReleaseNotesList() {
  const version = __APP_VERSION__.replace('~', '-');
  const index = releases.findIndex((release) => release.version === version);
  const entries = releases.slice(Math.max(0, index), Math.max(0, index) + 5);
  return (
    <div className="release-notes">
      {entries.map((release) => (
        <section key={release.version}>
          <h3>{release.version}{release.version === version && <span className="release-new">New</span>}</h3>
          <ul>
            {release.items.map(([platform, description]) => (
              <li key={description}><span className="muted">{platform} · </span>{description}</li>
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
}

export function ReleaseNotesAfterUpdate({ ready }: { ready: boolean }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (!ready || !dialog.current || dialog.current.open) return;
    if (localStorage.getItem(SEEN_RELEASE) === __APP_VERSION__) return;
    dialog.current.showModal();
  }, [ready]);

  return (
    <dialog
      ref={dialog}
      className="modal release-dialog"
      aria-labelledby="release-dialog-title"
      onClose={() => localStorage.setItem(SEEN_RELEASE, __APP_VERSION__)}
    >
      <h2 id="release-dialog-title">What’s new</h2>
      <ReleaseNotesList />
      <form method="dialog" className="row">
        <button className="primary" autoFocus>Done</button>
      </form>
    </dialog>
  );
}
