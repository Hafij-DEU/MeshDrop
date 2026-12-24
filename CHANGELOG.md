# Reefora Drop v0.16.0

## Google Drive

- New: Google Drive explains Free access and Full Drive access side by side: what each one includes and how to get it.
- New: Ask for Full Drive access inside the app. The developer answers, and the app tells you when you can sign in. There is room for 100 people.
- Improved: Using your own Google keys, which is free and has no limit of people, is offered in the same window, with the step-by-step guide.

## Settings

- New: Reefora Drop counts how many devices use it. Once a day it sends its version, the system and a code that changes every month, no name and no files. Turn it off in Settings › General › Count this device.

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.16.0/CHANGELOG.md) · [v0.15.0...v0.16.0](https://github.com/Hafij-DEU/MeshDrop/compare/v0.15.0...v0.16.0)

# Reefora Drop v0.15.0

## Google Drive

- New: Google Drive can use your own Google keys. You then get Full Drive access through a free Google project of your own. See Google Drive › Setup › Use your own Google keys, on the PC and on the phone.
- New: A step-by-step guide in the app shows how to make the keys, for one Google account or for several, with help for common errors.
- Improved: Each Google account keeps the keys it signed in with. Accounts you already use stay signed in.

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.15.0/CHANGELOG.md) · [v0.14.0...v0.15.0](https://github.com/Hafij-DEU/MeshDrop/compare/v0.14.0...v0.15.0)

# Reefora Drop v0.14.0

## New name and icon

- New: MeshDrop is now called Reefora Drop, and its icon has a small coral. It is the same app: your settings, paired devices, files and Google Drive sign-in stay as they are.
- Improved: Devices that still have MeshDrop keep working with Reefora Drop. Received files still go to the MeshDrop folder in Downloads.
- Improved: Harbor Files and App Hub are called Reefora Files and Reefora Hub here, their new names.

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.14.0/CHANGELOG.md) · [v0.13.7...v0.14.0](https://github.com/Hafij-DEU/MeshDrop/compare/v0.13.7...v0.14.0)

# MeshDrop v0.13.7

## Settings

- New: Settings opens as a window over the page you are on: the sections and a Find a setting box on the left, the settings on the right. Esc or ✕ takes you back. On phones, Settings stays a page.
- Improved: About shows the version, licence, source code and privacy as cards, and What’s new opens with one button.
- Improved: What’s new has one card per release. The latest is open, the older ones open with a click.

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.13.7/CHANGELOG.md) · [v0.13.6...v0.13.7](https://github.com/Hafij-DEU/MeshDrop/compare/v0.13.6...v0.13.7)

# MeshDrop v0.13.6

## Notifications on the PC

- New: choose per app what a click on its notification or call opens on the PC: WhatsApp in one browser, Messenger in another. Automatic uses the installed app, else your default browser. In Settings, Notifications, Open phone apps in (Linux).
- New: a Notification settings button next to the list of phone notifications.
- Fixed: a click on a notification often did nothing. A click on a WhatsApp notification or call from your phone, a missed call included, opens WhatsApp on the PC.
- Fixed: notifications from the phone show the app's name (WhatsApp Business), not its internal one (com.whatsapp.w4b).

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.13.6/CHANGELOG.md) · [v0.13.5...v0.13.6](https://github.com/Hafij-DEU/MeshDrop/compare/v0.13.5...v0.13.6)

# MeshDrop v0.13.5

Google Drive sign-in is open to everyone, without Google's warning page. Calls that ring on your phone show on the PC, and all four sound modes to the phone work again.

## Google Drive

- New: signing in asks only for the files that MeshDrop puts on your Drive. Google shows no "app isn't verified" page for this, and there is no limit on how many people can sign in.
- New: a **Full Drive access** switch under **Google Drive › Setup › Advanced**, on the PC and the phone. Turn it on to show, download, sync and mount everything on your Drive. Google then shows its warning page first, and lets a limited number of people do this until it has checked MeshDrop.
- Improved: accounts that are signed in already keep full access. Each account in Setup shows whether it has it.
- Improved: the Drive page says when a folder in use cannot be seen without full access.

## Phone notifications on the PC

- New: calls that ring on your phone, also from WhatsApp, show on the PC and stay there until the call ends or is answered. The phone app and the PC app both need this version.
- New: a click on a WhatsApp, Telegram, Messenger, Instagram or Discord notification from your phone opens that app on the PC, or its website.

## Sound

- Fixed: **PC sound to phone** was silent with UDP, ADPCM and Ultra 5ms. The PC did not know where to send the sound; only TCP played.
- Fixed: **PC sound to phone** over TCP stayed behind after a Wi-Fi hiccup. It now catches up by itself.
- Improved: **PC sound to phone** over TCP plays with less delay on good Wi-Fi.

## Shared mouse & keyboard

- Fixed: pairing a phone for wireless debugging with the QR code did nothing on Linux, where `adb` cannot find phones by itself. MeshDrop now finds the phone, pairs and connects.

## Browser extension

- Fixed: the MeshDrop button in Chrome, Brave and Edge said "No phone is reachable right now" although a phone was connected.

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.13.5/CHANGELOG.md) · [v0.13.3...v0.13.5](https://github.com/Hafij-DEU/MeshDrop/compare/v0.13.3...v0.13.5)

# MeshDrop v0.13.3

Everything since 0.13.2. MeshDrop's engine is now written in Rust, Google Drive and Live Sync are much safer and faster, and sound and phone windows run more smoothly over Wi-Fi.

## The Rust engine

- New (Ubuntu and Windows): sending, receiving, pairing, the hub and mesh, guests, internet links, watch parties, LocalSend and folder sync run on a new engine written in Rust. Your devices, pairings and unfinished sends carry over. If it cannot start, MeshDrop uses the old engine.
- New (phone): **Settings › Network › Engine** turns the same engine on. It is experimental and off by default. If it crashes twice in a row, the phone goes back to the old engine by itself (Android 11 and later).
- Improved: the `meshdrop` command is a program of its own. It starts faster and uses less memory; its commands and output are the same.
- Improved (Ubuntu): Bluetooth links, shared keyboard and mouse, remote control, hotspots, phone calls and messages, phone setup and Android Desk's windows run in Rust instead of Python and other helpers.
- Fixed: Ctrl+C stops the `meshdrop` command at once while it still checks a big file.

## Google Drive (PC)

- New: sign in to several Google accounts, switch between them, and sign out of one or all of them. Signing out asks twice.
- New: Live Sync has three modes: **Mirror**, **Overwrite and keep deleted**, and **Keep all versions**.
- New: Deletion Protection stops Live Sync before it deletes many files and asks what to do. You choose how strict it is for each folder.
- Improved: uploads, downloads, folder checks, Live Sync and the mounted Drive run in the Rust engine. An interrupted upload goes on from the byte Google already has.
- Improved: a more compact Google Drive page. Sign-in lets you choose the account and also copies its link, in case no browser page opens.
- Fixed: high CPU and memory use with long transfer lists.
- Fixed: a resumed download is no longer damaged when Google sends the whole file again.
- Fixed: a folder with a part that could not be read is no longer called safe to delete, and Live Sync no longer counts its files as deleted.

These downloads can sign in to Google Drive. Until Google has checked MeshDrop, it shows an "app isn't verified" page first and lets a limited number of people sign in.

## Sound between devices

- New: choose how sound travels: **TCP**, **UDP**, **ADPCM** or **Ultra 5 ms**. The choice follows on the other device at once, and a meter shows the data rate.
- New: Wi-Fi Voice Priority sends sound ahead of downloads. It is on by default.
- Improved: phone sound and microphone use Opus over Wi-Fi, about a tenth of the data.
- Fixed: stutter, dropouts and long delays in both directions, also on a busy Wi-Fi, while the phone webcam is on, or when another app opens on the phone.

## Phone apps, screen mirroring and second screen (PC)

- New: **Phone screen mirroring** has a page of its own, apart from **Phone apps** and **Second screen**.
- New: choices for the video codec (Auto, H.264, H.265) and for the resolution (Auto, 720p, 1080p) in Android Desk.
- New: **Keep app on phone** decides whether closing a PC window also closes the app.
- New: **Direct Wi-Fi** in Android Desk connects the phone straight to the PC with a QR code.
- Improved: the stream settings fit USB, a direct hotspot or router Wi-Fi by themselves, and USB is used first when both are there.
- Improved: closing MeshDrop closes the phone windows and gives the phones their settings back.
- Fixed: lag and broken sound over wireless debugging, missing app icons, and missing Back, Home and Recents buttons.

## Phone as webcam and phone music

- New: the phone has the same webcam controls as the PC, and a **Test preview** shows the picture inside MeshDrop.
- Fixed: the picture no longer lags in camera apps, and no longer stops when you rotate or switch the camera.
- Fixed: phone music shows videos that play on the phone, and Play, Pause, Next and Previous work again.

## Device files, messages and the rest

- Improved: opening and copying another device's files, also in GNOME Files and Harbor Files, sends several pieces at a time and uses less memory.
- Improved: link passwords and scanned PDFs are made in Rust on the phone.
- New: MeshDrop uses your computer's accent colour, and pages that changed carry a New or Modified tag for three days.
- Fixed: Ring, Vibrate and Silent work on Android 12 phones, and phone quick settings show an error when the phone refuses a change.
- Fixed: a text message with several lines was cut at its first line.
- Fixed: two-finger scrolling from the phone touchpad works in GNOME apps.
- Fixed: received names that end in a dot or a space are made safe on Windows.
- Fixed: "What's new" opens at the newest release on a small screen.

**All changes, build by build:** [CHANGELOG.md](https://github.com/Hafij-DEU/MeshDrop/blob/v0.13.3/CHANGELOG.md) · [v0.13.2...v0.13.3](https://github.com/Hafij-DEU/MeshDrop/compare/v0.13.2...v0.13.3)

# MeshDrop v0.13.3-nightly.20261223.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261223.3` · Base: `nightly-0.13.3-nightly.20261223.2`

## New (Windows): the Rust engine

- New (Windows): MeshDrop and the meshdrop command run on the Rust engine, like on Ubuntu. If it cannot start, MeshDrop uses the old engine.

## Fixed

- Fixed: "What's new" opened at its end on a small screen. It now opens at the newest release.

# MeshDrop v0.13.3-nightly.20261223.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261223.2` · Base: `nightly-0.13.3-nightly.20261223.1`

## Fixed (Android): Google Drive

- Fixed: Google Drive did not open on the phone. The app was built without its Google sign-in keys, so signing in could not work. If Drive asks for it, sign in once more on the phone.

# MeshDrop v0.13.3-nightly.20261223.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261223.1` · Base: `nightly-0.13.3-nightly.20261222.4`

## Improved: the rest of the app's work runs in Rust

- Improved (Ubuntu desktop): Google Drive folder uploads, the folder check, Live Sync, the transfer queue and the mounted Drive run in the Rust engine.
- Improved (Ubuntu desktop): Android Desk's windows and shared keyboard and mouse run in Rust. Closing MeshDrop closes the windows and gives the phones their settings back.
- Improved (Ubuntu desktop): Scheduled sends, sorting received files, and checking requests from other devices run in the Rust engine.
- Improved (Android): With the Rust engine turned on (Settings › Network › Engine), settings, Google Drive sign-in, scheduled sends and checking requests from other devices use it too.

## Fixed: Google Drive

- Fixed (Ubuntu desktop): A folder with a part that could not be read is no longer called safe to delete.
- Fixed (Ubuntu desktop): Live Sync in mirror mode no longer counts files in a folder it cannot read as deleted, and it tries again when Drive refuses to trash a file.

# MeshDrop v0.13.3-nightly.20261222.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261222.4` · Base: `nightly-0.13.3-nightly.20261222.3`

## Improved: more of the app runs in Rust

- Improved (Ubuntu desktop): Google Drive uploads, downloads and folder lists run in the Rust engine. An interrupted upload goes on from the byte Google already has.
- Improved (Ubuntu desktop): The phone's calls, text messages, quick settings and dark mode are read and changed by MeshDrop's Rust helper.
- Improved (Android): With the Rust engine turned on (Settings › Network › Engine), Received history, Google Drive and Share to Xiaomi use it too. A Drive download that does not match the file on Drive is refused.

## Fixed (Ubuntu desktop)

- Fixed: A text message with several lines was cut at its first line.
- Fixed: A resumed Google Drive download is no longer damaged when Google sends the whole file again.

# MeshDrop v0.13.3-nightly.20261222.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261222.3` · Base: `nightly-0.13.3-nightly.20261222.2`

## New (Android): the Rust engine, behind a switch

- New: Settings › Network › Engine turns on the new Rust engine, the one the PC app uses. It is experimental and off by default. If it crashes twice in a row, the phone goes back to the old engine by itself (Android 11 and later).

## Improved (Ubuntu desktop): Device files

- Improved: Opening, downloading and uploading another device's files runs in the Rust engine, several pieces at a time.

# MeshDrop v0.13.3-nightly.20261222.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261222.2` · Base: `nightly-0.13.3-nightly.20261222.1`

## Improved (Ubuntu desktop): Keyboard and mouse lane in the Rust engine

- Improved: Shared keyboard and mouse sends the pointer and key presses to the phone from MeshDrop's Rust engine (encrypted UDP with resends, pings and the fallback to app messages, as before). The TypeScript lane stays as the fallback.

# MeshDrop v0.13.3-nightly.20261222.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261222.1` · Base: `nightly-0.13.3-nightly.20261220.6`

## Improved (Ubuntu desktop): Device files in the Rust engine

- Improved: Device files in Harbor Files and GNOME Files (the local WebDAV address) now run inside MeshDrop's Rust engine, with one hop less for every folder listing, read and write. The helper and TypeScript servers stay as fallbacks.

# MeshDrop v0.13.3-nightly.20261220.6 (local nightly)

Tag: `nightly-0.13.3-nightly.20261220.6` · Base: `nightly-0.13.3-nightly.20261220.5`

## Fixed (Ubuntu desktop): Google Drive sign-in when the browser shows nothing

- Fixed: Google Drive sign-in also copies the sign-in link and tells you so: when your browser opens no page (a snap Brave already running in the background takes the link but shows no window), paste it into any browser.

# MeshDrop v0.13.3-nightly.20261220.5 (local nightly)

Tag: `nightly-0.13.3-nightly.20261220.5` · Base: `nightly-0.13.3-nightly.20261220.4`

## Google Drive sign-out (Ubuntu desktop)

- Improved: Google Drive setup lists your signed-in accounts, each with its own Sign out button, plus Sign out of all.
- Improved: Signing out of Google Drive asks twice, and the final button unlocks after 3 seconds, so you cannot sign out by accident.
- Removed: The × next to each Google account at the top of the Google Drive page. Sign out from Setup instead.
- Sign-in now writes each step to `~/.config/meshdrop/gdrive-signin.log` (no tokens), to show where a sign-in stops.

# MeshDrop v0.13.3-nightly.20261220.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261220.4` · Base: `nightly-0.13.3-nightly.20261220.3`

## Google Drive accounts (Ubuntu desktop)

- New: Sign out of one Google Drive account with the × next to it; its tokens are revoked at Google. Sign Out with several accounts now signs out of all of them.
- Fixed: Clicking Google Drive sign-in again while the browser page is open no longer cancels it ("A newer Google sign-in was started."): finish in any of the open sign-in tabs.

# MeshDrop v0.13.3-nightly.20261220.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261220.3` · Base: `nightly-0.13.3-nightly.20261220.2`

## Fixed (Ubuntu desktop): phone ringer mode and Google Drive sign-in

- Fixed: Ring, Vibrate and Silent in a phone's controls now work on Android 12 phones (they have no `cmd audio`; MeshDrop now asks AudioService directly), and the switch shows the mode the phone is really in.
- Fixed: Adding a second Google Drive account no longer breaks the Google Drive page, and keeps the first account signed in.
- Improved: Google Drive sign-in lets you choose the Google account, and the page updates by itself when you finish signing in the browser.
- Improved: Phone quick settings now show an error when the phone refuses a change, instead of doing nothing.

# MeshDrop v0.13.3-nightly.20261220.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261220.2` · Base: `nightly-0.13.3-nightly.20261220.1`

## Improved (Ubuntu desktop): the `meshdrop` command in Rust

- Improved: The `meshdrop` command now runs natively in Rust: it starts faster and uses less memory. Its commands, options, output and exit codes are the same.
- The TypeScript command stays as a fallback: `MESHDROP_ENGINE=ts meshdrop ...` runs it.

# MeshDrop v0.13.3-nightly.20261220.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261220.1` · Base: `nightly-0.13.3-nightly.20261219.4`

## Improved (Ubuntu desktop): the Rust engine is now the default

- Improved: Sending, receiving, pairing, the hub and mesh, guests, internet links, watch parties, LocalSend and Bluetooth now run on MeshDrop's new engine, written in Rust, for faster transfers with less memory and CPU. Your devices, pairings and unfinished sends carry over.
- Fixed: Pressing Ctrl-C while the `meshdrop` command is still checking a big file now stops it at once.
- The TypeScript engine stays as a fallback: set `MESHDROP_ENGINE=ts` to use it. Builds without the Rust engine (Windows for now) use it automatically.

# MeshDrop v0.13.3-nightly.20261219.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261219.4` · Base: `nightly-0.13.3-nightly.20261219.3`

## Improved (Ubuntu desktop): groundwork for a Rust transfer engine

- Improved: MeshDrop's file-transfer engine is being rewritten in Rust for faster transfers. The new engine sends, receives, pairs, joins meshes and works through the hub in tests, but it is not switched on yet, so nothing changes in use.

# MeshDrop v0.13.3-nightly.20261219.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261219.3` · Base: `nightly-0.13.3-nightly.20261219.2`

## Improved (Ubuntu desktop): Google Drive checks files in Rust

- Improved: Google Drive checks whether a file is already on Drive, and verifies downloads, with MeshDrop's Rust helper. Big files no longer slow the app or break up live sound while they are checked.
- The TypeScript check stays as a fallback if the helper is missing.

# MeshDrop v0.13.3-nightly.20261219.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261219.2` · Base: `nightly-0.13.3-nightly.20261219.1`

## Improved (Ubuntu desktop): ADPCM sound, phone setup and wireless ADB run in Rust

- Improved: ADPCM sound to your phone is encoded by MeshDrop's Rust helper, using less CPU, and its packets now get Wi-Fi voice priority when Wi-Fi Voice Priority is on.
- Improved: "Set up a phone (USB)" runs in the Rust helper.
- Improved: Reconnecting paired wireless-debugging phones runs in the Rust helper.
- The TypeScript versions stay as a fallback if the helper is missing.

# MeshDrop v0.13.3-nightly.20261219.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261219.1` · Base: `nightly-0.13.3-nightly.20261218.23`

## Improved (Ubuntu desktop): Device files bridge and hotspots run in Rust

- Improved: Opening your devices' files in GNOME Files or Harbor Files is served by MeshDrop's Rust helper, using less memory and CPU during big copies.
- Improved: Hosting and joining hotspots, and keeping a joined phone hotspot from using mobile data, run in the Rust helper.
- The TypeScript versions stay as a fallback if the helper is missing.

# MeshDrop v0.13.3-nightly.20261217.19 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.19` · Base: `nightly-0.13.3-nightly.20261217.18`

## Fixed (Ubuntu desktop): Fixed `remoteHost is not defined` in ADPCM UDP audio handler

- Fixed `remoteHost` → `remoteIp` (and `udpPortReq` → `udpPort`) in `controller.ts` and stripped `::ffff:` IPv4-mapped prefix in `adpcm.ts` so 5 ms UDP ADPCM starts cleanly without throwing an uncaught exception.

# MeshDrop v0.13.3-nightly.20261217.18 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.18` · Base: `nightly-0.13.3-nightly.20261217.17`

## Fixed (Desktop & Android): Eliminated universal audio delay across TCP, UDP, ADPCM, and Ultra 5ms

- **Android `MediaCast.java` & `LiveTrim.java`**: Fixed oversized `190 ms` `AudioTrack` hardware buffer that caused Android AudioFlinger to silently reject `PERFORMANCE_MODE_LOW_LATENCY` and fall back to the slow normal/deep mixer across all modes. `Ultra 5ms` and `ADPCM` now request the hardware minimum (`min`, true FastTrack) with `15/45 ms` trim, and `TCP`/`UDP` use a `60 ms` buffer with `45/95 ms` trim.
- **Desktop `remote.ts` & `opus.ts`**: Reduced `pw-record` capture latency from `20ms` to `10ms` across all modes, and added exact `fdsrc blocksize` + `queue max-size-buffers=2 leaky=downstream` in `opusUdpSender`.
- Includes the 5 ms self-synced UDP ADPCM transport (`adpcm.ts`, `ImaAdpcm.java`, `AppController.java`).

# MeshDrop v0.13.3-nightly.20261217.17 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.17` · Base: `nightly-0.13.3-nightly.20261217.16`

## Fixed (Desktop & Android): Eliminated ADPCM delay with self-synced 5 ms UDP packets

- Switched ADPCM mode from unbounded TCP (`16 KB` Node `Transform` + `16 KB` HTTP response + OS TCP send/recv queues that trapped 1–3 s of un-trimmed latency) to self-synced **5 ms UDP datagrams** (`246` bytes/packet carrying `(predL, idxL, predR, idxR)` state header + 240 ADPCM stereo frames, ~394 kbps) in `adpcm.ts`, `controller.ts`, `ImaAdpcm.java`, and `AppController.java`.
- Tightened the TCP ADPCM fallback (`highWaterMark: 1024`, `setNoDelay(true)`, `flushHeaders()`, and `2400`-byte backlog guard) for backward compatibility.

# MeshDrop v0.13.3-nightly.20261217.16 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.16` · Base: `nightly-0.13.3-nightly.20261217.15`

## Fixed (Desktop & Android): Fixed `peerOffline is not defined` so TCP / UDP / ADPCM / Ultra 5ms sync properly

- Fixed a typo (`!peerOffline` → `!away`) in `Sound.tsx` that threw `ReferenceError: peerOffline is not defined` and prevented transport mode changes from syncing between PC and phone.

# MeshDrop v0.13.3-nightly.20261217.15 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.15` · Base: `nightly-0.13.3-nightly.20261217.14`

## Fixed (Ubuntu desktop): Fixed "The PC refused (0)" when starting UDP / Ultra 5ms audio

- Flushed HTTP response headers immediately (`s.res.flushHeaders(); s.res.write('\n')`) on UDP / Ultra 5ms audio streams in `controller.ts` so Android receives `200 OK` instantly instead of timing out waiting 5 seconds for the first keepalive byte (`The PC refused (0)`).

# MeshDrop v0.13.3-nightly.20261217.14 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.14` · Base: `nightly-0.13.3-nightly.20261217.13`

## New (Desktop & Android): SonoBus-style Ultra 5ms mode + full bidirectional PC ↔ Phone transport sync

- Added **`Ultra 5ms`** (`SonoBus-style · Lowest lag`): 5 ms Opus frames over UDP (`128 kbps` VBR + In-Band FEC + QoS DSCP 46) paired with Android's `15/45 ms` ultra-low-latency `AudioTrack` fast-mixer.
- **Full bidirectional PC ↔ Phone sync:** Switching between **`TCP`**, **`UDP`**, **`ADPCM`**, and **`Ultra 5ms`** on either your PC or your phone now syncs immediately to the other device and switches the live stream automatically.

# MeshDrop v0.13.3-nightly.20261217.13 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.13` · Base: `nightly-0.13.3-nightly.20261217.12`

## New (Desktop & Android): Zero-latency IMA-ADPCM (384 kbps) & instant PC → Phone transport sync

- Replaced `Raw PCM` with **IMA-ADPCM (`384 kbps · 0 ms codec`)**: lightweight 4:1 sample-by-sample compression (4× smaller than Raw PCM, zero codec framing delay, trivial CPU cost on both PC and Android).
- **PC → Phone sync:** Clicking **`TCP`**, **`UDP`**, or **`ADPCM`** on your PC now automatically updates your phone's setting and switches the live audio stream immediately.

# MeshDrop v0.13.3-nightly.20261217.12 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.12` · Base: `nightly-0.13.3-nightly.20261217.11`

## New (Desktop & Android): Raw PCM (Uncompressed) option alongside TCP and UDP

- Added a 3rd selectable **`Raw PCM`** (`Uncompressed · No codec`) option directly inside **PC sound to phone** alongside **`TCP`** (`Opus · Zero drops`) and **`UDP`** (`Opus + FEC · Low lag`) so you can compare uncompressed zero-codec-delay streaming on 5 GHz Wi-Fi.

# MeshDrop v0.13.3-nightly.20261217.11 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.11` · Base: `nightly-0.13.3-nightly.20261217.10`

## Fixed (Desktop & Android): Eliminated 3-second audio word-chopping stutter on phone

- **Removed `dumpsys audio` from the 3-second `phone-sessions` ADB poll** (`phone_sessions.rs`, `phone-media.ts`) so MeshDrop no longer locks Android's `AudioService` every 3 seconds while streaming audio to your phone.
- **Fixed zero-hysteresis frame chopping in Android `LiveTrim.lan()`** (`120/120 ms` → `100/260 ms`), giving 160 ms of burst headroom so Wi-Fi packet bursts play smoothly without cutting words.

# MeshDrop v0.13.3-nightly.20261217.10 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.10` · Base: `nightly-0.13.3-nightly.20261217.9`

## Improved (Desktop & Android): TCP / UDP cards inside "PC sound to phone", QoS under Phone, & live bitrate meter

- Moved **Wi-Fi Voice Priority (QoS / DSCP 46)** under the **Phone** device-picker card so it sits as a shared audio setting.
- Embedded **`TCP`** (`Opus · Zero drops`) and **`UDP`** (`Opus + FEC · Low latency`) selector rectangles directly inside the **PC sound to phone** card.
- Added a **live bitrate readout (`XX kbps`)** right inside the `Live` badge on **both** `Phone sound to PC` and `PC sound to phone` cards.

# MeshDrop v0.13.3-nightly.20261217.9 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.9` · Base: `nightly-0.13.3-nightly.20261217.8`

## New (Ubuntu desktop): Wi-Fi Voice Priority (QoS / DSCP EF 46) built into MeshDrop

- Added **Wi-Fi Voice Priority (QoS / DSCP EF)** toggle right inside **Sound between devices** (enabled by default).
- Streams UDP + Opus directly from GStreamer `udpsink` with `qos-dscp=46` (Wi-Fi WMM Voice `AC_VO` priority), bypassing Node.js event-loop hops so your PC Wi-Fi card and router prioritize audio ahead of downloads—no router configuration required.

# MeshDrop v0.13.3-nightly.20261217.8 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.8` · Base: `nightly-0.13.3-nightly.20261217.7`

## Improved (Desktop & Android): Fixed Classic Wi-Fi audio, 96 kbps VBR Auto-bitrate + FEC, and in-page Sound switch

- **Sound between devices UI:** Added the **Wi-Fi sound transport** switch directly inside **Sound between devices** (right next to the Start/Stop controls) so you can toggle between `Classic (TCP + Opus, zero drops)` and `UDP + Opus (Low-latency + FEC)` on the spot.
- **Fixed Classic mode on Wi-Fi:** Classic Wi-Fi PC → Phone audio now uses **96 kbps VBR Opus over TCP** (16× less Wi-Fi traffic than raw PCM + 100% reliable TCP delivery = zero missing words).
- **Auto-bitrate (VBR) + In-Band FEC:** Both Classic and UDP modes now use `96 kbps` target with `bitrate-type=vbr` (auto-scaling bitrate) and `inband-fec=true packet-loss-percentage=10`.

# MeshDrop v0.13.3-nightly.20261217.7 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.7` · Base: `nightly-0.13.3-nightly.20261217.6`

## Improved (Ubuntu desktop): Opus In-Band FEC & 64 kbps UDP streaming to stop missing words

- Enabled **Opus In-Band FEC** (`inband-fec=true packet-loss-percentage=10`) in `opus.ts` so lost Wi-Fi packets are recovered cleanly instead of dropping words.
- Tuned `UDP + Opus` Wi-Fi bitrate to **64 kbps** (24× smaller than raw PCM) for better stability on congested Wi-Fi without sacrificing speech/music clarity.

# MeshDrop v0.13.3-nightly.20261217.6 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.6` · Base: `nightly-0.13.3-nightly.20261217.5`

## New (Desktop & Android): Dual-Mode Wi-Fi Sound Transport (Classic vs UDP + Opus)

- Kept your original **Classic (GStreamer / PipeWire)** audio mode 100% intact.
- Added **UDP + Opus (Low-drop Wi-Fi)** as an optional selectable transport in Settings → No Wi-Fi / Sound (`audioTransport`): streams 96 kbps stereo Opus RTP packets over UDP from PC to Android with zero TCP head-of-line blocking and built-in Opus packet-loss concealment.

# MeshDrop v0.13.3-nightly.20261217.5 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.5` · Base: `nightly-0.13.3-nightly.20261217.4`

## Fixed (Ubuntu desktop): Rolled back TCP_NODELAY & buffer shrinks while keeping Google Drive CPU/RAM fix

- Rolled back `TCP_NODELAY` (`controller.ts`) and restored `sound_sink.rs` (`60/100/300 ms`) and `liveaudio.ts` (`120/200 ms`) defaults so Wi-Fi audio no longer fragments into tiny TCP packets.
- Kept the Google Drive IPC summary-mode & revision-cache fixes that dropped CPU from ~90% to ~2% and RAM from ~4.9 GB to ~145 MB.

# MeshDrop v0.13.3-nightly.20261217.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.4` · Base: `nightly-0.13.3-nightly.20261217.3`

## Fixed (Ubuntu desktop): Cached Google Drive summary to eliminate periodic main-thread audio micro-stalls

- Cached `summarizeDrive()` by `revision` in `gdrive.ts` so background 4-second polls no longer rescan 131,933 transfer rows synchronously on the Electron main thread while live audio is streaming.

# MeshDrop v0.13.3-nightly.20261217.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.3` · Base: `nightly-0.13.3-nightly.20261217.2`

## Fixed (Ubuntu desktop): Eliminated 90% CPU / 4.9 GB RAM stall that caused severe audio dropouts

- **Root cause fixed:** `LiveSyncDeleteGuard` in `App.tsx` was polling `gdriveState()` every 4 seconds without `'summary'`, serializing all 131,933 historical Google Drive transfer rows over Electron IPC (~90% combined CPU and ~4.9 GB RAM) and freezing the main process event loop so live audio streams dropped words.
- Switched `LiveSyncDeleteGuard` to `gdriveState('summary')` and capped completed rows sent to the UI to the 500 most recent (while keeping all 131k+ records intact in SQLite).

# MeshDrop v0.13.3-nightly.20261217.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.2` · Base: `nightly-0.13.3-nightly.20261217.1`

## Fixed (Ubuntu desktop): Eliminated PC → Phone audio dropouts without adding delay

- Enabled `TCP_NODELAY` (`socket.setNoDelay(true)`) on live PC → Phone audio streams in `controller.ts` so 20 ms PipeWire audio chunks flush immediately without Nagle stalls or phone underruns.
- Balanced the Rust `sound-sink` jitter buffer (35 ms floor / 60 ms start / 180 ms cap) and `liveAudio` buffer (120 ms) to prevent dropouts while keeping delay minimal.

# MeshDrop v0.13.3-nightly.20261217.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261217.1` · Base: `nightly-0.13.3-nightly.20261216.12`

## Fixed (Ubuntu desktop): Low-latency bidirectional PC ↔ Phone audio streaming

- Tightened the Rust `sound-sink` adaptive jitter buffer (`START_MS` 100 → 40 ms, `FLOOR_MS` 60 → 25 ms, `CEIL_MS` 300 → 110 ms, `SLACK_MS` 150 → 50 ms, `CALM_S` 20 → 8 s) to eliminate ~300–450 ms phone-to-PC audio lag.
- Tightened `liveAudio` PC-to-phone buffer defaults (`maxMs` 120 → 60 ms, `startMs` 200 → 80 ms) to cut reverse-direction audio delay in half.

# MeshDrop v0.13.3-nightly.20261216.12 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.12` · Base: `nightly-0.13.3-nightly.20261216.11`

## New & Improved (Ubuntu desktop): Real Ubuntu/PC System Accent Color & Truly Compact Google Drive

- **System (PC) Accent Color:** MeshDrop now reads your real Ubuntu GNOME accent color (`gsettings org.gnome.desktop.interface accent-color` / `gtk-theme`, plus Windows/macOS `systemPreferences.getAccentColor()`) and sets **System (PC)** as the default palette so the entire app automatically follows your PC's accent color (e.g. Ubuntu Red).
- **Truly compact Google Drive UI:** Scaled down text, badges, buttons, inputs, cards, and list rows across Online Drive, Live Sync, Uploads, Downloads, and History so everything takes much less space while keeping all details.

# MeshDrop v0.13.3-nightly.20261216.11 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.11` · Base: `nightly-0.13.3-nightly.20261216.10`

## Improved (Ubuntu desktop): Unified animated Google Drive header, system accent color & compact listings

- Unified the Google Drive header into a **single animated sticky card** (animated cloud on the left, account/storage/switcher on the right, and the stat-tab bar directly underneath inside the same card—no duplicate outer banner).
- Switched Google Drive highlights, active tabs, account pills, and storage bar to use the **computer/app accent color** (`var(--accent)`).
- Compacted all Google Drive list views (`Online Drive`, `Live Sync`, `Uploads`, `Downloads`, `History`) so more items fit on screen with less scrolling while keeping every detail and control intact.

# MeshDrop v0.13.3-nightly.20261216.10 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.10` · Base: `nightly-0.13.3-nightly.20261216.9`

## Improved (Ubuntu desktop): Sticky glass Google Drive header, larger stat-tabs & instant tab switching

- Redesigned the Google Drive header into a **sticky frosted-glass hero card** with account/storage info pinned at the top and a roomy, easy-to-click **stat-tab bar** (`Online Drive`, `Uploads`, `Downloads`, `Live Sync`, `History`, `Harbor Files`).
- Memoized transfer list filtering & batch grouping (`useMemo` in `GoogleDrive.tsx`) so switching tabs is instant even with 130,000+ historical queue rows.

# MeshDrop v0.13.3-nightly.20261216.9 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.9` · Base: `nightly-0.13.3-nightly.20261216.8`

## Fixed (Ubuntu desktop): Phone screen mirroring page & 3-build badge limit

- Fixed `ExtendoPage` (`pages/Remote.tsx`) to forward `section` to `ExtendoView` so **Phone screen mirroring** displays the scrcpy phone mirroring page (Phone screen, Mirror options, Phone keys) instead of Second screen.
- Updated `changesFor()` (`ReleaseNotes.tsx`) so `New` / `Modified` badges only show for pages changed in the **last 3 builds**.

# MeshDrop v0.13.3-nightly.20261216.8 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.8` · Base: `nightly-0.13.3-nightly.20261216.7`

## Fixed (Ubuntu desktop): USB debugging always takes priority over Wi-Fi debugging

- Sorted ADB device lists (`kvm.ts`, `phonesetup.ts`) so active **USB debugging** connections always rank first ahead of Wi-Fi / mDNS wireless debugging (`host:port` and `_adb-tls-connect`), and updated wireless transport detection in `engines.ts`.

# MeshDrop v0.13.3-nightly.20261216.7 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.7` · Base: `nightly-0.13.3-nightly.20261216.6`

## Improved (Ubuntu desktop): Modern compact Google Drive UI & single-button Live Sync wizard

- Redesigned the Google Drive header with a sleek, compact segmented pill tab bar and unified account/storage switcher.
- Replaced the cluttered Live Sync toolbar with a single **`+ Add Live Sync Folder`** button that expands a clean 4-step setup panel—**1. Sync Mode**, **2. Security Priority**, **3. Local Folder**, and **4. Google Drive Destination**—each with its own `?` help tip.

# MeshDrop v0.13.3-nightly.20261216.6 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.6` · Base: `nightly-0.13.3-nightly.20261216.5`

## New & Improved (Ubuntu desktop): Full Rust Google Drive backend & Multi-Account support

- **Rust Google Drive engine** (`meshdrop-helper`): added native Rust `gdrive-api` (`list`, `upload-multipart`, parallel `rayon` `trash-batch`, streaming `download` via `ureq`), `gdrive-watch` (native Linux `notify`/`inotify` recursive watcher), `gdrive-queue` (`rusqlite` WAL), `gdrive-scan`, and `gdrive-hash`, all wired into `GDriveManager` with automatic fallback and zero data loss.
- **Multi-Account Google Drive**: connect multiple Gmail/Google Drive accounts and switch between them with 1 click right from the Google Drive header (`+ Add Account`), while keeping your existing saved account, queue, and Live Sync rules intact.

# MeshDrop v0.13.3-nightly.20261216.5 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.5` · Base: `nightly-0.13.3-nightly.20261216.4`

## Fixed (Ubuntu desktop): Google Drive engine startup (`nativeHelper`)

- Fixed `ReferenceError` in `main.ts` (`rustHelper()` → `nativeHelper()`) that prevented `GDriveManager` from starting in `20261216.4`, restoring saved Google Drive sign-in, queue, and Live Sync rules immediately on launch.

# MeshDrop v0.13.3-nightly.20261216.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.4` · Base: `nightly-0.13.3-nightly.20261216.3`

## Improved (Ubuntu desktop): Rust Google Drive scanner & hasher (`meshdrop-helper`)

- Added `gdrive-scan` and `gdrive-hash` in Rust (`apps/desktop/native/helper/src/gdrive.rs`) using `rayon` parallel directory walking + `sha2` hashing.
- Wired `GDriveManager.runLiveSync()` to use `meshdrop-helper gdrive-scan` on Linux (with automatic fallback on Windows) for significantly faster Live Sync folder scanning.

# MeshDrop v0.13.3-nightly.20261216.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.3` · Base: `nightly-0.13.3-nightly.20261216.2`

## Fixed (Ubuntu desktop): Instant Deletion Protection dismissal & 10× faster Drive Trash

- `resolveLiveDeleteWarning` (`gdrive.ts`) now clears `pendingDelete` and saves immediately before running Google Drive API calls so the Deletion Protection pop-up closes instantly and never re-appears mid-trash.
- Trashing confirmed files now runs in parallel batches of 10 (`Promise.allSettled`) instead of sequentially one-by-one (~10× faster).

# MeshDrop v0.13.3-nightly.20261216.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.2` · Base: `nightly-0.13.3-nightly.20261216.1`

## New (Ubuntu desktop): Per-folder Deletion Protection sensitivity (High / Normal / Low)

- Added a **Protection** priority selector (**High: 3+ files**, **Normal: 10+ files or ≥50%**, **Low: 50+ files or ≥80%**) when adding a Mirror Live Sync folder and directly on each Mirror folder card, while always protecting against full-folder deletion or moves.

# MeshDrop v0.13.3-nightly.20261216.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261216.1` · Base: `nightly-0.13.3-nightly.20261215.14`

## New & Improved (Ubuntu desktop): Google Drive Live Sync modes, Deletion Protection & color-coded UI

- **Three Live Sync modes** (`gdrive.ts`, `GoogleDrive.tsx`) with modern color-coded pill buttons and matching status badges on every Live Sync folder card:
  - **Mirror (Red):** overwrites modified files in-place and moves locally deleted files to Google Drive Trash.
  - **Overwrite modified, keep deleted (Blue):** overwrites modified files in-place while keeping deleted files safe on Google Drive.
  - **Keep all (Green):** never deletes or overwrites—uploads edits as numbered copies (`file (2).ext`).
- **Deletion Protection & Global Pop-up** (`gdrive.ts`, `App.tsx`): if a synced folder is deleted/moved/unmounted or a mass deletion occurs in Mirror mode, MeshDrop pauses without deleting anything on Google Drive, fires a desktop notification, and shows a persistent global pop-up with **Keep on Google Drive**, **Re-link Moved Folder**, and **Move to Drive Trash**.

# MeshDrop v0.13.3-nightly.20261215.14 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.14` · Base: `nightly-0.13.3-nightly.20261215.13`

## Fixed (Ubuntu desktop): Direct Wi-Fi sync with Harbor concurrent hostapd hotspot

- `NetMan.host()` (`netman.ts`) now detects an active `/run/harbor-hotspot` session (started from GNOME Quick Settings or Harbor Settings) and returns its live SSID/password directly without hitting Electron's `NoNewPrivs` `pkexec` restriction.
- Updated `engines.ts` hotspot tier detection to match the entire `10.42.*` subnet (`10.42.0.*` and `10.42.10.*`) for full 60 fps / 8 Mbit/s / 96 kbps Opus streaming over the direct hotspot.

# MeshDrop v0.13.3-nightly.20261215.13 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.13` · Base: `nightly-0.13.3-nightly.20261215.12`

## Fixed (Ubuntu desktop): Direct Wi-Fi On/Off toggle + automatic 2.4 GHz concurrent AP

- Added an explicit On/Off `Switch` and inline error text inside the Direct Wi-Fi popup (`AndroidDesk.tsx`).
- Updated `NetMan.host()` (`netman.ts`) to automatically switch active Intel 5 GHz Wi-Fi (`no-IR`) to 2.4 GHz before creating `meshdrop-ap0` on the same channel, keeping both router Wi-Fi and hotspot active together.

# MeshDrop v0.13.3-nightly.20261215.12 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.12` · Base: `nightly-0.13.3-nightly.20261215.11`

## Fixed (Ubuntu desktop): Wi-Fi audio/video stutter, 4 Mbit/s option & clean Phone apps page

- Switched Auto codec (`engines.ts`) to fast hardware H.264 (preventing H.265 virtual-display encoder stalls on MediaTek/mid-range phones that caused simultaneous audio and video dropouts), while keeping H.265 selectable manually.
- Added `4 Mbit/s` to the Android Desk Bitrate selector and removed the redundant `Phone desktop` tile from **Phone apps** (`AndroidDesk.tsx`).

# MeshDrop v0.13.3-nightly.20261215.11 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.11` · Base: `nightly-0.13.3-nightly.20261215.10`

## Fixed (Ubuntu desktop): Strict Second screen / Mirror separation & Direct Wi-Fi protection

- Removed the Mirror mode toggle and monitor selector from **Second screen** (`Extendo.tsx`); forced `mode: 'extend'`. **Phone screen mirroring** contains only mirroring, mirror options, and phone keys.
- Updated `NetMan.host()` (`netman.ts`) so Direct Wi-Fi never silently falls back to tearing down an active router Wi-Fi connection (checks for 5 GHz DFS channels like ch 52 where Intel `iwlwifi` forbids concurrent AP mode, and uses `/usr/sbin/iw` + settle wait for `meshdrop-ap0`).

# MeshDrop v0.13.3-nightly.20261215.10 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.10` · Base: `nightly-0.13.3-nightly.20261215.9`

## Improved (Ubuntu desktop): 3-tier Auto profile for USB, Direct Hotspot & Router Wi-Fi

- Updated `deskLaunch` (`engines.ts`) to automatically adapt codec, FPS, bitrate, and Opus audio buffer across USB (H.264, 60 fps, 8–12 Mbps, 128K/50 ms), Direct Hotspot `10.42.0.*` (H.265, 60 fps, 8 Mbps, 96K/80 ms), and Router Wi-Fi (H.265, 30 fps, 4 Mbps, 64K/120 ms).

# MeshDrop v0.13.3-nightly.20261215.9 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.9` · Base: `nightly-0.13.3-nightly.20261215.8`

## New & Improved (Ubuntu desktop): 3-page split & single-mirror focus

- Split **Phone apps** (Android Desk only), **Second screen** (Extendo only), and a new dedicated **Phone screen mirroring** page (mirror launcher, all mirror settings + Auto/H.264/H.265 codec selector, and all phone keys in one place).
- Updated `deskLaunch` (`engines.ts`) so clicking Mirror when a phone is already mirrored focuses the existing mirror window instead of spawning a duplicate stream.

# MeshDrop v0.13.3-nightly.20261215.8 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.8` · Base: `nightly-0.13.3-nightly.20261215.7`

## Improved (Ubuntu desktop): Persistent Direct Wi-Fi hotspot + concurrent virtual AP

- Saved hotspot SSID & password in `~/.config/meshdrop/hotspot.json` (`netman.ts`) so phones remember and reconnect automatically.
- Added concurrent virtual AP (`meshdrop-ap0`) creation on the active Wi-Fi channel so the PC stays connected to its router Wi-Fi and shares internet while hosting Direct Wi-Fi.

# MeshDrop v0.13.3-nightly.20261215.7 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.7` · Base: `nightly-0.13.3-nightly.20261215.6`

## Improved (Ubuntu desktop): Direct Wi-Fi button in Android Desk

- Removed the Direct Wi-Fi toggle from `Settings → Network` and added a **Direct Wi-Fi** button directly in the Android Desk top bar (`apps/desktop/src/renderer/components/AndroidDesk.tsx`).
- Clicking it automatically starts the PC hotspot, opens a full-window modal showing how it works plus the SSID, password, and QR code, and auto-minimizes once a phone connects (or when clicking Minimize / Stop Direct Wi-Fi).

# MeshDrop v0.13.3-nightly.20261215.6 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.6` · Base: `nightly-0.13.3-nightly.20261215.5`

## Improved & Fixed (Ubuntu desktop): bottom nav bar & Direct Wi-Fi warning popup

- Moved Back, Home, and Recents from the left rail to a 40 px phone-style bottom navigation bar in `meshdrop_toolbar.c` / `desk_layout.rs` / `scrcpy-3.3.4.patch` (and removed the empty left sidebar in Mirror mode).
- Rendered the Direct Wi-Fi warning modal in `Settings.tsx` via `createPortal(..., document.body)` so it overlays the full window cleanly without clipping or blocking controls.

# MeshDrop v0.13.3-nightly.20261215.5 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.5` · Base: `nightly-0.13.3-nightly.20261215.4`

## New (Ubuntu desktop): Android Desk Auto / 720p / 1080p virtual display mode

- Added a 3-way `Auto res` / `720p` / `1080p` selector in the Android Desk top bar (`apps/desktop/src/renderer/components/AndroidDesk.tsx`). In `Auto` mode, `deskLaunch` (`apps/desktop/src/main/engines.ts`) automatically uses 720p for video apps (YouTube, Morphe/ReVanced, Netflix, Twitch, etc.) to cut SurfaceFlinger/encoder load by 56%, while keeping full resolution for other apps.

# MeshDrop v0.13.3-nightly.20261215.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.4` · Base: `nightly-0.13.3-nightly.20261215.3`

## New & Fixed (Ubuntu desktop): Direct Wi-Fi (P2P) in Settings & USB audio tuning

- Added a **Direct Wi-Fi (P2P)** toggle in `Settings → Network` (`apps/desktop/src/renderer/pages/Settings.tsx`) with a confirmation warning modal before switching the PC's Wi-Fi to a direct hotspot.
- Tuned USB Android Desk sessions in `apps/desktop/src/main/engines.ts` to `--audio-codec=opus --audio-buffer=50 --audio-bit-rate=128K` and capped USB defaults to 60 fps / 8–12 Mbps for clearer voice and lower lag.

# MeshDrop v0.13.3-nightly.20261215.3 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.3` · Base: `nightly-0.13.3-nightly.20261215.2`

## New (Ubuntu desktop): Android Desk Auto / H.264 / H.265 video codec switch

- Added a 3-way `Auto` / `H.264` / `H.265` selector to the Android Desk top bar (`apps/desktop/src/renderer/components/AndroidDesk.tsx`). `Auto` selects H.265 over wireless ADB (cutting Wi-Fi bandwidth roughly in half) and H.264 over USB.

# MeshDrop v0.13.3-nightly.20261215.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.2` · Base: `nightly-0.13.3-nightly.20261215.1`

## New & Fixed (Ubuntu desktop): Android Desk close behavior, wireless stability & audio

- Added `keepAppOnClose` option (`Keep app on phone: On/Off` toggle in Android Desk, off by default): `--no-vd-destroy-content` is now only passed when enabled, so closing a PC window closes the app instead of reopening it on the phone.
- Capped wireless ADB sessions in `apps/desktop/src/main/engines.ts` to 30 fps / 4 Mbps and added `--audio-codec=opus --audio-buffer=120 --audio-bit-rate=64K` to prevent frame drops and audio stalls while keeping full resolution.

# MeshDrop v0.13.3-nightly.20261215.1 (local nightly)

Tag: `nightly-0.13.3-nightly.20261215.1` · Base: `nightly-0.13.3-nightly.20261214.2`

## Fixed (Ubuntu desktop): Android Desk lag and audio over wireless ADB

- Updated `deskLaunch` in `apps/desktop/src/main/engines.ts` to cap wireless ADB (`serial` with `:`) video bitrate to 5–6 Mbps and pass `--audio-buffer=80 --audio-bit-rate=64K` while keeping full resolution.

# MeshDrop v0.13.3-nightly.20261214.2 (local nightly)

Tag: `nightly-0.13.3-nightly.20261214.2` · Base: `nightly-0.13.3-nightly.20261213.26`

## Fixed (Ubuntu desktop): phone sound dropouts and latency

- Updated `Jitter` in `apps/desktop/native/helper/src/sound_sink.rs` with adaptive linear-interpolation rate matching (-0.8% slow / +2.0% fast catch-up above `target + 30 ms`), half-target fast resume with 5 ms fade-in instead of hard-muting for a full `target` on underruns, and tighter bounds (`START_MS=100`, `CEIL_MS=300`, `SLACK_MS=150`).
- Verified: all 3 `sound_sink` Rust unit tests pass (`cargo test sound_sink`).

# MeshDrop v0.13.3-nightly.20261213.26 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.26` · Base: `nightly-0.13.3-nightly.20261213.25`

## Improved (Ubuntu desktop): phone files through the WebDAV address

| Component | .25 | Now |
| --- | --- | --- |
| `fsdav.ts` download (`#get`) | one 512 KB piece asked, awaited, then the next | `DAV_WINDOW` = 4 pieces requested ahead, written in order |
| `fsdav.ts` upload (`#put`) | one 160 KB piece at a time | up to 4 pieces in flight; the first (offset 0) alone, the last (`done`) after all others |

- Not converted to Rust. The bridge is a `127.0.0.1` front for the mesh link: the bytes still go through the controller, so Rust there would gain almost nothing. The slowness was one round trip of the link per piece, and the fix is in TypeScript.
- Tested on the PC with a link simulated at 20 to 60 ms per request, answers out of order, 4.7 MB: download 515 ms -> 190 ms (2.7x), upload 1315 ms -> 406 ms (3.2x). Whole-file and range downloads and the upload are byte-identical to the source. `fsdav` and `fsshare` tests: all pass.
- Not tested: on a real phone over Wi-Fi. The phone is unchanged from `.25`.
- Files: `apps/desktop/src/main/fsdav.ts`, `apps/desktop/test/fsdav.test.ts` (new slow-link test).

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 97), `apps/browser-extension/manifest.json` (0.13.3.26).

# MeshDrop v0.13.3-nightly.20261213.25 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.25` · Base: `nightly-0.13.3-nightly.20261213.24`

## Replaced with Rust (Android): scrypt for link passwords

| Component | .24 | Now |
| --- | --- | --- |
| scrypt (RFC 7914), link password records (`MemberLinks`, N = 2^15, r = 8) | `engine/.../util/Scrypt.java` | `rust-core/src/scrypt.rs`, JNI `NativeEngine.nativeScrypt`, installed by `AndroidPlatform` through `Scrypt.useFast` |

- The Java code stays as the fallback (library missing, or Rust refuses the parameters).
- Same key as Java: both give `d09c3873…829d` for the same password and salt. Both RFC 7914 test vectors pass. On the PC, Java 162 ms, Rust 52 ms (the phone gap is expected to be larger).
- Files: `apps/android/rust-core/src/scrypt.rs` (new), `rust-core/src/lib.rs`, `rust-core/Cargo.toml` (`hmac`), `engine/.../util/Scrypt.java` (`useFast`), `NativeEngine.java`, `AndroidPlatform.java`.

## Tested

- RFC 7914 vectors and a Java/Rust comparison on the PC. `cargo check --target aarch64-linux-android` passes.
- Not tested on the phone: needs the new APK (create or join a link with a password).

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 96), `apps/browser-extension/manifest.json` (0.13.3.25). The PC is unchanged from `.23`.

