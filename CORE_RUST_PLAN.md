# Plan: rewrite `@meshdrop/core` in Rust

**Goal:** Replace the TypeScript engine (`packages/core/src`, 69 files, about 18,000 lines) with a Rust crate.
- It runs inside Electron as a Node-API addon.
- `controller.ts`, `kvm.ts`, `remote.ts` and `fsdav` then talk to Rust directly.
- It must stay **wire-compatible** with the Android app (its own Java engine, about 19,900 lines) and with the hub.

**Not a goal:** changing the protocol. `docs/protocol.md` (v1) is the contract, and nothing in it changes.

---

## What we already have
- **The spec:** `docs/protocol.md`, 762 lines.
  - It covers identity, TLS rules, HPKE and chunk sealing, the manifest, endpoints, resume, announce, pairing, the mesh and hub, guests, internet links, LocalSend, folder sync, photo backup and btmux.
- **Test vectors:** `protocol/vectors/`, 12 files.
  - `x509`, `pair`, `canonical`, `membership`, `envelope`, `invite`, `recovery`, `chunk`, `hpke-auth-p256`, `link`, `btmux`, `kvm-lane`.
  - Every Rust layer must pass them before anything uses it.
- **A second engine:** the Java engine proves the spec is enough to build an independent engine that interoperates.
- **Tests:** `packages/core/test`, 62 files. These include end-to-end, engine, hub, relay, LocalSend and transfer-speed tests, and they become the interop suite.
- **A Rust addon pattern:** `apps/desktop/native/second-screen` is already an in-process Node-API `cdylib` with `rustls` and `rcgen`, so the build and packaging path exists.
- **Crates already in the local cargo cache:**
  - networking and async: `tokio`, `tokio-rustls`, `hyper`, `axum`, `reqwest`, `socket2`, `if-addrs`;
  - crypto and certificates: `rustls`, `ring`, `rcgen`, `x509-parser`, `hkdf`, `zeroize`;
  - other: `qrcode`.
  - P-256 ECDH and ECDSA plus AES-GCM come from `ring`. HPKE (RFC 9180, DHKEM(P-256), HKDF-SHA256, AES-128-GCM) is about 200 lines on top of it, checked by `hpke-auth-p256.json`.

## How the switch stays safe
1. **One layer at a time, from the bottom.** First the pure functions with vectors, then the transport, then the services, and the orchestrator last.
2. **Both engines live side by side.** A setting or environment variable (`MESHDROP_ENGINE=rust|ts`) picks one, and TypeScript stays the default until the Rust engine passes the full matrix.
3. **The interop matrix gates every phase.** Rust↔TypeScript and Rust↔Java (Android) are tested in both directions: send, resume, pair, join, relay, guest upload, LocalSend.
4. **Same files on disk.** The Rust engine reads and writes the same `~/.config/meshdrop` (identity, trust, mesh, inbox state), so switching back and forth loses nothing.
5. **Same API to Electron.** The addon exposes an `Engine` with the 52 members `controller.ts` uses today, plus the same events. `controller.ts` changes one import, not its logic.
6. **The TypeScript engine is deleted only after** the Rust engine has been the default for 2 weeks of nightlies with no interop bug.

---

## Phases

Session counts are estimates. One session ends in one nightly `.deb`, as before.

### Phase 0: groundwork (1 session) — done
**Status:**
- The crate is `packages/core-rs` (`meshdrop-core`): an rlib plus a raw Node-API `cdylib` exporting `call(json)`.
- `apps/desktop/scripts/build-core.sh` builds `build/core/meshdrop_core.node` (830 KB, not in the `.deb` yet).
- `cargo test` runs the vectors (`tests/vectors.rs`).
- `packages/core/test/rust-parity.test.ts` checks Rust against TypeScript (8 tests).
- That parity test replaces the planned two-engine transfer harness for now. The transfer harness comes in Phase 2, when there is a transfer to run.

- Create the crate `packages/core-rs` (`meshdrop-core`) with:
  - `lib` for the engine;
  - `cdylib` for the Node-API addon, built by `scripts/build-core.sh` and packed like `second-screen`;
  - later a `bin` for the CLI.
- Add a vector runner: `cargo test` loads every file in `protocol/vectors/`.
- Add an interop harness: a script that starts a TypeScript engine and a Rust engine in temporary homes and runs a transfer between them.

### Phase 1: pure layers, no I/O (2 sessions)
**Status:** done. All 12 vector files pass in `cargo test` (13 tests).
- Done in session 1: identity and x509, canonical JSON and domain signatures.
  - Canonical JSON matches TypeScript on 2,000 random values, lone surrogates included.
  - Identities load across both engines, and Node completes a TLS handshake using a key and certificate made by Rust.
- Done in session 2 (`hpke.rs`, `chunk.rs`, `mesh.rs`, `recovery.rs`, `lanes.rs`, `sanitize.rs`):
  - HKDF and HPKE pass all 514 RFC 9180 encryptions. Chunk sealing, offers and the resume state match `chunk-v1` byte for byte, offer key order included.
  - Membership lists, relay envelopes, invite and pair links, and the recovery file match their vectors. Error messages are the TypeScript ones.
  - Internet link sealing, the KVM lane packet and btmux framing match their vectors.
  - `safeRelPath` gives the same path or the same refusal as TypeScript on 3,000 hostile paths.
  - `packages/core/test/rust-parity.test.ts` has 15 tests. Offers, chunks, signed lists, envelopes and recovery files made by one engine open in the other.
- `trust.ts` was ported in Phase 2 (`trust.rs`). Its `trust.json` is byte-identical in both directions.
- `members.ts`, `rootkey.ts` and the state books (`InviteBook`, `PairBook`, `ReplayGuard`) were ported at the start of Phase 3. Phase 1 is complete.
- Crates added: `p256` (static ECDH, which `ring` does not offer), `scrypt` and `unicode-normalization` (recovery file).

Each item is done when its vector file passes and a cross-check against the TypeScript output matches byte for byte.
- `identity.ts` and `x509.ts`: P-256 key, self-signed certificate with the exact profile, device id = SHA-256 of the DER, atomic write.
- `crypto/hkdf.ts`, `crypto/hpke.ts`, `chunk.ts`: HPKE auth mode and chunk sealing.
- `mesh/canonical.ts`, `membership.ts`, `members.ts`, `envelope.ts`, `invite.ts`, `pairlink.ts`, `recovery.ts`, `rootkey.ts`.
- `links/crypto.ts`, `kvm/lane.ts`, `bt/mux.ts` (framing only), `sanitize.ts`, `trust.ts` (file format).

### Phase 2: transport and transfers (3 sessions)
**Status:** gate met on Linux, except Rust↔Android, which needs a phone.
- Done in session 1:
  - `tls.rs`: pinned TLS 1.3 client and server with mutual certificates.
  - `inbox.rs`: the inbox, with the same files on disk as `inbox.ts`. A partial session written by one engine resumes in the other.
  - `receiver.rs`: the v1 transfer routes with the same statuses and error bodies: info, offer, chunk, complete, finish, cancel and membership.
  - `sender.rs`: sending with resume, retries and the in-flight memory cap, plus the outbox. The outbox file is the same as in `send.ts`.
  - Crates added: tokio, rustls, tokio-rustls and hyper.
- Tests:
  - `packages/core/test/rust-parity.test.ts` has 22 tests. `packages/core/test/rust-transfer.test.ts` has 6.
  - Both directions pass: 1 byte, an empty file, folders with empty directories, Unicode names, text, 40 MB with a hash check, and 1 GB.
  - Interrupted sends resume in the same engine, and also across engines through a shared outbox (Rust pauses and TypeScript resumes, and the reverse). Every chunk is stored exactly once.
  - A wrong pin and an untrusted sender are refused.
- Speed over loopback, 1 GB (`MESHDROP_SPEED_MB=1024`; the default test uses 256 MB):

  | Sender → receiver | Speed |
  | --- | --- |
  | TS → TS | 109 MB/s |
  | Rust → TS | 176 MB/s |
  | TS → Rust | 154 MB/s |
  | Rust → Rust | 247 MB/s |
