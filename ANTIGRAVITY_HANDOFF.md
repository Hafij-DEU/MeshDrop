# MeshDrop: handoff for the rest of the Rust port

## The command to paste into Antigravity

> Read `ANTIGRAVITY_HANDOFF.md`, `CORE_RUST_PLAN.md` and `RUST_MIGRATION_PLAN.md` in this repository first. Then do the work in section 3 of the handoff, in order, one task at a time. After each task, run the tests in section 4 for that task and compare the results with the expected results in section 5. Follow every rule in section 2. Ask me before every commit, push, release, and before deleting any code. Before each version bump, add its "What's new" entry first.

---

## 1. Where things stand (2026-12-20, branch `nightly`)

- **The Rust engine** is in `packages/core-rs` (crate `meshdrop-core`). It is about 40 modules and covers all of `packages/core` (TypeScript): transfers, pairing, the mesh and hub, relays, guests, internet links, watch parties, LocalSend, reach, add-ons, Bluetooth and folder sync.
- **The desktop app uses it by default** since nightly `0.13.3-nightly.20261220.1`.
  - It loads as a Node-API addon: `apps/desktop/build/core/meshdrop_core.node`, packaged at `resources/core/meshdrop_core.node`.
  - The engine is picked in `packages/core/src/engine-select.ts`. Rust is used when the addon loads. `MESHDROP_ENGINE=ts` forces TypeScript, and `MESHDROP_ENGINE=rust` forces Rust.
  - `packages/core/src/rust-engine.ts` is the JS class with the same members as the TS `Engine`. It calls the addon's JSON operations (`engineCreate`, `engineCall`) and receives events.
- **The `meshdrop` command is a Rust binary** since nightly `0.13.3-nightly.20261220.2`.
  - The source is `packages/core-rs/src/bin/meshdrop.rs`, packaged at `resources/core/meshdrop`.
  - `/usr/bin/meshdrop` points to `apps/desktop/build/meshdrop`, which runs that binary. It falls back to `cli.cjs` under Electron when `MESHDROP_ENGINE=ts` is set or the binary is missing.
- **The Android app still runs its own Java engine** (`apps/android/engine`). The user decided Android switches to Rust in one step at the end, through one engine-level JNI API, and not one module at a time.
  - `packages/core-rs/src/jni_api.rs` already exports `Java_io_github_hafijbge_meshdrop_engine_rust_RustCore_call`.
  - On the Java side, `apps/android/engine/src/main/java/io/github/hafijbge/meshdrop/engine/rust/RustCore.java` is the entry point.
- **Windows** has no Rust addon build yet, so Windows falls back to the TypeScript engine on its own.
- **Nothing is committed** since commit `f4a2460`. About 70 files changed: all of the Phase 6 work, the switch, the Rust CLI and both nightlies.
- **Latest package:** `apps/desktop/dist-deb/meshdrop_0.13.3-nightly.20261220.2_amd64.deb`, also copied to `/mnt/BA8EBF6B8EBF1EB7/Software (self)/Ubuntu DEB/`.
- **The detailed history** is in `CORE_RUST_PLAN.md`, in the "Status after ..." sections.

## 2. Rules (from the owner; do not break them)

1. **Never commit, push or release without asking first.**
   - Commit as the owner: `git -c user.name=Hafij-DEU -c user.email=343168028+Hafij-DEU@users.noreply.github.com commit ...`.
   - The repository sits on an NTFS disk, so git may need `-c safe.directory=*`.
2. **The first task is the commit.** Ask to commit the current uncommitted work as a baseline before you change anything.
3. **Every app shows "What's new".** This applies to every version bump.
   - Add the release entry **first**, in `apps/desktop/src/renderer/components/ReleaseNotes.tsx`. Add one entry to `pageChanges` (it may be `changes: []`) and one to `releases`, with items labelled `New`, `Improved`, `Fixed` or `Removed`.
   - Add the same entry at the top of `CHANGELOG.md`.
   - Bump `apps/desktop/package.json`. Nightly versions look like `0.13.3-nightly.YYYYMMDD.N`.
   - The lines must describe what changed **for the user**, not commit messages.
   - Never ship a version without its entry.
   - Android has its own What's new, kept the same way. Any Android version bump needs an entry there too.