# MeshDrop v0.13.3-nightly.20261213.24 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.24` · Base: `nightly-0.13.3-nightly.20261213.23`

## Replaced with Rust (Android): scan to PDF (first piece of the engine port)

| Component | .23 | Now |
| --- | --- | --- |
| One JPEG photo -> one-page PDF ("phone as scanner") | `engine/.../util/JpegPdf.java` | `rust-core/src/pdf.rs`, JNI `NativeEngine.nativeJpegToPdf`; `Pickers` calls `NativeEngine.jpegToPdf` |

- The Java `JpegPdf` stays as the fallback (library missing, or the JPEG refused). It is also still the code the engine unit tests use.
- Output is byte-for-byte the same as the Java one: compared on a test JPEG (10,179 bytes, identical).
- Files: `apps/android/rust-core/src/pdf.rs` (new), `rust-core/src/lib.rs`, `apps/android/app/src/main/java/io/github/hafijbge/meshdrop/NativeEngine.java`, `Pickers.java`.

## Tested

- Rust unit test passes (size read, A4 page, every xref offset right). `cargo check --target aarch64-linux-android` passes.
- Not tested on the phone: a real scan with the new APK.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 95), `apps/browser-extension/manifest.json` (0.13.3.24). The PC is unchanged from `.23`.

