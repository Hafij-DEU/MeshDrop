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
- Left for session 2:
  - `hub/server.ts` and `hub/held.ts` in Rust (the hub itself, `addMember`, `revoke`, the ingress).
  - An inviter that forwards a join to its online hub link (`requestJoin` exists; the join handler does not use it yet).
  - Relay hubs: `relays.ts`, moving to a relay while the main hub is away, failback, and draining held files from relay hubs.
  - The Android half of the gate (no phone was attached).

### Phase 5: the other services (3 sessions)
- `bt/links.ts`: Bluetooth links over the existing `meshdrop-helper bluetooth` socket.
- `localsend/*`: LocalSend v2.
- `guest/*`, `links/*`, `watch/*`: the guest tier, internet links and watch rooms. The HTML pages are copied as they are.
- `sync/*`: folder sync and photo backup.
- `reach/*`: ACME, NAT, the tunnel and DuckDNS.
- `addons.ts`: add-on transports become a small Rust trait plus a JavaScript bridge, so existing add-ons keep loading.

### Phase 6: the engine and the switch (2 sessions)
- `engine.ts` (2,931 lines): the orchestrator in Rust, built on Phases 1 to 5.
- The Node-API `Engine` class: the same methods and events as today, behind `MESHDROP_ENGINE=rust`.
- Then the files that were waiting on it:
  - `fsdav` calls the mesh directly;
  - `kvm.ts` stepping and routing move into `kvm-capture`;
  - `remote.ts` sits next to `remote-input`;
  - `controller.ts` keeps only the Electron-facing glue.
- **Gate:** the full interop matrix, then Rust becomes the default engine in a nightly.

### Phase 7: optional, after the switch (2 to 3 sessions)
- **CLI:** `meshdrop` (`cli.ts`, 854 lines) as a Rust binary from the same crate.
- **Android on the same engine:** replace the Java engine through JNI, which `apps/android/rust-core` already uses. Then one engine runs on every platform and the two can no longer drift apart.

**Total:** about 15 sessions for Phases 0 to 6, and 2 to 3 more for Phase 7.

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
> **"Test Rust↔Android (Phases 2 to 4), then do Phase 4 session 2 (the hub server) of `CORE_RUST_PLAN.md`"**
