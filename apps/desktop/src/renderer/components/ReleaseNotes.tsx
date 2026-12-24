import { useEffect, useRef, useState } from 'react';
import { t } from '../i18n.ts';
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
    version: '0.16.0',
    changes: [
      { page: 'Google Drive', kind: 'new', text: 'Free access and Full Drive access explained; ask for Full Drive access here, or use your own Google keys.' },
      { page: 'Google Drive', kind: 'new', on: 'phone', text: 'Free access and Full Drive access explained; ask for Full Drive access here, or use your own Google keys.' },
    ],
  },
  {
    version: '0.15.0',
    changes: [
      { page: 'Google Drive', kind: 'new', text: 'Use your own Google keys for Full Drive access, with a guide: Setup › Use your own Google keys.' },
      { page: 'Google Drive', kind: 'new', on: 'phone', text: 'Use your own Google keys for Full Drive access, with a guide: Setup › Use your own Google keys.' },
    ],
  },
  {
    version: '0.14.0',
    changes: [],
  },
  {
    version: '0.13.7',
    changes: [],
  },
  {
    version: '0.13.6',
    changes: [],
  },
  {
    version: '0.13.5',
    changes: [
      { page: 'Google Drive', kind: 'new', text: 'Sign in without Google\u2019s warning page. Full Drive access is under Setup › Advanced.' },
      { page: 'Google Drive', kind: 'new', on: 'phone', text: 'Sign in without Google\u2019s warning page. Full Drive access is under Setup › Advanced.' },
      { page: 'Sound', kind: 'modified', text: 'PC sound to phone over TCP: less delay, and it catches up after a Wi-Fi hiccup.' },
      { page: 'Sound', kind: 'modified', on: 'phone', text: 'PC sound to phone over TCP: less delay, and it catches up after a Wi-Fi hiccup.' },
    ],
  },
  {
    version: '0.13.3',
    changes: [
      { page: 'Google Drive', kind: 'modified', text: 'Several accounts, three Live Sync modes, Deletion Protection, and transfers in the Rust engine.' },
      { page: 'Sound', kind: 'modified', text: 'Choose TCP, UDP, ADPCM or Ultra 5 ms; Wi-Fi Voice Priority; no more stutter or long delay.' },
      { page: 'Sound', kind: 'modified', on: 'phone', text: 'Choose TCP, UDP, ADPCM or Ultra 5 ms, in step with the PC.' },
      { page: 'Phone mirror', kind: 'new', text: 'Phone screen mirroring has a page of its own, with all its settings and the phone keys.' },
      { page: 'Android Desk', kind: 'modified', text: 'Choices for codec and resolution, Direct Wi-Fi, and keeping the app on the phone when its window closes.' },
      { page: 'Webcam', kind: 'modified', text: 'Test preview shows the camera picture here, and the picture no longer lags or stops.' },
      { page: 'Device files', kind: 'modified', text: 'Opening and copying files sends several pieces at a time.' },
      { page: 'Network', kind: 'new', on: 'phone', text: 'Engine: turn on the new Rust engine (experimental, off by default).' },
    ],
  },
  {
    version: '0.13.3-nightly.20261223.2',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'phone', text: 'Signing in to Google Drive works again on the phone.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261223.1',
    changes: [
      { page: 'Google Drive', kind: 'modified', text: 'Folder uploads, the folder check, Live Sync and the mounted Drive run in the Rust engine. A folder that could not be read in full is no longer called safe to delete.' },
      { page: 'Google Drive', kind: 'modified', on: 'phone', text: 'With the Rust engine turned on, signing in runs in it.' },
      { page: 'Android Desk', kind: 'modified', text: 'Windows, App Groups and the theme link run in Rust.' },
      { page: 'Keyboard and mouse', kind: 'modified', text: 'Sharing with a phone runs in the Rust engine.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261222.4',
    changes: [
      { page: 'Google Drive', kind: 'modified', text: 'Uploads, downloads and folder lists run in the Rust engine; an interrupted upload goes on from the byte Google already has.' },
      { page: 'Google Drive', kind: 'modified', on: 'phone', text: 'With the Rust engine turned on, uploads and downloads run in it, and a download that does not match the file on Drive is refused.' },
      { page: 'Android Desk', kind: 'modified', text: 'Text messages with several lines are shown whole.' },
      { page: 'Share to Xiaomi', kind: 'modified', on: 'phone', text: 'With the Rust engine turned on, sending and receiving run in it.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261222.3',
    changes: [
      { page: 'Network', kind: 'new', on: 'phone', text: 'Engine: try the new Rust engine, the one the PC app uses. It is off until you turn it on.' },
      { page: 'Device files', kind: 'modified', text: 'Copying a device\'s files both ways runs in the Rust engine, several pieces at a time.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261222.2',
    changes: [
      { page: 'Keyboard and mouse', kind: 'modified', text: 'The pointer and keys now travel to the phone from the Rust engine.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261222.1',
    changes: [
      { page: 'Device files', kind: 'modified', text: 'Opening a device\'s files in Harbor Files or GNOME Files goes straight through the Rust engine.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261220.6',
    changes: [],
  },
  {
    version: '0.13.3-nightly.20261220.5',
    changes: [
      { page: 'Google Drive', kind: 'modified', text: 'Setup lists your signed-in accounts, each with its own Sign out. Signing out asks twice.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261220.4',
    changes: [
      { page: 'Google Drive', kind: 'new', text: 'A sign-out button (×) next to each Google account. Sign Out with several accounts signs out of all of them.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261220.3',
    changes: [
      { page: 'Google Drive', kind: 'modified', text: 'Signing in updates the page by itself when the browser is done, and lets you pick which Google account to use.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261220.2',
    changes: [],
  },
  {
    version: '0.13.3-nightly.20261220.1',
    changes: [],
  },
  {
    version: '0.13.3-nightly.20261219.4',
    changes: [],
  },
  {
    version: '0.13.3-nightly.20261219.3',
    changes: [
      { page: 'Google Drive', kind: 'modified', text: 'File checks run in Rust, off the app\'s main thread.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261219.2',
    changes: [
      { page: 'Sound', kind: 'modified', text: 'ADPCM sound is encoded in Rust and gets Wi-Fi voice priority.' },
      { page: 'Devices', kind: 'modified', text: 'Set up a phone (USB) runs in Rust.' },
      { page: 'Android Desk', kind: 'modified', text: 'Reconnecting wireless ADB phones runs in Rust.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261219.1',
    changes: [
      { page: 'Device files', kind: 'modified', text: 'Opening device files in GNOME Files or Harbor Files runs in Rust.' },
      { page: 'No Wi-Fi', kind: 'modified', text: 'Hotspots and the mobile-data guard run in Rust.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.19',
    changes: [
      { page: 'Sound', kind: 'modified', text: 'Fixed remoteHost ReferenceError and IPv4-mapped address handling in 5 ms UDP ADPCM mode.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.18',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'both', text: 'Cut universal delay across TCP, UDP, ADPCM, and Ultra 5ms: fixed Android AudioTrack FastTrack buffer sizing, 10 ms PipeWire capture, and leaky 2-frame GStreamer UDP queues.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.17',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'both', text: 'Switched ADPCM mode to self-synced 5 ms UDP packets (~394 kbps) to eliminate TCP bufferbloat delay.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.16',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'both', text: 'Fixed peerOffline ReferenceError so TCP / UDP / ADPCM / Ultra 5ms sync reliably between PC and phone.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.15',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Fixed "The PC refused (0)" when starting UDP or Ultra 5ms audio by flushing HTTP 200 headers immediately.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.14',
    changes: [
      { page: 'Sound', kind: 'new', on: 'both', text: 'Added SonoBus-style Ultra 5ms mode (5 ms Opus UDP + 15/45 ms low-latency mixer) alongside TCP, UDP, and ADPCM, with full bidirectional PC ↔ Phone sync.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.13',
    changes: [
      { page: 'Sound', kind: 'new', on: 'both', text: 'Replaced Raw PCM with zero-latency IMA-ADPCM (384 kbps, 0 ms codec delay) and added automatic PC → Phone transport sync when switching TCP / UDP / ADPCM.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.12',
    changes: [
      { page: 'Sound', kind: 'new', on: 'both', text: 'Added Raw PCM (uncompressed, zero codec delay) option alongside TCP and UDP inside PC sound to phone.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.11',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'both', text: 'Fixed 3-second word-chopping stutter: stopped phone-sessions from running dumpsys audio every 3s over ADB and added 160 ms burst headroom to Android LiveTrim.lan().' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.10',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'both', text: 'Embedded TCP and UDP selector cards inside PC sound to phone, moved Wi-Fi Voice QoS under Phone, and added live kbps bitrate badges to both audio directions.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.9',
    changes: [
      { page: 'Sound', kind: 'new', on: 'pc', text: 'Wi-Fi Voice Priority (QoS / DSCP EF 46) toggle right inside Sound between devices—streams UDP + Opus directly from GStreamer udpsink with WMM Voice priority, no router setup needed.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.8',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'both', text: 'Added Wi-Fi sound transport switch directly inside Sound between devices, upgraded Classic Wi-Fi mode to reliable 96 kbps VBR Opus over TCP (zero missing words), and enabled 96 kbps VBR + In-Band FEC for UDP + Opus.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.7',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Enabled Opus In-Band FEC (packet-loss-percentage=10) and tuned UDP + Opus to 64 kbps to eliminate missing words over Wi-Fi.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.6',
    changes: [
      { page: 'Sound', kind: 'new', on: 'both', text: 'Dual-mode Wi-Fi sound transport: keep Classic (GStreamer/PipeWire) or switch to UDP + Opus (96 kbps, AudioRelay-style) to eliminate Wi-Fi dropouts.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.5',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Rolled back TCP_NODELAY and buffer shrinks to restore stable Wi-Fi audio while keeping the Google Drive CPU/RAM fixes.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.4',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Cached Google Drive summary by revision so background polls no longer cause periodic main-thread audio micro-stalls.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.3',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Fixed severe audio dropouts caused by a background Google Drive IPC poll serializing 131k+ rows every 4 seconds (CPU drops from ~90% to <2%, RAM from ~4.9 GB to ~250 MB).' },
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Fixed high CPU/RAM usage by switching background deletion-guard polling to summary mode and capping IPC completed-row payloads to 500.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.2',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Enabled TCP_NODELAY on PC → Phone audio streams and balanced jitter buffers to eliminate audio dropouts without adding delay.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261217.1',
    changes: [
      { page: 'Sound', kind: 'modified', on: 'pc', text: 'Low-latency bidirectional audio: tightened Rust sound-sink jitter buffer (40 ms start, 110 ms cap) and PC-to-phone liveAudio buffer (60 ms cap) to eliminate audio lag.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.12',
    changes: [
      { page: 'Appearance', kind: 'new', on: 'pc', text: 'Real Ubuntu/PC System Accent Color: MeshDrop now reads your Ubuntu GNOME / OS accent color automatically as the default "System (PC)" palette.' },
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Truly compact Google Drive layout: scaled down text, badges, buttons, and rows across all tabs so everything takes much less space.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.11',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Unified animated Google Drive header (no duplicate banner), computer/app accent color, and compact listings across all tabs while keeping all details.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.10',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Sticky frosted-glass Google Drive header with larger stat-tabs and instant tab switching (memoized for 130k+ queue rows).' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.9',
    changes: [
      { page: 'Phone mirror', kind: 'modified', on: 'pc', text: 'Fixed Phone screen mirroring page so it renders the scrcpy Phone Mirroring view (Phone screen, Mirror options, and Phone keys) instead of Second screen.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.8',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'USB debugging now always takes first priority over Wi-Fi / wireless debugging whenever a phone is plugged in via USB.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.7',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Modern compact Google Drive header + single-button expandable Live Sync setup panel with individual ? help tips for Sync Mode, Security Priority, Local Folder, and Save Location.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.6',
    changes: [
      { page: 'Google Drive', kind: 'new', on: 'pc', text: 'Full Rust Google Drive backend (parallel scan, hash, API list/upload/trash-batch, native inotify watcher, rusqlite queue) + Multi-Account Gmail switching.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.5',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Fixed Google Drive engine startup bug so your saved login, queue, and Live Sync rules load immediately.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.4',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Live Sync folder scanning now runs in Rust (meshdrop-helper gdrive-scan with rayon) for much faster large-folder checks.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.3',
    changes: [
      { page: 'Google Drive', kind: 'modified', on: 'pc', text: 'Fixed Deletion Protection pop-up repeating while trashing, and sped up Drive Trash by ~10× using parallel batches.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.2',
    changes: [
      { page: 'Google Drive', kind: 'new', on: 'pc', text: 'Added per-folder Deletion Protection sensitivity (High 3+, Normal 10+, Low 50+) for Mirror Live Sync rules.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261216.1',
    changes: [
      { page: 'Google Drive', kind: 'new', on: 'pc', text: 'Added 3 color-coded Live Sync modes (Mirror / Trash deleted, Overwrite modified & keep deleted, Keep all numbered copies) with matching status badges.' },
      { page: 'Google Drive', kind: 'new', on: 'pc', text: 'Added Deletion Protection: pauses mass/folder deletions with a desktop notification and a persistent global pop-up to Keep on Drive, Re-link Moved Folder, or Move to Drive Trash.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.14',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Direct Wi-Fi now automatically detects and reuses Harbor\'s active concurrent hostapd hotspot (10.42.10.x) with high-speed 60 fps / 8 Mbit/s streaming, with no pkexec error inside Electron.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.13',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Direct Wi-Fi popup now has an On/Off toggle switch, displays errors clearly, and automatically shifts Intel Wi-Fi from 5 GHz to 2.4 GHz so concurrent Wi-Fi + Hotspot works without dropping internet.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.12',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Fixed severe audio/video stutter on Wi-Fi by using fast hardware H.264 in Auto mode, added 4 Mbit/s bitrate option, and removed the redundant Phone desktop tile.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.11',
    changes: [
      { page: 'Extendo', kind: 'modified', on: 'pc', text: 'Second screen now only shows Extend mode (no Mirror option).' },
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Direct Wi-Fi no longer silently disconnects your router Wi-Fi when concurrent virtual AP cannot start on a DFS channel.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.10',
    changes: [
      { page: 'Phone mirror', kind: 'modified', on: 'pc', text: 'Auto mode now adapts across all three transports: USB (H.264, 60 fps, 8–12 Mbps), Direct Hotspot (H.265, 60 fps, 8 Mbps), and Router Wi-Fi (H.265, 30 fps, 4 Mbps).' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.9',
    changes: [
      { page: 'Phone mirror', kind: 'new', on: 'pc', text: 'Dedicated Phone screen mirroring page with mirror button, all mirror settings (including Auto/H.264/H.265), and phone keys in one place; focuses the existing mirror window instead of opening duplicates.' },
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Renamed to Phone apps and focused solely on Android Desk app windows.' },
      { page: 'Extendo', kind: 'modified', on: 'pc', text: 'Second screen now focuses solely on using your phone/tablet as a second monitor.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.8',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Direct Wi-Fi now keeps the same hotspot name and password every time and uses a concurrent virtual AP (meshdrop-ap0) so your PC stays connected to router Wi-Fi and shares internet.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.7',
    changes: [
      { page: 'Android Desk', kind: 'new', on: 'pc', text: 'Moved Direct Wi-Fi into the Android Desk top bar: clicking it starts the PC hotspot automatically, shows the QR code and password in a popup, and minimizes automatically when your phone connects.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.6',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Moved the Back, Home, and Recents buttons to a phone-style bottom navigation bar (and removed the empty left sidebar in Mirror mode).' },
      { page: 'Network', kind: 'modified', on: 'pc', text: 'Fixed the Direct Wi-Fi warning dialog so it renders cleanly over the whole window instead of clipping inside the settings card.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.5',
    changes: [
      { page: 'Android Desk', kind: 'new', on: 'pc', text: 'Added an Auto res / 720p / 1080p virtual display switch: Auto uses 720p for video apps like YouTube to stop dual-encoder lag, and full resolution for other apps.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.4',
    changes: [
      { page: 'Network', kind: 'new', on: 'pc', text: 'Added a Direct Wi-Fi (P2P hotspot) toggle with a confirmation warning popup in Settings → Network.' },
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'USB Android Desk sessions now use 128 kbps Opus with a tight 50 ms audio buffer and balanced 8–12 Mbps video cap for clearer voice and lower lag.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.3',
    changes: [
      { page: 'Android Desk', kind: 'new', on: 'pc', text: 'Added an Auto / H.264 / H.265 video codec switch in the top bar (Auto picks H.265 over Wi-Fi for ~half the bandwidth and H.264 over USB).' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.2',
    changes: [
      { page: 'Android Desk', kind: 'new', on: 'pc', text: 'Added a "Keep app on phone" toggle (off by default so closing a PC window does not reopen the app on your phone) and capped wireless ADB to 30 fps / 4 Mbps with Opus audio buffering.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261215.1',
    changes: [
      { page: 'Android Desk', kind: 'modified', on: 'pc', text: 'Wireless ADB sessions now use a smoother video bitrate cap and audio buffer to stop lag and audio dropouts while keeping full resolution.' },
    ],
  },
  {
    version: '0.13.3-nightly.20261214.2',
    changes: [
      { page: 'Home', kind: 'modified', on: 'pc', text: 'Phone sound on the PC now uses adaptive rate matching and a tighter jitter buffer to prevent dropouts and lag.' },
    ],
  },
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
    version: '0.16.0',
    date: '2026-12-24',
    features: [],
    items: [
      ['New', 'Google Drive explains Free access and Full Drive access side by side: what each one includes and how to get it.'],
      ['New', 'Ask for Full Drive access inside the app. The developer answers, and the app tells you when you can sign in. There is room for 100 people.'],
      ['Improved', 'Using your own Google keys, which is free and has no limit of people, is offered in the same window, with the step-by-step guide.'],
      ['New', 'Reefora Drop counts how many devices use it. Once a day it sends its version, the system and a code that changes every month, no name and no files. Turn it off in Settings › General › Count this device.'],
    ],
  },
  {
    version: '0.15.0',
    date: '2026-12-24',
    features: [],
    items: [
      ['New', 'Google Drive can use your own Google keys. You then get Full Drive access through a free Google project of your own. See Google Drive › Setup › Use your own Google keys, on the PC and on the phone.'],
      ['New', 'A step-by-step guide in the app shows how to make the keys, for one Google account or for several, with help for common errors.'],
      ['Improved', 'Each Google account keeps the keys it signed in with. Accounts you already use stay signed in.'],
    ],
  },
  {
    version: '0.14.0',
    date: '2026-12-24',
    features: [],
    items: [
      ['New', 'MeshDrop is now called Reefora Drop, and its icon has a small coral. It is the same app: your settings, paired devices, files and Google Drive sign-in stay as they are.'],
      ['Improved', 'Devices that still have MeshDrop keep working with Reefora Drop. Received files still go to the MeshDrop folder in Downloads.'],
      ['Improved', 'Harbor Files and App Hub are called Reefora Files and Reefora Hub here, their new names.'],
    ],
  },
  {
    version: '0.13.7',
    date: '2026-12-24',
    features: [],
    items: [
      ['New', 'Settings opens as a window over the page you are on: the sections and a Find a setting box on the left, the settings on the right. Esc or ✕ takes you back. On phones, Settings stays a page.'],
      ['Improved', 'About shows the version, licence, source code and privacy as cards, and What’s new opens with one button.'],
      ['Improved', 'What’s new has one card per release. The latest is open, the older ones open with a click.'],
    ],
  },
  {
    version: '0.13.6',
    date: '2026-12-24',
    features: [],
    items: [
      ['New', "Choose per app what a click on its notification or call opens on the PC: WhatsApp in one browser, Messenger in another. Automatic uses the installed app, else your default browser. In Settings, Notifications, Open phone apps in (Linux)."],
      ['New', 'A Notification settings button next to the list of phone notifications.'],
      ['Fixed', 'A click on a notification often did nothing. A click on a WhatsApp notification or call from your phone, a missed call included, opens WhatsApp on the PC.'],
      ['Fixed', 'Notifications from the phone show the app’s name (WhatsApp Business), not its internal one (com.whatsapp.w4b).'],
    ],
  },
  {
    version: '0.13.5',
    date: '2026-12-24',
    features: ['driveUploads'],
    items: [
      ['New', 'Google Drive: signing in asks only for the files MeshDrop puts on your Drive. No warning page from Google, and no limit on how many people can sign in.'],
      ['New', 'Google Drive › Setup › Advanced: the Full Drive access switch lets MeshDrop show, download, sync and mount your whole Drive.'],
      ['New', 'Calls that ring on your phone, also from WhatsApp, show on the PC and stay there until the call ends or is answered.'],
      ['New', 'A click on a WhatsApp, Telegram, Messenger, Instagram or Discord notification from your phone opens that app on the PC, or its website.'],
      ['Improved', 'Google Drive accounts that are signed in already keep full access.'],
      ['Improved', 'PC sound to phone: less delay with TCP on good Wi-Fi.'],
      ['Fixed', 'PC sound to phone: UDP, ADPCM and Ultra 5ms were silent; only TCP played.'],
      ['Fixed', 'Pairing a phone for wireless debugging with the QR code did nothing on Linux.'],
      ['Fixed', 'PC sound to phone: TCP stayed behind after a Wi-Fi hiccup. It now catches up by itself.'],
      ['Fixed', 'Browser extension: it said that no phone is reachable although one was connected.'],
    ],
  },
  {
    version: '0.13.3',
    date: '2026-12-23',
    features: ['androidDesk', 'phoneMusic', 'driveUploads'],
    items: [
      ['New', 'Sending, receiving, pairing, guests, links and folder sync run on a new engine written in Rust on Ubuntu and Windows. Your devices, pairings and unfinished sends carry over.'],
      ['New', 'Phone: Settings › Network › Engine turns the Rust engine on. It is experimental and off by default.'],
      ['New', 'Google Drive: several accounts, three Live Sync modes, and Deletion Protection before many files are deleted.'],
      ['New', 'Sound between devices: choose TCP, UDP, ADPCM or Ultra 5 ms. Wi-Fi Voice Priority sends sound ahead of downloads.'],
      ['New', 'Phone screen mirroring has a page of its own. Android Desk has choices for codec, resolution, Direct Wi-Fi and keeping the app on the phone.'],
      ['New', 'Phone as webcam: controls on the phone too, and a Test preview on the PC.'],
      ['Improved', 'Google Drive transfers and Live Sync run in Rust. An interrupted upload goes on from the byte Google already has.'],
      ['Improved', 'Opening and copying another device’s files sends several pieces at a time.'],
      ['Improved', 'The meshdrop command starts faster and uses less memory.'],
      ['Fixed', 'Sound between phone and PC no longer stutters, drops out or falls behind.'],
      ['Fixed', 'The phone webcam no longer lags in camera apps or stops when you rotate or switch the camera.'],
      ['Fixed', 'Phone apps: lag over wireless debugging, missing icons, and missing Back, Home and Recents buttons.'],
      ['Fixed', 'Ring, Vibrate and Silent work on Android 12 phones, and long text messages are no longer cut.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261223.3',
    items: [
      ['New', 'PC (Windows): MeshDrop and the meshdrop command run on the Rust engine, like on Ubuntu. If it cannot start, MeshDrop uses the old engine.'],
      ['Fixed', '“What’s new” opened at its end on a small screen. It now opens at the newest release.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261223.2',
    items: [
      ['Fixed', 'Phone: Google Drive did not open, because the app was built without its Google sign-in keys. If Drive asks for it, sign in once more on the phone.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261223.1',
    items: [
      ['Improved', 'PC: Google Drive folder uploads, the folder check, Live Sync, the transfer queue and the mounted Drive run in the Rust engine.'],
      ['Improved', 'PC: Android Desk\'s windows and shared keyboard and mouse run in Rust. Closing MeshDrop closes the windows and gives the phones their settings back.'],
      ['Improved', 'PC: scheduled sends, sorting received files, and checking requests from other devices run in the Rust engine.'],
      ['Improved', 'Phone: with the Rust engine turned on (Settings › Network › Engine), settings, Google Drive sign-in, scheduled sends and checking requests from other devices use it too.'],
      ['Fixed', 'PC: a Google Drive folder with a part that could not be read is no longer called safe to delete.'],
      ['Fixed', 'PC: Live Sync in mirror mode no longer counts files in a folder it cannot read as deleted, and it tries again when Drive refuses to trash a file.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261222.4',
    items: [
      ['Improved', 'PC: Google Drive uploads, downloads and folder lists run in the Rust engine. An interrupted upload goes on from the byte Google already has.'],
      ['Improved', 'PC: the phone\'s calls, text messages, quick settings and dark mode are read and changed by MeshDrop\'s Rust helper.'],
      ['Improved', 'Phone: with the Rust engine turned on (Settings › Network › Engine), Received history, Google Drive and Share to Xiaomi use it too. A Drive download that does not match the file on Drive is refused.'],
      ['Fixed', 'PC: a text message with several lines was cut at its first line.'],
      ['Fixed', 'PC: a resumed Google Drive download is no longer damaged when Google sends the whole file again.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261222.3',
    items: [
      ['New', 'Phone: Settings › Network › Engine turns on the new Rust engine, the one the PC app uses. It is experimental and off by default; if it crashes twice in a row, the phone goes back to the old engine by itself.'],
      ['Improved', 'PC: opening, downloading and uploading another device\'s files runs in the Rust engine, several pieces at a time.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261222.2',
    items: [
      ['Improved', 'Shared keyboard and mouse: the pointer and key presses now travel to the phone from MeshDrop\'s Rust engine, with the same resends and fallback as before.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261222.1',
    items: [
      ['Improved', 'Device files in Harbor Files and GNOME Files now run inside MeshDrop\'s Rust engine, with one hop less for every folder listing, read and write.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261220.6',
    items: [
      ['Fixed', 'Google Drive sign-in also copies the sign-in link and tells you so: when your browser opens no page, paste it into any browser.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261220.5',
    items: [
      ['Improved', 'Google Drive setup lists your signed-in accounts, each with its own Sign out button, plus Sign out of all.'],
      ['Improved', 'Signing out of Google Drive asks twice, and the final button unlocks after 3 seconds, so you cannot sign out by accident.'],
      ['Removed', 'The × next to each Google account at the top of the Google Drive page. Sign out from Setup instead.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261220.4',
    items: [
      ['New', 'Sign out of one Google Drive account with the × next to it. Sign Out with several accounts now signs out of all of them.'],
      ['Fixed', 'Clicking Google Drive sign-in again while the browser page is open no longer cancels it: finish in any of the open sign-in tabs.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261220.3',
    items: [
      ['Fixed', 'Ring, Vibrate and Silent in a phone\'s controls now work on Android 12 phones, and the switch shows the mode the phone is really in.'],
      ['Fixed', 'Adding a second Google Drive account no longer breaks the Google Drive page, and keeps the first account signed in.'],
      ['Improved', 'Google Drive sign-in lets you choose the Google account, and the page updates by itself when you finish signing in the browser.'],
      ['Improved', 'Phone quick settings now show an error when the phone refuses a change, instead of doing nothing.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261220.2',
    items: [
      ['Improved', 'The meshdrop command now runs natively in Rust: it starts faster and uses less memory. Its commands and output are the same; set MESHDROP_ENGINE=ts to use the old one.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261220.1',
    items: [
      ['Improved', 'Sending, receiving, pairing, the hub, guests, links, LocalSend and Bluetooth now run on MeshDrop\'s new engine, written in Rust, for faster transfers with less memory and CPU. Your devices, pairings and unfinished sends carry over.'],
      ['Fixed', 'Pressing Ctrl-C while the meshdrop command is still checking a big file now stops it at once.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261219.4',
    items: [
      ['Improved', 'Groundwork for a faster file-transfer engine written in Rust. It is not switched on yet, so nothing changes in use.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261219.3',
    items: [
      ['Improved', 'Google Drive checks whether files are already on Drive, and verifies downloads, in MeshDrop\'s Rust helper. Big files no longer slow the app or break up live sound while they are checked.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261219.2',
    items: [
      ['Improved', 'ADPCM sound to your phone is encoded by MeshDrop\'s Rust helper, using less CPU, and gets Wi-Fi voice priority when Wi-Fi Voice Priority is on.'],
      ['Improved', 'Set up a phone (USB) runs in the Rust helper.'],
      ['Improved', 'Reconnecting paired wireless-debugging phones runs in the Rust helper.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261219.1',
    items: [
      ['Improved', 'Opening your devices\' files in GNOME Files or Harbor Files now runs in MeshDrop\'s Rust helper, using less memory and CPU during big copies.'],
      ['Improved', 'Hosting and joining hotspots, and keeping a joined phone hotspot off your mobile data, now run in the Rust helper.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.19',
    items: [
      ['Fixed', 'ADPCM UDP startup crash: fixed remoteHost is not defined in controller.ts and stripped ::ffff: IPv4-mapped prefix in adpcm.ts.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.18',
    items: [
      ['Fixed', 'Universal audio delay across all 4 modes: fixed Android AudioTrack oversized 190 ms buffer (which caused AudioFlinger to reject FastTrack low-latency mode), tightened LiveTrim to 45/95 ms (TCP/UDP) and 15/45 ms min-buffer (ADPCM/Ultra 5ms), cut PipeWire capture to 10 ms, and added 2-buffer leaky GStreamer queues.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.17',
    items: [
      ['Fixed', 'ADPCM long delay: switched ADPCM mode from unbounded TCP to self-synced 5 ms UDP datagrams (246 bytes/packet with predictor state header, ~394 kbps) so TCP buffering can no longer trap 1–3 s of latency.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.16',
    items: [
      ['Fixed', 'Sound transport sync: fixed peerOffline is not defined in Sound.tsx so TCP, UDP, ADPCM, and Ultra 5ms now sync instantly between PC and phone.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.15',
    items: [
      ['Fixed', 'UDP / Ultra 5ms audio startup: flushed HTTP 200 headers immediately in controller.ts so Android no longer times out with "The PC refused (0)".'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.14',
    items: [
      ['New', 'SonoBus-style Ultra 5ms audio mode (Desktop + Android): 5 ms Opus frames over UDP + QoS DSCP 46 + 15/45 ms hardware low-latency mixer, plus full bidirectional PC ↔ Phone sync across TCP, UDP, ADPCM, and Ultra 5ms.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.13',
    items: [
      ['New', 'Zero-latency IMA-ADPCM (384 kbps, 4:1 compression, 0 ms framing delay) replaces Raw PCM inside PC sound to phone, and clicking TCP / UDP / ADPCM on your PC now automatically syncs and switches your phone stream immediately.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.12',
    items: [
      ['New', 'Sound between devices (Desktop + Android): added Raw PCM (uncompressed, zero codec delay) as a 3rd option alongside TCP (Opus) and UDP (Opus + FEC) inside the PC sound to phone card.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.11',
    items: [
      ['Fixed', 'Audio word-chopping stutter (Desktop + Android): removed dumpsys audio from the 3-second ADB phone-sessions poll (which locked Android AudioService every 3s) and gave Android LiveTrim.lan() 160 ms of burst headroom (100/260 ms instead of 120/120 ms) so bursts play whole instead of chopping words.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.10',
    items: [
      ['Improved', 'Sound between devices: embedded TCP and UDP selector cards inside "PC sound to phone", placed Wi-Fi Voice Priority (QoS / DSCP 46) under the Phone section, and added a live kbps bitrate meter to both Phone → PC and PC → Phone streams.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.9',
    items: [
      ['New', 'Wi-Fi Voice Priority (QoS / DSCP EF 46): added toggle inside Sound between devices (on by default) and switched UDP + Opus to stream directly from GStreamer udpsink with qos-dscp=46 so your PC Wi-Fi card and router prioritize audio over downloads without touching router settings.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.8',
    items: [
      ['Improved', 'Sound between devices (Desktop + Android): added the Wi-Fi sound transport switch directly inside the Sound control page, upgraded Classic Wi-Fi mode to reliable 96 kbps VBR Opus over TCP (zero missing words, 16× less Wi-Fi traffic), and enabled 96 kbps VBR + In-Band FEC for UDP + Opus.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.7',
    items: [
      ['Improved', 'UDP + Opus Wi-Fi sound: enabled Opus In-Band FEC (inband-fec=true, packet-loss-percentage=10) and tuned bitrate to 64 kbps so lost Wi-Fi packets recover cleanly instead of dropping words.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.6',
    items: [
      ['New', 'Dual-mode Wi-Fi sound transport (Desktop + Android): kept Classic (GStreamer/PipeWire) intact and added optional UDP + Opus (96 kbps stereo, zero TCP head-of-line blocking) in Settings → No Wi-Fi.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.5',
    items: [
      ['Fixed', 'Audio rollback: removed TCP_NODELAY fragmentation and restored proven sound-sink / liveAudio buffer defaults while keeping the Google Drive 90% CPU / 4.9 GB RAM fixes.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.4',
    items: [
      ['Fixed', 'Eliminated periodic audio micro-stalls by caching summarizeDrive() by revision in gdrive.ts instead of rescanning 131k+ rows on the main thread every 4 seconds.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.3',
    items: [
      ['Fixed', 'Severe audio dropouts & 90% CPU / 4.9 GB RAM spike: fixed background LiveSyncDeleteGuard polling gdriveState() without summary mode (which serialized 131,933 rows over IPC every 4 seconds and froze the main process event loop).'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.2',
    items: [
      ['Fixed', 'PC → Phone audio dropouts: enabled TCP_NODELAY (socket.setNoDelay(true)) on live audio streams so 20 ms chunks flush immediately without Nagle stalls, and balanced jitter buffers to stop cutouts without adding delay.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261217.1',
    items: [
      ['Fixed', 'PC ↔ Phone audio lag: tightened the Rust sound-sink jitter buffer (40 ms start / 110 ms cap / 8 s recovery) and PC-to-phone liveAudio buffer (60 ms max) for much lower latency in both directions.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.12',
    items: [
      ['New', 'System (PC) Accent Color: MeshDrop now reads your real Ubuntu GNOME accent color (and Windows/macOS system accent) and uses it automatically as the default palette.'],
      ['Improved', 'Google Drive UI: scaled down text, buttons, badges, inputs, and list rows across all tabs for a genuinely compact view that takes far less space while keeping every detail.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.11',
    items: [
      ['Improved', 'Google Drive UI: merged the animated cloud banner and stat-tab bar into one unified sticky header using your computer/app accent color, and compacted all list views (Online Drive, Live Sync, Uploads, Downloads, History) to reduce scrolling while preserving every detail.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.10',
    items: [
      ['Improved', 'Google Drive UI: sticky frosted-glass hero header with pinned account/storage info, larger easy-to-click stat-tabs, and instant tab switching via memoized transfer grouping.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.9',
    items: [
      ['Fixed', 'Phone screen mirroring: forwarded the section prop in ExtendoPage so Phone screen mirroring renders the scrcpy Phone Mirroring interface instead of Second screen.'],
      ['Improved', 'New / Modified sidebar badges now only show for pages changed in the last 3 builds (older badges clear automatically).'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.8',
    items: [
      ['Fixed', 'ADB connection priority: USB debugging now always takes first priority over Wi-Fi / wireless debugging across Phone apps, Mirroring, Second screen, and Phone setup.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.7',
    items: [
      ['Improved', 'Google Drive UI redesign: compact modern pill tab bar, sleek account/storage header, and a single "+ Add Live Sync Folder" button that expands a clean 4-section setup card (Sync Mode, Security Priority, Local Folder, Google Drive Destination) with its own ? help tip on every section.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.6',
    items: [
      ['New', 'Full Rust Google Drive backend (meshdrop-helper): folder scanning, SHA-256 hashing, Drive API listing, multipart uploads, parallel Drive Trash, native inotify Live Sync watching, and rusqlite WAL queue support now run in Rust for maximum speed.'],
      ['New', 'Multi-Account Google Drive: sign in to multiple Gmail/Drive accounts (+ Add Account) and switch between them in 1 click without losing your existing session or queue.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.5',
    items: [
      ['Fixed', 'Google Drive engine startup: fixed helper reference in main.ts so Google Drive starts cleanly and restores your existing sign-in, queue, and Live Sync rules immediately.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.4',
    items: [
      ['Improved', 'Google Drive Live Sync: moved folder scanning & stat to Rust (meshdrop-helper gdrive-scan using rayon parallel threads) for much faster sync checks on large folders.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.3',
    items: [
      ['Fixed', 'Live Sync Deletion Protection: pop-up now closes immediately when confirmed (no more repeating prompts) and moves files to Google Drive Trash ~10× faster using parallel batches of 10.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.2',
    items: [
      ['New', 'Google Drive Live Sync: added per-folder Deletion Protection sensitivity (High: warns at 3+ deleted files, Normal: 10+ or ≥50%, Low: 50+ or ≥80%) so you can tune strictness per folder while always protecting against full-folder removal or moves.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261216.1',
    items: [
      ['New', 'Google Drive Live Sync: added three color-coded sync modes—Mirror (Red, trash deleted & overwrite modified), Overwrite modified & keep deleted (Blue), and Keep all versions as numbered copies (Green)—with matching status badges on every Live Sync folder card.'],
      ['New', 'Live Sync Deletion Protection: pauses mass or full-folder deletions before touching Google Drive, sends a desktop notification, and shows a persistent global pop-up to Keep on Google Drive, Re-link Moved Folder, or Move to Drive Trash.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.14',
    items: [
      ['Fixed', 'Direct Wi-Fi now automatically detects and reuses Harbor\'s active concurrent hostapd hotspot (10.42.10.x) for 60 fps / 8 Mbit/s streaming without pkexec errors inside Electron.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.13',
    items: [
      ['Fixed', 'Direct Wi-Fi popup: added an On/Off toggle switch and inline error display, and automatically switches active Intel Wi-Fi to 2.4 GHz when starting the concurrent virtual AP (meshdrop-ap0) so both router Wi-Fi and hotspot run together.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.12',
    items: [
      ['Fixed', 'Android Desk & Mirroring audio/video stuttering: Auto codec now uses fast hardware H.264 (fixing MediaTek H.265 virtual-display stalls) and added 4 Mbit/s to the Bitrate choices.'],
      ['Improved', 'Removed the redundant Phone desktop tile from Phone apps so Phone apps, Second screen, and Phone screen mirroring are completely separate.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.11',
    items: [
      ['Fixed', 'Second screen now strictly uses Extend mode with all Mirror UI removed; Phone screen mirroring has no Extend/Second screen UI.'],
      ['Fixed', 'Direct Wi-Fi no longer silently drops your router Wi-Fi on DFS 5 GHz channels—it keeps your router connected and reports clearly if the router channel blocks concurrent AP mode.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.10',
    items: [
      ['Improved', 'Auto streaming profile now tunes codec, FPS, bitrate, and audio buffer separately for USB (H.264, 60 fps, 8–12 Mbps, 128K Opus), Direct Hotspot (H.265, 60 fps, 8 Mbps, 96K Opus), and Router Wi-Fi (H.265, 30 fps, 4 Mbps, 64K Opus).'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.9',
    items: [
      ['New', 'Split mirroring into three clean pages: Phone apps (Android Desk only), Second screen (phone as second monitor only), and a new dedicated Phone screen mirroring page with all mirror settings, codec switch, and phone keys in one place.'],
      ['Improved', 'Phone screen mirroring now focuses the existing mirror window instead of opening a second duplicate stream.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.8',
    items: [
      ['Improved', 'Direct Wi-Fi: reuses a saved hotspot name and password every time (stored in ~/.config/meshdrop/hotspot.json) and creates a concurrent virtual AP (meshdrop-ap0) on the same Wi-Fi channel so your PC stays connected to your router and shares internet simultaneously.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.7',
    items: [
      ['Improved', 'Android Desk: moved Direct Wi-Fi from Settings to the Android Desk top bar—clicking it starts the PC hotspot automatically, shows a popup with the QR code and password, and auto-minimizes once your phone connects.'],
      ['Fixed', 'Second Screen → Phone screen mirror now uses the exact same smooth mirror launcher and settings as Phone apps & screen.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.6',
    items: [
      ['Improved', 'Android Desk: moved Back, Home, and Recents to a phone-style bottom bar (and removed the unused left rail in Mirror mode).'],
      ['Fixed', 'Settings → Network: Direct Wi-Fi warning popup now renders over the full window via portal instead of clipping inside the toggle card.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.5',
    items: [
      ['New', 'Android Desk: added an Auto res / 720p / 1080p switch in the top bar—Auto automatically uses 720p for video apps (YouTube, ReVanced/Morphe, Netflix, etc.) so audio and video stay smooth, while keeping full resolution for all other apps.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.4',
    items: [
      ['New', 'Settings → Network: added a Direct Wi-Fi (P2P hotspot) toggle with a confirmation warning popup explaining that router Wi-Fi disconnects while Direct Wi-Fi is active.'],
      ['Fixed', 'Android Desk over USB: tuned audio to 128 kbps Opus with a 50 ms buffer and balanced video bitrate/FPS to improve voice clarity and cut lag.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.3',
    items: [
      ['New', 'Android Desk: added an Auto / H.264 / H.265 codec toggle in the top bar—Auto uses H.265 over Wi-Fi (half the bandwidth) and H.264 over USB.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.2',
    items: [
      ['New', 'Android Desk: added "Keep app on phone: On/Off" toggle so closing a PC window closes the app instead of moving it back to your phone (off by default).'],
      ['Fixed', 'Android Desk over Wi-Fi: capped wireless ADB to 30 fps / 4 Mbps with Opus audio (120 ms buffer) to stop frame drops and keep app audio steady.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261215.1',
    items: [
      ['Fixed', 'Android Desk over Wi-Fi (wireless ADB): capped video bitrate to 5–6 Mbps and added an 80 ms audio buffer so video and app sound stay smooth without lowering resolution.'],
    ],
  },
  {
    version: '0.13.3-nightly.20261214.2',
    items: [
      ['Fixed', 'Phone sound played on the PC: added gentle clock-drift rate matching, fast half-target resume with fade-in, and a tighter jitter buffer so audio stays steady without dropouts or 1-second lag.'],
    ],
  },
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
    date: '2026-12-12',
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
    date: '2026-12-10',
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
  {
    version: '0.12.22',
    date: '2026-12-09',
    items: [
      ['New', 'Settings, appearance, received files, clipboard, notifications and network are together in one Settings menu.'],
      ['New', 'Phone: download a whole Google Drive folder, and see phone uploads and downloads in their own tabs.'],
      ['Improved', 'Phone: received files are checked faster by a small Rust library.'],
      ['Improved', 'A clearer layout on small phones and tablets, with Connect another device on Home.'],
    ],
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
  // only the latest edit within the last 3 builds (older badges clear automatically)
  for (const release of pageChanges.slice(start, start + 3)) {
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

/** The date of a release: "2026-12-23", or the build date in a nightly's version, as "23 Dec 2026". */
function releaseDate(release: { version: string; date?: string }): string {
  const m = /(\d{4})-?(\d{2})-?(\d{2})/.exec(release.date ?? release.version);
  if (!m) return '';
  const d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  return Number.isNaN(d.getTime()) ? '' : d.toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' });
}

/** The installed release and the 3 before it, newest first. */
export function ReleaseNotesList() {
  const version = __APP_VERSION__.replace('~', '-');
  // a stable release lists the stable releases before it, a nightly every build
  const list = version.includes('-') ? releases : releases.filter((release) => !release.version.includes('-'));
  const index = list.findIndex((release) => release.version === version);
  const entries = list.slice(Math.max(0, index), Math.max(0, index) + 4);
  // red NEW tags on the installed release's changes, for 3 days after it was first opened
  const [fresh, setFresh] = useState(false);
  useEffect(() => {
    if (index < 0) return;
    let off = false;
    void (badgeExpiry ??= getBadgeExpiry()).then((expiry) => {
      if (!off) setFresh(expiry > Date.now());
    });
    return () => {
      off = true;
    };
  }, [index]);
  return (
    <div className="release-notes">
      {entries.map((release, i) => {
        const latest = i === 0 && release.version === version;
        const date = releaseDate(release);
        return (
          <details key={release.version} className="release-card" open={i === 0}>
            <summary>
              <b>{release.version}</b>
              {date && <span className="muted release-date">{date}</span>}
            </summary>
            <ul>
              {release.items.map(([label, description]) => (
                <li key={description}>
                  {latest && fresh && <span className="release-new">New</span>}
                  <span className={`release-kind ${label.toLowerCase()}`}>{label}</span> {description}
                </li>
              ))}
            </ul>
          </details>
        );
      })}
    </div>
  );
}

/** About: opens the same list whenever the user wants it. */
export function ReleaseNotesButton() {
  const dialog = useRef<HTMLDialogElement>(null);
  return (
    <>
      <button type="button" onClick={() => { dialog.current?.showModal(); if (dialog.current) dialog.current.scrollTop = 0; }}>
        {t('Show')}
      </button>
      <dialog ref={dialog} className="modal release-dialog" aria-label={t('What’s new')} onClick={(e) => e.target === e.currentTarget && dialog.current?.close()}>
        <h2>{t('What’s new')}</h2>
        <ReleaseNotesList />
        <form method="dialog" className="row">
          <button className="primary" autoFocus>{t('Close')}</button>
        </form>
      </dialog>
    </>
  );
}

export function ReleaseNotesAfterUpdate({ ready }: { ready: boolean }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (!ready || !dialog.current || dialog.current.open) return;
    const seen = localStorage.getItem(SEEN_RELEASE);
    if (seen === __APP_VERSION__) return;
    // a brand-new install has its onboarding instead: only remember the version
    if (seen === null) return void localStorage.setItem(SEEN_RELEASE, __APP_VERSION__);
    dialog.current.showModal();
    dialog.current.scrollTop = 0; // the focus on Done scrolled a long list to its end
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