# MeshDrop v0.13.3-nightly.20261213.23 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.23` · Base: `nightly-0.13.3-nightly.20261213.22`

## Replaced with Rust (Ubuntu desktop): phone music polling

| Component | .22 | Now |
| --- | --- | --- |
| Every 2.5 s: list adb phones, ask each for its playback, parse it | `PhoneMedia.readSessions` + `parsePhoneSession` in `phone-media.ts` | `meshdrop-helper phone-sessions` (Rust; each phone asked in its own thread; same shell script and rules, including the title of a video whose session is stopped) |

- The TypeScript path stays as the fallback if the helper is missing or fails. The play/pause/next keys and the MPRIS player were already Rust or unchanged.
- Files: `apps/desktop/native/helper/src/phone_sessions.rs` (new), `src/main.rs`, `apps/desktop/src/main/phone-media.ts` (`setPhoneSessionsHelper`), `apps/desktop/src/main/main.ts`.
- Not ported (still TypeScript): the wireless-ADB reconnect loop (`wifi-adb.ts`). Its discovery step is already Rust; the rest is timers and `adb` calls with little to gain.

## Tested

- Rust unit tests: 17 pass (2 new: playing with commas in the title; sound while the session says stopped).
- Live on the phone (TECNO LG7n): returned the YouTube video's real title, "Playing", the right actions.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 94), `apps/browser-extension/manifest.json` (0.13.3.23). The phone is unchanged from `.21`.

