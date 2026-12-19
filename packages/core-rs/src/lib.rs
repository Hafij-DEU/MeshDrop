//! MeshDrop's engine in Rust: wire protocol v1 (docs/protocol.md), byte-compatible with the
//! TypeScript engine (`packages/core`) and the Android Java engine. Built up one layer at a time
//! (CORE_RUST_PLAN.md); every layer passes the frozen vectors in protocol/vectors/.
//!
//! The Node-API addon exports one function, `call(requestJson) -> responseJson`, like the
//! second-screen addon: `{"op": ..., ...}` in, `{"ok": true, "value": ...}` or
//! `{"ok": false, "error": "..."}` out.

pub mod books;
pub mod canonical;
pub mod discovery;
pub mod chunk;
pub mod hpke;
pub mod hub_client;
pub mod identity;
pub mod inbox;
pub mod lanes;
pub mod members;
pub mod mesh;
pub mod pairing;
pub mod receiver;
pub mod recovery;
pub mod rootkey;
pub mod sanitize;
pub mod sender;
pub mod tls;
pub mod trust;
pub mod x509;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

type EventQueue = Arc<Mutex<Vec<Value>>>;

fn test_events() -> &'static Mutex<std::collections::HashMap<u16, EventQueue>> {
    static Q: std::sync::OnceLock<Mutex<std::collections::HashMap<u16, EventQueue>>> = std::sync::OnceLock::new();
    Q.get_or_init(Default::default)
}

type DiscoveryEntry = (discovery::Discovery, EventQueue);

fn test_discoveries() -> &'static Mutex<Vec<DiscoveryEntry>> {
    static D: std::sync::OnceLock<Mutex<Vec<DiscoveryEntry>>> = std::sync::OnceLock::new();
    D.get_or_init(Default::default)
}

type BookEntry = (String, Arc<Mutex<books::PairBook>>, Arc<Mutex<books::InviteBook>>);

fn test_books() -> &'static Mutex<std::collections::HashMap<u16, BookEntry>> {
    static B: std::sync::OnceLock<Mutex<std::collections::HashMap<u16, BookEntry>>> = std::sync::OnceLock::new();
    B.get_or_init(Default::default)
}

/// Mesh members (re-read from disk, so a test can move the list) plus manually paired devices.
struct TestTrust {
    members: Box<dyn Fn() -> Option<Arc<members::MembershipStore>> + Send + Sync>,
    manual: Arc<Mutex<trust::TrustStore>>,
}

impl trust::TrustSource for TestTrust {
    fn is_trusted(&self, d: &str) -> bool {
        let c = members::CompositeTrust { members: (self.members)(), manual: TrustOf(&self.manual) };
        c.is_trusted(d)
    }
    fn get(&self, d: &str) -> Option<trust::TrustedDevice> {
        let c = members::CompositeTrust { members: (self.members)(), manual: TrustOf(&self.manual) };
        trust::TrustSource::get(&c, d)
    }
}

struct TrustOf<'a>(&'a Mutex<trust::TrustStore>);

impl trust::TrustSource for TrustOf<'_> {
    fn is_trusted(&self, d: &str) -> bool {
        self.0.lock().unwrap().is_trusted(d)
    }
    fn get(&self, d: &str) -> Option<trust::TrustedDevice> {
        trust::TrustSource::get(&*self.0.lock().unwrap(), d)
    }
}

type HubEntry = (hub_client::HubClient, EventQueue);

fn test_hubs() -> &'static Mutex<Vec<HubEntry>> {
    static H: std::sync::OnceLock<Mutex<Vec<HubEntry>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

/// The engine's async runtime (one per process, started on first use).
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(4).thread_name("meshdrop-core").enable_all().build().expect("tokio runtime"))
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    if s.len() % 2 != 0 {
        bail!("odd hex length");
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("bad hex")).collect()
}

fn s<'a>(req: &'a Value, k: &str) -> Result<&'a str> {
    req.get(k).and_then(Value::as_str).with_context(|| format!("missing string field {k}"))
}

