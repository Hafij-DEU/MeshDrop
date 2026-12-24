//! MeshDrop's engine in Rust: wire protocol v1 (docs/protocol.md), byte-compatible with the
//! TypeScript engine (`packages/core`) and the Android Java engine. Built up one layer at a time
//! (CORE_RUST_PLAN.md); every layer passes the frozen vectors in protocol/vectors/.
//!
//! The Node-API addon exports one function, `call(requestJson) -> responseJson`, like the
//! second-screen addon: `{"op": ..., ...}` in, `{"ok": true, "value": ...}` or
//! `{"ok": false, "error": "..."}` out.

pub mod appcore;
pub mod appfiles;
pub mod books;
pub mod book;
pub mod drive;
pub mod drive_access;
pub mod drive_auth;
pub mod drive_clock;
pub mod drive_folder;
pub mod drive_mount;
pub mod drive_sync;
#[cfg(feature = "node")]
pub mod drive_queue;
pub mod qrshare;
pub mod settings;
pub mod bt;
pub mod canonical;
pub mod discovery;
pub mod guest;
pub mod chunk;
pub mod counter;
pub mod hpke;
pub mod held;
pub mod hub_client;
pub mod hub_server;
pub mod identity;
pub mod localsend;
pub mod inbox;
pub mod lanes;
pub mod links;
pub mod members;
pub mod os;
pub mod mesh;
pub mod pages;
pub mod pairing;
pub mod fsdav;
pub mod fsshare;
#[cfg(all(feature = "node", unix))]
pub mod kvm;
pub mod kvm_lane;
pub mod peer_close;
pub mod receiver;
pub mod recovery;
pub mod rootkey;
pub mod sanitize;
pub mod sync;
pub mod engine;
pub mod engine_api;
pub mod jsbridge;
pub mod reach;
pub mod relays;
pub mod addons;
pub mod sender;
pub mod tls;
pub mod trust;
pub mod uploads;
pub mod watch;
pub mod x509;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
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

/// Serves a relayed request through a receiver (a device behind a hub).
pub(crate) async fn relay_to_receiver(rx: Arc<receiver::Receiver>, peer: String, method: String, path: String, ctype: Option<String>, body: bytes::Bytes) -> hub_client::Answer {
    use http_body_util::BodyExt;
    let mut b = hyper::Request::builder().method(method.as_str()).uri(path.as_str()).header("content-length", body.len());
    if let Some(ct) = &ctype {
        b = b.header("content-type", ct.as_str());
    }
    let req = b.body(receiver::body_of(body)).expect("request");
    let res = rx.handle(Some(Arc::from(peer.as_str())), req).await;
    let status = res.status().as_u16();
    let content_type = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
    let body = res.into_body().collect().await.map(|c| c.to_bytes()).unwrap_or_default();
    hub_client::Answer { status, content_type, body, no_reply: false }
}
type HubServerEntry = (Arc<hub_server::HubServer>, EventQueue);
type LsEntry = (Arc<localsend::LocalSendReceiver>, EventQueue);

struct GuestEntry {
    book: Arc<guest::GuestBook>,
    uploads: Mutex<Option<Arc<guest::GuestUploads>>>,
    room: Mutex<Option<Arc<guest::Room>>>,
    partial: PathBuf,
    inbox: PathBuf,
    rooms: PathBuf,
    events: EventQueue,
}

fn test_guests() -> &'static Mutex<Vec<Arc<GuestEntry>>> {
    static H: std::sync::OnceLock<Mutex<Vec<Arc<GuestEntry>>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

struct IngressEntry {
    store: Arc<links::LinkStore>,
    uploads: Arc<guest::GuestUploads>,
    rooms: Arc<watch::WatchRooms>,
    events: EventQueue,
}

/// Internet ingress servers (link store, link uploads, watch rooms) by handle (tests).
fn test_ingress() -> &'static Mutex<Vec<Arc<IngressEntry>>> {
    static H: std::sync::OnceLock<Mutex<Vec<Arc<IngressEntry>>>> = std::sync::OnceLock::new();
    H.get_or_init(|| Mutex::new(Vec::new()))
}

type ReachEntry = (Arc<reach::ReachManager>, EventQueue);

/// Internet reach managers by handle, and finished background jobs (tests).
fn test_reach() -> &'static Mutex<Vec<ReachEntry>> {
    static H: std::sync::OnceLock<Mutex<Vec<ReachEntry>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

fn test_jobs() -> &'static Mutex<Vec<Option<Value>>> {
    static H: std::sync::OnceLock<Mutex<Vec<Option<Value>>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

/// Runs `f` on the runtime; its result is read later with `job` (the caller keeps serving meanwhile).
fn spawn_job<F: std::future::Future<Output = Result<Value>> + Send + 'static>(f: F) -> Value {
    let id = {
        let mut j = test_jobs().lock().unwrap();
        j.push(None);
        j.len() - 1
    };
    runtime().spawn(async move {
        let r = match f.await {
            Ok(v) => json!({ "ok": true, "value": v }),
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        };
        test_jobs().lock().unwrap()[id] = Some(r);
    });
    json!(id)
}

pub(crate) fn detect_options(v: Option<&Value>) -> reach::DetectOptions {
    let v = v.cloned().unwrap_or(json!({}));
    reach::DetectOptions {
        public_ip_urls: v.get("publicIpUrls").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()),
        ssdp: reach::SsdpOptions {
            address: v.pointer("/ssdp/address").and_then(Value::as_str).map(str::to_string),
            port: v.pointer("/ssdp/port").and_then(Value::as_u64).map(|p| p as u16),
            timeout_ms: v.pointer("/ssdp/timeoutMs").and_then(Value::as_u64),
        },
        gateway: match v.get("gateway") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(g) => Some(g.as_str().map(str::to_string)),
        },
        natpmp_port: v.get("natpmpPort").and_then(Value::as_u64).map(|p| p as u16),
    }
}

type BtLinkEntry = (Arc<Mutex<Option<Arc<bt::BtLink>>>>, Arc<std::sync::atomic::AtomicU16>);

/// Bluetooth links by handle (the desktop tests and Android's RustBtLink).
fn test_bt_links() -> &'static Mutex<Vec<BtLinkEntry>> {
    static H: std::sync::OnceLock<Mutex<Vec<BtLinkEntry>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

#[derive(Clone)]
struct BtManager {
    links: Arc<bt::BtLinks>,
    radio: Arc<TcpRadio>,
    #[allow(dead_code)]
    trusted: Arc<Mutex<Vec<String>>>,
    on_lan: Arc<Mutex<Vec<String>>>,
    events: EventQueue,
}

fn test_bt_managers() -> &'static Mutex<Vec<BtManager>> {
    static H: std::sync::OnceLock<Mutex<Vec<BtManager>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

/// A radio for tests: Bluetooth addresses map to TCP ports on 127.0.0.1; every incoming connection
/// is from `inbound` (the one other device in range).
struct TcpRadio {
    peers: Mutex<std::collections::HashMap<String, u16>>,
    inbound: String,
    away: std::sync::atomic::AtomicBool,
    dialled: std::sync::atomic::AtomicU64,
    listener: Mutex<Option<tokio::net::TcpListener>>,
    task: Mutex<Option<tokio::task::AbortHandle>>,
}