# MeshDrop v0.13.3-nightly.20261213.22 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.22` · Base: `nightly-0.13.3-nightly.20261213.21`

## Fixed (Ubuntu desktop): video title missing

| Component | .21 | Now |
| --- | --- | --- |
| `parsePhoneSession` fallback (`phone-media.ts`) | "Playing in YouTube" | the title and channel from that app's own media session (stopped sessions keep the current metadata), "Playing in <App>" only when it has none |

- Test: `apps/desktop/test/phone-media.test.ts` (new case with a stopped session that has a title). Not tested in the installed app.
- Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 93), `apps/browser-extension/manifest.json` (0.13.3.22). The phone is unchanged from `.21`.

# MeshDrop v0.13.3-nightly.20261213.21 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.21` · Base: `nightly-0.13.3-nightly.20261213.20`

## Fixed (Android): sound breaks up when another app is opened

| Component | .20 | Now |
| --- | --- | --- |
| Sound and mic capture threads (`MediaCast.sound`, `MediaCast.mic`) | normal thread priority | `THREAD_PRIORITY_URGENT_AUDIO` |

- Cause: with MeshDrop in the background, the capture and Opus encoding thread got less CPU and fell behind. The `.19` stats showed the gaps climbing from 6 to 21 while the stream was otherwise steady at real time.
- Files: `apps/android/app/src/main/java/io/github/hafijbge/meshdrop/MediaCast.java`.