4. **The wire protocol must not change.** `docs/protocol.md` (v1) is the contract.
   - Rust must stay compatible with the TypeScript engine, the Java engine and the hub.
   - Test vectors are in `protocol/vectors/`.
5. **Keep the TypeScript engine** as a fallback. Delete it only after Rust has been the default for 2 weeks of nightlies with no interop bug, **and** the owner says yes.
6. **Do not stop the owner's running MeshDrop desktop app.** It holds ports 53317, 53319 and 53320. Stop only processes you started. Run tests that need those ports in the network namespace (section 4).
7. **Edit files with a script or an editor tool, not `sed -i`.** `sed -i` is unreliable on this NTFS disk.
8. **Privacy:** never put the owner's e-mail or personal data into requests to outside services.
9. **Docs and comments** are written in plain, complete sentences. Update the "Status after ..." section and the "How to continue" line of `CORE_RUST_PLAN.md` after each task.

## 3. The work, in order

### Task 1: commit the baseline (ask first)
- Run `git status` and show the owner the list of files.
- Propose one commit, for example: "Rust engine by default, Rust meshdrop CLI (nightlies 20261220.1 and .2)".
- Commit only after the owner says yes. Do not push unless asked.

### Task 2: the Phase 6 moves (desktop main process onto the Rust engine)
Today these four files still talk to the engine through the JS wrapper. The goal: each one calls the Rust core directly, and `controller.ts` keeps only the glue Electron needs. Do them one at a time, and test after each.

**2a. `apps/desktop/src/main/fsdav.ts` (458 lines) and `meshdrop-helper fsdav`: DONE** (2026-12-22, see "Status after the fsdav move" in `CORE_RUST_PLAN.md`; not yet in a nightly)
- Today the Rust helper (`apps/desktop/native/helper/src/fsdav.rs`) serves WebDAV. Every device call goes back to Node over JSON lines, and from there into the controller and the engine.
- Goal: the device calls go straight to the core.
  - Use `appSend` and `streamPost`, or new `engine_api` operations if needed.
  - One option is a new engine operation the helper reaches through the addon. Another is to move the fsdav server into `packages/core-rs` as a module started by an engine call (`fsdavStart`/`fsdavStop`).
  - The second option is simpler, because the engine already owns the mesh connections.
- Keep the TypeScript path as the fallback when `engineKind()` is `'ts'`.
- Tests: `apps/desktop/test/fsdav.test.ts`. It already runs against both implementations, so add the Rust-engine run.

**2b. `apps/desktop/src/main/kvm.ts` (945 lines) into the helper's `kvm-capture`**
- Move the stepping and routing (which screen edge leads to which device, and how input events are forwarded) into the Rust helper's `kvm-capture`.
- Input events then go to the core directly, over the KVM lane. `protocol/vectors/kvm-lane.json` holds the framing, and `packages/core-rs/src/lanes.rs` implements it.
- `kvm.ts` becomes a thin client that starts it, stops it and passes settings.
- Read the Android Java KVM receiver first, so the behaviour matches.

**2c. `apps/desktop/src/main/remote.ts` (407 lines) next to `remote-input`**
- The same pattern: the receiving side of remote input runs in the helper's `remote-input` and gets its events from the core.

**2d. `apps/desktop/src/main/controller.ts` (2,524 lines)**
- After 2a to 2c, remove from the controller everything that only moved bytes between the engine and those modules.
- What stays: IPC to the renderer, notifications, settings, the tray, history, and the app/stream handlers that need Electron.
- Do not change the renderer's IPC contract. `apps/desktop/src/main/preload.ts` and the renderer must not notice the change.