impl bt::BtPlatform for TcpRadio {
    fn bonded(&self) -> sender::BoxFut<'static, Result<Vec<bt::BtBonded>>> {
        let b = self.peers.lock().unwrap().keys().map(|a| bt::BtBonded { address: a.clone(), name: a.clone() }).collect();
        Box::pin(async move { Ok(b) })
    }
    fn dial(&self, address: &str) -> sender::BoxFut<'static, Result<bt::BoxIo>> {
        self.dialled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let port = self.peers.lock().unwrap().get(address).copied().filter(|_| !self.away.load(std::sync::atomic::Ordering::SeqCst));
        Box::pin(async move {
            let port = port.context("host is down")?;
            let t = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
            t.set_nodelay(true)?;
            Ok(Box::new(t) as bt::BoxIo)
        })
    }
    fn listen(&self, on_conn: bt::OnConn) -> sender::BoxFut<'static, Result<()>> {
        let l = self.listener.lock().unwrap().take();
        let inbound = self.inbound.clone();
        if let Some(l) = l {
            let h = tokio::spawn(async move {
                loop {
                    let (t, _) = crate::os::accept(&l).await;
                    let _ = t.set_nodelay(true);
                    on_conn(Box::new(t), inbound.clone());
                }
            });
            *self.task.lock().unwrap() = Some(h.abort_handle());
        }
        Box::pin(async { Ok(()) })
    }
    fn stop(&self) {
        if let Some(t) = self.task.lock().unwrap().take() {
            t.abort();
        }
    }
}
type LsDiscEntry = (Arc<localsend::LocalSendDiscovery>, EventQueue);

fn test_ls() -> &'static Mutex<Vec<LsEntry>> {
    static H: std::sync::OnceLock<Mutex<Vec<LsEntry>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

fn test_ls_disc() -> &'static Mutex<Vec<LsDiscEntry>> {
    static H: std::sync::OnceLock<Mutex<Vec<LsDiscEntry>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