Not tested: needs the new APK.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 92), `apps/browser-extension/manifest.json` (0.13.3.21). No deb for this nightly: the PC side is unchanged from `.20`.

# MeshDrop v0.13.3-nightly.20261213.20 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.20` · Base: `nightly-0.13.3-nightly.20261213.19`

## Fixed (Ubuntu desktop): phone music missed a playing video

| Component | .19 | Now |
| --- | --- | --- |
| Phone playback poll (`phone-media.ts`) | `dumpsys media_session` only: playing = an active session in a play state | one adb shell call (`POLL_SCRIPT`): the sessions, then each app with media sound started now (`dumpsys audio`, pid → package via `/proc/PID/cmdline`) |

- Cause: YouTube (`app.morphe.android.youtube`) played a video with its session left at `state=1` (stopped) and `active=false`. MeshDrop saw nothing: the Phone music card said "Play something…", there was no MPRIS player, so the Fusion Desk taskbar showed nothing.
- Now, when no session says it is playing but an app's media sound is playing, that app shows as "Playing in <App>". Its media keys work (they reach the media-button session); the session's stale title is not shown. MeshDrop's own sound is ignored.
- Files: `apps/desktop/src/main/phone-media.ts` (`POLL_SCRIPT`, `AUDIO_MARK`, `appName`, `parsePhoneSession`), `apps/desktop/test/phone-media.test.ts`.

