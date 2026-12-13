import { useEffect, useRef, useState } from 'react';
import type { PageId } from '../registry.ts';

/** What a nightly build changed on a page: shown as a New or Modified tag in the sidebar and on the page. */
type Stamp = 'new' | 'modified';
/** `on`: where the change shows, the PC app (the default) or the phone app. */
interface PageChange { page: PageId; kind: Stamp; text: string; on?: 'pc' | 'phone' }

const ON_PHONE = /Android/i.test(navigator.userAgent);

/** "0.13.3-nightly.20261213.14" as comparable numbers (a version without them sorts first). */
function order(version: string): number[] {
  return version.split(/[.-]/).map((part) => Number(part)).filter((n) => Number.isFinite(n));
}

function atOrBefore(a: string, b: string): boolean {
  const x = order(a);
  const y = order(b);
  for (let i = 0; i < Math.max(x.length, y.length); i++) if ((x[i] ?? 0) !== (y[i] ?? 0)) return (x[i] ?? 0) < (y[i] ?? 0);
  return true;
}

// Newest first. Every nightly adds its entry here together with its What's new entry below.
const pageChanges: readonly { version: string; changes: readonly PageChange[] }[] = [
  {
    version: '0.13.3-nightly.20261213.26',
    changes: [
      { page: 'Devices', kind: 'modified', on: 'pc', text: 'Opening or copying phone files from other apps is about three times faster on a slow link.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.25',
    changes: [
      { page: 'Devices', kind: 'modified', on: 'phone', text: 'Link passwords are checked by the Rust core, faster.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.24',
    changes: [
      { page: 'Home', kind: 'modified', on: 'phone', text: 'Scan to PDF is now made by the Rust core.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.23',
    changes: [
      { page: 'Home', kind: 'modified', on: 'pc', text: 'Phone music is now read by the Rust helper.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.22',
    changes: [
      { page: 'Home', kind: 'modified', on: 'pc', text: 'Phone music shows the video title and channel, not only the app name.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.21',
    changes: [
      { page: 'Remote', kind: 'modified', on: 'phone', text: 'Sound and microphone sent to a PC keep up while you use other apps.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.20',
    changes: [
      { page: 'Home', kind: 'modified', on: 'pc', text: 'Phone music also shows apps that play without saying so, such as a video in YouTube.' },
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'App icons appear as they load, 40 at a time.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.19',
    changes: [
      { page: 'Remote', kind: 'modified', on: 'phone', text: 'Sound and microphone sent to a PC over Wi-Fi now go as Opus (about a tenth of the data), so they keep up next to the webcam.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.18',
    changes: [
      { page: 'Remote', kind: 'modified', on: 'pc', text: 'Phone sound on this PC adapts its buffer to your Wi-Fi, so it no longer breaks up.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.17',
    changes: [
      { page: 'Remote', kind: 'modified', on: 'pc', text: 'Phone sound on this PC plays smoothly over Wi-Fi: a short buffer in Rust absorbs late packets.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.16',
    changes: [
      { page: 'Android Desk', kind: 'modified', text: 'Real app icons in the app grid and the dock, and the phone side (app list, icons, keys, opening and closing apps) now runs in Rust.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.15',
    changes: [
      { page: 'Webcam', kind: 'new', text: 'Work the PC webcam from here: Start/Stop, Back/Front, Rotate and Mirror, the same controls as on the PC.', on: 'phone' },
      { page: 'Home', kind: 'modified', text: 'Phone music: Play, Pause, Next and Previous work again (here and in the taskbar).' },
      { page: 'Android Desk', kind: 'modified', text: 'Mirror windows have Back, Home and Recents buttons.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.14',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'Camera apps no longer fall behind: the phone camera now offers a variable frame rate, as before 0.13.3, instead of a fixed 30 a second.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.13',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'The phone camera no longer lags in camera apps: each frame now carries its real time, so apps show frames as they come.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.11',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'The phone camera on this PC now runs in Rust, GStreamer no longer needed: the phone shows as its own camera in call apps, and switching Back/Front keeps the same picture size, so apps keep showing it.' },
      { page: 'Webcam', kind: 'modified', text: 'Test preview opens the camera again by itself after a Back/Front switch or a rotation.' },
      { page: 'Remote', kind: 'modified', text: 'Two-finger scrolling on the phone touchpad now scrolls in every app on this PC, GNOME apps included.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.10',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'The PC side of the camera is back on GStreamer, as in 0.13.2: the phone camera shows again as its own camera in call apps, and the picture no longer lags. The Rust sink is used only when GStreamer is missing.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.9',
    changes: [
      { page: 'Webcam', kind: 'new', text: 'Test preview: shows what video calls get from "MeshDrop camera", with its size and frames a second, and says when no picture arrives.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.8',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'Fixed: after Back/Front or rotation the PC camera stopped, and old camera processes kept running. One camera process now takes over from the last, and a size an app has locked is kept, with black bars.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.7',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'The camera and microphone for the webcam are captured in Rust (Android NDK) instead of Java.', on: 'phone' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.6',
    changes: [
      { page: 'Remote', kind: 'modified', text: 'Controlling this PC from the phone (mouse and keyboard) runs in Rust instead of Python.' },
      { page: 'Devices', kind: 'modified', text: 'Bluetooth links with phones and PCs run in Rust instead of Python.' },
      { page: 'Keyboard and mouse', kind: 'modified', text: 'Reading the mouse and keyboard, the screen edges and the switch shortcut run in Rust instead of Python.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261213.5',
    changes: [
      { page: 'Webcam', kind: 'modified', text: 'The phone camera on the PC (MeshDrop camera) runs in Rust instead of GStreamer.' },
      { page: 'Home', kind: 'modified', text: 'Phone music in GNOME media controls runs in Rust instead of Python.' },
      { page: 'Android Desk', kind: 'modified', text: 'Reconnecting wireless ADB phones runs in Rust instead of Python.' },
    ],
  },
];

const releases = [
  {
    version: '0.13.3-nightly.20261213.26',
    items: [
      ['Improved', 'Phone files in other apps (the WebDAV address): downloads and uploads send several pieces at once, about three times faster over Wi-Fi.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.25',
    items: [
      ['Improved', 'Link passwords on the phone are processed in Rust (about three times faster).'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.24',
    items: [
      ['Improved', 'Phone scanner: the PDF is built by the Rust core.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.23',
    items: [
      ['Improved', 'Phone music: reading what the phone is playing now runs in Rust.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.22',
    items: [
      ['Fixed', 'Phone music and the taskbar show the title of a video playing on the phone.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.21',
    items: [
      ['Fixed', 'Phone sound on the PC no longer breaks up when you open another app on the phone.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.20',
    items: [
      ['Fixed', 'Phone music and the taskbar now show a video playing on the phone.'],
      ['Fixed', 'Phone apps & screen: app icons replace the letters as they load.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.19',
    items: [
      ['Fixed', 'Phone sound and microphone on the PC no longer fall behind while the phone webcam is on.'],
      ['Improved', 'Phone sound and microphone over Wi-Fi use Opus: about a tenth of the data.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.18',
    items: [
      ['Fixed', 'Phone sound on the PC no longer breaks up on a busy Wi-Fi: its buffer grows and shrinks with the network.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.17',
    items: [
      ['Fixed', 'Phone sound on the PC no longer stutters over Wi-Fi.'],
      ['Improved', 'Phone sound now plays through a Rust player with a short buffer.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.16',
    items: [
      ['Fixed', 'Phone apps & screen: apps show their real icons instead of letters.'],
      ['Improved', 'Phone apps & screen: the app list, icons, keys and opening or closing apps now run in Rust.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.15',
    items: [
      ['New', 'Phone as webcam: the phone app has the same controls as the PC (Start/Stop, Back/Front, Rotate, Mirror).'],
      ['New', 'New and Modified tags in the phone app too, for what changed on the phone.'],
      ['Fixed', 'Phone music: Play, Pause, Next and Previous work again, in the app and the taskbar.'],
      ['Fixed', 'Android Desk: mirror windows have Back, Home and Recents buttons.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.14',
    items: [
      ['Fixed', 'Phone as webcam: the picture no longer lags in camera apps such as GNOME Camera.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.13',
    items: [
      ['Fixed', 'Phone as webcam: no more lag in camera apps such as GNOME Camera.'],
      ['Improved', 'The change note on a page can be closed with its ✕ button. It comes back only when a later version changes that page again.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.12',
    items: [
      ['Improved', 'The change note on a page shows only its latest change (the full list stays in What\'s new).'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.11',
    items: [
      ['Improved', 'Phone as webcam: the PC side now runs in Rust: the phone shows as its own camera in call apps again, without GStreamer.'],
      ['Fixed', 'Phone as webcam: switching Back/Front no longer freezes the picture in apps that are watching it.'],
      ['Fixed', 'Phone as webcam: Test preview comes back by itself after a switch or a rotation.'],
      ['Fixed', 'Remote: two-finger scrolling on the phone touchpad works in GNOME apps.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.10',
    items: [
      ['Fixed', 'Phone as webcam: the phone camera shows again as its own camera in call apps (camera switch), and the picture no longer lags.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.9',
    items: [
      ['New', 'Phone as webcam: a Test preview shows the camera picture inside MeshDrop, with its size and frames a second.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.8',
    items: [
      ['Fixed', 'Phone as webcam: the PC camera kept working after switching Back/Front or rotating, even while a call app is open.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261213.7',
    items: [
      ['Rust', 'Phone as webcam: the phone captures its camera and microphone in Rust instead of Java.'],
      ['New', 'Pages changed in a nightly build show a red New or blue Modified tag in the sidebar and in the page title, with a note on the page that says what changed.'],
    ],
  },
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

/** True while the New and Modified tags of this version show (3 days after its first launch). */
function useBadgeVisible(active: boolean): boolean {
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!active) return;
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
  }, [active]);
  return active && visible;
}

/** The changes to a page in this nightly line: the installed build and the nightlies before it. */
export function changesFor(page: PageId, version = __APP_VERSION__.replace('~', '-')): (PageChange & { version: string })[] {
  // the installed nightly, or the newest one before it (a nightly that changed no page has no entry)
  const start = pageChanges.findIndex((release) => atOrBefore(release.version, version));
  if (start < 0) return [];
  const here = ON_PHONE ? 'phone' : 'pc';
  // only the latest edit: the newest nightly (up to the installed one) that changed this page here
  for (const release of pageChanges.slice(start)) {
    const changes = release.changes.filter((c) => c.page === page && (c.on ?? 'pc') === here);
    if (changes.length) return changes.map((c) => ({ ...c, version: release.version }));
  }
  return [];
}

function stampOf(changes: readonly PageChange[]): Stamp | null {
  return changes.length === 0 ? null : changes.some((c) => c.kind === 'new') ? 'new' : 'modified';
}

function StampTag({ kind }: { kind: Stamp }) {
  return kind === 'new' ? <span className="release-new">New</span> : <span className="release-new release-modified">Modified</span>;
}

/** A New or Modified tag for a page that this nightly line changed: in the sidebar and the page head. */
export function PageStamp({ page }: { page: PageId }) {
  const kind = stampOf(changesFor(page));
  return useBadgeVisible(kind !== null) && kind ? <StampTag kind={kind} /> : null;
}

/** On the page itself: exactly what this nightly line changed in it. */
export function PageChanges({ page }: { page: PageId }) {
  const changes = changesFor(page);
  // closed with its ✕: stays closed until a later nightly changes this page again
  const key = `meshdrop.pageNoteClosed.${page}`;
  const latest = changes[0]?.version ?? '';
  const [closed, setClosed] = useState(() => {
    try {
      return localStorage.getItem(key) === latest;
    } catch {
      return false;
    }
  });
  const visible = useBadgeVisible(changes.length > 0);
  if (!visible || closed) return null;
  const close = () => {
    try {
      localStorage.setItem(key, latest);
    } catch {
      // private storage off: closed for this visit only
    }
    setClosed(true);
  };
  return (
    <div className="page-changes" role="note">
      <button type="button" className="page-changes-close" aria-label="Close" title="Close" onClick={close}>
        ✕
      </button>
      {changes.map((c) => (
        <p key={c.version + c.text}>
          <StampTag kind={c.kind} /> {c.text} <span className="muted">({c.version})</span>
        </p>
      ))}
    </div>
  );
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