/// One request from JavaScript.
///
/// `json` carries JSON text (not a parsed value) where exact UTF-16 strings matter: JavaScript
/// sends `JSON.stringify(x)`, which escapes lone surrogates, and Rust parses it with JS semantics.
pub fn dispatch(req: &Value) -> Result<Value> {
    Ok(match s(req, "op")? {
        "version" => json!(VERSION),
        "canonical" => json!(canonical::canonical_text(s(req, "json")?)?),
        "deviceId" => json!(identity::device_id_of(&unhex(s(req, "certDerHex")?)?)),
        "identity" => {
            let dir = PathBuf::from(s(req, "dir")?);
            if !dir.is_absolute() {
                bail!("identity: dir must be absolute");
            }
            let id = identity::load_or_create(&dir)?;
            json!({
                "deviceId": id.device_id,
                "certDerHex": identity::hex(&id.cert_der),
                "spkiDerHex": identity::hex(&x509::spki_der(canonical::public_point(&id.key))),
            })
        }
        "x509Tbs" => {
            let pkcs8 = identity::pem_decode("PRIVATE KEY", s(req, "privateKeyPem")?)?;
            let key = identity::key_from_pkcs8(&pkcs8)?;
            let spki = x509::spki_der(canonical::public_point(&key));
            json!(identity::hex(&x509::tbs(&spki, &unhex(s(req, "serialHex")?)?, s(req, "commonName")?)))
        }
        "verifyDomain" => {
            let point = x509::spki_point(&unhex(s(req, "spkiDerHex")?)?)?;
            json!(canonical::verify_domain(s(req, "domain")?, s(req, "payload")?.as_bytes(), s(req, "sig")?, &point))
        }
        "safeRelPath" => {
            let canonical::JVal::Str(p) = canonical::parse(s(req, "json")?)? else { bail!("path must be a string") };
            json!(sanitize::safe_rel_path(&p)?)
        }
        "serializeManifest" => json!(chunk::serialize_manifest(&canonical::parse(s(req, "json")?)?)?),
        "createOffer" => {
            let sk = hpke::secret_from_pkcs8(&unhex(s(req, "pkcs8Hex")?)?)?;
            let peer = hpke::public_from_point(&x509::spki_point(&unhex(s(req, "peerSpkiHex")?)?)?)?;
            let (offer, ctx) = chunk::create_offer(s(req, "deviceId")?, &sk, &peer, &canonical::parse(s(req, "json")?)?, None)?;
            json!({ "offer": offer, "ctx": chunk::export_ctx(&ctx) })
        }
        "acceptOffer" => {
            let sk = hpke::secret_from_pkcs8(&unhex(s(req, "pkcs8Hex")?)?)?;
            let sender = hpke::public_from_point(&x509::spki_point(&unhex(s(req, "senderSpkiHex")?)?)?)?;
            let (m, ctx) = chunk::accept_offer(s(req, "deviceId")?, &sk, &sender, req.get("offer").context("missing offer")?)?;
            json!({ "manifestJson": chunk::serialize_manifest(&m)?, "ctx": chunk::export_ctx(&ctx) })
        }
        "sealChunk" | "openChunk" => {
            let ctx = chunk::import_ctx(s(req, "ctx")?)?;
            let n = |k: &str| req.get(k).and_then(Value::as_u64).filter(|v| *v <= u32::MAX as u64).with_context(|| format!("missing u32 field {k}"));
            let (f, i, data) = (n("fileId")? as u32, n("index")? as u32, unhex(s(req, "dataHex")?)?);
            let out = if s(req, "op")? == "sealChunk" { chunk::seal_chunk(&ctx, s(req, "sessionId")?, f, i, &data)? } else { chunk::open_chunk(&ctx, s(req, "sessionId")?, f, i, &data)? };
            json!(identity::hex(&out))
        }
        "validateList" => json!(canonical::canonical(&mesh::validate_list(&canonical::parse(s(req, "json")?)?)?)?),
        "verifySigned" => {
            let point = x509::spki_point(&unhex(s(req, "anchorSpkiHex")?)?)?;
            json!(canonical::canonical(&mesh::verify_signed(&canonical::parse(s(req, "json")?)?, &point)?)?)
        }
        "openFrame" => {
            let frame = unhex(s(req, "frameHex")?)?;
            let point = x509::spki_point(&unhex(s(req, "senderSpkiHex")?)?)?;
            let (h, body) = mesh::decode_frame(&frame)?;
            mesh::open_envelope(&h, body, |_| Some(point.clone()))?;
            json!({ "header": canonical::canonical(&h)?, "bodyHex": identity::hex(body) })
        }
        "parseInvite" => {
            let i = mesh::parse_invite_uri(s(req, "uri")?)?;
            json!({ "secretHex": identity::hex(&i.secret), "inviter": i.inviter, "mesh": i.mesh, "lan": i.lan.iter().map(|a| json!({"host": a.host, "port": a.port})).collect::<Vec<_>>(), "hubUrls": i.hub_urls, "expiresAt": i.expires_at, "uri": mesh::invite_uri(&i) })
        }
        "parsePair" => {
            let p = mesh::parse_pair_link_uri(s(req, "uri")?)?;
            json!({ "secretHex": identity::hex(&p.secret), "owner": p.owner, "alias": p.alias, "lan": p.lan.iter().map(|a| json!({"host": a.host, "port": a.port})).collect::<Vec<_>>(), "expiresAt": p.expires_at, "uri": mesh::pair_link_uri(&p) })
        }
        "joinProof" => json!(mesh::join_proof(&unhex(s(req, "secretHex")?)?, s(req, "newId")?, s(req, "inviter")?)),
        "recoveryImport" => {
            let weak = req.get("weak").and_then(Value::as_bool).unwrap_or(false);
            let (pem, m) = recovery::import(s(req, "text")?, s(req, "passphrase")?, weak)?;
            json!({ "rootKeyPem": pem, "membership": canonical::canonical(&m)? })
        }
        "linkSealManifest" => json!(identity::hex(&lanes::link_seal_manifest(&unhex(s(req, "keyHex")?)?, s(req, "linkId")?, &canonical::parse(s(req, "json")?)?)?)),
        "uploadKey" => json!(identity::hex(&lanes::upload_key(&unhex(s(req, "keyHex")?)?, s(req, "linkId")?, &unhex(s(req, "saltHex")?)?)?)),
        "trustAdd" => {
            let mut st = trust::TrustStore::open(std::path::Path::new(s(req, "file")?))?;
            st.add(req.get("device").context("missing device")?)?;
            json!(st.list().iter().map(trust::TrustedDevice::to_json).collect::<Vec<_>>())
        }
        "trustList" => json!(trust::TrustStore::open(std::path::Path::new(s(req, "file")?))?.list().iter().map(trust::TrustedDevice::to_json).collect::<Vec<_>>()),
        "pairingCode" => json!(trust::pairing_code(s(req, "a")?, s(req, "b")?)),
        // test servers and clients for the TLS interop tests
        "tlsEchoServe" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let cfg = tls::server_config(&id)?;
            let listener = runtime().block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
            let port = listener.local_addr()?.port();
            runtime().spawn(tls::serve(listener, cfg, |peer, req| async move {
                let (method, path) = (req.method().to_string(), req.uri().path().to_string());
                let body = tls::read_body(req, 1 << 20).await.unwrap_or_default();
                tls::json_response(200, &json!({ "peer": peer.as_deref(), "method": method, "path": path, "bodyHex": identity::hex(&body) }))
            }));
            json!(port)
        }
        "tlsRequest" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let cfg = tls::client_config(&id)?;
            let port = req.get("port").and_then(Value::as_u64).context("missing port")? as u16;
            let (host, expect, method, path, body) = (s(req, "host")?, s(req, "expect")?, s(req, "method")?, s(req, "path")?, unhex(s(req, "bodyHex")?)?);
            let r = runtime().block_on(async {
                let conn = tls::connect_pinned(host, port, cfg, expect, tls::DEFAULT_CONNECT_TIMEOUT).await?;
                tls::pinned_request(conn, method, path, body.into(), &[("content-type", "application/octet-stream".into())], tls::DEFAULT_REQUEST_IDLE_TIMEOUT).await
            })?;
            json!({ "status": r.status, "json": r.json()?, "body": String::from_utf8_lossy(&r.body) })
        }
        // a receiver for the cross-engine transfer tests; events are polled with receiverEvents
        "receiverServe" => {
            let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
            let trust: Arc<dyn trust::TrustSource> = Arc::new(trust::TrustStore::open(std::path::Path::new(s(req, "trustFile")?))?);
            let inbox = Arc::new(inbox::Inbox::new(s(req, "inbox")?));
            let events = Arc::new(Mutex::new(Vec::<Value>::new()));
            let sink = events.clone();
            let rx = receiver::Receiver::new(receiver::Options {
                id,
                trust,
                inbox,
                on_event: Box::new(move |e| sink.lock().unwrap().push(e)),
                alias: Some("Rust receiver".into()),
                device_type: None,
                membership: None,
                accepting: None,
                on_join: None,
                on_pair: None,
            });
            let listener = runtime().block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
            let port = listener.local_addr()?.port();
            test_events().lock().unwrap().insert(port, events);
            runtime().spawn(receiver::serve(listener, rx));
            json!(port)
        }
        "receiverEvents" => {
            let port = req.get("port").and_then(Value::as_u64).context("missing port")? as u16;
            let q = test_events().lock().unwrap().get(&port).cloned().context("no such receiver")?;
            let drained: Vec<Value> = q.lock().unwrap().drain(..).collect();
            json!(drained)
        }
        // a Rust send for the cross-engine transfer tests (blocking; `abortAfterBytes` pauses it)
        "sendFiles" => {
            let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
            let t = sender::Target {
                device_id: s(req, "deviceId")?.into(),
                host: s(req, "host")?.into(),
                port: req.get("port").and_then(Value::as_u64).context("missing port")? as u16,
                point: unhex(s(req, "point")?)?,
            };
            let mut items = Vec::new();
            for it in req.get("items").and_then(Value::as_array).context("missing items")? {
                let path = || it.get("srcPath").and_then(Value::as_str).map(PathBuf::from).context("missing srcPath");
                items.push(match it.get("kind").and_then(Value::as_str) {
                    Some("file") => sender::SendItem::File(path()?),
                    Some("dir") => sender::SendItem::Dir(path()?),
                    Some("text") => sender::SendItem::Text { text: it.get("text").and_then(Value::as_str).unwrap_or_default().into(), clipboard: it.get("clipboard") == Some(&json!(true)) },
                    _ => bail!("invalid send item"),
                });
            }
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut o = sender::SendOptions { cancel: Some(cancel.clone()), concurrency: req.get("concurrency").and_then(Value::as_u64).map(|c| c as usize), ..Default::default() };
            if let Some(dir) = req.get("outbox").and_then(Value::as_str) {
                o.outbox = Some(Arc::new(sender::Outbox::new(dir)));
            }
            if let Some(d) = req.get("retryDelaysMs").and_then(Value::as_array) {
                o.retry_delays_ms = Some(d.iter().filter_map(Value::as_u64).collect());
            }
            if let Some(limit) = req.get("abortAfterBytes").and_then(Value::as_u64) {
                let total = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let last: Arc<Mutex<std::collections::HashMap<u32, u64>>> = Arc::default();
                o.on_progress = Some(Arc::new(move |_sid: &str, fid: u32, sent: u64, _total: u64| {
                    let prev = last.lock().unwrap().insert(fid, sent).unwrap_or(0);
                    let all = total.fetch_add(sent.saturating_sub(prev), std::sync::atomic::Ordering::SeqCst) + sent.saturating_sub(prev);
                    if all >= limit {
                        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }));
            }
            let started = std::time::Instant::now();
            let r = runtime().block_on(async { tokio::spawn(async move { sender::send_to(id, &t, &items, &o).await }).await })?;
            let mut v = r.to_json();
            v["ms"] = json!(started.elapsed().as_millis() as u64);
            v
        }
        // mesh state files (mesh/members.ts) and the root key (mesh/rootkey.ts)
        "membersInit" => {
            let home = PathBuf::from(s(req, "home")?);
            let anchor = members::parse_anchor(s(req, "anchorPem")?)?;
            let signed = canonical::parse(s(req, "json")?)?;
            let st = members::MembershipStore::init(&home, &anchor, &signed)?;
            json!(st.version())
        }
        "membersLoad" => {
            let home = PathBuf::from(s(req, "home")?);
            match members::MembershipStore::load(&home)? {
                None => Value::Null,
                Some(st) => {
                    let mut cur = String::new();
                    canonical::stringify(&st.current(), &mut cur);
                    json!({ "version": st.version(), "current": cur })
                }
            }
        }
        "membersAccept" => {
            let home = PathBuf::from(s(req, "home")?);
            let st = members::MembershipStore::load(&home)?.context("no mesh state")?;
            let signed = canonical::parse(s(req, "json")?)?;
            let r = st.accept(&signed)?;
            let ids = req.get("check").and_then(Value::as_array).cloned().unwrap_or_default();
            let trusted: Vec<bool> = ids.iter().filter_map(Value::as_str).map(|d| trust::TrustSource::is_trusted(&st, d)).collect();
            let revoked: Vec<bool> = ids.iter().filter_map(Value::as_str).map(|d| st.is_revoked(d)).collect();
            json!({ "result": r.as_str(), "trusted": trusted, "revoked": revoked })
        }
        "rootKey" => {
            let home = PathBuf::from(s(req, "home")?);
            let had = rootkey::has_root_key(&home);
            let der = rootkey::load_or_create_root_key(&home)?;
            let key = identity::key_from_pkcs8(&der)?;
            json!({ "had": had, "point": identity::hex(canonical::public_point(&key)) })
        }
        "saveRootKey" => {
            rootkey::save_root_key(&PathBuf::from(s(req, "home")?), &unhex(s(req, "pkcs8")?)?)?;
            Value::Null
        }
        // discovery for the cross-engine tests; events are polled with discoveryEvents
        "discoveryStart" => {
            let self_ = discovery::Announce {
                device_id: s(req, "deviceId")?.into(),
                alias: s(req, "alias")?.encode_utf16().collect(),
                device_type: s(req, "deviceType")?.into(),
                port: req.get("port").and_then(Value::as_u64).context("missing port")? as u16,
            };
            let events = Arc::new(Mutex::new(Vec::<Value>::new()));
            let sink = events.clone();
            let mut o = discovery::Options::new(
                self_,
                Box::new(move |e| {
                    let v = match e {
                        discovery::Event::Peer(p) => json!({ "type": "peer", "peer": p.to_json() }),
                        discovery::Event::Lost(p) => json!({ "type": "lost", "peer": p.to_json() }),
                        discovery::Event::Error(m) => json!({ "type": "error", "message": m }),
                    };
                    sink.lock().unwrap().push(v);
                }),
            );
            o.port = req.get("discoveryPort").and_then(Value::as_u64).unwrap_or(53318) as u16;
            o.iface = req.get("iface").and_then(Value::as_str).map(str::parse).transpose()?;
            o.interval = std::time::Duration::from_millis(req.get("intervalMs").and_then(Value::as_u64).unwrap_or(5000));
            o.ttl = std::time::Duration::from_millis(req.get("ttlMs").and_then(Value::as_u64).unwrap_or(15000));
            o.announce = req.get("announce") != Some(&json!(false));
            let d = discovery::Discovery::new(o)?;
            let _g = runtime().enter();
            d.start();
            let handle = test_discoveries().lock().unwrap().len();
            test_discoveries().lock().unwrap().push((d, events));
            json!(handle)
        }
        "discoveryEvents" => {
            let (d, q) = test_discoveries().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such discovery")?;
            let drained: Vec<Value> = q.lock().unwrap().drain(..).collect();
            json!({ "events": drained, "peers": d.peers().iter().map(|p| p.to_json()).collect::<Vec<_>>() })
        }
        "discoveryProbe" => {
            // runs in the background (the peer may live in the calling process); the result arrives as a `probe` event
            let (d, q) = test_discoveries().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such discovery")?;
            let port = req.get("port").and_then(Value::as_u64).context("missing port")? as u16;
            let host = s(req, "host")?.to_string();
            runtime().spawn(async move {
                let r = d.probe(&host, port, std::time::Duration::from_millis(5000)).await;
                q.lock().unwrap().push(match r {
                    Ok(()) => json!({ "type": "probe", "ok": true }),
                    Err(e) => json!({ "type": "probe", "ok": false, "error": e.to_string() }),
                });
            });
            Value::Null
        }
        "discoveryStop" => {
            if let Some((d, _)) = test_discoveries().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize) {
                d.stop();
            }
            Value::Null
        }
        // a whole test device: receiver + join/pair routes + membership, mesh state from `home`
        "meshServe" => {
            let home = PathBuf::from(s(req, "home")?);
            let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
            let alias = s(req, "alias")?.to_string();
            let manual = Arc::new(Mutex::new(trust::TrustStore::open(&home.join("trust.json"))?));
            let pair_book = Arc::new(Mutex::new(books::PairBook::new(books::system_clock())));
            let invites = Arc::new(Mutex::new(books::InviteBook::new(books::system_clock())));
            let events = Arc::new(Mutex::new(Vec::<Value>::new()));
            let (sink, sink2) = (events.clone(), events.clone());
            let members_of = {
                let home = home.clone();
                move || members::MembershipStore::load(&home).ok().flatten().map(Arc::new)
            };
            let pair = pairing::PairHandler {
                id: id.clone(),
                alias: alias.clone(),
                book: pair_book.clone(),
                trust: manual.clone(),
                on_paired: Box::new(move |d, a| sink2.lock().unwrap().push(json!({ "type": "paired", "deviceId": d, "alias": a }))),
            };
            let join = pairing::JoinHandler { id: id.clone(), invites: invites.clone(), members: Box::new(members_of.clone()), hub: None, manual_trust: manual.clone(), queued: Mutex::new(Default::default()) };
            let trust: Arc<dyn trust::TrustSource> = Arc::new(TestTrust { members: Box::new(members_of.clone()), manual: manual.clone() });
            let rx = receiver::Receiver::new(receiver::Options {
                id: id.clone(),
                trust,
                inbox: Arc::new(inbox::Inbox::new(s(req, "inbox")?)),
                on_event: Box::new(move |e| sink.lock().unwrap().push(e)),
                alias: Some(alias),
                device_type: None,
                membership: Some(Box::new(move || {
                    members_of().map(|m| {
                        let mut t = String::new();
                        canonical::stringify(&m.current(), &mut t);
                        serde_json::from_str(&t).unwrap_or(Value::Null)
                    })
                })),
                accepting: None,
                on_join: Some(Box::new(move |p, b| join.handle(p, b))),
                on_pair: Some(Box::new(move |p, b| pair.handle(p, b))),
            });
            let listener = runtime().block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
            let port = listener.local_addr()?.port();
            test_events().lock().unwrap().insert(port, events);
            test_books().lock().unwrap().insert(port, (id.device_id.clone(), pair_book, invites));
            runtime().spawn(receiver::serve(listener, rx));
            json!(port)
        }
        "pairLinkCreate" | "inviteCreate" => {
            let port = req.get("port").and_then(Value::as_u64).context("missing port")? as u16;
            let (me, pb, ib) = test_books().lock().unwrap().get(&port).cloned().context("no such device")?;
            let lan = vec![mesh::Addr { host: "127.0.0.1".into(), port }];
            if s(req, "op")? == "pairLinkCreate" {
                let l = pb.lock().unwrap().create(&me, s(req, "alias")?, &lan);
                json!(mesh::pair_link_uri(&l))
            } else {
                let i = ib.lock().unwrap().create(&me, s(req, "mesh")?, &lan, &[], req.get("maxUses").and_then(Value::as_f64).unwrap_or(1.0));
                json!(mesh::invite_uri(&i))
            }
        }
        "pairByLink" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let (owner, a) = runtime().block_on(pairing::pair_by_link(&id, s(req, "uri")?, s(req, "alias")?))?;
            json!({ "owner": owner, "host": a.host, "port": a.port })
        }
        "joinViaLan" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let r = runtime().block_on(pairing::join_via_lan(&id, s(req, "uri")?, s(req, "alias")?, &PathBuf::from(s(req, "home")?)))?;
            json!(if r == pairing::Joined::Member { "member" } else { "provisional" })
        }
        "completeJoin" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let st = runtime().block_on(pairing::complete_join(&id, &PathBuf::from(s(req, "home")?)))?;
            json!(st.version())
        }
        "pullMembership" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let store = members::MembershipStore::load(&PathBuf::from(s(req, "home")?))?.context("no mesh state")?;
            let port = req.get("port").and_then(Value::as_u64).context("missing port")? as u16;
            json!(runtime().block_on(pairing::pull_membership(&id, &store, s(req, "deviceId")?, s(req, "host")?, port))?)
        }
        // a Rust device behind a hub (pinned hub link to 127.0.0.1:hubPort); events via hubStatus
        "hubDevice" => {
            let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
            let members = Arc::new(members::MembershipStore::load(&PathBuf::from(s(req, "home")?))?.context("no mesh state")?);
            let events = Arc::new(Mutex::new(Vec::<Value>::new()));
            let (sink, sink2) = (events.clone(), events.clone());
            let m2 = members.clone();
            let rx = receiver::Receiver::new(receiver::Options {
                id: id.clone(),
                trust: members.clone(),
                inbox: Arc::new(inbox::Inbox::new(s(req, "inbox")?)),
                on_event: Box::new(move |e| sink.lock().unwrap().push(json!({ "type": "receiver", "e": e }))),
                alias: Some("Rust member".into()),
                device_type: None,
                membership: Some(Box::new(move || Some(m2.current_json()))),
                accepting: None,
                on_join: None,
                on_pair: None,
            });
            let handler: hub_client::Handler = Arc::new(move |peer, method, path, ctype, body| {
                let rx = rx.clone();
                Box::pin(async move {
                    let mut b = hyper::Request::builder().method(method.as_str()).uri(path.as_str()).header("content-length", body.len());
                    if let Some(ct) = &ctype {
                        b = b.header("content-type", ct.as_str());
                    }
                    let req = b.body(receiver::body_of(body)).expect("request");
                    let res = rx.handle(Some(Arc::from(peer.as_str())), req).await;
                    let status = res.status().as_u16();
                    let content_type = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
                    use http_body_util::BodyExt;
                    let body = res.into_body().collect().await.map(|c| c.to_bytes()).unwrap_or_default();
                    hub_client::Answer { status, content_type, body, no_reply: false }
                })
            });
            let mut o = hub_client::HubOptions::new(id, members, handler, Box::new(move |e| sink2.lock().unwrap().push(e)));
            let port = req.get("hubPort").and_then(Value::as_u64).context("missing hubPort")? as u16;
            o.hub_lan = Some(Box::new(move || Some(mesh::Addr { host: "127.0.0.1".into(), port })));
            o.backoff_ms = vec![50, 50];
            let hc = hub_client::HubClient::new(o);
            let _g = runtime().enter();
            hc.start();
            let mut all = test_hubs().lock().unwrap();
            all.push((hc, events));
            json!(all.len() - 1)
        }
        "hubStatus" | "hubStop" | "hubSendStart" => {
            let (hc, q) = test_hubs().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such device")?;
            match s(req, "op")? {
                "hubStop" => {
                    hc.stop();
                    Value::Null
                }
                "hubStatus" => {
                    let drained: Vec<Value> = q.lock().unwrap().drain(..).collect();
                    json!({ "state": hc.state(), "linked": hc.linked_hub(), "directory": hc.directory(), "events": drained })
                }
                _ => {
                    // a send through the hub, in the background; its result arrives as a `send` event
                    let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
                    let to = s(req, "deviceId")?.to_string();
                    let items: Vec<sender::SendItem> = req.get("items").and_then(Value::as_array).context("missing items")?.iter().filter_map(|it| it.get("srcPath").and_then(Value::as_str)).map(|p| sender::SendItem::File(PathBuf::from(p))).collect();
                    let held = req.get("holdBytes").and_then(Value::as_u64);
                    let tr = Arc::new(hub_client::RelayTransport::new(id.clone(), hc.clone(), &to, held));
                    let t = sender::Target { device_id: to, host: String::new(), port: 0, point: unhex(s(req, "point")?)? };
                    let o = sender::SendOptions { transport: Some(tr), retry_delays_ms: Some(vec![10, 10]), ..Default::default() };
                    runtime().spawn(async move {
                        let r = tokio::spawn(async move { sender::send_to(id, &t, &items, &o).await }).await;
                        q.lock().unwrap().push(match r {
                            Ok(r) => json!({ "type": "send", "result": r.to_json() }),
                            Err(e) => json!({ "type": "send", "error": e.to_string() }),
                        });
                    });
                    Value::Null
                }
            }
        }
        "joinViaHub" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            runtime().block_on(hub_client::join_via_hub(&id, s(req, "uri")?, s(req, "alias")?, &PathBuf::from(s(req, "home")?)))?;
            Value::Null
        }
        other => bail!("unknown op {other}"),
    })
}