## Fixed (Ubuntu desktop): Android Desk icons stayed letters

| Component | .19 | Now |
| --- | --- | --- |
| Icon loading (`AndroidDesk.tsx` `loadApps`) | every missing icon in one request (~25 s), shown only if the page had not changed meanwhile | batches of 40, each shown as it arrives |

- The icons were fetched (112 in `~/.cache/android-desk/icons`) but the grid kept the letters.
- Files: `apps/desktop/src/renderer/components/AndroidDesk.tsx`.

## Tested

- phone-media tests: 4 pass (new: sound playing with a stopped session; the app's own sound ignored).
- `POLL_SCRIPT` on the phone (TECNO LG7n, Android 12) while YouTube played: "Playing in YouTube".
- tsc passes.

Not tested: the icon grid and the taskbar in the installed app.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 91), `apps/browser-extension/manifest.json` (0.13.3.20).

# MeshDrop v0.13.3-nightly.20261213.19 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.19` · Base: `nightly-0.13.3-nightly.20261213.18`

## Fixed (Android): phone sound and microphone starved on Wi-Fi

| Component | .18 | Now |
| --- | --- | --- |
| Phone sound → PC over Wi-Fi | raw PCM, 1536 kbit/s | Opus RTP, 128 kbit/s (or the Settings value if higher), as over Bluetooth |
| Phone microphone → PC over Wi-Fi | raw PCM, 768 kbit/s | Opus RTP, 64 kbit/s |

- Cause: the `.18` stats file showed the PC got 11.1 s of sound in 16 s (about 70% of real time), so every buffer ran dry: 29 gaps, the target pinned at 400 ms. The phone's measured throughput to the PC was 3.9 Mbit/s (RSSI −71), and the webcam's JPEG stream was using most of it.
- Opus over Wi-Fi does not drop frames: only a Bluetooth link has the backlog check. If the phone's Opus encoder fails, raw PCM is used as before.
- The PC needs no change: it already decodes Opus uploads by content type (`audio/opus-rtp`, `opusdec`).
- Files: `apps/android/engine/src/main/java/io/github/hafijbge/meshdrop/engine/app/AppController.java` (`streamStart`).

## Tested

- `:engine:compileJava` passes. The phone has `c2.android.opus.encoder`.

Not tested: sound with the new APK.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 90), `apps/browser-extension/manifest.json` (0.13.3.19).

# MeshDrop v0.13.3-nightly.20261213.18 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.18` · Base: `nightly-0.13.3-nightly.20261213.17`

## Fixed (Ubuntu desktop): phone sound still choppy on the PC

| Component | .17 | Now |
| --- | --- | --- |
| Jitter buffer in `meshdrop-helper sound-sink` | fixed 80 ms target, 250 ms cap | adaptive target: starts at 120 ms, +40 ms after each gap (up to 400 ms), −40 ms after 20 s without one (down to 60 ms); cap = target + 200 ms |

- Cause: the phone's ping to this PC measured 2–78 ms (35 ms average). Over TCP that gives bursts of 100–300 ms. The fixed 80 ms ran dry on each burst and refilled with silence. PipeWire counts no error for that silence, so pw-top showed 0 while the sound still broke up.
- New: every 2 s the sink writes `target_ms buffered_ms gaps dropped_ms received_ms` to `$XDG_RUNTIME_DIR/meshdrop-sound.stats`, so the buffer can be checked live.
- Files: `apps/desktop/native/helper/src/sound_sink.rs`.

## Tested

- Rust unit tests: 15 pass (fill, a gap raises the target, the delay cap, the target settling after 20 s).

Not tested: real phone sound in the installed app (the stats file shows it once installed).

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 89), `apps/browser-extension/manifest.json` (0.13.3.18).

# MeshDrop v0.13.3-nightly.20261213.17 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.17` · Base: `nightly-0.13.3-nightly.20261213.16`

## Replaced with Rust (Ubuntu desktop): phone sound on the PC speakers

| Component | .16 | Now |
| --- | --- | --- |
| Phone sound → PC speakers (`meshdrop-sound` node) | `pw-cat --latency 20ms` | `meshdrop-helper sound-sink` (Rust, PipeWire stream with a jitter buffer) |

- Cause of the choppy sound: sound over Wi-Fi arrives in bursts. pw-cat played only what had arrived, so each late packet was an underrun (pw-top showed 922 errors on `meshdrop-sound` in one session).
- Now playback starts once 80 ms is buffered. After a gap it refills to 80 ms rather than stuttering packet by packet. Beyond 250 ms it drops the oldest sound, so the delay stays short.
- pw-cat stays as the fallback without the helper.
- Files: `apps/desktop/native/helper/src/sound_sink.rs` (new), `src/main.rs`, `Cargo.toml` (pipewire feature `v0_3_49` for the requested buffer size), `apps/desktop/src/main/remote.ts` (`speakerSink`).

## Tested

- Rust unit tests: 15 pass (fill, play, refill, delay cap).
- The same bursty feed (8 s, 5–70 ms gaps) played at once through both: pw-cat 29 underruns, the Rust sink 0 errors and 0 refills.

Not tested: real phone sound in the installed app.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 88), `apps/browser-extension/manifest.json` (0.13.3.17).

# MeshDrop v0.13.3-nightly.20261213.16 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.16` · Base: `nightly-0.13.3-nightly.20261213.15`

## Replaced with Rust (Ubuntu desktop): Android Desk's adb side

| Operation | .15 | Now |
| --- | --- | --- |
| App list (`scrcpy --list-apps`, else `pm list packages -3`) | `engines.ts` `readDeskApps`, `parseListApps`, `prettyPkg` | `meshdrop-helper android-desk apps` |
| App icons (push the dumper, read its stream, cache PNGs) | `engines.ts` `deskIcons`, `parseIconStream` | `meshdrop-helper android-desk icons` (writes `~/.cache/android-desk/icons/PKG.png`) |
| Back/Home/Recents keys | `deskKey` | `android-desk key` |
| An app's launcher activity | `launcherOf` | `android-desk launcher` |
| Open an app on a window's display | `am start` in `openGroupedApp` | `android-desk open` |
| Close an app | `stopDeskPackage` | `android-desk stop` |

- Every argument is checked in Rust before it reaches adb (package names, serial, component, numbers). Every adb call has a time limit.
- The TypeScript path stays as the fallback when the helper is missing.
- Still TypeScript: the scrcpy window processes (start, turn, close), App Group state and the dock catalog, all tied to Electron.
- Files: `apps/desktop/native/helper/src/android_desk.rs` (new), `src/main.rs`, `apps/desktop/src/main/engines.ts` (`setDeskHelper`, `viaHelper`), `apps/desktop/src/main/main.ts`.

## Fixed (Ubuntu desktop): app icons in Android Desk

- The app grid showed letters only. Icons needed an `icon_dumper.dex` that MeshDrop never shipped; it came only from a separate Android Desk app's cache.
- New: `apps/desktop/native/icon-dumper/IconDumper.java`, built to `icon_dumper.dex` (committed, 4 KB) and shipped in `engines/android-desk/`. It runs on the phone as the shell user and reads each app's icon from the app's own resources at 480 dpi (320, then the default, when an app has none at that size).
- `scripts/build-icon-dumper.sh` (new, called by `build-deb.sh` and `build-linux.sh`) compiles it with the Android SDK when one is present, else ships the committed dex.

## Tested

- Rust unit tests: 13 pass (package and serial checks, names, `--list-apps` lines, icon stream).
- Against the phone (TECNO LG7n, Android 12): 113 apps with real names, 112 icons in 25 s the first time (cached after that), Settings/Brave/Gmail/WhatsApp icons correct, launcher resolved for Brave, a bad package name refused before adb.

Not tested: the Android Desk window in the installed app.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 87), `apps/browser-extension/manifest.json` (0.13.3.16).

# MeshDrop v0.13.3-nightly.20261213.15 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.15` · Base: `nightly-0.13.3-nightly.20261213.14`

## New (phone app): webcam controls on the phone

- The phone's Phone as webcam page has a "Webcam on <PC>" card: Start/Stop, Back/Front, Rotate, Mirror, plus a Live pill. These are the same controls as the PC page.
- The PC answers a new app message, `{kind: "webcam", set?: {on, camera, rotate, mirror}}`, with its current webcam settings. The phone asks every 3 s while the page is open.
- Who may: the phone that is (or becomes) the webcam, unless another phone's camera is on. A phone allowed to control the PC always may. An older PC answers 400 and the card says to update it.
- Files: `apps/desktop/src/main/controller.ts` (`#onApp` case `webcam`), `apps/desktop/src/renderer/components/Webcam.tsx` (`WebcamPhone`), `apps/desktop/src/renderer/pages/Remote.tsx`.

## New (phone app): New/Modified tags on the phone

- Page changes now say where they show (`on: 'pc' | 'phone'`, default PC). The phone app shows tags and notes only for phone changes, the PC only for PC ones.
- A nightly with no page changes no longer hides the tags: the newest entry at or before the installed version is used.
- File: `apps/desktop/src/renderer/components/ReleaseNotes.tsx` (`changesFor`, `atOrBefore`).

## Fixed (desktop): phone music Play/Pause/Next/Previous

- `adb shell cmd media_session dispatch` fails on newer Android ("packageName may not be empty"). The PC now sends media key events (`input keyevent` 126/127/85/87/88/86), which reach the same active player. The taskbar (MPRIS) uses the same path.
- Files: `apps/desktop/src/main/phone-media.ts`, `apps/desktop/test/phone-media.test.ts`.

## Fixed (desktop): Back/Home/Recents in Android Desk mirror windows

- Mirror windows now run MeshDrop's scrcpy with its toolbar in a new `mirror` mode: the rail with Back, Home and Recents only, no turn or close-app buttons. Keys go to the phone's own screen.
- Files: `apps/desktop/native/android-desk-toolbar/meshdrop_toolbar.c` (`mirrored`), `apps/desktop/src/main/engines.ts` (`deskLaunch`, `useDeskToolbar`). `meshdrop-scrcpy` was rebuilt from the pinned scrcpy 3.3.4 source.
- `scripts/build-android-desk-toolbar.sh`: no longer deletes `scrcpy-server` when it is given by a relative path.

## Tested

- `phone-media.test.ts` passes. Desktop tests: 173/185; the 9 i18n failures were there before, and the 3 cliphelper ones fail only under full-suite load (13/13 alone).
- A media key event reached the phone (rc 0).
- Mirror window: `meshdrop-scrcpy` with `MESHDROP_TOOLBAR=mirror` ran against the phone with no errors.