- Found and fixed: `serde_json` parses floats up to 1 ULP off unless `float_roundtrip` is on. That made a stored `mtimeMs` differ from a fresh one, so about 1 resume in 4 started a new session.
- Left:
  - Rust↔Android over Wi-Fi: no phone was attached.
  - `transport.ts`: only the LAN transport is ported. The relay and hub transports come in Phase 4 (the relay transport is done; see Phase 4).
  - `multisend.ts`: sending to several devices.
  - The receiver's join, pair, app, sync, links and live-stream routes. They arrive with their phases and answer 404 until then.
  - The addon is not packed in the .deb yet. The app still runs the TypeScript engine, so nothing changes for users.

- `tls.ts`: pinned rustls client and server. The pin is the SPKI hash, and per the spec there are no CA or expiry checks.
- `api/server.ts` and `api/handler.ts`: the v1 endpoints on hyper/axum.
- `transfer/send.ts`, `transport.ts`, `multisend.ts`: sending with resume. `inbox.ts`: receiving, part files, landing.
- **Gate:** TypeScript→Rust and Rust→TypeScript transfers of 1 byte, 1 GB and an interrupted transfer that resumes; Rust↔Android over Wi-Fi; `transfer-speed.test.ts` at least as fast.

### Phase 3: finding and pairing devices (2 sessions)
**Status:** the LAN parts are done and tested on Linux. Android and the hub paths are not.
- Done in session 1:
  - `members.rs`: the mesh state files. `membership.json` and `anchor.pem` are byte-identical between engines. Accept gives updated, same, stale and fork, and loading fails closed with the same messages.
  - `rootkey.rs`: a root key made by either engine loads in the other. Saving never replaces a key, and bad files are refused with the same messages.
  - `books.rs`: `InviteBook`, `PairBook` and `ReplayGuard`, with unit tests.
  - `discovery.rs`: multicast announces and the unpinned TLS probe.
  - `pairing.rs`: the `POST pair` and `POST join` routes, plus `pair_by_link`, `join_via_lan`, `complete_join` and `pull_membership`.
  - Crates added: `if-addrs` and `socket2`.
- Tests (`packages/core/test`):
  - `rust-parity.test.ts` now has 26 tests. The new ones cover the mesh state files and the root key.
  - `rust-discovery.test.ts` (4 tests):
    - Each engine hears the other's announces, with the packet's source as the host.
    - Both accept and refuse the same 30 hostile announce packets.
    - Each probes the other's info endpoint, and both refuse a server that lies about its device id with the same message.
  - `rust-pairing.test.ts` (6 tests):
    - A device joins through an inviter of the other engine, in both directions: provisional, then member, with byte-identical `membership.json`. A used invite and an invite for another mesh are refused.
    - A phone pairs by link in both directions. A wrong proof and a reused link are refused, and the newly paired phone then sends a file.
    - A newer list is pulled over the LAN in both directions. A revoked device is then refused with 403.
- Left:
  - The gate's Android part: pair and join with a phone, revoke and recover. No phone was attached (`adb devices` was empty).
  - Joining through the hub (`joinViaHub`, and an inviter that forwards to an online hub link), and the hub's `addMember`. They come with the hub in Phase 4. Until then a Rust inviter that is not the hub admits devices provisionally.
  - `relays.ts`, which moves to Phase 4 with the relay.
  - `pairManual`, `pairByLink`'s trust step and the discovery wiring live in `engine.ts`. They move with the engine in Phase 6.
  - A small difference: a join or pair request whose certificate holds a non-P-256 key gets 400 from Rust. TypeScript fails later, when it adds the key to the trust store.

- `discovery.ts`: the announce packet over multicast, plus addresses from `if-addrs`.
- Pairing (M1): codes, pair links and the trust store.
- Mesh (M2): `join.ts`, `membership`, `propagate.ts`, revocation, the recovery file, `relays.ts`.
- **Gate:** pair and join a mesh with an Android phone, revoke and recover.

### Phase 4: hub and relay (2 sessions)
- `hub/client.ts`: hub link, relay envelopes, held files (`hub/held.ts`).
- `hub/server.ts`: the hub itself, last in this phase because it also runs on its own.
- **Gate:** a Rust device behind the hub reaches an Android phone through it, with a TypeScript hub and with a Rust hub.

**Status after session 1 (the hub client):**
- Done in `packages/core-rs/src/hub_client.rs`:
  - The hub link over WebSocket (tokio-tungstenite on our own TLS stream). The LAN address is pinned to the hub's device id; public URLs use CA validation; `ws://` is allowed to loopback only.
  - The hello/auth/welcome handshake, including handing our list to a hub with an older one and adopting a recovered hub's newer list.
  - Pushed membership lists, the directory, and revocation (only with proof: a root-signed list without us). A refusal without proof stops the link as "refused".
  - Serving relayed requests through the Rust receiver, with replay protection and a cache of 1024 answers.
  - `registerInvite`, `requestJoin` (signed control messages), ping every 240 s, and the reconnect backoff.
  - `RelayTransport` for the sender, both live relay and held (the offer carries `holdBytes`; a hub reply with `held: true` latches held mode). The sender now takes any `Transport`, and a held send ends with status "held".
  - `join_via_hub`.
- The receiver now takes a boxed request body, so relayed envelopes go through the same routes as LAN requests.
- Tests: `packages/core/test/rust-hub.test.ts` (6) has a Rust device behind a TypeScript hub. It links, takes a pushed list, receives a relayed 3 MB file from a TypeScript device, sends one back, sends a held file that arrives when the target comes online, joins through the hub ingress, and stops when revoked. The combined run of 190 tests passed 3 times.
- Left for session 2: done in session 2, below.

**Status after session 2 (the hub server):**
- Done:
  - `held.rs`: the held-file store (`hub/held.ts`), with the same files and layout as TypeScript, so either engine can take over a hub's held directory.
  - `hub_server.rs`: the hub (`hub/server.ts`). It serves the WebSocket on the device's HTTPS port (hyper upgrade) and on the 127.0.0.1 ingress. It covers the handshake, the caps on links waiting to authenticate (also counting raw bytes before auth), the directory, relaying with timeouts, held sessions and their replay with delivery notices, `addMember`, `revoke`, `setUrls`, joins over the hub, member joins (`requestJoin`), invite registration, signed control messages, and merging a newer list a device brings. Without the root key it works as a relay hub.
  - `tls::serve_ip`: connections can now be upgraded, and handlers get the peer's IP address.
  - A Rust inviter that is not the hub forwards LAN joins to its online hub link. Without a link it admits provisionally and signs the newcomer in on the next link. The receiver's join and pair hooks are now async.
- Tests: `packages/core/test/rust-hub-server.test.ts` (10):
  - TypeScript devices link to the Rust hub, take pushed lists, relay a file, and send a held file that is delivered on link with a notice.
  - A Rust device behind the Rust hub exchanges files with a TypeScript device.
  - Revocation, a non-member turned away, `requestJoin`, a join over the ingress with a used invite refused, and join forwarding with a Rust hub and with a late TypeScript hub.
  - The combined run of 214 tests passed 3 times; `cargo test` passes.
- Left:
  - `relays.ts` and relay-hub failover in the client: moving to a relay hub while the main hub is away, failback, and draining held files from relay hubs. These move to Phase 6, with the engine glue that runs relay hubs.
  - The Android half of the gate (no phone was attached).

### Phase 5: the other services (3 sessions)
- `bt/links.ts`: Bluetooth links over the existing `meshdrop-helper bluetooth` socket.
- `localsend/*`: LocalSend v2.
- `guest/*`, `links/*`, `watch/*`: the guest tier, internet links and watch rooms. The HTML pages are copied as they are.
- `sync/*`: folder sync and photo backup.
- `reach/*`: ACME, NAT, the tunnel and DuckDNS.
- `addons.ts`: add-on transports become a small Rust trait plus a JavaScript bridge, so existing add-ons keep loading.