// ------------------------------------------------------------------------------------------------
// Node-API boundary (symbols come from the host process: Node or Electron)

type Env = *mut c_void;
type JsValue = *mut c_void;
type CallbackInfo = *mut c_void;

extern "C" {
    fn napi_get_cb_info(env: Env, info: CallbackInfo, argc: *mut usize, argv: *mut JsValue, this: *mut JsValue, data: *mut *mut c_void) -> i32;
    fn napi_get_value_string_utf8(env: Env, value: JsValue, buf: *mut c_char, size: usize, read: *mut usize) -> i32;
    fn napi_create_string_utf8(env: Env, text: *const c_char, size: usize, result: *mut JsValue) -> i32;
    fn napi_create_function(env: Env, name: *const c_char, len: usize, cb: extern "C" fn(Env, CallbackInfo) -> JsValue, data: *mut c_void, out: *mut JsValue) -> i32;
    fn napi_set_named_property(env: Env, target: JsValue, name: *const c_char, value: JsValue) -> i32;
}

fn reply(op: impl FnOnce() -> Result<Value>) -> String {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(op)) {
        Ok(Ok(v)) => json!({ "ok": true, "value": v }),
        Ok(Err(e)) => json!({ "ok": false, "error": format!("{e:#}") }),
        Err(_) => json!({ "ok": false, "error": "MeshDrop core stopped unexpectedly." }),
    }
    .to_string()
}