Not tested: the toolbar's look, the phone webcam card on the phone, the phone tags.

Version: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 86), `apps/browser-extension/manifest.json` (0.13.3.15).

# MeshDrop v0.13.3-nightly.20261213.14 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.14` · Base: `nightly-0.13.3-nightly.20261213.13`

## Fixed (Ubuntu desktop): phone camera still lagged in camera apps

- Cause: the Rust PipeWire camera offered a fixed 30 frames a second (a 0–60 range, 30 by default). Apps took 30, the phone sends about 25 (fewer in the dark), and they fell behind waiting for frames that never came.
- Now it offers a variable rate (`0/1`), as GStreamer's `pipewiresink` did in 0.13.2. All other node properties already matched GStreamer's (compared with `pw-dump`).
- Check: `pipewiresrc ! fakesink sync=true` negotiates `framerate=0/1` and gets every frame of a 25 fps source.
- File: `apps/desktop/native/helper/src/pw_camera.rs` (`format`).

Not tested: GNOME Camera itself.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 85), `apps/browser-extension/manifest.json` (0.13.3.14).

# MeshDrop v0.13.3-nightly.20261213.13 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.13` · Base: `nightly-0.13.3-nightly.20261213.12`

## Fixed (Ubuntu desktop): phone camera lag in camera apps

- Cause: the PipeWire camera from .11 sent frames without a timestamp. Apps that pace frames by time (GNOME Camera, anything GStreamer-based) got every frame stamped `0.006 s` and showed them late or in bursts.
- Now each buffer carries a header with its time (`CLOCK_MONOTONIC`) and number, as GStreamer's `pipewiresink` did.
- Check: through `pipewiresrc ! fakesink sync=true`, .12 gave the same pts on every frame. The new build gives rising pts at the same 32 frames a second.
- File: `apps/desktop/native/helper/src/pw_camera.rs` (`header_meta`; `process` writes the raw buffer).

## Improved (desktop): close button on page change notes

- The New/Modified note at the top of a changed page has a ✕. Closed, it stays closed until a later nightly changes that page again (kept per page in local storage).
- Files: `apps/desktop/src/renderer/components/ReleaseNotes.tsx` (`PageChanges`), `apps/desktop/src/renderer/styles.css` (`.page-changes-close`).

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 84), `apps/browser-extension/manifest.json` (0.13.3.13).

# MeshDrop v0.13.3-nightly.20261213.12 (local nightly)

Tag:  · Base: 

## Improved (desktop): page change notes show only the latest change

- The New/Modified note on a page (and its tag in the sidebar) now lists only the newest nightly that changed that page, not every nightly since .5.
- What's new still lists every release.
- File:  ().

Version only: ,  (versionCode 83),  (0.13.3.12).

# MeshDrop v0.13.3-nightly.20261213.11 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.11` · Base: `nightly-0.13.3-nightly.20261213.10`

## Replaced with Rust (Ubuntu desktop): the PC side of Phone as webcam, GStreamer removed

| Part | .10 | Now |
| --- | --- | --- |
| JPEG decode | GStreamer `jpegdec` | `zune-jpeg` (SIMD), decoded straight to YCbCr |
| Rotate, mirror, YUYV | `videoflip` + `videoconvert` | one table-driven pass, 4 threads (`rayon`) |
| PipeWire camera "<phone> camera (MeshDrop)" | `pipewiresink` | `pipewire` crate: a Video/Source node (`pw_camera.rs`) |
| V4L2 "MeshDrop camera" | `v4l2sink` | Rust writer (since .5) |

- The output size is chosen at the first frame. A later frame of another shape (the other lens) is fitted into it with black bars, so apps watching do not stall on a size change.
- GStreamer (`gst-launch-1.0`) is only a fallback when the helper is missing.
- New runtime need: `libpipewire-0.3` (part of every Ubuntu desktop since 22.04).
- Files: `apps/desktop/native/helper/src/camera_sink.rs`, `src/pw_camera.rs` (new), `Cargo.toml`/`Cargo.lock` (zune-jpeg, rayon, pipewire), `apps/desktop/src/main/remote.ts` (`cameraSink`, `helperCameraArgs`).

## Fixed (Ubuntu desktop): two-finger scroll from the phone touchpad

- `meshdrop-helper remote-input` sent "finish" with every scroll event. GTK apps took that as a scroll that ended before it moved and ignored it.
- Now a scroll is a run of events closed by one "finish" 120 ms after the last one, as a real touchpad does.
- File: `apps/desktop/native/helper/src/remote_input.rs`.

## Fixed (Ubuntu desktop): Test preview after a switch

- The preview opens the camera again when the picture stops for 2 s, the camera ends, or opening fails.
- File: `apps/desktop/src/renderer/components/Webcam.tsx` (`CameraTest`).

## Tested

- Rust unit tests: 10 pass (render: turn, mirror, fit, colours; JPEG to YCbCr; splitter; arguments).
- PipeWire camera: a test pattern appeared as a Video/Source node, and `pipewiresrc` read a correct picture (turned 90°, colours right).
- CPU: 1280x720 at 30 fps, turned 90°, used about 31% of one core (92% before the table-driven pass).
- Scroll: a GTK 4 window got 0 events from .10 and 30 from .11. Chromium got wheel events from both.
- Preview: Chromium (Electron 42) reads "MeshDrop camera" at 29 fps.

Not tested: a real call app on the new PipeWire node, and two-finger scrolling from the phone itself.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 82), `apps/browser-extension/manifest.json` (0.13.3.11).

# MeshDrop v0.13.3-nightly.20261213.10 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.10` · Base: `nightly-0.13.3-nightly.20261213.9`

## Reverted to non-Rust (Ubuntu desktop): the PC side of Phone as webcam

| Feature | .5 to .9 | Now |
| --- | --- | --- |
| Turning the phone's JPEG frames into a webcam on the PC | `meshdrop-helper camera-sink` (Rust, V4L2 loopback only) | `gst-launch-1.0` (GStreamer, as in 0.13.2), feeding both the PipeWire camera and the V4L2 loopback |

Why:
- The Rust sink fed only /dev/video0. GStreamer also creates the PipeWire camera "<phone> camera (MeshDrop)", the second camera that call apps could switch to. That switch disappeared in .5.
- The Rust sink decodes and converts every frame on one CPU core, so the picture lagged. GStreamer decodes faster.

The Rust sink stays as a fallback when `gst-launch-1.0` is not installed.

Still in Rust: the phone side of the camera and microphone (.7), and every other helper from .5 and .6.

File: `apps/desktop/src/main/remote.ts` (`cameraSink`, `hasGst`).

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 81), `apps/browser-extension/manifest.json` (0.13.3.10).

# MeshDrop v0.13.3-nightly.20261213.9 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.9` · Base: `nightly-0.13.3-nightly.20261213.8`

## New (Ubuntu desktop): Test preview on Phone as webcam

- A **Test preview** switch on the Phone as webcam page opens "MeshDrop camera" inside MeshDrop, the way a call app would.
- It shows the picture, its size and how many frames a second arrive, in red when none arrive.
- Files: `apps/desktop/src/renderer/components/Webcam.tsx` (`CameraTest`), `apps/desktop/src/renderer/styles.css`.
- The Phone as webcam page and the sidebar show a red **New** tag for it.

Found while testing: a black picture had a dark scene behind it, not a broken stream. The phone sent its Back camera at about 25 frames a second, but the scene was dark (average brightness 36 of 235). Back and Front are chosen in MeshDrop. The call app sees one camera, "MeshDrop camera", so it shows no switch.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 80), `apps/browser-extension/manifest.json` (0.13.3.9). Android code is the same as .7.

# MeshDrop v0.13.3-nightly.20261213.8 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.8` · Base: `nightly-0.13.3-nightly.20261213.7`

## Fixed (Ubuntu desktop): Phone as webcam stopped after rotating or switching camera

Cause: the Rust camera sink from build .5 (`meshdrop-helper camera-sink`) set the virtual camera's size once and quit when the device refused a new size ("the camera device refused 720x1280: Invalid argument"). v4l2loopback refuses a new size while the last writer is still closing, or while an app (Zoom, Meet, Brave, OBS) is watching. Old sinks could also stay running and fight over /dev/video0. Four were seen at once.

Fix, in `apps/desktop/native/helper/src/camera_sink.rs`:
- One writer per device. A new camera sink stops the older one (pid file `/run/user/1000/meshdrop-camera-sink-<device>.pid`, SIGTERM, then SIGKILL after 1.5 s).
- It retries the size change for 2 seconds.
- If the size stays locked, the picture is fitted into the size the device has, with black bars, instead of the sink quitting.

Tested:
- 9 Rust unit tests pass, including fitting a tall picture into a wide locked size.
- A second sink stopped the first.
- The installed app's camera fed /dev/video0 again (720×1280, rotate 270).

What's new and the Phone as webcam page note describe this fix.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 79), `apps/browser-extension/manifest.json` (0.13.3.8). Android code is the same as .7.

# MeshDrop v0.13.3-nightly.20261213.7 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.7` · Base: `nightly-0.13.3-nightly.20261213.6`

## Moved to Rust in this build (Android app)

| Feature | Before | Now |
| --- | --- | --- |
| Phone as webcam: the phone camera (JPEG frames, 1280×720, quality 70, front or back) | Java Camera2 + ImageReader in `MediaCast.java` | Rust, NDK Camera2 + AImageReader, in `rust-core/src/media.rs` (`libmeshdrop_native.so`) |
| Phone as webcam: the phone microphone (48 kHz mono, voice-communication input) | Java `AudioRecord` in `MediaCast.java` | Rust, AAudio, in `rust-core/src/media.rs` |

Java still handles the permission requests, the foreground service and the stream to the PC. It asks Rust for each frame and each block of samples. If the native library is missing it, the Java capture code runs instead. Logcat tag `MeshDropCast` says which one ran (`camera: rust` or `camera: java`).

Files changed:
- New: `apps/android/rust-core/src/media.rs`.
- `apps/android/rust-core/src/lib.rs`, `Cargo.toml` and `Cargo.lock`: the media module, plus the `ndk` and `ndk-sys` crates.
- `apps/android/app/src/main/jniLibs/arm64-v8a/libmeshdrop_native.so`: rebuilt. It now links `libcamera2ndk`, `libmediandk` and `libaaudio`.
- `apps/android/app/src/main/java/io/github/hafijbge/meshdrop/NativeEngine.java`: six new native methods.
- `apps/android/app/src/main/java/io/github/hafijbge/meshdrop/MediaCast.java`: the camera and the microphone use Rust first.

## New in the app: New and Modified tags

- A page changed in the nightly line shows a tag in the sidebar and next to its title: red **New** or blue **Modified**. The page also shows a note saying exactly what changed and in which build.
- The tags cover the installed nightly and the nightlies before it, back to `.5`, for 3 days after the first launch of the installed version.
- Tagged now: Phone as webcam (.5, .7), Home (phone music, .5), Phone apps & screen (wireless ADB, .5), Remote control & find (.6), Devices (Bluetooth, .6), Shared mouse & keyboard (.6).
- The yellow New tag is now red, as the What's new rules ask.
- Files: `apps/desktop/src/renderer/components/ReleaseNotes.tsx` (`pageChanges`, `PageStamp`, `PageChanges`), `App.tsx` (sidebar and page head), `pages/Home.tsx` (Phone music card), `styles.css`.

Tested:
- The native library cross-compiles for arm64. It exports the six new JNI functions and links only system libraries that Android 10+ has.
- The Android Java code compiles. The desktop typecheck passes.