**Status after session 1 (LocalSend):**
- Done:
  - `packages/core-rs/src/localsend.rs`: LocalSend v2 (`localsend/*.ts`).
    - The receiver serves TLS 1.2 and 1.3 with this device's certificate. It waits for the owner's answer and streams uploads to the partial folder. A sender that gives up while waiting frees the session.
    - The sender checks the peer's certificate fingerprint before any byte goes out, refuses plain HTTP, and streams files.
    - Discovery and `parse_announce` are ported.
  - `packages/core-rs/src/uploads.rs`: `ensure_dir` and `land` from `guest/uploads.ts`, for the guest tier next.
  - rustls now builds with TLS 1.2 support; only the LocalSend configs use it, and the mesh stays TLS 1.3 only.
- Tests: `packages/core/test/rust-localsend.test.ts` (11):
  - The Rust receiver passes the TypeScript receiver's protocol checks and takes files and a note from the TypeScript sender.
  - The Rust sender delivers to the TypeScript receiver, refuses a wrong certificate and plain HTTP before any request, and registers.
  - Both engines parse announces alike and find each other by multicast.
  - The combined run of 234 tests passed 3 times.
- Left for Phase 5:
  - Session 2: `bt/*` (Bluetooth links and the mux), `guest/*`, `links/*`, `watch/*`.
  - Session 3: `sync/*`, `reach/*`, `addons.ts`.
  - Testing against the LocalSend app itself (on a phone).

**Status after session 2 (so far):**
- Done:
  - `bt.rs`: btmux links (`bt/mux.ts`) and the link manager (`bt/links.ts`) behind a `BtPlatform` trait; framing is shared with `lanes.rs`.
    - It also has the Android-only behaviour of the Java engine: fill frames while sound arrives (`LinkOptions::fill`), and `backlog` by the port a local client dialled from.
  - `guest.rs`: guest book, uploads, room mode and the plain-HTTP guest server.
  - `pages.rs` and `pages/`: the guest, room, link and watch pages, written from the TypeScript modules by `scripts/export-pages.mjs` and embedded with `include_str!`.
  - Features: `node` (the desktop addon, default) and `jni` (`RustCore.call` for Android).
- Tests:
  - `rust-bt.test.ts` (12): Rust and TypeScript links and link managers both ways.
  - `rust-guest.test.ts` (4): the same browser conversation against both guest servers gives equal transcripts, and the embedded pages equal the TypeScript ones.
  - Android's Java engine tests on the Rust link (host JNI build): `BtLinkTest` 9/9, `BtLinksTest` 7/7, `BtStreamInteropTest` 1/1.
- Also done:
  - `links.rs`: the internet link store (sealing, password with scrypt and a try limit, download cap, sessions, member uploads of links they sealed, prune) and the `/l/` routes (downloads, the key check, sealed offers and slices decrypted on the hub into the guest uploads).
  - `watch.rs`: watch-party rooms (playback state, members, chat, host lock, event streams, room videos) and the `/w/` routes, including Range for room videos and the Google Drive relay (HTTPS with webpki roots).
  - `GuestUploads::write_bytes` for slices that are already decrypted; the guest server passes the client address to the watch routes (wrong-code limit per address).
- Tests:
  - `rust-ingress.test.ts` (2): the same conversation against the TypeScript and Rust ingress. The links transcript has 72 steps and compares the decrypted link data, uploads that land and member imports. The watch transcript has 67 steps and compares both members' event streams, Range answers and the wrong-code limit.
  - Two timing-only test fixes found under load: `rust-bt` waits until the mesh stub holds both connections before a reset, and `rust-localsend` waits for the `rejected` event (TypeScript also removes the partial folder before emitting it).
- Session 2 of Phase 5 is complete. Next: session 3 (`sync/*`, `reach/*`, `addons.ts`).

**Status after session 3 (sync, reach, add-ons):**
- Done:
  - `sync.rs`: folder sync (`sync/*.ts`). It has the ignore rules, the three-way decision, conflict-copy names in local time, the scan with its hash cache, and the store (including the 0.3.0 single-folder files). It also has the `sync/{index,file,poke}` routes and one pull round (resume into `.meshdrop-partial`, replaced and deleted files to `Deleted`).
    - The receiver gained `Options::on_sync`, like the TypeScript `sync` option: trusted peers only, 404 without it.
    - Android's Java sync matches the TypeScript one. Its only extra is the `SyncFolder` abstraction for picked folders (SAF URIs), which stays on the Android side.
  - `reach.rs`: internet reach (`reach/*.ts`), desktop only (Android has none):
    - one HTTP or HTTPS request (`fetch`);
    - UPnP IGD (SSDP and SOAP) and NAT-PMP;
    - detection (CGNAT or not) and DuckDNS;
    - an ACME DNS-01 client with ES256 JWS;
    - the Tailscale Funnel and Cloudflare tunnel drivers, which run the installed programs without a shell;
    - `ReachManager` with the public TLS listener for port-forward mode. Its certificate can be swapped on renewal; it serves a handler that the engine provides.
  - `x509.rs` gained `build_csr` and `cert_expiry_and_names`. `addons.rs` holds the add-on contract (`ADDON_API_VERSION`, peers, offers, events, the `AddonTransport` trait). The add-ons themselves stay JavaScript modules loaded by the desktop app.
- Tests:
  - `rust-sync.test.ts` (2):
    - The Rust sync routes answer 26 requests like the TypeScript ones: slices, ranges, stale hashes, ignored paths, traversal, bad numbers, pokes and partners.
    - Real rounds run both ways between a TypeScript device and a Rust device: adds, a file over two slices, edits, deletes to `Deleted`, conflict copies named after each side, and agreeing base files.
  - `rust-reach.test.ts` (5): the same fakes answer both engines, and every answer, error, program call and status must match. The fakes are a UPnP gateway, NAT-PMP, DuckDNS, an ACME CA (openssl) and fake `tailscale` and `cloudflared` programs on PATH.
    - Tunnel modes: missing, logged out, Funnel not allowed or refused, on, and Cloudflare running then stopped with SIGTERM.
    - Port-forward mode: no token or a wrong token, a certificate over DNS-01, a manual rule and a UPnP rule, the public TLS listener, and the rule removed on off.
  - Cargo: 13 lib tests and 13 vectors. The wide TypeScript run (671 tests) fails only the CLI tests that start `src/cli.ts` with a Node that cannot load TypeScript. Android `BtLinkTest` 9/9 and `BtLinksTest` 7/7 run on Rust.
- Phase 5 is complete. Next: Phase 6 (the engine), which also takes the relay-hub failover, multisend and the engine glue left from earlier phases.

**Android (decided 2026-12-20):** each module matches the Java engine's behaviour now; Android switches to Rust in one step in Phase 7, through one engine-level JNI API.
- The Java `BtLink` already delegates to Rust when the library is present (`engine/rust/RustCore`); Android's `meshdrop_native` does not link the core yet, so phones still run Java.
- JVM tests: build with `cargo build --release --no-default-features --features jni --target-dir target/jni` (engine/build.gradle finds it; `-Dmeshdrop.rust=off` forces Java). The interop tests need a `node` that runs TypeScript, and the hub tests fail while the installed desktop app holds port 53319.