extern "C" fn call(env: Env, info: CallbackInfo) -> JsValue {
    let response = reply(|| {
        let (mut argc, mut value, mut size) = (1usize, ptr::null_mut(), 0usize);
        // Node-API owns env, info and value for the duration of this callback.
        unsafe {
            if napi_get_cb_info(env, info, &mut argc, &mut value, ptr::null_mut(), ptr::null_mut()) != 0
                || argc != 1
                || napi_get_value_string_utf8(env, value, ptr::null_mut(), 0, &mut size) != 0
                || size > 16 * 1024 * 1024
            {
                bail!("invalid core request");
            }
            let mut buf = vec![0u8; size + 1];
            let mut read = 0;
            if napi_get_value_string_utf8(env, value, buf.as_mut_ptr().cast(), buf.len(), &mut read) != 0 || read != size {
                bail!("cannot read core request");
            }
            dispatch(&serde_json::from_slice(&buf[..read]).context("core request is not JSON")?)
        }
    });
    let mut result = ptr::null_mut();
    // Node copies the string before this returns.
    unsafe { napi_create_string_utf8(env, response.as_ptr().cast(), response.len(), &mut result) };
    result
}

#[no_mangle]
pub extern "C" fn napi_register_module_v1(env: Env, exports: JsValue) -> JsValue {
    let mut f = ptr::null_mut();
    let name = c"call";
    unsafe {
        if napi_create_function(env, name.as_ptr(), 4, call, ptr::null_mut(), &mut f) == 0
            && napi_set_named_property(env, exports, name.as_ptr(), f) == 0
        {
            exports
        } else {
            ptr::null_mut()
        }
    }
}