Not tested yet: the Rust camera and microphone on the phone. Check them after installing: start Phone as webcam from the PC, then run `adb logcat -s MeshDropCast`.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 78), `apps/browser-extension/manifest.json` (0.13.3.7).

# MeshDrop v0.13.3-nightly.20261213.6 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.6` · Base: `nightly-0.13.3-nightly.20261213.5`

## Moved to Rust in this build (Ubuntu desktop)

The last three Python helpers are now subcommands of the Rust program **meshdrop-helper** (`apps/desktop/native/helper`). Each one keeps the old helper's input and output exactly. The Python script stays as a fallback when the binary is missing.

| Feature | Before | Now |
| --- | --- | --- |
| Control this PC from the phone (remote mouse and keyboard, through GNOME's RemoteDesktop portal) | `meshdrop-input.py` (Python) | `meshdrop-helper remote-input` |
| Bluetooth links with phones and PCs (BlueZ RFCOMM profile, bonded list, dial, Bluetooth audio, scanning and busy state) | `meshdrop-bt.py` (Python) | `meshdrop-helper bluetooth` |
| Shared keyboard and mouse (reads /dev/input, virtual pointer through /dev/uinput, edges, switch shortcut) | `meshdrop-evdev.py` (Python) | `meshdrop-helper kvm-capture` |

Files changed:
- New: `apps/desktop/native/helper/src/remote_input.rs`, `src/bluetooth.rs`, `src/kvm_capture.rs`.
- `apps/desktop/native/helper/src/main.rs`: three new subcommands.
- `apps/desktop/src/main/remote.ts`: remote input starts the helper.
- `apps/desktop/src/main/bluetooth.ts`: Bluetooth starts the helper.
- `apps/desktop/src/main/controller.ts`: shared keyboard and mouse starts the helper.
- `apps/desktop/src/main/main.ts`: passes the helper path to all three.
- What's new now lists build .5's three changes one per line.
- Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 77), `apps/browser-extension/manifest.json` (0.13.3.6).

Differences from the Python helpers:
- Shared keyboard and mouse reads GNOME's pointer settings with the `gsettings` command, when the dconf database changes, instead of through PyGObject.
- The `MESHDROP_EVDEV_OPENER` restart path is not ported. The app does not set it.

Tested:
- Rust unit tests: 8 pass, including the kernel ioctl numbers and the shortcut parser.
- Shared keyboard and mouse: a fake uinput mouse drove the Python and Rust helpers the same way. The output was identical: start, edge activation, motion, click, wheel, release.
- Bluetooth: a test build under another UUID, so it could run next to the installed MeshDrop. It registered with BlueZ and reported audio, busy and scanning. Earbuds and headphones were left out of the bonded list. A dial to an unknown device answered "not paired". The profile was removed when stdin closed.
- Remote input: started from the saved portal token without a GNOME prompt, saved the new token, and sent pointer moves without errors.
- Desktop typecheck passes. 176 of 185 desktop tests pass.

Not tested: a real Bluetooth connection with a phone, a real touchpad, or the switch shortcut keys.

Not changed: Android app code.

Known, already in 0.13.2: 9 translation-completeness tests fail (untranslated strings).

# MeshDrop v0.13.3-nightly.20261213.5 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.5` · Base: `nightly-0.13.3-nightly.20261213.4`

## Moved to Rust in this build (Ubuntu desktop)

A new Rust program, **meshdrop-helper** (`apps/desktop/native/helper`), replaces three non-Rust helpers. It keeps each helper's input and output exactly, and the old helper stays as a fallback when the binary is missing.

| Feature | Before | Now |
| --- | --- | --- |
| Phone webcam on the PC ("MeshDrop camera") | `gst-launch-1.0` pipeline (GStreamer) | `meshdrop-helper camera-sink`: decodes the phone's JPEG frames and writes them to the v4l2loopback device. Mirror and Rotate apply. GStreamer is still used when no writable MeshDrop camera device exists. |
| Phone music in GNOME's media controls (MPRIS) | `meshdrop-phone-media.py` (Python) | `meshdrop-helper phone-media` |
| Reconnecting wireless ADB phones (Avahi lookup) | `meshdrop-adb-discovery.py` (Python) | `meshdrop-helper adb-discovery` |

Files changed:
- New: `apps/desktop/native/helper/` (Cargo.toml, Cargo.lock, src/main.rs, src/camera_sink.rs, src/phone_media.rs, src/adb_discovery.rs) and `apps/desktop/scripts/build-helper.sh`.
- `apps/desktop/src/main/remote.ts`: the camera sink uses the helper.
- `apps/desktop/src/main/main.ts`: phone media player and ADB discovery use the helper.
- `apps/desktop/src/main/wifi-adb.ts`: discovery runs the helper.
- `apps/desktop/electron-builder.yml`, `scripts/build-deb.sh`, `scripts/build-linux.sh`: build and ship `meshdrop-helper`.
- `apps/browser-extension/manifest.json` and `apps/desktop/test/handoff.test.ts`: the extension keeps a number-only `version` (0.13.3.5) and carries the nightly string in `version_name`.

Tested:
- Rust unit tests (4): splitting the JPEG stream, including an embedded thumbnail, YUYV conversion, arguments and the ADB name filter.
- Camera: an ffmpeg test pattern through the helper into /dev/video0, captured back at 360×640 with rotate 90 and mirror.
- Media player: on the session bus the properties have the right D-Bus types, PlayPause is forwarded and answered, Stop is refused when the phone does not support it, and the name is released when playback ends.
- ADB discovery: queries Avahi without errors. No phone was announcing wireless debugging, so the result was empty, the same as the Python script.
- Desktop typecheck passes. The media and wireless-ADB tests pass.

Version only: `apps/desktop/package.json`, `apps/android/app/build.gradle` (versionCode 76), release notes in `ReleaseNotes.tsx`.

Not changed: Android app code. Still Python and kept: remote input (meshdrop-input.py), Bluetooth (meshdrop-bt.py), keyboard and mouse sharing (meshdrop-evdev.py).

Known, already in 0.13.2: 9 translation-completeness tests fail (untranslated strings).

# MeshDrop v0.13.3-nightly.20261213.4 (local nightly)

Tag: `nightly-0.13.3-nightly.20261213.4`. Not a release: built locally to test before features move to Rust.

## Nightly

- Built from MeshDrop 0.13.2 (branch codex/phone-media) with every feature. It replaces the Rust-only test nightly 0.13.3-nightly.20261213.3.
- Android versionCode 75, signed with the MeshDrop release key, so it installs over the current app.
- Later nightlies move features to Rust one at a time. Each gets an entry here and a git tag.

# MeshDrop v0.13.2

## Phone sign-in

- Pair an Android phone and approve Ubuntu sign-in with its fingerprint. Your password still works.
- The lock screen opens by itself after you approve on the phone. You do not need to click or press a key on the PC. Turn this on with **Sign in automatically after fingerprint approval**. It takes effect the next time you sign in.
- Fixed: turning on automatic sign-in failed with a permission error.
- Optional: unlock GNOME Keyring with the same approval.

## Android Desk

- Phones on Android 12 and older keep apps running in Android Desk while the phone screen is off, also on battery. Turn on **Keep the phone awake**. The phone's sleep and lock timeouts are restored when the window closes.
- The launcher cards, search, app grid and controls follow MeshDrop's light or dark mode.
- The phone screen can be turned off for app, desktop and mirror modes.

## Phone music and quick settings

- MeshDrop Home shows separate playback controls for each phone and tablet that is playing media.
- On Linux, Fusion Desk's taskbar shows the phone's current track, with play, pause and skip.
- Quick settings controls act on the matching Android device. Screenshot copies the image to the PC clipboard.

## Desktop

- The window title bar follows the selected app theme. Language and theme controls stay clear of it.
- Links point to the renamed repository, Hafij-DEU/MeshDrop.
- The changelog shows the last five updates. The newest one is marked **New** in the changelog and on its sidebar pages.

# MeshDrop v0.13.0

This release brings the native preview work since v0.12.22 to MeshDrop 0.13.0.

## Android Desk and debugging

- Launch apps in **App Group** for one shared window, or use **Standalone** for separate windows. The app picker shows installed app icons and names. Open apps use an icon-only sidebar with Back, Home and Recents.
- The title bar identifies the connected device, offers the other orientation, closes the current app, and can open that app as a standalone window.
- Android Desk uses MeshDrop’s light or dark PC theme and Inter typography. The Android companion can match its theme to the PC during a session.
- Fixed icon loading for large app lists and carried Android Desk navigation into its app window.
- The desktop reuses authorized USB or Wi-Fi debugging connections and rediscovers paired Wi-Fi debugging endpoints after port changes and restarts.
- MeshDrop can remind a paired device to enable Wireless debugging when it finds the device on Wi-Fi, and again when a feature requires it. Initial Android authorization and pairing still take place on the phone.

## Integrated Second screen

- Run the second-screen host inside MeshDrop on Linux and open the built-in receiver in MeshDrop on Android. This includes the Rust host, tablet input, clipboard and file transfer.
- First-time Wi-Fi pairing shows a code on both devices. The PC can reject it, allow it once or allow the device for future sessions.
- Updated the receiver’s overlay and save location. Files sent to the tablet are placed under `Download/MeshDrop/Second screen`.

## Google Drive uploads and Live Sync

- Moved desktop transfer persistence into SQLite and reduced the amount of queue state loaded by the UI. Large queues can resume from saved progress after a restart.
- Folder uploads show scanning, comparison, review and queuing progress. Matching files are skipped and reported as **Already available**.
- Transfer settings apply as they change. The UI shows running workers and large uploads use the new chunk size on the next request.
- Incomplete folder uploads stay in **Uploads**, with **Upload remaining**, **Cancel remaining**, and a permanent **Remove** action. Approved preparation retries on temporary Drive or network failures.
- **Remove** asks for confirmation and clears the transfer records while preserving files already on disk or Google Drive. Missing source folders show a warning.
- Live Sync has separate local and Drive folder pickers, inline creation of a new Drive folder, manual progress and background notifications.
- The Android APK reads Drive responses through APIs available on Android 10 through 12, including transfer verification responses.

## Harbor Files integration

- Pasting local files or folders into the MeshDrop-backed Google Drive mount makes a one-time entry in MeshDrop’s upload queue. Copy keeps the source. Cut removes successfully verified source files.
- In the mount, compatible Harbor Files builds can create folders, copy and move Drive items, and move items to Google Drive Trash. Copying from the mount to a local folder remains available.
- A folder name conflict offers **Merge**, **Keep Numbered** or **Cancel**. Merge preserves differing files with conflicting names by numbering the incoming files.

## Interface and packaging

- The Android Home page keeps **Send file** as the top sharing action, with device actions in the device list.
- **What’s new** shows the current release and the previous four entries. Updated features have more visible **New** badges.
- The Linux package bundles the native Android Desk toolbar, the Second screen host and the Wi-Fi debugging discovery helper.

## Compatibility

- The native Second screen host uses PipeWire and GNOME/Mutter on Linux. Android requires Android 10 or later.
- Android controls first-time debugging authorization. Some phones lock the virtual display when the device itself locks.
- The mounted Drive controls in Harbor Files require Harbor Files 0.5.63 or a compatible integration build.
- The Linux x86_64 installer was built on Ubuntu 26.04.1 LTS. Its bundled Android Desk uses FFmpeg 8 libraries, SDL2 and libusb.
- Use the checksums supplied with the release to verify the downloads.