### Phase 6: the engine and the switch (5 sessions)
- `engine.ts` (2,931 lines): the orchestrator in Rust, built on Phases 1 to 5.
- The Node-API `Engine` class: the same methods and events as today, behind `MESHDROP_ENGINE=rust`.
- The work is split into three sessions, because the engine is bigger than first planned:
  1. **Session 1:** the async Node-API bridge and the LAN engine. That covers start/stop, peers, pairing, send/outbox/resume, the device view, auto-resume, photo backups and folder sync.
  2. **Session 2:** the hub and mesh in the engine. That covers hub init/join/invites/revoke, routing through the hub, relays with relay-hub failover and failback, held files, and multisend through the hub.
  3. **Session 3** was too big for one session, so it is split in three:
     - **3a:** the bridge for requests from Rust answered by JS, app messages and live streams, LAN guests, rooms, watch parties and internet links.
     - **3b:** LocalSend, reach, add-ons, and Bluetooth (the JS radio's sockets reach the core through the bridge).
     - **3c:** the switch gate below.
- Then the files that were waiting on it:
  - `fsdav` calls the mesh directly;
  - `kvm.ts` stepping and routing move into `kvm-capture`;
  - `remote.ts` sits next to `remote-input`;
  - `controller.ts` keeps only the Electron-facing glue.
- **Gate:** the full interop matrix, then Rust becomes the default engine in a nightly.

**Status after Phase 6 session 1 (LAN engine):**
- **`core-rs/src/engine.rs`** holds the engine.
  - Lifecycle: create (identity, alias truncated to 64 UTF-16 units, `deviceType` checked), start, and stop. Stop closes open connections and waits for in-flight sends, which end 'cancelled' and stay resumable.
  - `LiveTrust` re-reads trust.json when another process changes it. Trust puts mesh members first and never trusts a revoked device.
  - `manual-peers.json` holds manual addresses, which are re-probed on start.
  - Peers, `resolveDeviceId` (`UnknownDeviceError` with the same messages), and `devices()` with the paired/member/nearby roles.
  - Send: items are prepared once, then sent per target. A trusted device that is away fails 'offline' and waits in the outbox. Also `resumePending`, and `listOutbox`/`removeOutbox` (`UnknownOutboxEntryError`).
  - Pairing: `pairProbe`, `pairingCode`, `pairManual` (checked twice), pair links (`createPairLink`, `POST pair`, `pairByLink`), `addNearby`, `unpair`, `forgetPeer` and `scanSubnet`.
  - Auto-resume: a 30 s throttle per device, re-run when the device is seen during a run.
  - Receiving can be paused. Photo backups land in `<backupDir>/<sender>/`.
  - Folder sync: `syncPut` validation with the same messages, `syncRemove`, `syncStatus`, `syncNow`, one round at a time per folder and partner, a 60 s tick, and pokes. A `notify` watcher pokes partners 2 s after the last local change.
- **`sender.rs`** gained `prepare_items`, `send_prepared`, `resume_entry`, `is_session_active`, `post_cancel_via`, and `fail_with` (fail after the outbox entry exists).
- **`engine_api.rs`:** `engineCreate` (sync) and `engineCall` (async), one handle per engine. Errors keep their name and data.
- **Node-API:** `callAsync(json, cb)` and `onEvent(cb)` on threadsafe functions.
  - Answers travel on the event queue, so a call's events always reach JS before its answer.
  - The per-call function only keeps the process alive. The event function is unref'd.
  - `engineSync` answers quick methods at once.
- **`core/src/rust-engine.ts`:** `RustEngine` has the same methods, getters (`port`, `backupDir`, `receiving`, `trust`) and `'event'` events as `Engine`.
  - `vitest.config.ts` swaps it in for the tests' `src/engine.ts` imports when `MESHDROP_ENGINE=rust` (`test/engine-rust-shim.ts`).
- **Results with `MESHDROP_ENGINE=rust`:**
  - `engine.test.ts`: 16/16 non-CLI cases.
  - `engine-sync.test.ts`: 9/9.
  - `engine-views.test.ts`: 12/18. The 6 others need the hub (session 2) or the app/stream handlers (session 3).
  - Flaky case: "never auto-resumes a send whose source changed" failed in 1 of 4 full-file runs and passes alone. The Rust sender can finish 64 MiB before the test rewrites the file.
- **Regression:** the TS runs are unchanged, tsc reports 0 errors, the cargo tests pass, and the JNI build is clean.
- **Next:** Phase 6 session 2 (hub and mesh in the engine).

**Status after Phase 6 session 2 (hub and mesh):**
- **`core-rs/src/engine.rs`** now runs the mesh.
  - The mesh state can change while the engine runs: joins, revocation and recovery replace it. `EngineTrust` reads the same state.
  - Start creates the main hub (root key and mesh) or a relay hub (named in the relay list) on the mesh port. The mesh server routes `/mesh/v1/hub` upgrades to it. The ingress port is `hub.ingressPort` (default 53319). A taken ingress port stops a main hub from starting but not a relay hub.
  - The hub client links to the hub (loopback on the hub itself, else the discovered or last-known `hub-addr.json` address). Its events become `{source:'mesh'}` events: online, offline, membership, relays, directory (auto-resume), revoked (leave the mesh), invite-used, held-delivered and held-failed.
  - Jobs: invite.json sync, mesh pick-up, `hub/requests` (revoke, relays) every 1 s, and `mesh-pending.json` every 10 s. LAN membership pulls run while the hub is away, at most once a minute per peer.
  - Routes: the LAN (also through directory addresses), else relay when the target is online on the hub, else held, else unreachable. Held sends reserve `estimateHoldBytes`. A transient LAN failure, or a relay 'http-503 offline', is sent once more through the hub. Resumes use relay instead of held. `devices()` shows reach 'hub' and the directory's `lastSeen`.
  - Calls: `hubInit`, `setHubUrls`, `hubIngressPort`, `hubDirectory`, `createInvite` (group: 20 uses), `join` (LAN, then the hub), `members`, `revoke`, `relays`, `relaysSet`, `resolveRelays`, `hubStatus`, `exportRecovery` and `importRecovery`. Error messages match the TS engine.
- **`relays.rs`** (new) ports `mesh/relays.ts`: validate, sign and verify (domain `meshdrop-relays-v1`), and `RelayStore` (`relays.json`).
- **`hub_client.rs`:** relay targets are tried after the main hub, and the relay's hello must name it. On a relay hub the client tries the main hub every `failback` and switches quietly. On the main hub it opens a drain link to each relay every `drain`; the link answers replayed frames and closes after 15 s idle or 120 s.
- **`pairing.rs`:** `JoinHandler.manual_trust` is a `ManualTrust` trait object, so the engine writes through `LiveTrust`.
- **Results with `MESHDROP_ENGINE=rust`:**
  - `engine-hub.test.ts`: 4/4, CLI steps included.
  - `engine-relay.test.ts`: the failover case passes. The link case needs session 3.
  - `engine-views.test.ts`: 15/18. The 3 others need the app and stream handlers (session 3).
  - `engine.test.ts` and `engine-sync.test.ts`: 34/34.
- **CLI tests:** they pass when child processes get the TS loader: `NODE_OPTIONS="--import <register.mjs>"`.
- **Regression:** the full TS suite passes (663 cases; 6 cases hit the 5 s timeout under full load and pass alone). tsc reports 0 errors, the cargo tests pass (with a new relays test), and the JNI build is clean.
- **Next:** Phase 6 session 3 (guests, links, watch, LocalSend, reach, Bluetooth, app messages and streams).

**Status after Phase 6 session 3a (bridge, app/streams, guests, rooms, watch, links):**
- **`core-rs/src/jsbridge.rs`** (new) carries requests from the core to the app.
  - `ask` sends a request on the engine's event stream (`{handle, request}`). The app answers with the `engineReply` op. A request is never awaited on a path a synchronous engine call could block.
  - Live bytes move over loopback pipes: a token line, then the byte stream. The core opens one for each incoming stream; the app opens one with `enginePipe` for each body it sends.
  - `flush` waits until the app has every earlier event. The guest claim uses it before answering, so `opened` reaches the app first.
- **Receiver:** new `POST app` (256 KiB, `bad-json`) and `links/...` (2 MiB) hooks.
- **Engine:**
  - The mesh server sends `/mesh/v1/stream/...` to the app's stream handler. The answer is a JSON head line, then the body, streamed both ways.
  - New calls: `appSend`, `streamPost`, `lanHost`, and `setLanAddrs` (RustEngine re-reads its `lanAddrs` function on start and before it hands out an address).
  - Guests: the guest server (default port 53320; a taken port means no guests), `guestStart`/`End`/`Share`/`Unshare`/`Accept`/`Reject`/`State`, and the timer that ends a session for real.
  - Rooms: `roomStart`/`End`/`State`/`Post`/`Save`.
  - Watch parties: `watchCreate`/`List`/`End`/`PlayLocal`, served on the guest server and on the hub's ingress. LAN links come first. `WatchError` keeps its status and code.
  - Internet links on the hub (`linkCreate`, `linkList`, `linkRevoke`, owner-url, auto-accept drop boxes). On a member, the link is sealed locally and only ciphertext is uploaded through the hub relay (`member-links.json`). The hub side is in `links/...`.
- **`hub_server.rs`:** an `ingress_http` route on the plain-HTTP ingress (watch, then links).
- **RustEngine** draws the QR codes (`qrcode`) for guests, rooms and links.
- **Results with `MESHDROP_ENGINE=rust`** (all 14 engine test files):
  - 80 of 91 cases pass.
  - 8 failures are 3b work: `btlinks` (5), `engine-localsend` (1) and `engine-reach` (2).
  - The other 3 are timing. Two CLI cases sit near the 5 s limit on both engines because CLI children start through the TS loader. The third is the known auto-resume race.
  - engine-views 18/18, pairlink 6/6, engine-guest 4/4, engine-link 3/3, room 1/1, watch 7/7, engine-relay 2/2 and engine-hub 4/4.
- **Regression:** the TS suite passes 665 cases. 4 cases hit the 5 s timeout under full load and pass alone. tsc reports 0 errors, the cargo tests pass, and the JNI build is clean.
- **Next:** Phase 6 session 3b (LocalSend, reach, add-ons, Bluetooth).

**Status after Phase 6 session 3b (LocalSend, reach, add-ons, Bluetooth):**
- **LocalSend:** the engine runs `localsend.rs`.
  - The HTTPS receiver uses the device certificate (default port 53317; a taken port means no interop this run). The multicast discovery starts only when discovery is on or an interface is given.
  - Registering peers join the peer list. Offers, received files and rejections become guest events with `via: 'localsend'`. Offers are accepted or rejected through `guestAccept`/`guestReject`, and `guestState` lists them.
  - LocalSend apps show in `devices()` as role `localsend`.
  - New calls: `localsendPeers` and `localsendSend` (progress comes back as internal `progress` events that RustEngine does not pass on), plus `lsPort` and `lsSelf`.
- **Reach:** the hub starts a `ReachManager`.
  - `hub_server.rs` has a new `public_handler`: the hub link, then the ingress routes (watch, links), on the public TLS listener.
  - Publishing a URL updates the hub's URL list directly.
  - New calls: `reachStatus`, `reachConfig`, `reachDetect` and `reachSet`. The `reach.runner` test seam runs in JS through the bridge (`reachRun`); without it the CLIs run from PATH.
- **Bluetooth:** `BtLinks` runs in the core and drives the app's radio (`opts.bt.platform`) through the bridge.
  - `btBonded`, `btDial` and `btListen` are requests to the app. Each RFCOMM connection is joined to a loopback pipe. Incoming connections get their pipe from `btIncoming`. `btConnected` and `btQuiet` (polled every 0.5 s) report radio state.
  - Routes have a new `Bt(normal, priority)` kind. The link mode picks LAN, Bluetooth or the hub, as in engine.ts. An on-demand dial waits up to `dialTimeoutMs` (8 s). Live sound takes the priority lane. `lanHost` never answers for Bluetooth. Sends to `all` include linked devices, and a device in Bluetooth mode never falls back to the hub.
  - `devices()` reports `reach: 'bt'`. A link coming up emits `bt up` and auto-resumes.
  - Live streams carry the mesh connection's `remotePort`, so `btBacklog` works for the stream handler.
  - New calls: `setLinkPolicy`, `linkPolicy`, `linkMode`, `viaBluetooth`, `btBacklog`, `btDevice`, `btAddress`, `btLinked` and `btAvailable`.
- **Add-ons** are JavaScript modules, so they stay in RustEngine. The engine shows their peers, lists and routes their offers, and sends through them. Their files land through the core (`addonLand`: a safe name in the inbox). New test: `test/engine-addons.test.ts`, which passes on both engines.
- **Results with `MESHDROP_ENGINE=rust`** (15 engine test files): 89 of 92 cases pass.
  - btlinks 5/5, engine-localsend 1/1, engine-reach 2/2 and engine-addons 1/1.
  - The 3 failures are the CLI cases that time out under load on both engines. They pass alone.
- **Regression:** the TS suite passes 665 cases. 5 cases hit timeouts under full load and pass alone. tsc reports 0 errors, the cargo tests pass, and the JNI build is clean.
- **Next:** Phase 6 session 3c, the switch gate. Run the full interop matrix, then ask before Rust becomes the default engine in a nightly. The fsdav/kvm/remote/controller moves follow.

**Status after Phase 6 session 3c (the switch gate):**
- **Engine choice:** `core/src/engine-select.ts` (new) has `createEngine(opts, kind)` and `engineKind()`.
  - `MESHDROP_ENGINE=rust` runs the Rust engine. Anything else runs TypeScript, which is still the default.
  - The CLI and the desktop controller create their engines through it.
  - A compile-time check fails the build if RustEngine lacks a public member of `Engine`.
  - The controller looks up a room with `watchList()` instead of the TS-only `watch` table. RustEngine gained `watchLinks`.
- **TS↔Rust matrix:** `test/engine-interop.test.ts` (new) runs each case in both directions. The cases are:
  - pair by address and by link;
  - send files, text and clipboard;
  - resume on the same engine, and resume after the app switches engines on the same home;
  - join a hub of the other engine, relay both ways, and a held file fetched after the receiver comes back;
  - LocalSend both ways.
  - Result: 12/12, three runs in a row.
- **Rust↔Java matrix:** the Android `:engine:test` suite drives `cli.ts`, which now runs on Rust when `MESHDROP_ENGINE=rust`.
  - The first run found three Rust-only bugs. All three are fixed:
    - A serving RustEngine did not keep Node alive, so `listen` exited at once. A ref'd timer now holds the process while a serving engine runs.
    - Android writes PKCS#8 keys without the optional public key, and ring refused them. `identity::full_pkcs8` now re-encodes such keys with the public key (`p256`). This also covers root keys. There is a new unit test.
    - Stop did not interrupt hashing, so Ctrl-C during `send` of a large file took the whole hash. `prepare_items` now checks the cancel flag on every read.
  - Result: 190 of 210 on both engines, case for case.
  - The installed desktop app holds ports 53317, 53319 and 53320. The hub tests were therefore rerun in a private network namespace (`unshare --user --map-root-user --net`, then a nested `--map-user=1000` for Gradle, with a dummy LAN interface). Hub, relay, revoke, WSS, relay-hub, member-link and join tests then pass on both engines.
  - The only failure left is `LiveTrimTest.onWiFiKeepsAtMost120msQueued`. It is a Java-only test, unrelated to the engine, and fails the same way with either CLI.
- **Guest upload** is a browser protocol, not engine to engine. `engine-guest.test.ts` passes on both engines.
- **Regression:**
  - The Rust engine suite (16 files, CLI children on Rust) passes 105 of 107. The 2 failures are CLI cases that time out under full load and pass alone. `engine.test.ts` alone passes 25/25.
  - The TS suite passes 677 cases. The 5 failures are the same load timeouts, and they pass alone.
  - tsc reports 0 errors in core. The desktop tsc errors (adpcm, main.ts, ReleaseNotes, the controller's live-sound stream) were there before this session.
  - The cargo tests pass (16 + 13), and the addon and JNI builds are clean.
- **Before Rust becomes the default (waiting for the owner's go-ahead):**
  - Pack `build/core/meshdrop_core.node` into the .deb and AppImage (electron-builder `extraResources`).
  - Point `coreAddonPath()` at `process.resourcesPath` in the packaged app.
  - Make `engineKind()` default to `rust`, with `MESHDROP_ENGINE=ts` as the way back. Also consider a hidden setting.
  - Bump the nightly version, add its CHANGELOG / What's new entry first, then build.
- **Next:** with the go-ahead, flip the default in a nightly. After that come the fsdav/kvm/remote/controller moves, then Phase 7.

**Status after the switch (nightly 0.13.3-nightly.20261220.1): Rust is the default engine.**
- **Choice:** `engineKind()` picks Rust when its core loads. `MESHDROP_ENGINE=ts` goes back to TypeScript. A build without the addon (Windows for now) falls back to TypeScript on its own (`rustCoreAvailable()`).
- **Packaging:** `build-deb.sh` and `build-linux.sh` run `build-core.sh`. electron-builder puts the addon at `resources/core/meshdrop_core.node` (Linux only).
  - `coreAddonPath()` looks in `process.resourcesPath/core/`, then next to the `meshdrop` command's `cli.cjs`, then the dev build.
  - The .deb grew by about 4.6 MB.
- **Bugs the desktop tests found, all fixed:**
  - Live-stream request bodies now go to the app in frames (a u32 length, then the bytes; an empty frame ends the body). Before, the core half-closed the pipe to end the body, so Node stopped reading it and never saw the core close it. The pipe now stays open both ways until the answer ends.
  - `peer_close.rs` (new) wraps the mesh connection's IO. hyper reads nothing while it streams a response, so the stream probes for the caller's EOF itself. Bytes read ahead wait, in order, for hyper. Without this, a quiet stream (UDP ADPCM sound, whose TCP stream carries nothing) went on after the phone hung up.
  - The stream's `req` sets `complete` like IncomingMessage. The controller lets an Opus upload's tail decode only when it is set.
  - The guest server waits for a new `flush` hook before it answers an offer or an upload, so the app has the offer event (and its notification) first.
- **Results with Rust as the default:**
  - Android `:engine:test` against the Rust CLI, in a private network namespace: 206 of 210 pass. The 3 skips are normal; the one failure is the Java-only `LiveTrimTest`.
  - Desktop tests: 172 of 190 pass. The failures match the TypeScript engine's case for case (i18n, NetMan, hotspot, gdrive queue, the browser-extension version, cliphelper timing).
  - Core: engine.test + rust-pairing + engine-interop pass 43/43. The default suite passes 677. The Rust engine suite passes 104 of 107; its failures are CLI load timeouts.
  - Cargo tests pass (17 + 13), and the JNI build is clean.
- **Packaged check:** `meshdrop_0.13.3-nightly.20261220.1_amd64.deb` holds `resources/core/meshdrop_core.node`. Its `meshdrop` command runs the Rust core under Electron with `MESHDROP_ENGINE=rust`, the default and `ts`. The packaged GUI has not been started yet.
- **Next:** the fsdav/kvm/remote/controller moves, then Phase 7.

**Status after the Rust CLI (nightly 0.13.3-nightly.20261220.2): the `meshdrop` command is a Rust binary.**
- **Binary:** `packages/core-rs/src/bin/meshdrop.rs`, built by the same `cargo build --release`. It drives the engine through the same `engine_api` JSON calls the Node addon uses, so app and command line behave the same. Events go to one sink thread; the core's `flush` request is answered there.
- **Parity:** every command, option, message and exit code of `cli.ts`, including the `printable()` escaping, `hub/requests` hand-off to a running listener, the `listen.pid` check (TLS handshake, device id compare), passphrase prompt without echo, terminal QR codes (`qrcode` crate), and two-step Ctrl-C (130/143). A diff of 25 one-shot commands on fresh homes prints the same as `cli.ts`.
- **Packaging:** `build-core.sh` also installs `build/core/meshdrop`; electron-builder puts it at `resources/core/meshdrop`. `build/meshdrop` (the `/usr/bin/meshdrop` symlink target) runs it, or `cli.cjs` under Electron with `MESHDROP_ENGINE=ts` or when the binary is missing. `check-deb.sh` checks both.
- **Tests:** `MESHDROP_CLI_BIN=<binary>` makes `engine.test.ts`, `engine-hub.test.ts` and Android's `testutil/Node.java` run the binary instead of `node cli.ts`.
  - Core: engine.test + engine-hub 29/29 on the binary.
  - Android `:engine:test` in the network namespace, on the binary: 206 of 210; the one failure is the Java-only `LiveTrimTest`, as before.

**Status after the fsdav move (Phase 6, desktop moves 1 of 4): Device files run in the core.**
- `packages/core-rs/src/fsdav.rs` is the WebDAV bridge from `meshdrop-helper fsdav`, moved into the crate. Its two calls to the app (device names, one `{kind:'fs'}` message) are now a `Backend` trait.
- The engine's backend (`EngineDav` in `engine_api.rs`) lists trusted non-LocalSend devices and calls `Engine::app_send` directly. No request goes through JS any more.
- New engine calls: `fsdavStart {dir, port, window, read, write}` gives `{port, token, url}`; `fsdavStop`. `dispose` stops the bridge too. `RustEngine` has `fsdavStart()` and `fsdavStop()`.
- `apps/desktop/src/main/fsdav.ts` tries the core first (`CoreDav`, passed by the controller when the engine is Rust), then the helper (TypeScript engine), then its own TypeScript server.
- Tests: `apps/desktop/test/fsdav.test.ts` runs its PROPFIND/GET/range/PUT/MKCOL/MOVE/DELETE cases on a "Rust core" variant too: two paired Rust engines, with the bridge in one core reading the other's shared folder over the mesh. 8/8 pass. Cargo tests pass.
- **Next:** `kvm.ts` into `kvm-capture`, then `remote.ts`, then trim `controller.ts`.

**Status after the kvm move (Phase 6, desktop moves 2 to 4).**
- `packages/core-rs/src/kvm_lane.rs` is the driving side of the KVM lane from `packages/core/src/kvm/lane.ts`: encrypted UDP moves (sent again after 8 and 24 ms), numbered events resent every 25 ms until acknowledged, a 1 s ping and a 3.5 s dead timer.
- Engine calls: `laneOpen {host, port, key}` gives an id; `laneMove`, `laneEvent`, `lanePending` and `laneClose` are sync, so moves and events keep their order. News goes to the event sink as `{lane, info}` or `{lane, dead, pending}`. `RustEngine.openLane()` gives a `CoreLane` with the LaneDrive shape.
- `kvm.ts` opens the lane through `KvmDeps.openLane` (set by the controller on the Rust engine), falling back to `LaneDrive`. Its pointer math stays in TS: it is per-motion arithmetic fed by the Rust `kvm-capture` helper, with no mesh or crypto work left.
- `packages/core/test/kvm-lane.test.ts` runs its LaneDrive cases on both lanes against the same fake phone: 6/6 pass.
- `remote.ts`: no move. Its input already runs in Rust (`meshdrop-helper remote-input`); what is left is Electron and OS glue (the laser window, `.desktop` app list, `pw-play` ringing), with no engine or mesh work.
- `controller.ts`: no trim beyond the two seams above. Its remaining code is the Electron IPC and settings glue the plan keeps in TS.
- Phase 6 is done on the desktop. **Next:** Phase 7 (Android on the Rust engine).

### Phase 7: optional, after the switch (2 to 3 sessions)
- **CLI:** done in nightly 0.13.3-nightly.20261220.2 (`src/bin/meshdrop.rs`).
- **Android on the same engine:** replace the Java engine through JNI, which `apps/android/rust-core` already uses. Then one engine runs on every platform and the two can no longer drift apart.

**Total:** about 18 sessions for Phases 0 to 6, and 2 to 3 more for Phase 7.

**Status: Phase 7 Android, session 1 (the base).**
- `packages/core-rs/src/jni_api.rs` has `RustCore.listen()`: engine events and core requests go to the static Java method `RustCore.onCore(String)`. The class is kept as a global reference, because threads started by the core cannot look up app classes on Android.
- `engine/rust/RustEngineCore.java` creates an engine and makes any `engine_api` call by name. Events arrive in order on one thread. Requests are answered on a pool: `flush` and `app` work; `stream`, `bt*` and `reachRun` answer with an error for now.
- `RustEngineCoreTest` passes on the JVM against the host JNI build: two engines pair, an app message is answered from Java, and events arrive.
- The core compiles for `aarch64-linux-android` (`--lib --no-default-features --features jni`). It has not run on a phone.
- `apps/android/rust-core` does **not** link the core yet, although the comment in `RustCore.java` says so. Linking it makes `RustCore.available()` true, which also switches `BtLink` to Rust, so do that only together with the switch.
- **Next:** a Java engine with the public API of `Engine.java` (75 public methods, 2157 lines) on top of `RustEngineCore`, behind a switch, in groups: devices and pairing, send and outbox, links and guest, sync, streams, Bluetooth. Then link, build the APK and test on the phone.

**Status: Phase 7 Android, session 2 (identity, devices, pairing).**
- `engine/rust/RustEngine.java` has the `Engine.java` API on the core for lifecycle, events, devices, pairing (not by QR link), receiving on/off, link policy and app messages. It takes the same `EngineConfig` and opens the same home folder. The app does not use it yet.
- **Identity:** the core takes `identity: {keyPkcs8, certDer}` (base64) in its options. Java opens the Keystore-sealed `key.bin` and hands the key over in memory; the core writes no copy. A test takes over a Java engine's home, checks the sealed key is untouched, and goes back to the Java engine.
- **Fixed:** the sender refused symlinks with the x86 value of `O_NOFOLLOW`, which means something else on arm64. It now uses `libc::O_NOFOLLOW`.
- **Refused at creation for now:** an inbox that is not a folder, and Bluetooth.
- **Not wired yet:** `cfg.resolver`, `cfg.syncFolders`, `cfg.activity` (wake locks) and `cfg.lanAddrs`; pairing by link; subnet scan.
- **Platform seams the core needs before the switch:**
  1. Inbox: the core writes into a folder. Android publishes finished files to MediaStore (`MediaStoreSink`), so let the core finish each file in the app's private folder and ask Java to publish it and answer with where it landed.
  2. Sending: `content://` sources (`UriSource`) have no path. Pass an open file descriptor from Java and read it by position; the outbox must keep the URI and ask Java to open it again on resume.
  3. Sync: SAF folders (`SafSyncFolder`) have no path either.
  4. Bluetooth: `btBonded`, `btDial`, `btListen` and `btStop` answered through `AndroidBt`.
- **Next:** seams 1 and 2 with the send and outbox group.

**Status: Phase 7 Android, session 3 (transfers, links, mesh, folder sync).** `RustEngine.java` now covers everything the app calls except live streams and Bluetooth. The app still runs the Java engine.
- **Files only the app can reach** (`core-rs/src/appfiles.rs`, answered by `engine/rust/AppFiles.java`): the core asks one small request per step.
  - *Inbox:* with `inboxSink: true`, partial data stays in `<home>/inbox-core` with the same crash-safe log, and Java publishes each finished file (`InboxSink`, MediaStore on Android). Guest and link uploads land the same way.
  - *Sources:* a file is sent by reference. Java hands over an open descriptor (`FdSource.detachFd`), and the core reads it by position. The outbox keeps the reference. An outbox entry written by either engine is finished by the other.
  - *Synced folders:* a picked folder is reached through `SyncFolder`. Unfinished downloads stay in `<home>/sync/partial`. There is no watcher, so a round that found or made changes tells the partner to pull.
- **Also in `RustEngine`:** clipboard, print and burn sends, `resumePending`, the outbox list, wake-lock activity, guests, internet links, QR pair links, subnet scan, joining, hub status, relay list, network change and idle mode.
- **New in the core for phones:** `networkChanged`, `setIdle`, `manualReprobeMs` (paired devices that are gone are forgotten; the desktop leaves it off) and `cliPoll: false` (no one-second poll of the home folder).
- **Fixed in the shared code (the desktop has it too):** an internet link made by a member read each sealed file into memory whole; it now uploads slice by slice. A hub link that was stopped while a message arrived could report "offline" twice.
- **Tests:** `RustEngineFilesTest`, `RustEngineLinksTest`, `RustEngineMeshTest` and `RustEngineSyncTest`, against the Java engine and a Node hub.
- **Not tested yet:** the descriptor path (`detachFd`) and MediaStore need a phone; the JVM tests answer with paths.
- **To decide at the switch:** half-received files of the Java engine (`<home>/inbox-state`) are not taken over. The sender starts those again.
- **Not offered by the core:** `probeDirectoryAddrs` (a test switch) and `guestPort()`.

**Status: Phase 7 Android, session 4 (live streams and Bluetooth).** `RustEngine.java` now covers everything the app calls. The app still runs the Java engine.
- **Live streams:** `streamOpen` connects in the core and hands the app a loopback pipe (`streamFrom`, `streamTo`). Over Bluetooth it takes the link's priority lane, and the camera is refused there.
- **Bluetooth:** the core runs the links (`bt.rs`, as on the desktop). `engine/rust/AppRadio.java` answers `btBonded`, `btDial`, `btListen` and `btStop` from `BtPlatform`, and pumps each RFCOMM socket to a loopback pipe. The phone's `fill` frames are on.
- **`restartBluetooth`:** the core waits until the app has closed its old listening socket before it asks for a new one.
- **Small pipe buffers (8 KB) for RFCOMM, on the core's side for the desktop too:** a loopback socket holds up to 3.8 MB by default. On a 200 KB/s radio that is about 20 s of file data ahead of live sound. With small buffers a stream starts and ends in about 0.5 s beside a running file.
- **Tests:** `RustEngineLiveTest`, against Node and Java engines with a faked radio.
- **Not tested yet:** a real RFCOMM socket and real sound need the phone.

**Status: Phase 7 Android, session 5 (the app logic on either engine; device files).** The app still runs the Java engine.
- **One interface:** `engine/MeshEngine.java` holds every engine call the app makes. `Engine` and `RustEngine` implement it, `AppController` uses only it, and `MeshEngine.create(cfg, rust)` picks one. A taken port is a `BindException` on both.
- **Tests:** `AppControllerTest` runs every case on the Java engine and on the Rust one.
- **Device files moved to the core for both apps** (`core-rs/src/fsshare.rs`, a port of `fsshare.ts` and `FsShare.java`): the core answers `{kind:'fs'}` messages itself and asks the app only which folders are shared (`fsRoots`). `fsDownload` and `fsUpload` copy four pieces at a time. On the desktop, a 10 MB file on loopback took 43 ms, against 132 ms with the TypeScript copy.
- **WebDAV:** on the Rust engine Android uses the core's `fsdav.rs` (with its read-ahead) and no longer needs `FsDav.java`.
- **Stricter than before:** an upload piece never goes through a link left at the `.meshdrop-part` name.
- **Still Java:** `AppController` itself (state, events, actions), settings, history. The desktop's `controller.ts` does the same work, so both are best moved together.
- **Next:** link the core into the APK behind a switch and test it on a phone. The controller works on both engines now, so this can come before the controller's own move.

**Status: Phase 7 Android, session 6 (the Rust engine in the APK, behind a switch).** The Java engine stays the default.
- **Library:** `apps/android/rust-core` links `meshdrop-core` (feature `jni`); `libmeshdrop_native.so` grows from 0.35 MB to 8.6 MB. It now unwinds on a panic, so the core can answer it as an error.
- **Switch:** Settings › Network › Engine, "Use the new Rust engine (experimental)" (`rustEngine`, off by default). It changes the engine while the app runs and keeps the identity, trust and history. After two native crashes in a row (Android 11 and later) the app goes back to the Java engine by itself.
- **Bluetooth links of the Java engine stay Java** in the app (`RustCore.inJavaEngine()`): only JVM tests mix the two.
- **Fixed for Android:** SELinux refuses hard links to every app (`EACCES`). `trust.rs` and `uploads.rs` now fall back to a rename, as `inbox.rs` did already.
- **R8** keeps `RustCore`, its native methods and `onCore`: the core finds them by name.
- **Tried on a phone** (TECNO LG7n, Android 12, debug build): start, pairing, files and folders both ways with equal SHA-256, device files, app messages, discovery, switching the engine while it runs.
- **Not tried on a phone:** Bluetooth links, mesh and hub, guests, folder sync on a picked folder, live sound and camera, a long time with the screen off, the signed release build.
- **To try it:** `gradle -PtestApp :app:assembleDebug` builds `io.github.hafijbge.meshdrop.test`, which installs beside the real app with its own data. `DebugCommands` CALL runs any controller call over adb.
- **Next:** try the rest of the list on a phone, then make Rust the default.

**Status: app work moved to Rust (after session 6).**
- **Transfer rows and received history** (`core-rs/src/book.rs`): the core reduces its own engine events into the rows both apps show, so progress no longer crosses into JavaScript or Java. The desktop uses it through `transfers.ts` and `history.ts`, Android through `TransferRows.java` and `HistoryStore.java`. The same `desktop-history.json` is used.
- **Google Drive requests and transfers** (`core-rs/src/drive.rs`): listing, folders, Trash, checksums, and uploads and downloads that resume, for both apps. After a failed chunk it asks Google which byte it has. A download that gets `200` instead of `206` starts the file again (it was appended before), and Android now rejects a download with a wrong checksum.
- **Phone commands of Android Desk** (`meshdrop-helper phone`, `phone_ops.rs`): calls, text messages, quick settings, dark mode. A text message with line breaks is no longer cut at the first line.
- **Share to Xiaomi** (`core-rs/src/qrshare.rs`): both directions. Android joins or hosts the hotspot and stores the files.
- **Settings** (`core-rs/src/settings.rs`): reading, checking and saving, with the rules of each app. Nothing is kept in the core between calls. Android still reads the file in Java at start, because the "Rust engine" switch is in it; changes go through the core once the switch is on.
- **The saved Google Drive queue** (`core-rs/src/drive_queue.rs`, PC only): the same `gdrive-queue.sqlite3`, which transfers start next, pausing, resuming, cancelling and priorities (one change of the file each), and what becomes of a transfer that ended early: retry, fail, or wait for its source. `gdrive-queue.test.ts` runs the same random changes on the core and on the TypeScript fallback and compares the files. SQLite is built into the PC addon and the command line, not into the Android library.
- **Google Drive accounts and sign-in** (`core-rs/src/drive_auth.rs`): the sign-in page's address, tokens and their renewal, whose Drive it is, and on the PC the list of accounts (switch, remove, sign out). The app still opens the browser and takes the answer on its loopback address. Android's sign-in through the core now checks `state` and uses PKCE; its Java code does neither.
- **Live Sync of a Drive folder** (`core-rs/src/drive_sync.rs`, used by the PC app): scanning, comparing, making folders, moving deleted files to Trash, and the stop that asks before a mass delete. Two gaps of the TypeScript round are closed: a folder that cannot be read no longer counts as deleted files, and a file Drive refused to trash is tried again. Hidden files are still synced, as the helper's scan did: leaving them out would trash them on Drive in mirror mode. The app still starts the rounds, watches the folder and queues the uploads.
- **Removed:** the helper's `gdrive-hash`, `gdrive-api` and `gdrive-queue`, which the core replaces.
- **Switches:** on Android all of this follows the "Rust engine" setting (`RustCore.chosen()`), still off by default. On the desktop it follows `MESHDROP_ENGINE`; the TypeScript code stays as the fallback.
- **Already in Rust before this:** hotspot, Bluetooth, wireless ADB, phone setup, input injection and keyboard/mouse capture (`meshdrop-helper`).
- **Uploading a folder to Drive, and the folder check** (`core-rs/src/drive_folder.rs`, used by the PC app): what of a folder is on Drive already, making its folders there, the same comparison for single files, and the check that everything arrived. They run as jobs of `drive_sync.rs` (`driveSyncWait`, `driveSyncStop`). When a folder that could not be made ready is tried again is said by `drive_queue.rs`. The app asks the person, queues the files as their folders come, and starts the retries. One gap is closed, in the TypeScript fallback too: a folder with a part that could not be read is no longer called safe to delete. `gdrive-folder.test.ts` runs the same cases on both.
- **The mounted Drive** (`core-rs/src/drive_mount.rs`, used by the PC app): what a paste into it uploads, removing the source of a Cut, moving, copying and trashing on Drive itself, and the answers of its WebDAV server. The app keeps the two local servers (WebDAV with the sign-in page, and the paste socket) and passes on the bytes of a file that is opened. `gdrive-mount-core.test.ts` runs the same cases on the core and on TypeScript.
- **When Drive work is due** (`core-rs/src/drive_clock.rs`, used by the PC app): one clock watches the Live Sync folders and says when a round, a waiting folder upload or the queue is due. It replaces the app's timers and one helper process per folder. A folder that was replaced by another is watched again.
- **Android Desk's windows** (`apps/desktop/native/helper/src/desk.rs` and `desk_awake.rs`, used by the PC app): one helper process while the app runs. It starts scrcpy, fills the dock, does what the toolbar asks (App Groups, turning, joining, keys), links a phone's theme to the PC's, and holds an older phone awake while it has a window. When the app goes away, however it ends, the windows close and the phones get their own settings back. `engines.ts` keeps the calls of the app and the TypeScript fallback for a PC without the helper. `desk-session.test.ts` runs it with a made-up phone and a made-up scrcpy.
- **Shared keyboard and mouse** (`core-rs/src/kvm.rs`, used by the PC app): the session that crosses to a phone, drives it and comes home, with adb, the injector and QR pairing. Pointer moves no longer pass through the app's JavaScript. The app (`kvm-core.ts`) keeps the QR picture, the translations and the app messages. `kvm.test.ts` runs the same cases on the core and on TypeScript.
- **The main app actions:** `packages/core-rs/src/appcore.rs` decides for both apps what `controller.ts` and `AppController.java` each decided before. Calls are `app {do, ...}`:
  - `message`: checks and cleans every app message from another device, or gives the refusal. It also turns the Remote page's events into input for the helper.
  - `schedule`: keeps the sends that wait for their time, in the same `scheduled.json`.
  - `file` and `announce`: put received files in folders by kind, and say what goes on the clipboard, what is printed and what the notices are. The apps translate the notices.
  - `measure`, `runnable`, `page` and `watchFind`: the size of a send, files that would start a program, a page to go on with, and the watch party with a code.
  - One change on Android: a bad phone number is refused before the app looks at its permissions.
  - The checks in TypeScript and Java stay as the fallback, for when the other engine is chosen.
- **Windows:** the core and the command line compile for Windows (`x86_64-pc-windows-gnu`, `apps/desktop/scripts/build-core-win.sh`).
  - `packages/core-rs/src/os.rs` holds what differs between Linux/Android and Windows: reading at a place, file ids, private files, links, everyday paths, error numbers, local time, processes and hidden typing. The rest of the core has no Windows code apart from a few lines.
  - The Node-API functions are looked up in the running program, whatever its name is (`MeshDrop.exe` or `node.exe`).
  - The installer packs `resources\core\` when `apps/desktop/build/core-win/` is there; without it, or when the addon does not load, the TypeScript engine runs as before.
  - Not in the core on Windows: the shared mouse and keyboard, Android Desk and what else needs `meshdrop-helper`. They were Linux only before.
  - Listeners ask for IPv4 and IPv6 together (`os::listen_everywhere`), since Windows keeps a `[::]` socket to IPv6, and go on after a client that hangs up too soon (`os::accept`).
  - **Tried in Wine 10 on Linux, not on Windows itself yet.** There the engine tests give what they give on Linux, apart from six that need `openssl` or Unix signals. The Windows and Linux command lines sent a folder to each other in both directions, and the installed app received one. What Wine cannot show and what to do on Windows 11: `docs/windows.md`.
- **Stays TypeScript or Java:** what only the app can do: windows, notices, the clipboard, permissions, the camera and sound streams, hotspots, Bluetooth, and starting the engine.
- **Not tried:** the Rust Drive code with a real Google account, and Share to Xiaomi with a real Xiaomi phone. Both were tested against servers on the same computer. Android Desk's windows in Rust were tried with a real tablet (Android 16, over Wi-Fi).

---

## Risks and how each is handled
- **A wire mismatch with Android.** Handled by the vectors per layer, the Rust↔Java gate per phase, and keeping TypeScript as the fallback engine.
- **TLS details:** rustls must accept any well-formed self-signed P-256 certificate with no validity checks. This needs a custom `ServerCertVerifier` and `ClientCertVerifier` that pin the SPKI hash. It is tested against a certificate made by AndroidKeyStore.
- **New crates the cache lacks** (`napi`, `p256` if needed): fetching them needs a network build once. `ring` covers the crypto, so HPKE can be built without a new crate.
- **Uncommitted work.** None of the current nightly work is committed. Commit a baseline before Phase 0, because this plan touches the engine every other part depends on.
- **Packaging size:** the addon adds a few MB to the `.deb`. That is measured in Phase 0.

## Order of the first three sessions
1. Phase 0, then Phase 1 identity, x509 and canonical (vectors passing).
2. The rest of Phase 1.
3. Phase 2 TLS and the receive side.

To start, say:
> **"Do Phase 7 session 7 in `CORE_RUST_PLAN.md`: try the Rust engine on a phone, then make it the default"**
