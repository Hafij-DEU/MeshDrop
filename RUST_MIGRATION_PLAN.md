# MeshDrop Rust Backend Migration Plan

**Goal:** Keep Electron and the React UI (`apps/desktop/src/renderer/`). Move the desktop main-process backend (`apps/desktop/src/main/`, about 13,100 lines of TypeScript) into the Rust helper (`apps/desktop/native/helper/`, binary `meshdrop-helper`), spread over 3 sessions.

**Pattern for every module:**
- The Rust helper gets a subcommand.
- The TypeScript module becomes a thin client that spawns that subcommand: a one-shot JSON call, or a long-lived process speaking JSON lines.
- The old TypeScript code stays as the fallback when the helper is missing, and is what the existing vitest suites drive with fakes.
- Where a test can, it runs against both implementations (see `test/fsdav.test.ts`).

**Stays in TypeScript:**
- `main.ts` and `preload.ts`: Electron windows, tray, IPC and the context bridge cannot run in Rust in an Electron app.
- `i18n.ts`, `keys.ts`, `debugging-prompts.ts`: UI strings and tables, so Rust gains nothing here.

---

## Already in Rust before this plan
- `gdrive-scan`, `gdrive-hash`, `gdrive-api`, `gdrive-watch`, `gdrive-queue` (`src/gdrive.rs`).
  - `gdrive-queue` and `gdrive-hash` are built but **not wired**: `gdrive.ts` still uses the TypeScript `DriveQueue` and hashing. Session 3 wires them.
- `android-desk`, `bluetooth`, `camera-sink`, `kvm-capture`, `phone-media`, `phone-sessions`, `pw-camera`, `remote-input`, `sound-sink`, `adb-discovery`.

---

## Session 1 — done in `0.13.3-nightly.20261219.1`
- [x] `fsdav.ts` → `meshdrop-helper fsdav` (`src/fsdav.rs`).
  - The WebDAV server, read-ahead and write-behind run in Rust.
  - Device calls go back to Node over JSON lines, because the mesh link is still in `controller.ts`.
- [x] `netman.ts` → `meshdrop-helper netman devices|wifi|host|join|stop|guard` (`src/netman.rs`).
  - The tether guard is a long-lived `netman guard` process.
  - The join password goes over stdin.

## Session 2 — done in `0.13.3-nightly.20261219.2`
- [x] `adpcm.ts` → `meshdrop-helper adpcm-send HOST PORT [--qos]` and `adpcm-encode` (`src/adpcm.rs`).
  - The output is byte-identical to the TypeScript encoder.
  - UDP packets get DSCP 46 when Wi-Fi Voice Priority is on.
- [x] `phonesetup.ts` → `meshdrop-helper phone-setup devices|run` (`src/phone_setup.rs`).
- [x] `wifi-adb.ts` → `meshdrop-helper wifi-adb` (`src/wifi_adb.rs`): the whole reconnect loop and the `adb track-devices` watch.

**Kept in TypeScript, with the reason:**
- `opus.ts`: it only builds gst-launch command lines; GStreamer already does the work natively.
- `udp-audio.ts`: no caller left.
- `liveaudio.ts`: trims a stream in-process, and a process hop would add lag.
- `settings.ts`, `history.ts`, `desktop.ts`: small synchronous files read at startup; a helper process would make them slower.
- `selfupdate.ts`, `cliphelper.ts`, `legacyawake.ts`: they need Electron (`app`, the clipboard, `userData`).
- `addons.ts`: it loads JavaScript transports into the engine.
- `windows.ts`: Windows only, and the helper is Linux only.
- `bluetooth.ts`, `second-screen.ts`, `phone-login.ts`: already in Rust; what remains is loader glue.
- `handoff.ts`: each request is one call into the controller, so a Rust server would only add a hop.

**Moved to Session 3:**
- `kvm.ts` and `remote.ts`: every input event goes through the mesh link in `controller.ts`, so they move with it.

## Session 3 — partly done in `0.13.3-nightly.20261219.3`
- [x] `gdrive.ts` hashing → `meshdrop-helper gdrive-hash [--md5]`.
  - The SHA-256 and MD5 checks for "already on Drive" and download verification now run off Electron's main thread.
  - The results match `sha256sum` and `md5sum`.
- Kept: `gdrive-queue.ts` stays on `node:sqlite`.
  - SQLite is already native code there, and every queue call is synchronous.
  - A helper process would make each call async across the whole of `gdrive.ts`, for no gain.
  - The Rust `gdrive-queue` subcommand stays unused.

**Finding that changes the rest of the plan:**
- `controller.ts`, `engines.ts`, `kvm.ts` and `remote.ts` all sit on `@meshdrop/core` (`packages/core`, about 18,000 lines).
  - It holds the transfer engine (`engine.ts`, 2,931 lines), TLS, mesh join and recovery, the hub client and server, the Bluetooth mux, LocalSend and discovery.
- `apps/android/rust-core` has only JNI helpers (hashing, media, PDF, scrypt), with no transfer protocol to reuse.
- So moving these files means rewriting `@meshdrop/core` in Rust. That is a project of its own, many sessions long, and it must stay wire-compatible with the Android app and the hub.

## Open decision
- [x] Rewrite `@meshdrop/core` in Rust: decided, planned in `CORE_RUST_PLAN.md` (Phases 0 to 7, about 15 sessions).
- [ ] The Google Drive sync engine (plan, conflicts, retries in `gdrive.ts`) as a long-lived `gdrive-sync` process.

## How to continue
In a new session, say:
> **"Test Rust↔Android (Phases 2 to 4), then do Phase 4 session 2 (the hub server) of `CORE_RUST_PLAN.md`"**