fn test_hub_servers() -> &'static Mutex<Vec<HubServerEntry>> {
    static H: std::sync::OnceLock<Mutex<Vec<HubServerEntry>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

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
        "engineCreate" => engine_api::create(req)?,
        // a quick engine method, answered at once: `{ ok, value | error, name?, data? }`
        "engineReply" => {
            jsbridge::reply(req);
            Value::Null
        }
        "enginePipe" => {
            let (token, port) = jsbridge::open_pipe();
            json!({ "token": token, "port": port })
        }
        "engineSync" => serde_json::from_str(&engine_api::answer(runtime().block_on(engine_api::call(req.clone()))))?,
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
            let poke_sink = events.clone();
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
                on_sync: req.get("syncHome").and_then(Value::as_str).map(|home| {
                    let pokes = poke_sink.clone();
                    sync::routes(Arc::new(sync::SyncStore::new(std::path::Path::new(home))), Arc::new(move |peer: &str, folder: Option<&str>| pokes.lock().unwrap().push(json!({ "type": "sync-poke", "peer": peer, "folder": folder }))))
                }),
                on_app: None,
                on_links: None,
            });
            let listener = runtime().block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
            let port = listener.local_addr()?.port();
            test_events().lock().unwrap().insert(port, events);
            runtime().spawn(receiver::serve(listener, rx));
            json!(port)
        }
        "job" => {
            let j = test_jobs().lock().unwrap();
            j.get(req.get("job").and_then(Value::as_u64).context("missing job")? as usize).cloned().flatten().unwrap_or(Value::Null)
        }
        // a program run as the reach drivers run them (PATH may be replaced)
        "reachRun" => {
            let r = reach::ExecRunner { path: req.get("path").and_then(Value::as_str).map(Into::into) };
            let args: Vec<String> = req.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
            let out = runtime().block_on(reach::Runner::run(&r, s(req, "cmd")?, &args, req.get("timeoutMs").and_then(Value::as_u64).map(std::time::Duration::from_millis)));
            json!({ "code": out.code, "stdout": out.stdout, "stderr": out.stderr })
        }
        // the reach building blocks, one call each (blocking: run it from a child process when the
        // other end lives in the calling one)
        "reachCall" => {
            let igd = || -> Result<reach::Igd> { Ok(reach::Igd { control: s(req, "control")?.into(), service: s(req, "service")?.into() }) };
            let port = |k: &str| req.get(k).and_then(Value::as_u64).map(|p| p as u16);
            match s(req, "fn")? {
                "isShared" => json!(reach::is_shared(s(req, "ip")?)),
                "defaultGateway" => json!(reach::default_gateway(Some(std::path::Path::new(s(req, "file")?)))),
                "ssdpDiscover" => json!(runtime().block_on(reach::ssdp_discover(&detect_options(req.get("options")).ssdp))?),
                "igdFromLocation" => runtime().block_on(reach::igd_from_location(s(req, "location")?))?.to_json(),
                "upnpExternalIp" => json!(runtime().block_on(reach::upnp_external_ip(&igd()?))?),
                "upnpMap" => {
                    let m = reach::Mapping { external_port: port("externalPort").unwrap_or(0), internal_port: port("internalPort").unwrap_or(0), internal_client: s(req, "internalClient")?, description: s(req, "description")?, lease_sec: 0 };
                    runtime().block_on(reach::upnp_map(&igd()?, &m))?;
                    Value::Null
                }
                "upnpUnmap" => {
                    runtime().block_on(reach::upnp_unmap(&igd()?, port("externalPort").unwrap_or(0)))?;
                    Value::Null
                }
                "pmpExternalIp" => json!(runtime().block_on(reach::pmp_external_ip(s(req, "gateway")?, port("port"), req.get("timeoutMs").and_then(Value::as_u64)))?),
                "pmpMap" => json!(runtime().block_on(reach::pmp_map(s(req, "gateway")?, port("internalPort").unwrap_or(0), port("externalPort").unwrap_or(0), req.get("lifetime").and_then(Value::as_u64).unwrap_or(0) as u32, port("port"), req.get("timeoutMs").and_then(Value::as_u64)))?),
                "detect" => runtime().block_on(reach::detect(&detect_options(req.get("options")))).to_json(),
                "duckdns" => {
                    let u = reach::DuckUpdate {
                        domain: s(req, "domain")?.into(),
                        token: s(req, "token")?.into(),
                        ip: req.get("ip").and_then(Value::as_str).map(str::to_string),
                        txt: req.get("txt").and_then(Value::as_str).map(str::to_string),
                        clear_txt: req.get("clearTxt").and_then(Value::as_bool).unwrap_or(false),
                        base_url: req.get("baseUrl").and_then(Value::as_str).map(str::to_string),
                    };
                    runtime().block_on(reach::duckdns_update(&u))?;
                    Value::Null
                }
                // a certificate for `domain`, the TXT record published through a DuckDNS-like `duckUrl`
                "acme" => {
                    let (duck, token, name) = (s(req, "duckUrl")?.to_string(), s(req, "token")?.to_string(), s(req, "duckName")?.to_string());
                    let (d2, t2, n2) = (duck.clone(), token.clone(), name.clone());
                    let o = reach::ObtainOptions {
                        directory_url: s(req, "directoryUrl")?.into(),
                        account_key: reach::AccountKey::generate()?,
                        domain: s(req, "domain")?.into(),
                        email: req.get("email").and_then(Value::as_str).map(str::to_string),
                        set_txt: Box::new(move |txt| {
                            let u = reach::DuckUpdate { domain: name.clone(), token: token.clone(), txt: Some(txt), base_url: Some(duck.clone()), ..Default::default() };
                            Box::pin(async move { reach::duckdns_update(&u).await })
                        }),
                        clear_txt: Some(Box::new(move || {
                            let u = reach::DuckUpdate { domain: n2.clone(), token: t2.clone(), txt: Some(String::new()), clear_txt: true, base_url: Some(d2.clone()), ..Default::default() };
                            Box::pin(async move { reach::duckdns_update(&u).await })
                        })),
                        propagation_ms: Some(0),
                        poll_ms: Some(10),
                    };
                    let (cert, key) = runtime().block_on(reach::obtain_certificate(&o))?;
                    json!({ "certPem": cert, "keyPem": key })
                }
                other => anyhow::bail!("unknown reach fn {other}"),
            }
        }
        // a reach manager; publishes go to its events, its public listener answers "public <method> <path>"
        "reachNew" => {
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let ev = events.clone();
            let ingress = req.get("ingressPort").and_then(Value::as_u64).unwrap_or(53319) as u16;
            let env = reach::ReachEnv {
                home: PathBuf::from(s(req, "home")?),
                ingress_port: Arc::new(move || ingress),
                attach_public: Arc::new(|r: guest::Req| {
                    let t = format!("public {} {}", r.method(), r.uri());
                    Box::pin(async move { reach::text_response(200, t) })
                }),
                publish: Arc::new(move |url: Option<String>, previous: Option<String>| {
                    ev.lock().unwrap().push(json!({ "type": "publish", "url": url, "previous": previous }));
                    Box::pin(async { anyhow::Ok(()) })
                }),
                runner: Arc::new(reach::ExecRunner { path: req.get("path").and_then(Value::as_str).map(Into::into) }),
                acme_directory: req.get("acmeDirectory").and_then(Value::as_str).map(str::to_string),
                duckdns_url: req.get("duckdnsUrl").and_then(Value::as_str).map(str::to_string),
                detect: detect_options(req.get("detect")),
                propagation_ms: req.get("propagationMs").and_then(Value::as_u64),
            };
            let m = {
                let _rt = runtime().enter();
                reach::ReachManager::new(env)
            };
            let mut all = test_reach().lock().unwrap();
            all.push((m, events));
            json!(all.len() - 1)
        }
        // set | save | start | stop | detect run as a job; status, config, lastDetection and events answer now
        "reachDo" => {
            let (m, events) = test_reach().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such manager")?;
            let cfg = req.get("cfg").cloned().unwrap_or(json!({}));
            let token = req.get("token").and_then(Value::as_str).map(str::to_string);
            let unpublish = req.get("unpublish").and_then(Value::as_bool).unwrap_or(false);
            match s(req, "action")? {
                "status" => m.status(),
                "config" => m.config(),
                "lastDetection" => m.last_detection(),
                "events" => Value::Array(std::mem::take(&mut *events.lock().unwrap())),
                "save" => {
                    m.save(&cfg, token.as_deref())?;
                    m.config()
                }
                "set" => spawn_job(async move { m.set(&cfg, token.as_deref()).await }),
                "start" => spawn_job(async move { Ok(m.start().await) }),
                "stop" => spawn_job(async move {
                    m.stop(unpublish).await;
                    Ok(m.status())
                }),
                "detect" => spawn_job(async move { Ok(m.detect().await) }),
                other => anyhow::bail!("unknown reach action {other}"),
            }
        }
        "syncSetConfig" => {
            let store = sync::SyncStore::new(std::path::Path::new(s(req, "home")?));
            let folders: Vec<sync::SyncFolderConfig> = req.get("folders").and_then(Value::as_array).context("missing folders")?.iter().map(|f| sync::SyncFolderConfig {
                name: f["name"].as_str().unwrap_or_default().into(),
                folder: f["folder"].as_str().unwrap_or_default().into(),
                partners: f["partners"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
            }).collect();
            store.set_config(&folders)?;
            Value::Array(store.config().iter().map(sync::SyncFolderConfig::to_json).collect())
        }
        // one sync round against a partner over the LAN (blocking)
        "syncRound" => {
            let id = identity::load_or_create(&PathBuf::from(s(req, "dir")?))?;
            let transport: Arc<dyn sender::Transport> = Arc::new(sender::Lan::new(&id, s(req, "host")?, req.get("port").and_then(Value::as_u64).context("missing port")? as u16, s(req, "partner")?, std::time::Duration::from_secs(10))?);
            let o = sync::RoundOptions {
                folder: PathBuf::from(s(req, "folder")?),
                name: s(req, "name")?.into(),
                store: Arc::new(sync::SyncStore::new(std::path::Path::new(s(req, "home")?))),
                transport,
                self_id: id.device_id.clone(),
                partner: s(req, "partner")?.into(),
                partner_alias: s(req, "partnerAlias").unwrap_or("Partner").into(),
                cancel: None,
                now: req.get("now").and_then(Value::as_u64),
            };
            runtime().block_on(sync::sync_round(&o))?.to_json()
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
            // with hubPort: this device also links to a hub, and forwards LAN joins to it
            let hub_cell: Arc<std::sync::OnceLock<hub_client::HubClient>> = Arc::new(std::sync::OnceLock::new());
            let hc_of = {
                let c = hub_cell.clone();
                move || c.get().cloned()
            };
            let join = Arc::new(pairing::JoinHandler {
                id: id.clone(),
                invites: invites.clone(),
                members: Box::new(members_of.clone()),
                hub: None,
                manual_trust: manual.clone(),
                queued: Mutex::new(Default::default()),
                hub_client: Some(Box::new(hc_of)),
            });
            let pair = Arc::new(pair);
            let join2 = join.clone();
            let trust: Arc<dyn trust::TrustSource> = Arc::new(TestTrust { members: Box::new(members_of.clone()), manual: manual.clone() });
            let rx = receiver::Receiver::new(receiver::Options {
                id: id.clone(),
                trust,
                inbox: Arc::new(inbox::Inbox::new(s(req, "inbox")?)),
                on_event: Box::new(move |e| sink.lock().unwrap().push(e)),
                alias: Some(alias),
                device_type: None,
                membership: Some(Box::new({
                    let members_of = members_of.clone();
                    move || members_of().map(|m| {
                        let mut t = String::new();
                        canonical::stringify(&m.current(), &mut t);
                        serde_json::from_str(&t).unwrap_or(Value::Null)
                    })
                })),
                accepting: None,
                on_join: Some(Box::new(move |p, b| {
                    let join = join.clone();
                    Box::pin(async move { join.handle(&p, &b).await })
                })),
                on_sync: None,
                on_app: None,
                on_links: None,
                on_pair: Some(Box::new(move |p, b| {
                    let pair = pair.clone();
                    Box::pin(async move { pair.handle(&p, &b) })
                })),
            });
            if let Some(hub_port) = req.get("hubPort").and_then(Value::as_u64) {
                let members = members_of().context("no mesh state")?;
                let rx2 = rx.clone();
                let handler: hub_client::Handler = Arc::new(move |peer, method, path, ctype, body| {
                    let rx = rx2.clone();
                    Box::pin(async move { relay_to_receiver(rx, peer, method, path, ctype, body).await })
                });
                let (sink3, cell2) = (events.clone(), hub_cell.clone());
                let mut o = hub_client::HubOptions::new(id.clone(), members, handler, Box::new(move |e| {
                    if e["type"] == "online" {
                        if let Some(hc) = cell2.get().cloned() {
                            let join = join2.clone();
                            runtime().spawn(async move { join.flush(&hc).await });
                        }
                    }
                    sink3.lock().unwrap().push(json!({ "type": "hub", "e": e }));
                }));
                o.hub_lan = Some(Box::new(move || Some(mesh::Addr { host: "127.0.0.1".into(), port: hub_port as u16 })));
                o.backoff_ms = vec![50, 50];
                let hc = hub_client::HubClient::new(o);
                let _ = hub_cell.set(hc.clone());
                let _g = runtime().enter();
                hc.start();
            }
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
                on_sync: None,
                on_app: None,
                on_links: None,
            });
            let handler: hub_client::Handler = Arc::new(move |peer, method, path, ctype, body| {
                let rx = rx.clone();
                Box::pin(async move { relay_to_receiver(rx, peer, method, path, ctype, body).await })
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
        // a Rust hub on 127.0.0.1 (TLS port, plus an ingress when asked); calls via hubServerCall
        "hubServe" => {
            let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
            let home = PathBuf::from(s(req, "home")?);
            let members = Arc::new(members::MembershipStore::load(&home)?.context("no mesh state")?);
            let mut o = hub_server::HubServerOptions::new(id, members);
            if let Some(r) = req.get("rootHome").and_then(Value::as_str) {
                let pkcs8 = rootkey::load_or_create_root_key(&PathBuf::from(r))?;
                o.root_key = Some(Arc::new(identity::key_from_pkcs8(&pkcs8)?));
            }
            if let Some(h) = req.get("held").and_then(Value::as_str) {
                o.held = Some(Arc::new(held::HeldStore::new(h, req.get("quota").and_then(Value::as_u64), None, books::system_clock())));
            }
            o.invites = Some(Arc::new(Mutex::new(books::InviteBook::new(books::system_clock()))));
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            o.on_event = Box::new(move |e| sink.lock().unwrap().push(e));
            let _g = runtime().enter();
            let hub = hub_server::HubServer::new(o);
            let (port, ingress) = runtime().block_on(async {
                let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let port = l.local_addr()?.port();
                tokio::spawn(hub.clone().serve_tls(l));
                let ingress = if req.get("ingress") == Some(&Value::Bool(true)) { Some(hub.listen_ingress(0).await?) } else { None };
                anyhow::Ok((port, ingress))
            })?;
            let mut all = test_hub_servers().lock().unwrap();
            all.push((hub, events));
            json!({ "handle": all.len() - 1, "port": port, "ingress": ingress })
        }
        "hubServerCall" => {
            let (hub, q) = test_hub_servers().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such hub")?;
            match s(req, "call")? {
                "addMember" => hub.add_member(s(req, "deviceId")?, s(req, "alias")?, s(req, "publicKeyPem")?)?,
                "revoke" => runtime().block_on(hub.revoke(s(req, "deviceId")?))?,
                "setUrls" => hub.set_urls(&req.get("urls").and_then(Value::as_array).context("missing urls")?.iter().filter_map(|u| u.as_str().map(String::from)).collect::<Vec<_>>())?,
                "online" => json!(hub.online()),
                "directory" => hub.directory(),
                "anchorPem" => json!(hub.anchor_pem()),
                "events" => Value::Array(q.lock().unwrap().drain(..).collect()),
                "close" => {
                    runtime().block_on(hub.close());
                    Value::Null
                }
                other => bail!("unknown hub call {other}"),
            }
        }
        "ping" => json!("pong"),
        // The app's transfer rows and received history (book.rs)
        "bookOpen" => book::open(req)?,
        "book" => book::call(req)?,
        "settings" => settings::call(req)?,
        // What both apps decide alike (appcore.rs)
        "app" => runtime().block_on(appcore::call(req))?,
        #[cfg(feature = "node")]
        "driveQueue" => drive_queue::call(req)?,
        // The PC's mouse and keyboard on a phone
        #[cfg(all(feature = "node", unix))]
        "kvm" => kvm::call(req)?,
        // Android calls this from its own worker threads; the desktop uses callAsync
        "qrshare" => runtime().block_on(qrshare::call(s(req, "method")?, req.get("args").unwrap_or(&Value::Null)))?,
        "drive" => runtime().block_on(drive::call(s(req, "method")?, req.get("args").unwrap_or(&Value::Null)))?,
        // Guests: the plain-HTTP guest server with its book, uploads and room (guestCall)
        // Internet ingress (what a hub's tunnel points at): watch parties, then internet links
        "ingressServe" => {
            let dir = PathBuf::from(s(req, "dir")?);
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let ev = events.clone();
            let uploads = guest::GuestUploads::new(PathBuf::from(s(req, "partial")?), Arc::new(inbox::Inbox::new(s(req, "inbox")?)), Box::new(move |e| ev.lock().unwrap().push(e)));
            let store = links::LinkStore::new(dir.join("links"), req.get("quotaBytes").and_then(Value::as_u64), None);
            let rooms = watch::WatchRooms::new(dir.join("watch"));
            let u2 = uploads.clone();
            let lh = links::LinkHandler::new(store.clone(), Arc::new(move |_id: &str| Some(u2.clone())), pages::LINK_PAGE);
            let wh = watch::WatchHandler::new(rooms.clone(), pages::WATCH_PAGE);
            let port = runtime().block_on(async {
                let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let port = l.local_addr()?.port();
                tokio::spawn(async move {
                    loop {
                        let (tcp, peer) = crate::os::accept(&l).await;
                        let (lh, wh) = (lh.clone(), wh.clone());
                        tokio::spawn(async move {
                            let svc = hyper::service::service_fn(move |mut req: guest::Req| {
                                req.extensions_mut().insert(peer);
                                let (lh, wh) = (lh.clone(), wh.clone());
                                async move {
                                    let r = match wh.handle(req).await {
                                        Ok(r) => r,
                                        Err(req) => match lh.handle(req).await {
                                            Ok(r) => r,
                                            Err(_) => hyper::Response::builder().status(404).body(guest::full(bytes::Bytes::new())).unwrap(),
                                        },
                                    };
                                    Ok::<_, std::convert::Infallible>(r)
                                }
                            });
                            let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(tcp), svc).await;
                        });
                    }
                });
                anyhow::Ok(port)
            })?;
            let mut all = test_ingress().lock().unwrap();
            all.push(Arc::new(IngressEntry { store, uploads, rooms, events }));
            json!({ "handle": all.len() - 1, "port": port })
        }
        "ingressCall" => {
            let g = test_ingress().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such ingress")?;
            let str_of = |k: &str| req.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            let lerr = |e: links::LinkError| anyhow::anyhow!("{} {}", e.status, e.code);
            let gerr = |e: guest::GuestError| anyhow::anyhow!("{} {}", e.status, e.code);
            let werr = |e: watch::WatchError| anyhow::anyhow!("{} {}", e.status, e.code);
            let b64 = |k: &str| base64::Engine::decode(&base64::engine::general_purpose::STANDARD, str_of(k)).context("bad base64");
            let room = || g.rooms.get(&str_of("code")).context("no such room");
            match s(req, "call")? {
                "linkCreate" => {
                    let c = links::LinkCreate {
                        files: req.get("files").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(|f| PathBuf::from(f).into()).collect()).unwrap_or_default(),
                        text: req.get("text").and_then(Value::as_str).map(str::to_string),
                        expires_in_ms: req.get("expiresInMs").and_then(Value::as_f64),
                        password: req.get("password").and_then(Value::as_str).map(str::to_string),
                        max_downloads: req.get("maxDownloads").and_then(Value::as_f64),
                        allow_uploads: req.get("allowUploads").and_then(Value::as_bool) == Some(true),
                        auto_accept: req.get("autoAccept").and_then(Value::as_bool) == Some(true),
                    };
                    let (id, key, expires_at) = runtime().block_on(g.store.create(c)).map_err(lerr)?;
                    json!({ "id": id, "key": base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, key), "expiresAt": expires_at })
                }
                "linkRevoke" => {
                    g.store.revoke(&str_of("id")).map_err(lerr)?;
                    Value::Null
                }
                "linkList" => Value::Array(g.store.list()),
                "linkPrune" => {
                    g.store.prune();
                    Value::Null
                }
                "linkSessions" => json!(g.store.session_count()),
                "linkAutoAccepts" => json!(g.store.auto_accepts(&str_of("id"))),
                "linkImportBegin" => {
                    let x = req.get("import").context("missing import")?;
                    let im = links::LinkImport {
                        id: x["id"].as_str().unwrap_or_default().into(),
                        key_hash: x["keyHash"].as_str().unwrap_or_default().into(),
                        label: x["label"].as_str().unwrap_or_default().into(),
                        expires_in_ms: x["expiresInMs"].as_f64().unwrap_or(f64::NAN),
                        files: x["files"].as_array().map(|a| a.iter().map(|f| f["size"].as_f64().unwrap_or(f64::NAN)).collect()).unwrap_or_default(),
                        manifest: base64::Engine::decode(&base64::engine::general_purpose::STANDARD, x["manifest"].as_str().unwrap_or_default())?,
                        password: x.get("password").filter(|p| p.is_object()).map(|p| (p["salt"].as_str().unwrap_or_default().into(), p["hash"].as_str().unwrap_or_default().into())),
                        max_downloads: x.get("maxDownloads").and_then(Value::as_f64),
                    };
                    g.store.import_begin(&str_of("owner"), &im).map_err(lerr)?;
                    Value::Null
                }
                "linkImportPut" => json!(g.store.import_put(&str_of("owner"), &str_of("id"), req.get("i").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize, req.get("offset").and_then(Value::as_f64).unwrap_or(f64::NAN), &b64("data")?).map_err(lerr)?),
                "linkImportDone" => {
                    g.store.import_done(&str_of("owner"), &str_of("id")).map_err(lerr)?;
                    Value::Null
                }
                "linkListOwned" => Value::Array(g.store.list_owned(&str_of("owner"))),
                "linkRevokeOwned" => {
                    g.store.revoke_owned(&str_of("owner"), &str_of("id")).map_err(lerr)?;
                    Value::Null
                }
                "pending" => Value::Array(g.uploads.pending()),
                "accept" => {
                    runtime().block_on(g.uploads.accept(&str_of("id"))).map_err(gerr)?;
                    Value::Null
                }
                "reject" => {
                    runtime().block_on(g.uploads.reject(&str_of("id"))).map_err(gerr)?;
                    Value::Null
                }
                "events" => Value::Array(std::mem::take(&mut *g.events.lock().unwrap())),
                "watchCreate" => {
                    let _rt = runtime().enter();
                    g.rooms.start();
                    let r = g.rooms.create(&str_of("name")).map_err(werr)?;
                    json!({ "code": r.code, "hostToken": r.host_token })
                }
                "watchEnd" => {
                    runtime().block_on(g.rooms.end(&str_of("code")));
                    Value::Null
                }
                "watchView" => room()?.view(),
                "watchTick" => {
                    room()?.tick();
                    Value::Null
                }
                "watchAddMedia" => {
                    room()?.add_media(&str_of("id"), watch::Media { path: PathBuf::from(str_of("path")), name: str_of("name"), size: req.get("size").and_then(Value::as_u64).unwrap_or(0), owned: false });
                    Value::Null
                }
                "watchPlayMedia" => room()?.play_media(&str_of("id"), &str_of("by")).map_err(werr)?.to_json(),
                "stop" => {
                    runtime().block_on(g.rooms.stop());
                    Value::Null
                }
                c => bail!("unknown ingress call {c}"),
            }
        }
        "guestServe" => {
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let book = Arc::new(guest::GuestBook::default());
            let shared: Vec<guest::SharedFile> = req.get("shared").and_then(Value::as_array).map(|a| a.iter().filter_map(|f| Some(guest::SharedFile { id: f["id"].as_str()?.into(), name: f["name"].as_str()?.into(), size: f["size"].as_u64()?, path: PathBuf::from(f["path"].as_str()?), opener: None })).collect()).unwrap_or_default();
            let alias = s(req, "alias").unwrap_or("PC").to_string();
            let g = Arc::new(GuestEntry {
                book: book.clone(),
                uploads: Mutex::new(None),
                room: Mutex::new(None),
                partial: PathBuf::from(s(req, "partial")?),
                inbox: PathBuf::from(s(req, "inbox")?),
                rooms: PathBuf::from(s(req, "rooms").unwrap_or("/nonexistent")),
                events: events.clone(),
            });
            let (g1, g2, ev) = (g.clone(), g.clone(), events.clone());
            let server = guest::GuestServer::new(guest::GuestServerOptions {
                book,
                uploads: Box::new(move || g1.uploads.lock().unwrap().clone()),
                shared: Box::new(move || shared.clone()),
                alias: Box::new(move || alias.clone()),
                page: guest::GUEST_PAGE,
                room_page: guest::ROOM_PAGE,
                on_claim: Some(Box::new(move || {
                    ev.lock().unwrap().push(json!({ "type": "guest-claimed" }));
                    Box::pin(async {})
                })),
                flush: None,
                room: Some(Box::new(move || g2.room.lock().unwrap().clone())),
                watch: None,
            });
            let port = runtime().block_on(async {
                let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let port = l.local_addr()?.port();
                tokio::spawn(server.serve(l));
                anyhow::Ok(port)
            })?;
            let mut all = test_guests().lock().unwrap();
            all.push(g);
            json!({ "handle": all.len() - 1, "port": port })
        }
        "guestCall" => {
            let g = test_guests().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such guest server")?;
            let id = || req.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let uploads = || g.uploads.lock().unwrap().clone().context("no session");
            let gerr = |e: guest::GuestError| anyhow::anyhow!("{} {}", e.status, e.code);
            match s(req, "call")? {
                "open" => {
                    let (token, expires_at) = g.book.open(req.get("ttlMs").and_then(Value::as_u64));
                    let ev = g.events.clone();
                    *g.uploads.lock().unwrap() = Some(guest::GuestUploads::new(g.partial.clone(), Arc::new(inbox::Inbox::new(g.inbox.clone())), Box::new(move |e| ev.lock().unwrap().push(e))));
                    json!({ "token": token, "expiresAt": expires_at })
                }
                "end" => {
                    g.book.end();
                    if let Some(u) = g.uploads.lock().unwrap().take() {
                        runtime().block_on(u.cancel_all());
                    }
                    Value::Null
                }
                "current" => json!(g.book.current().map(|(t, e, c)| json!({ "token": t, "expiresAt": e, "claimed": c }))),
                "pending" => Value::Array(uploads()?.pending()),
                "accept" => {
                    runtime().block_on(uploads()?.accept(&id())).map_err(gerr)?;
                    Value::Null
                }
                "reject" => {
                    runtime().block_on(uploads()?.reject(&id())).map_err(gerr)?;
                    Value::Null
                }
                "events" => Value::Array(g.events.lock().unwrap().drain(..).collect()),
                "roomOpen" => {
                    let ev = g.events.clone();
                    let room = runtime().block_on(guest::Room::open(&g.rooms, s(req, "title")?, req.get("ttlMs").and_then(Value::as_u64).unwrap_or(3_600_000), Box::new(move || ev.lock().unwrap().push(json!({ "type": "room-change" })))))?;
                    let token = room.token.clone();
                    *g.room.lock().unwrap() = Some(room);
                    json!(token)
                }
                "roomAdd" => {
                    let room = g.room.lock().unwrap().clone().context("no room")?;
                    let data = std::fs::read(s(req, "path")?)?;
                    let n = data.len() as u64;
                    let p = runtime().block_on(room.add(s(req, "name")?, "Host", http_body_util::Full::new(bytes::Bytes::from(data)), Some(n))).map_err(|e| anyhow::anyhow!("room {}", e.0))?;
                    p.to_json()
                }
                "roomClose" => {
                    if let Some(r) = g.room.lock().unwrap().take() {
                        runtime().block_on(r.close());
                    }
                    Value::Null
                }
                other => bail!("unknown call {other}"),
            }
        }
        "pages" => Value::Object(pages::ALL.iter().map(|(n, p)| (n.to_string(), json!({ "html": p.html, "js": p.js, "css": p.css }))).collect()),
        // Bluetooth: a btmux link over TCP (btLinkCall), and the link manager on a TCP stand-in radio
        "btLink" => {
            let mesh = Arc::new(std::sync::atomic::AtomicU16::new(req.get("meshPort").and_then(Value::as_u64).unwrap_or(1) as u16));
            let m2 = mesh.clone();
            let mut o = bt::LinkOptions::new(req.get("dialer").and_then(Value::as_bool).unwrap_or(false), s(req, "selfId")?, Arc::new(move || m2.load(std::sync::atomic::Ordering::SeqCst)));
            if let Some(p) = req.get("pingMs").and_then(Value::as_u64) {
                o.ping = std::time::Duration::from_millis(p);
            }
            o.fill = req.get("fill").and_then(Value::as_bool).unwrap_or(false);
            let slot: Arc<Mutex<Option<Arc<bt::BtLink>>>> = Arc::default();
            let port = if let Some(to) = req.get("connect").and_then(Value::as_u64) {
                let l = runtime().block_on(async move {
                    let t = tokio::net::TcpStream::connect(("127.0.0.1", to as u16)).await?;
                    t.set_nodelay(true)?;
                    anyhow::Ok(bt::BtLink::start(t, o))
                })?;
                *slot.lock().unwrap() = Some(l);
                0
            } else {
                let l = runtime().block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))?;
                let port = l.local_addr()?.port();
                let slot2 = slot.clone();
                runtime().spawn(async move {
                    if let Ok((t, _)) = l.accept().await {
                        let _ = t.set_nodelay(true);
                        *slot2.lock().unwrap() = Some(bt::BtLink::start(t, o));
                    }
                });
                port
            };
            let mut all = test_bt_links().lock().unwrap();
            all.push((slot, mesh));
            json!({ "handle": all.len() - 1, "port": port })
        }
        "btLinkCall" => {
            let (slot, mesh) = test_bt_links().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such link")?;
            let ms = std::time::Duration::from_millis(req.get("ms").and_then(Value::as_u64).unwrap_or(0));
            if s(req, "call")? == "awaitConnected" {
                // the far end of the bridge (Android's RFCOMM pump) connects to the listener first
                let end = std::time::Instant::now() + ms;
                while slot.lock().unwrap().is_none() && std::time::Instant::now() < end {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                return Ok(json!(slot.lock().unwrap().is_some()));
            }
            let Some(l) = slot.lock().unwrap().clone() else { return Ok(Value::Null) };
            match s(req, "call")? {
                "awaitReady" => json!(runtime().block_on(async { tokio::time::timeout(ms, l.ready()).await.ok().and_then(Result::ok) })),
                "awaitClosed" => json!(runtime().block_on(async { tokio::time::timeout(ms, l.wait_closed()).await.is_ok() })),
                "meshPort" => {
                    mesh.store(req.get("port").and_then(Value::as_u64).unwrap_or(1) as u16, std::sync::atomic::Ordering::SeqCst);
                    Value::Null
                }
                "release" => {
                    l.close();
                    *slot.lock().unwrap() = None;
                    Value::Null
                }
                "state" => json!({
                    "peer": l.ports().and(l.peer_id()),
                    "ports": l.ports().map(|(a, b)| json!({ "normal": a, "priority": b })),
                    "streams": l.streams(),
                    "closed": l.closed(),
                    "error": l.close_error(),
                    "lastActiveMs": guest::now_ms().saturating_sub(l.last_active().elapsed().as_millis() as u64),
                }),
                "backlog" => json!(l.backlog(req.get("port").and_then(Value::as_u64).unwrap_or(0) as u16)),
                "open" => json!(l.open_raw(req.get("priority").and_then(Value::as_bool).unwrap_or(false))),
                "credit" => {
                    l.credit_raw(req.get("id").and_then(Value::as_u64).unwrap_or(0) as u32, req.get("n").and_then(Value::as_u64).unwrap_or(0));
                    Value::Null
                }
                "close" => {
                    l.close();
                    Value::Null
                }
                other => bail!("unknown call {other}"),
            }
        }
        "btLinksStart" => {
            let radio = Arc::new(TcpRadio {
                peers: Mutex::new(req.get("peers").and_then(Value::as_object).map(|o| o.iter().filter_map(|(a, p)| p.as_u64().map(|p| (a.clone(), p as u16))).collect()).unwrap_or_default()),
                inbound: s(req, "inbound")?.to_string(),
                away: Default::default(),
                dialled: Default::default(),
                listener: Mutex::new(Some(runtime().block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))?)),
                task: Mutex::new(None),
            });
            let port = radio.listener.lock().unwrap().as_ref().map(|l| l.local_addr().map(|a| a.port()).unwrap_or(0)).unwrap_or(0);
            let strs = |k: &str| -> Vec<String> { req.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
            let trusted = Arc::new(Mutex::new(strs("trusted")));
            let on_lan = Arc::new(Mutex::new(strs("onLan")));
            let mesh = req.get("meshPort").and_then(Value::as_u64).unwrap_or(1) as u16;
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let ms = |k: &str, d: u64| std::time::Duration::from_millis(req.get(k).and_then(Value::as_u64).unwrap_or(d));
            let backoff = req.get("backoffMs").and_then(Value::as_array).map(|a| (std::time::Duration::from_millis(a[0].as_u64().unwrap_or(10_000)), std::time::Duration::from_millis(a[1].as_u64().unwrap_or(900_000)))).unwrap_or(bt::DEFAULT_BACKOFF);
            let (t1, t2, l1) = (trusted.clone(), trusted.clone(), on_lan.clone());
            let links = bt::BtLinks::new(bt::BtLinksOptions {
                platform: radio.clone(),
                self_id: s(req, "selfId")?.to_string(),
                mesh_port: Arc::new(move || mesh),
                is_trusted: Arc::new(move |id| t1.lock().unwrap().iter().any(|t| t == id)),
                trusted_ids: Arc::new(move || t2.lock().unwrap().clone()),
                on_lan: Arc::new(move |id| l1.lock().unwrap().iter().any(|t| t == id)),
                file: req.get("file").and_then(Value::as_str).map(PathBuf::from),
                backoff,
                connected_delay: ms("connectedDelayMs", 3000),
                idle: ms("idleMs", 60_000),
                tick: req.get("tickMs").and_then(Value::as_u64).filter(|t| *t > 0).map(std::time::Duration::from_millis),
                fill: false,
                ping: ms("pingMs", 15_000),
                on_event: Arc::new(move |e| sink.lock().unwrap().push(e)),
            });
            if let Some(p) = req.get("policy") {
                links.set_policy(bt::LinkPolicy::from_json(p));
            }
            let l2 = links.clone();
            runtime().block_on(async move { l2.start().await })?;
            let mut all = test_bt_managers().lock().unwrap();
            all.push(BtManager { links, radio, trusted, on_lan, events });
            json!({ "handle": all.len() - 1, "port": port })
        }
        "btLinksCall" => {
            let m = test_bt_managers().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such manager")?;
            let id = || req.get("deviceId").and_then(Value::as_str).unwrap_or_default().to_string();
            match s(req, "call")? {
                "linked" => json!(m.links.linked()),
                "linkPorts" => json!(m.links.link(&id()).and_then(|l| l.ports()).map(|(a, b)| json!({ "normal": a, "priority": b }))),
                "addressOf" => json!(m.links.address_of(&id())),
                "mode" => json!(m.links.mode(&id()).as_str()),
                "events" => Value::Array(m.events.lock().unwrap().drain(..).collect()),
                "dialled" => json!(m.radio.dialled.load(std::sync::atomic::Ordering::SeqCst)),
                "ensure" => {
                    // answered through events: blocking here would stall a TypeScript peer in this process
                    let (links, ev, d, t) = (m.links.clone(), m.events.clone(), id(), req.get("timeoutMs").and_then(Value::as_u64).unwrap_or(8000));
                    runtime().spawn(async move {
                        let ok = links.ensure(&d, std::time::Duration::from_millis(t)).await.is_some();
                        ev.lock().unwrap().push(json!({ "type": "ensured", "deviceId": d, "ok": ok }));
                    });
                    Value::Null
                }
                "tick" => {
                    let (links, ev) = (m.links.clone(), m.events.clone());
                    runtime().spawn(async move {
                        links.tick().await;
                        ev.lock().unwrap().push(json!({ "type": "ticked" }));
                    });
                    Value::Null
                }
                "setPolicy" => {
                    let _g = runtime().enter();
                    m.links.set_policy(bt::LinkPolicy::from_json(req.get("policy").context("missing policy")?));
                    Value::Null
                }
                "setPeers" => {
                    *m.radio.peers.lock().unwrap() = req.get("peers").and_then(Value::as_object).map(|o| o.iter().filter_map(|(a, p)| p.as_u64().map(|p| (a.clone(), p as u16))).collect()).unwrap_or_default();
                    Value::Null
                }
                "setAway" => {
                    m.radio.away.store(req.get("away").and_then(Value::as_bool).unwrap_or(false), std::sync::atomic::Ordering::SeqCst);
                    Value::Null
                }
                "setOnLan" => {
                    *m.on_lan.lock().unwrap() = req.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                    Value::Null
                }
                "stop" => {
                    m.links.stop();
                    Value::Null
                }
                other => bail!("unknown call {other}"),
            }
        }
        // LocalSend: a receiver on 127.0.0.1 (lsCall), the sender, and discovery (lsDiscoveryCall)
        "lsServe" => {
            let id = Arc::new(identity::load_or_create(&PathBuf::from(s(req, "dir")?))?);
            let mut me = req.get("self").cloned().unwrap_or(json!({}));
            me["fingerprint"] = json!(id.device_id);
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let rx = localsend::LocalSendReceiver::new(localsend::ReceiverOptions {
                self_info: Box::new(move || me.clone()),
                partial_dir: PathBuf::from(s(req, "partial")?),
                inbox_root: PathBuf::from(s(req, "inbox")?),
                on_event: Box::new(move |e| sink.lock().unwrap().push(e)),
                answer_timeout: std::time::Duration::from_millis(req.get("answerTimeoutMs").and_then(Value::as_u64).unwrap_or(120_000)),
                accepting: None,
            });
            let port = runtime().block_on(async {
                let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let port = l.local_addr()?.port();
                let rx2 = rx.clone();
                tokio::spawn(async move { rx2.serve(l, &id).await });
                anyhow::Ok(port)
            })?;
            let mut all = test_ls().lock().unwrap();
            all.push((rx, events));
            json!({ "handle": all.len() - 1, "port": port })
        }
        "lsCall" => {
            let (rx, q) = test_ls().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such receiver")?;
            match s(req, "call")? {
                "pending" => Value::Array(rx.pending()),
                "accept" => {
                    rx.accept(s(req, "id")?);
                    Value::Null
                }
                "reject" => {
                    rx.reject(s(req, "id")?);
                    Value::Null
                }
                "events" => Value::Array(q.lock().unwrap().drain(..).collect()),
                other => bail!("unknown call {other}"),
            }
        }
        "lsSend" => {
            let peer = localsend::LsPeer::from_json(req.get("peer").context("missing peer")?).context("bad peer")?;
            let me = req.get("self").cloned().context("missing self")?;
            let paths: Vec<PathBuf> = req.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(PathBuf::from)).collect()).unwrap_or_default();
            let text = req.get("text").and_then(Value::as_str);
            let timeout = req.get("answerTimeoutMs").and_then(Value::as_u64).map(std::time::Duration::from_millis);
            runtime().block_on(localsend::ls_send(&peer, &me, &paths, text, timeout, None)).map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?;
            Value::Null
        }
        "lsRegister" => {
            let peer = localsend::LsPeer::from_json(req.get("peer").context("missing peer")?).context("bad peer")?;
            json!(runtime().block_on(localsend::ls_register(&peer, req.get("self").context("missing self")?)))
        }
        "lsParseAnnounce" => {
            let now = req.get("now").and_then(Value::as_u64).unwrap_or(0);
            match localsend::parse_announce(s(req, "msg")?.as_bytes(), s(req, "host")?, now) {
                Some((p, announce)) => {
                    let mut v = p.to_json();
                    v["announce"] = json!(announce);
                    v
                }
                None => Value::Null,
            }
        }
        "lsDiscoveryStart" => {
            let me = req.get("self").cloned().context("missing self")?;
            let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let me2 = me.clone();
            let mut o = localsend::DiscoveryOptions::new(Arc::new(move || me.clone()), Arc::new(move |e| sink.lock().unwrap().push(e)));
            if let Some(p) = req.get("port").and_then(Value::as_u64) {
                o.port = p as u16;
            }
            if let Some(i) = req.get("iface").and_then(Value::as_str) {
                o.iface = Some(i.parse()?);
            }
            if let Some(t) = req.get("intervalMs").and_then(Value::as_u64) {
                o.interval = std::time::Duration::from_millis(t);
            }
            let regs = events.clone();
            o.register = Some(Arc::new(move |p: localsend::LsPeer| {
                let (me, regs) = (me2.clone(), regs.clone());
                Box::pin(async move {
                    let ok = localsend::ls_register(&p, &me).await;
                    regs.lock().unwrap().push(json!({ "type": "registered", "alias": p.alias, "ok": ok }));
                    ok
                })
            }));
            let d = localsend::LocalSendDiscovery::new(o);
            let _g = runtime().enter();
            d.start()?;
            let mut all = test_ls_disc().lock().unwrap();
            all.push((d, events));
            json!(all.len() - 1)
        }
        "lsDiscoveryCall" => {
            let (d, q) = test_ls_disc().lock().unwrap().get(req.get("handle").and_then(Value::as_u64).context("missing handle")? as usize).cloned().context("no such discovery")?;
            match s(req, "call")? {
                "peers" => Value::Array(d.peers().iter().map(|p| p.to_json()).collect()),
                "events" => Value::Array(q.lock().unwrap().drain(..).collect()),
                "stop" => {
                    d.stop();
                    Value::Null
                }
                other => bail!("unknown call {other}"),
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

/// The answer to one request: {ok, value} or {ok: false, error}; a panic is an error, not a crash.
pub(crate) fn reply(op: impl FnOnce() -> Result<Value>) -> String {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(op)) {
        Ok(Ok(v)) => json!({ "ok": true, "value": v }),
        Ok(Err(e)) => json!({ "ok": false, "error": format!("{e:#}") }),
        Err(_) => json!({ "ok": false, "error": "Reefora Drop core stopped unexpectedly." }),
    }
    .to_string()
}

// ------------------------------------------------------------------------------------------------
// Node-API boundary (symbols come from the host process: Node or Electron)

#[cfg(feature = "node")]
mod node_api {
use super::*;
use std::ffi::{c_char, c_void};
use std::ptr;

type Env = *mut c_void;
type JsValue = *mut c_void;
type CallbackInfo = *mut c_void;

/// Declares the Node-API functions. On Linux the loader binds them to the host process. Windows binds by
/// the program's file name, and it is `node.exe` in one place and `MeshDrop.exe` in another: there each is
/// looked up in the running program at its first call.
macro_rules! node_functions {
    ($(fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> i32;)*) => {
        #[cfg(not(windows))]
        extern "C" {
            $(fn $name($($arg: $ty),*) -> i32;)*
        }
        $(
            #[cfg(windows)]
            unsafe fn $name($($arg: $ty),*) -> i32 {
                static F: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
                let f = *F.get_or_init(|| host_function(concat!(stringify!($name), "\0")));
                if f == 0 {
                    return 9; // napi_generic_failure
                }
                // SAFETY: the host's function of this name has this signature (Node-API is a stable ABI).
                let f: unsafe extern "C" fn($($ty),*) -> i32 = std::mem::transmute(f);
                f($($arg),*)
            }
        )*
    };
}

/// The address of a function the running program exports, or 0.
#[cfg(windows)]
fn host_function(name: &'static str) -> usize {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    // SAFETY: a null name is the program itself, and `name` ends with a NUL.
    unsafe { GetProcAddress(GetModuleHandleW(ptr::null()), name.as_ptr().cast()) as usize }
}

node_functions! {
    fn napi_get_cb_info(env: Env, info: CallbackInfo, argc: *mut usize, argv: *mut JsValue, this: *mut JsValue, data: *mut *mut c_void) -> i32;
    fn napi_get_value_string_utf8(env: Env, value: JsValue, buf: *mut c_char, size: usize, read: *mut usize) -> i32;
    fn napi_create_string_utf8(env: Env, text: *const c_char, size: usize, result: *mut JsValue) -> i32;
    fn napi_create_function(env: Env, name: *const c_char, len: usize, cb: extern "C" fn(Env, CallbackInfo) -> JsValue, data: *mut c_void, out: *mut JsValue) -> i32;
    fn napi_set_named_property(env: Env, target: JsValue, name: *const c_char, value: JsValue) -> i32;
    fn napi_create_threadsafe_function(
        env: Env,
        func: JsValue,
        async_resource: JsValue,
        async_resource_name: JsValue,
        max_queue_size: usize,
        initial_thread_count: usize,
        thread_finalize_data: *mut c_void,
        thread_finalize_cb: *mut c_void,
        context: *mut c_void,
        call_js_cb: extern "C" fn(Env, JsValue, *mut c_void, *mut c_void),
        result: *mut Tsfn,
    ) -> i32;
    fn napi_call_threadsafe_function(func: Tsfn, data: *mut c_void, is_blocking: i32) -> i32;
    fn napi_release_threadsafe_function(func: Tsfn, mode: i32) -> i32;
    fn napi_unref_threadsafe_function(env: Env, func: Tsfn) -> i32;
    fn napi_call_function(env: Env, recv: JsValue, func: JsValue, argc: usize, argv: *const JsValue, result: *mut JsValue) -> i32;
    fn napi_get_undefined(env: Env, result: *mut JsValue) -> i32;
}

type Tsfn = *mut c_void;

/// A threadsafe function handle; Node-API allows calling and releasing it from any thread.
#[derive(Clone, Copy)]
struct SendTsfn(Tsfn);
// SAFETY: napi_call_threadsafe_function and napi_release_threadsafe_function are thread-safe.
unsafe impl Send for SendTsfn {}
unsafe impl Sync for SendTsfn {}

/// Runs on the JS thread: calls the JS callback with the queued string (`data`, a Box<String>).
extern "C" fn call_js(env: Env, cb: JsValue, _ctx: *mut c_void, data: *mut c_void) {
    // SAFETY: data was made by Box::into_raw in `queue`; env/cb are null when Node is tearing down.
    let text = unsafe { Box::from_raw(data.cast::<String>()) };
    if env.is_null() || cb.is_null() {
        return;
    }
    unsafe {
        let (mut arg, mut undef, mut out) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        if napi_create_string_utf8(env, text.as_ptr().cast(), text.len(), &mut arg) == 0 && napi_get_undefined(env, &mut undef) == 0 {
            napi_call_function(env, undef, cb, 1, &arg, &mut out);
        }
    }
}

fn queue(f: SendTsfn, text: String) {
    let data = Box::into_raw(Box::new(text));
    // SAFETY: f is live (released only after its last call); data is freed by call_js, or here on failure.
    if unsafe { napi_call_threadsafe_function(f.0, data.cast(), 0) } != 0 {
        drop(unsafe { Box::from_raw(data) });
    }
}

/// Wraps JS function `cb` (argument `index` of this call) in a threadsafe function.
unsafe fn tsfn_arg(env: Env, info: CallbackInfo, want: usize) -> Result<(Vec<JsValue>, SendTsfn)> {
    let mut argc = want;
    let mut argv = vec![ptr::null_mut(); want];
    if napi_get_cb_info(env, info, &mut argc, argv.as_mut_ptr(), ptr::null_mut(), ptr::null_mut()) != 0 || argc != want {
        bail!("invalid core call");
    }
    let mut name = ptr::null_mut();
    napi_create_string_utf8(env, c"meshdrop-core".as_ptr(), 13, &mut name);
    let mut f = ptr::null_mut();
    if napi_create_threadsafe_function(env, argv[want - 1], ptr::null_mut(), name, 0, 1, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), call_js, &mut f) != 0 {
        bail!("cannot create a threadsafe function");
    }
    Ok((argv, SendTsfn(f)))
}

unsafe fn string_arg(env: Env, value: JsValue) -> Result<String> {
    let mut size = 0usize;
    // a Google Drive queue of 60,000 files is saved in one request of 20 MB, so that it is saved whole or not at all
    if napi_get_value_string_utf8(env, value, ptr::null_mut(), 0, &mut size) != 0 || size > 256 * 1024 * 1024 {
        bail!("invalid core request");
    }
    let mut buf = vec![0u8; size + 1];
    let mut read = 0;
    if napi_get_value_string_utf8(env, value, buf.as_mut_ptr().cast(), buf.len(), &mut read) != 0 || read != size {
        bail!("cannot read core request");
    }
    buf.truncate(read);
    String::from_utf8(buf).context("core request is not UTF-8")
}

/// `callAsync(json, cb)`: an engine method; cb(answer) runs later on the JS thread.
extern "C" fn call_async(env: Env, info: CallbackInfo) -> JsValue {
    // SAFETY: Node-API owns env and info for the duration of this callback.
    unsafe {
        let mut undef = ptr::null_mut();
        napi_get_undefined(env, &mut undef);
        let Ok((argv, f)) = tsfn_arg(env, info, 2) else { return undef };
        let req = string_arg(env, argv[0]).and_then(|t| serde_json::from_str::<Value>(&t).context("core request is not JSON"));
        match req {
            Err(e) => {
                queue(f, engine_api::answer(Err(e)));
                napi_release_threadsafe_function(f.0, 0);
            }
            Ok(req) => {
                let id = req.get("call").cloned();
                engine_api::call_async(req, move |answer| {
                    // Through the event queue when the caller numbered the call: its events then
                    // reach JS before its answer. cb only keeps the process alive meanwhile.
                    match (id, engine_api::event_sink()) {
                        (Some(id), Some(sink)) => {
                            sink(json!({ "call": id, "answer": serde_json::from_str::<Value>(&answer).unwrap_or(Value::Null) }));
                            queue(f, String::new());
                        }
                        _ => queue(f, answer),
                    }
                    // last use of f
                    napi_release_threadsafe_function(f.0, 0);
                })
            }
        }
        undef
    }
}

/// `onEvent(cb)`: engine events, as JSON strings, go to cb (replacing an earlier cb). The
/// callback does not keep the process alive.
extern "C" fn on_event(env: Env, info: CallbackInfo) -> JsValue {
    static CURRENT: Mutex<Option<SendTsfn>> = Mutex::new(None);
    // SAFETY: Node-API owns env and info for the duration of this callback.
    unsafe {
        let mut undef = ptr::null_mut();
        napi_get_undefined(env, &mut undef);
        let Ok((_, f)) = tsfn_arg(env, info, 1) else { return undef };
        napi_unref_threadsafe_function(env, f.0);
        if let Some(old) = CURRENT.lock().unwrap().replace(f) {
            napi_release_threadsafe_function(old.0, 0);
        }
        engine_api::set_event_sink(Some(Arc::new(move |v: Value| queue(f, v.to_string()))));
        undef
    }
}

extern "C" fn call(env: Env, info: CallbackInfo) -> JsValue {
    let response = reply(|| {
        let (mut argc, mut value) = (1usize, ptr::null_mut());
        // Node-API owns env, info and value for the duration of this callback.
        let request = unsafe {
            if napi_get_cb_info(env, info, &mut argc, &mut value, ptr::null_mut(), ptr::null_mut()) != 0 || argc != 1 {
                bail!("invalid core request");
            }
            string_arg(env, value)?
        };
        dispatch(&serde_json::from_str(&request).context("core request is not JSON")?)
    });
    let mut result = ptr::null_mut();
    // Node copies the string before this returns.
    unsafe { napi_create_string_utf8(env, response.as_ptr().cast(), response.len(), &mut result) };
    result
}

#[no_mangle]
pub extern "C" fn napi_register_module_v1(env: Env, exports: JsValue) -> JsValue {
    let fns: [(&std::ffi::CStr, extern "C" fn(Env, CallbackInfo) -> JsValue); 3] = [(c"call", call), (c"callAsync", call_async), (c"onEvent", on_event)];
    for (name, cb) in fns {
        let mut f = ptr::null_mut();
        // SAFETY: env and exports are live during module registration.
        unsafe {
            if napi_create_function(env, name.as_ptr(), name.to_bytes().len(), cb, ptr::null_mut(), &mut f) != 0 || napi_set_named_property(env, exports, name.as_ptr(), f) != 0 {
                return ptr::null_mut();
            }
        }
    }
    exports
}
}

#[cfg(feature = "jni")]
pub mod jni_api;