After Task 2, bump the nightly (What's new entry first), build the .deb (section 4), and ask before committing.

### Task 3: Phase 7, Android on the Rust engine (the big one)
Goal: the Android app runs `packages/core-rs` through JNI, and the Java engine retires. The switch happens in one step, behind a switch that can turn it back off.

1. **Read the Java engine API first.** Read `apps/android/engine/src/main/java/io/github/hafijbge/meshdrop/engine/Engine.java` and the classes the app calls (`apps/android/app`).
   - List every method and event the app uses.
   - Map each one to an `engine_api` method. The full list is the `match` in `packages/core-rs/src/engine_api.rs::call`.
   - Missing operations go into `engine_api.rs`, so desktop and Android share them.
2. **Grow the JNI layer** in `packages/core-rs/src/jni_api.rs`. It must provide:
   - `call(requestJson) -> answerJson`, which already exists, plus an async variant with a Java callback. Use `engine_api::call_async`.
   - **Events:** set `engine_api::set_event_sink`. The sink calls a static Java method, attaching the thread with `JavaVM::attach_current_thread`, and passes `{handle, event}` JSON.
   - **Requests from the core to the app** (`{handle, request}`: flush, app messages, stream handlers, Bluetooth sockets, reach runner). The desktop answers these in `rust-engine.ts` through the loopback bridge in `packages/core-rs/src/jsbridge.rs`: a token line, then bytes, with stream bodies framed as a u32 BE length plus bytes and an empty frame at the end. Android can use the same bridge over loopback sockets.
   - **Bluetooth:** the Java radio's RFCOMM sockets reach the core through the bridge, the same way the desktop's JS radio does (see `btIncoming`, `btConnected` and `btQuiet`). Java `BtLink` already delegates to Rust when the library is present.
3. **The Java facade.** Add a `RustEngine` Java class with the same public API as `Engine.java`, built on `RustCore`.
   - Pick the engine with one switch: a build flag plus a hidden setting, like `-Dmeshdrop.rust=off` in tests. The Java engine stays the fallback.
4. **Build for Android.**
   - Use `cargo ndk` (or the NDK clang linkers in `.cargo/config.toml`) for `aarch64-linux-android`, `armv7-linux-androideabi` and `x86_64-linux-android`.
   - Use `--no-default-features --features jni`.
   - Package the `.so` with the app, either merged into the existing `meshdrop_native` from `apps/android/rust-core` or as a second library. `rust-core` today has only hashing, media, PDF and scrypt helpers and does not link the engine.
   - Check the APK size against the last release.
5. **Android specifics** to keep from the Java engine:
   - foreground service lifetime;
   - Wi-Fi and multicast locks for discovery;
   - storage paths (SAF and `Download/MeshDrop`);
   - the Android keystore key format. Rust already accepts PKCS#8 without a public key, in `identity.rs::full_pkcs8`.
   - Identity, trust and mesh files must stay readable by both engines, so switching back loses nothing.
6. **Tests:**
   - The JVM test suite (`:engine:test`) can run against Rust on the host with the host JNI build (section 4).
   - Then test on a real phone with the owner: send and receive both ways with the desktop, pair, join a mesh, the hub relay, guests, LocalSend and Bluetooth.
   - The owner has to install and test the APK. Ask them.
7. **Release** as an Android nightly, with the What's new entry first and the switch on by default only after the owner has tested it.

### Task 4 (optional, ask first): Windows
- Build the addon and the `meshdrop` binary for `x86_64-pc-windows-msvc` (or gnu), and add them to electron-builder's `win.extraResources`.
- `build/meshdrop.cmd` should then run the binary.
- Today Windows uses the TypeScript engine.

### Task 5 (only after 2 weeks of clean nightlies, and the owner's yes): remove the TypeScript engine
- Delete the TS engine code in `packages/core/src`. Keep what the desktop still imports for types, and keep `rust-engine.ts` and `engine-select.ts`.
- Move the remaining tests to the Rust engine, and remove the `MESHDROP_ENGINE=ts` fallbacks, including the `cli.cjs` fallback in `apps/desktop/build/meshdrop`.

## 4. How to build and test (this machine)

**Rust (from `packages/core-rs`):**
```bash
cargo test --release --offline                     # 17 lib + 13 vector tests
cargo build --release --offline                    # addon .so + meshdrop binary
cargo build --release --offline --no-default-features --features jni --target-dir target/jni   # host JNI build for the Android JVM tests
```
The cargo cache is offline. Any new crate needs a network fetch once, so ask before adding one.

**Node and TypeScript tests:**
- The system `node` cannot run `.ts` files.
- Use a Node with type stripping (Node 23.6 or later, or `--experimental-strip-types` on 22.6 or later), or the loader the previous session used. It lived under `/tmp/claude-1000/s/301700214320/scratchpad/node-ts/` and may be gone after a reboot.
- pnpm lives at `/home/hafij/.cache/node/corepack/pnpm/12.26.0`. Add it to `PATH`.
```bash
cd packages/core && npx vitest run                                  # core suite, default engine (Rust)
cd packages/core && MESHDROP_ENGINE=ts npx vitest run               # TypeScript engine
cd packages/core && MESHDROP_CLI_BIN=$PWD/../core-rs/target/release/meshdrop npx vitest run test/engine.test.ts test/engine-hub.test.ts   # CLI tests on the Rust binary
cd apps/desktop && npx vitest run                                   # desktop suite
```

**The addon and the .deb:**
```bash
bash apps/desktop/scripts/build-core.sh       # addon + binary into apps/desktop/build/core/
cd apps/desktop && bash scripts/build-deb.sh  # runs build-core.sh, writes dist-deb/, copies to "/mnt/BA8EBF6B8EBF1EB7/Software (self)/Ubuntu DEB"
```
`scripts/check-deb.sh` builds the package again and then checks it. To check an existing package only, run the checks after its `bash scripts/build-deb.sh` line.

**Android JVM tests:**
- Gradle is at `~/.local/opt/gradle-8.11.1/bin/gradle`. Run it from `apps/android` with `--offline`.
- The interop tests start the desktop CLI. `apps/android/engine/src/test/java/io/github/hafijbge/meshdrop/engine/testutil/Node.java` uses the Rust binary when `MESHDROP_CLI_BIN` is set.
- They need ports 53319 and up free, so run them in a private network namespace. The installed app keeps running outside it:
```bash
cd apps/android
unshare --user --map-root-user --net sh -c "ip link set lo up && ip link add d0 type dummy && ip addr add 10.77.0.2/24 dev d0 && ip link set d0 up && unshare --user --map-user=1000 --map-group=1000 ~/.local/opt/gradle-8.11.1/bin/gradle --no-daemon --offline -q :engine:test --rerun-tasks --tests 'io.github.hafijbge.meshdrop.engine.*'"
```
  - The nested `unshare` maps uid 1000 back, because Gradle fails as fake root with "Could not initialize native services".
  - The dummy interface `d0` gives invites a LAN address.
  - Quote the `--tests` pattern so the shell does not expand it.
  - Results are in `engine/build/test-results/test/*.xml`.
  - Add `-Dmeshdrop.rust=off` to force the Java engine in the code paths that can use Rust.

## 5. Expected results today (the baseline to compare with)

- **Cargo:** all tests pass.
- **Core, default engine:** 677 pass. A few CLI cases can time out under full load and pass when run alone.
- **Core, CLI tests on the Rust binary:** 29/29.
- **TS↔Rust interop** (`packages/core/test/engine-interop.test.ts`): 12/12.
- **Desktop:** 172 of 190 pass. The failures happen on both engines and predate this work:
  - i18n ×9, NetMan, phone setup, the gdrive large queue, the handoff extension version, cliphelper ×3 to 4 (timing), and hotspot.
- **Android `:engine:test`** in the namespace, against the Rust CLI: 206 of 210 pass, with 3 skips. The one failure, `LiveTrimTest.onWiFiKeepsAtMost120msQueued`, is Java-only and fails on every engine.
- **Desktop `tsc`:** 28 error lines that predate this work (`adpcm.ts`, `main.ts:583`, the ReleaseNotes `'both'` type, `controller.ts:1765`). Core `tsc` is clean.

A new failure that is not on this list is a regression. Fix it before you go on.

## 6. Things that bit the previous sessions

- **Live-stream bodies between the core and JS are framed** (a u32 BE length, then the bytes; an empty frame ends the body).
  - Do not half-close the pipe: Node would stop reading it.
  - `packages/core-rs/src/peer_close.rs` detects that the caller hung up during a streamed response, because hyper does not read then.
- **The guest server calls the `flush` hook before it answers**, so the app has the event first. Keep that order on Android too.
- **`RustEngine` must keep Node's event loop alive while it serves.** It does this with `#keepAlive` in `rust-engine.ts`. Without it, `meshdrop listen` exits at once.
- **Hashing big files must check the cancel flag**, or Ctrl-C waits until the hash is done.
- **Android keys are PKCS#8 without a public key.** Rust accepts them through `identity.rs::full_pkcs8`.
- **A Bash hook may refuse a command** after many `grep` calls in a row. The refused command did not run; run it again.
