//! The engine as the app calls it: JSON in, JSON out, one handle per engine. `engineCreate` is
//! synchronous; every other method runs on the core runtime and answers later (Node-API
//! `callAsync`, and the JNI engine API in Phase 7). Engine events go to one process-wide sink as
//! `{ handle, event }`.

use crate::engine::{Engine, EngineOptions, NamedError, SendFlags};
use crate::sender::{SendItem, SendResult};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub type Sink = Arc<dyn Fn(Value) + Send + Sync>;

fn engines() -> &'static Mutex<HashMap<u64, Arc<Engine>>> {
    static E: OnceLock<Mutex<HashMap<u64, Arc<Engine>>>> = OnceLock::new();
    E.get_or_init(Default::default)
}

fn sink() -> &'static Mutex<Option<Sink>> {
    static S: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Where engine events go (`{ handle, event }`); None drops them.
pub fn set_event_sink(s: Option<Sink>) {
    *sink().lock().unwrap() = s;
}

/// The current event sink, if any.
pub fn event_sink() -> Option<Sink> {
    sink().lock().unwrap().clone()
}

/// The WebDAV bridge of each engine (`fsdavStart`), stopped by `fsdavStop` or `dispose`.
fn davs() -> &'static Mutex<HashMap<u64, crate::fsdav::Server>> {
    static D: OnceLock<Mutex<HashMap<u64, crate::fsdav::Server>>> = OnceLock::new();
    D.get_or_init(Default::default)
}

/// The KVM lanes JS opened (`laneOpen`), by id. News goes to the event sink as `{ lane, info }` or
/// `{ lane, dead, pending }`.
fn lanes() -> &'static Mutex<HashMap<u64, crate::kvm_lane::Lane>> {
    static L: OnceLock<Mutex<HashMap<u64, crate::kvm_lane::Lane>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn lane_op(m: &str, a: &Value) -> Result<Value> {
    use base64::Engine as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = a.get("id").and_then(Value::as_u64).unwrap_or(0);
    Ok(match m {
        "laneOpen" => {
            let key = base64::engine::general_purpose::STANDARD.decode(str_arg(a, "key")?)?;
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let news = move |n: crate::kvm_lane::LaneNews| {
                let v = match n {
                    crate::kvm_lane::LaneNews::Info(info) => json!({ "lane": id, "info": info }),
                    crate::kvm_lane::LaneNews::Dead(left) => {
                        lanes().lock().unwrap().remove(&id);
                        json!({ "lane": id, "dead": true, "pending": left })
                    }
                };
                if let Some(s) = event_sink() {
                    s(v);
                }
            };
            let port = a.get("port").and_then(Value::as_u64).context("missing port")? as u16;
            let lane = {
                let _g = crate::runtime().enter();
                crate::kvm_lane::Lane::open(str_arg(a, "host")?, port, key, news)?
            };
            lanes().lock().unwrap().insert(id, lane);
            json!(id)
        }
        "laneMove" => {
            if let Some(l) = lanes().lock().unwrap().get(&id) {
                l.move_to(a["x"].as_f64().unwrap_or(0.0) as f32, a["y"].as_f64().unwrap_or(0.0) as f32);
            }
            Value::Null
        }
        "laneEvent" => {
            if let Some(l) = lanes().lock().unwrap().get(&id) {
                l.event(a.get("e").cloned().unwrap_or(Value::Null));
            }
            Value::Null
        }
        "lanePending" => json!(lanes().lock().unwrap().get(&id).map(|l| l.pending()).unwrap_or_default()),
        _ => {
            lanes().lock().unwrap().remove(&id);
            Value::Null
        }
    })
}

/// The bridge's device calls go straight to the engine: trusted devices (LocalSend ones have no
/// shared folders) and `app_send`.
struct EngineDav(std::sync::Weak<Engine>);

impl crate::fsdav::Backend for EngineDav {
    fn names(&self) -> Vec<(String, String)> {
        let Some(e) = self.0.upgrade() else { return vec![] };
        let shown = e.devices().into_iter().filter(|d| d.get("trusted") == Some(&json!(true)) && d.get("role").and_then(Value::as_str) != Some("localsend"));
        crate::fsdav::unique_names(shown.map(|d| (d["alias"].as_str().unwrap_or_default().to_string(), d["deviceId"].as_str().unwrap_or_default().to_string())).collect::<Vec<_>>())
    }

    fn call(&self, device: &str, msg: Value, ms: u64) -> Option<Value> {
        let e = self.0.upgrade()?;
        // the bridge's own threads, never a runtime thread: blocking here is fine
        crate::runtime().block_on(e.app_send(device, &msg, std::time::Duration::from_millis(ms))).ok()
    }
}

fn engine(req: &Value) -> Result<Arc<Engine>> {
    let h = req.get("handle").and_then(Value::as_u64).context("missing handle")?;
    engines().lock().unwrap().get(&h).cloned().ok_or_else(|| anyhow!("unknown engine handle"))
}

fn str_arg<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a.get(k).and_then(Value::as_str).with_context(|| format!("missing {k}"))
}

fn ids_arg(a: &Value) -> Result<Option<Vec<String>>> {
    match a.get("ids") {
        Some(Value::String(s)) if s == "all" => Ok(None),
        Some(Value::Array(v)) => Ok(Some(v.iter().map(|x| x.as_str().map(str::to_string).context("device ids are strings")).collect::<Result<_>>()?)),
        _ => bail!("missing ids"),
    }
}

/// `{ref, name, mime}`: a file the app opens (a content URI on Android).
fn ref_file(v: &Value) -> Result<crate::sender::RefFile> {
    Ok(crate::sender::RefFile { reference: str_arg(v, "ref")?.into(), name: str_arg(v, "name")?.into(), mime: v.get("mime").and_then(Value::as_str).unwrap_or_default().into() })
}

fn items_arg(a: &Value) -> Result<Vec<SendItem>> {
    let mut items = Vec::new();
    for it in a.get("items").and_then(Value::as_array).context("missing items")? {
        let path = || it.get("srcPath").and_then(Value::as_str).map(PathBuf::from).context("missing srcPath");
        items.push(match it.get("kind").and_then(Value::as_str) {
            Some("file") => SendItem::File(path()?),
            Some("dir") => SendItem::Dir(path()?),
            Some("ref") => SendItem::Ref(ref_file(it)?),
            Some("tree") => SendItem::Tree {
                reference: str_arg(it, "ref")?.into(),
                name: str_arg(it, "name")?.into(),
                files: it.get("files").and_then(Value::as_array).context("missing files")?.iter().map(ref_file).collect::<Result<_>>()?,
                empty_dirs: strings(it, "emptyDirs"),
            },
            Some("text") => SendItem::Text { text: it.get("text").and_then(Value::as_str).unwrap_or_default().into(), clipboard: it.get("clipboard") == Some(&json!(true)) },
            _ => bail!("invalid send item"),
        });
    }
    Ok(items)
}

fn flags(a: &Value) -> SendFlags {
    let b = |k: &str| a.get(k) == Some(&json!(true));
    SendFlags { tag: a.get("tag").and_then(Value::as_str).map(str::to_string), backup: b("backup"), clipboard_files: b("clipboardFiles"), burn: b("burn"), print: b("print") }
}

fn strings(a: &Value, k: &str) -> Vec<String> {
    a.get(k).and_then(Value::as_array).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn results(r: Vec<SendResult>) -> Value {
    Value::Array(r.iter().map(SendResult::to_json).collect())
}

/// `engineCreate`: a new engine (no sockets yet) and what the app shows of it.
pub fn create(req: &Value) -> Result<Value> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let opts = EngineOptions::from_json(req.get("opts").unwrap_or(&Value::Null))?;
    let e = Engine::create(opts)?;
    let h = NEXT.fetch_add(1, Ordering::SeqCst);
    e.set_requester(Some(Arc::new(move |r: Value| {
        let s = sink().lock().unwrap().clone();
        if let Some(s) = s {
            s(json!({ "handle": h, "request": r }));
        }
    })));
    e.set_sink(Some(Arc::new(move |ev: Value| {
        let s = sink().lock().unwrap().clone();
        if let Some(s) = s {
            s(json!({ "handle": h, "event": ev }));
        }
    })));
    let v = json!({
        "handle": h, "deviceId": e.id.device_id, "home": e.home, "inboxDir": e.inbox_dir, "alias": e.alias, "deviceType": e.device_type,
        "backupDir": e.backup_dir(), "port": e.port(),
    });
    engines().lock().unwrap().insert(h, e);
    Ok(v)
}

/// `engineCall`: one method of an engine, `{ handle, method, args }`.
pub async fn call(req: Value) -> Result<Value> {
    let null = Value::Null;
    let a = req.get("args").unwrap_or(&null);
    let m = req.get("method").and_then(Value::as_str).context("missing method")?;
    if m.starts_with("drive") {
        return crate::drive::call(m, a).await;
    }
    if m == "countDevice" {
        return crate::counter::tick(a).await;
    }
    if m == "app" {
        return crate::appcore::call(a).await;
    }
    let e = engine(&req)?;
    Ok(match m {
        "start" => {
            e.start().await?;
            json!(e.port())
        }
        "stop" => {
            e.stop().await;
            Value::Null
        }
        "dispose" => {
            davs().lock().unwrap().remove(&req["handle"].as_u64().unwrap_or(0));
            e.stop().await;
            e.set_sink(None);
            let h = req["handle"].as_u64().unwrap_or(0);
            engines().lock().unwrap().remove(&h);
            Value::Null
        }
        "port" => json!(e.port()),
        "laneOpen" | "laneMove" | "laneEvent" | "lanePending" | "laneClose" => lane_op(m, a)?,
        "fsdavStart" => {
            let h = req["handle"].as_u64().unwrap_or(0);
            let mut d = davs().lock().unwrap();
            if !d.contains_key(&h) {
                let n = |k: &str, def: u64| a.get(k).and_then(Value::as_u64).unwrap_or(def);
                let backend: Arc<dyn crate::fsdav::Backend> = Arc::new(EngineDav(Arc::downgrade(&e)));
                let srv = crate::fsdav::start(std::path::Path::new(str_arg(a, "dir")?), n("port", 47820) as u16, n("window", 4) as usize, n("read", 512 * 1024), n("write", 160 * 1024) as usize, backend)?;
                d.insert(h, srv);
            }
            let srv = &d[&h];
            json!({ "port": srv.port, "token": srv.token, "url": srv.url() })
        }
        "fsdavStop" => {
            davs().lock().unwrap().remove(&req["handle"].as_u64().unwrap_or(0));
            Value::Null
        }
        "trustList" => Value::Array(e.trust_list().iter().map(|d| d.to_json()).collect()),
        "trustAdd" => {
            e.trust_add(a.get("device").context("missing device")?)?;
            Value::Null
        }
        "trustRemove" => {
            e.trust_remove(str_arg(a, "deviceId")?)?;
            Value::Null
        }
        "trustGet" => e.trust_get(str_arg(a, "deviceId")?).map(|d| d.to_json()).unwrap_or(Value::Null),
        "peers" => e.peers(),
        "resolveDeviceId" => json!(e.resolve_device_id(str_arg(a, "query")?)?),
        "send" => results(e.send(ids_arg(a)?, items_arg(a)?, flags(a)).await?),
        "resumePending" => results(e.resume_pending().await?),
        "listOutbox" => e.list_outbox(),
        "bindBook" => {
            e.bind_book(a.get("book").and_then(Value::as_u64).map(crate::book::get).transpose()?);
            Value::Null
        }
        "nameBookRows" => {
            e.name_book_rows();
            Value::Null
        }
        "bookOutbox" => e.book_outbox()?,
        "removeOutbox" => e.remove_outbox(str_arg(a, "sessionId")?).await?,
        "pairProbe" => e.pair_probe(str_arg(a, "host")?, a.get("port").and_then(Value::as_f64).unwrap_or(f64::NAN)).await?,
        "pairingCode" => json!(e.pairing_code(str_arg(a, "deviceId")?)),
        "pairManual" => e.pair_manual(str_arg(a, "host")?, a.get("port").and_then(Value::as_f64).unwrap_or(f64::NAN), str_arg(a, "alias")?, a.get("expect").and_then(Value::as_str)).await?,
        "createPairLink" => e.create_pair_link()?,
        "endPairLink" => {
            e.end_pair_link();
            Value::Null
        }
        "pairByLink" => e.pair_by_link(str_arg(a, "uri")?, a.get("alias").and_then(Value::as_str)).await?,
        "devices" => Value::Array(e.devices()),
        "addNearby" => {
            e.add_nearby(str_arg(a, "host")?, a.get("port").and_then(Value::as_u64).unwrap_or(crate::engine::DEFAULT_MESH_PORT as u64) as u16).await?;
            Value::Null
        }
        "unpair" => {
            e.unpair(str_arg(a, "query")?)?;
            Value::Null
        }
        "forgetPeer" => {
            e.forget_peer(str_arg(a, "deviceId")?);
            Value::Null
        }
        "scanSubnet" => {
            let strs = |k: &str| a.get(k).and_then(Value::as_array).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>());
            let ports = a.get("ports").and_then(Value::as_array).map(|v| v.iter().filter_map(|x| x.as_u64().map(|p| p as u16)).collect());
            json!(e.scan_subnet(strs("subnets"), ports, a.get("timeoutMs").and_then(Value::as_u64), a.get("concurrency").and_then(Value::as_u64).map(|c| c as usize)).await?)
        }
        "receiving" => json!(e.receiving()),
        "setReceiving" => {
            e.set_receiving(a.get("on") == Some(&json!(true)));
            Value::Null
        }
        "setIdle" => {
            e.set_idle(a.get("on") == Some(&json!(true)));
            Value::Null
        }
        "networkChanged" => {
            e.network_changed();
            Value::Null
        }
        "syncConfig" => e.sync_config(),
        "syncPut" => {
            let partners: Vec<String> = a.get("partners").and_then(Value::as_array).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
            e.sync_put(a.get("name").and_then(Value::as_str), a.get("folder").and_then(Value::as_str).unwrap_or_default(), &partners, a.get("previous").and_then(Value::as_str))?
        }
        "syncRemove" => {
            e.sync_remove(str_arg(a, "name")?)?;
            Value::Null
        }
        "syncStatus" => e.sync_status(),
        "syncNow" => {
            e.sync_now(a.get("name").and_then(Value::as_str)).await?;
            Value::Null
        }
        "setAppHandler" => {
            e.set_app_handler(a.get("on") == Some(&json!(true)));
            Value::Null
        }
        "setStreamHandler" => {
            e.set_stream_handler(a.get("on") == Some(&json!(true)));
            Value::Null
        }
        "appSend" => e.app_send(str_arg(a, "deviceId")?, a.get("msg").unwrap_or(&Value::Null), std::time::Duration::from_millis(a.get("timeoutMs").and_then(Value::as_u64).unwrap_or(10_000))).await?,
        "streamPost" => json!(e.stream_post(str_arg(a, "deviceId")?, str_arg(a, "path")?, str_arg(a, "contentType")?, str_arg(a, "token")?).await?),
        "setFsShare" => {
            e.set_fs_share(a.get("on") == Some(&json!(true)));
            Value::Null
        }
        "fsDownload" => {
            e.fs_download(str_arg(a, "deviceId")?, str_arg(a, "path")?, std::path::Path::new(str_arg(a, "dest")?)).await?;
            Value::Null
        }
        "fsUpload" => json!(e.fs_upload(str_arg(a, "deviceId")?, items_arg(a)?.first().context("missing items")?, str_arg(a, "dir")?).await?),
        "fsdavNames" => {
            use crate::fsdav::Backend;
            json!(EngineDav(Arc::downgrade(&e)).names())
        }
        "streamOpen" => e.stream_open(str_arg(a, "deviceId")?, str_arg(a, "path")?, a.get("contentType").and_then(Value::as_str)).await?,
        "restartBluetooth" => {
            e.restart_bluetooth().await;
            Value::Null
        }
        "lanHost" => json!(e.lan_host(str_arg(a, "deviceId")?).await?),
        "setLanAddrs" => {
            let addrs = a.get("addrs").and_then(Value::as_array).map(|v| v.iter().filter_map(|x| Some(crate::mesh::Addr { host: x["host"].as_str()?.into(), port: x["port"].as_u64()? as u16 })).collect());
            e.set_lan_addrs(addrs);
            Value::Null
        }
        "lsSelf" => e.ls_self(),
        "lsPort" => json!(e.ls_port()),
        "localsendPeers" => e.localsend_peers(),
        "localsendSend" => {
            e.localsend_send(str_arg(a, "fingerprint")?, &strings(a, "paths"), a.get("text").and_then(Value::as_str), a.get("progress").and_then(Value::as_u64)).await?;
            Value::Null
        }
        "addonLand" => json!(e.addon_land(str_arg(a, "part")?, str_arg(a, "name")?)?),
        "reachStatus" => e.reach_status(),
        "reachConfig" => e.reach_config(),
        "reachDetect" => e.reach_detect().await?,
        "reachSet" => e.reach_set(a.get("cfg").unwrap_or(&Value::Null), a.get("duckdnsToken").and_then(Value::as_str)).await?,
        "btIncoming" => e.bt_incoming(str_arg(a, "address")?),
        "btConnected" => {
            e.bt_connected(str_arg(a, "address")?);
            Value::Null
        }
        "btQuiet" => {
            e.set_bt_quiet(a.get("on") == Some(&json!(true)));
            Value::Null
        }
        "setLinkPolicy" => {
            e.set_link_policy(a.get("policy").unwrap_or(&Value::Null));
            Value::Null
        }
        "linkPolicy" => e.link_policy(),
        "linkMode" => json!(e.link_mode(str_arg(a, "deviceId")?)),
        "viaBluetooth" => json!(e.via_bluetooth(str_arg(a, "deviceId")?).await?),
        "btBacklog" => json!(e.bt_backlog(str_arg(a, "deviceId")?, a.get("port").and_then(Value::as_u64).unwrap_or(0) as u16)?),
        "btDevice" => json!(e.bt_device(str_arg(a, "address")?)),
        "btAddress" => json!(e.bt_address(str_arg(a, "deviceId")?)?),
        "btLinked" => json!(e.bt_linked()),
        "btAvailable" => json!(e.bt_available()),
        "guestStart" => e.guest_start(a.get("minutes").and_then(Value::as_f64), a.get("ttlMs").and_then(Value::as_f64)).await?,
        "guestEnd" => {
            e.guest_end().await;
            Value::Null
        }
        "guestShare" => e.guest_share(a.get("paths").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default())?,
        "guestUnshare" => {
            e.guest_unshare(str_arg(a, "id")?);
            Value::Null
        }
        "guestAccept" => {
            e.guest_accept(str_arg(a, "id")?).await?;
            Value::Null
        }
        "guestReject" => {
            e.guest_reject(str_arg(a, "id")?).await?;
            Value::Null
        }
        "guestState" => e.guest_state(),
        "roomStart" => e.room_start(a.get("minutes").and_then(Value::as_f64), a.get("title").and_then(Value::as_str)).await?,
        "roomEnd" => {
            e.room_end().await;
            Value::Null
        }
        "roomState" => e.room_state(),
        "roomPost" => {
            e.room_post(str_arg(a, "path")?).await?;
            Value::Null
        }
        "roomSave" => json!(e.room_save(str_arg(a, "id")?)?),
        "watchCreate" => e.watch_create(str_arg(a, "name")?)?,
        "watchList" => e.watch_list(),
        "watchEnd" => {
            e.watch_end(str_arg(a, "code")?).await;
            Value::Null
        }
        "watchPlayLocal" => {
            e.watch_play_local(str_arg(a, "code")?, str_arg(a, "path")?)?;
            Value::Null
        }
        "linkCreate" => e.link_create(a).await?,
        "linkList" => e.link_list().await?,
        "linkRevoke" => {
            e.link_revoke(str_arg(a, "id")?).await?;
            Value::Null
        }
        "hubInit" => e.hub_init(&strings(a, "urls"))?,
        "setHubUrls" => e.set_hub_urls(&strings(a, "urls"))?,
        "hubIngressPort" => json!(e.hub_ingress_port()),
        "hubDirectory" => e.hub_directory(),
        "createInvite" => e.create_invite(a.get("group") == Some(&json!(true)))?,
        "join" => json!(e.join(str_arg(a, "uri")?, a.get("alias").and_then(Value::as_str)).await?),
        "members" => e.members(),
        "revoke" => e.revoke(str_arg(a, "prefix")?).await?,
        "relays" => Value::Array(e.relays()),
        "relaysSet" => {
            let mut rs = vec![];
            for r in a.get("relays").and_then(Value::as_array).context("missing relays")? {
                let id = r.get("deviceId").and_then(Value::as_str).context("bad relay")?;
                rs.push((id.to_string(), strings(r, "urls")));
            }
            Value::Array(e.relays_set(&rs)?)
        }
        "resolveRelays" => {
            let raw = a.get("raw").and_then(Value::as_array).cloned().unwrap_or_default();
            Value::Array(e.resolve_relays(&raw)?.into_iter().map(|(id, urls)| json!({ "deviceId": id, "urls": urls })).collect())
        }
        "hubStatus" => e.hub_status(),
        "exportRecovery" => json!(e.export_recovery(str_arg(a, "passphrase")?)?),
        "importRecovery" => e.import_recovery(str_arg(a, "text")?, str_arg(a, "passphrase")?)?,
        _ => bail!("unknown engine method {m}"),
    })
}

/// The answer string: `{ ok, value }` or `{ ok: false, error, name?, data? }`.
pub fn answer(r: Result<Value>) -> String {
    match r {
        Ok(v) => json!({ "ok": true, "value": v }),
        Err(e) => match e.downcast_ref::<NamedError>() {
            Some(n) => json!({ "ok": false, "error": n.message, "name": n.name, "data": n.data }),
            None => json!({ "ok": false, "error": format!("{e:#}") }),
        },
    }
    .to_string()
}

/// Runs `call` on the core runtime; `done` gets the answer string (never on the caller's stack).
pub fn call_async(req: Value, done: impl FnOnce(String) + Send + 'static) {
    crate::runtime().spawn(async move {
        let r = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(call(req))).await;
        done(match r {
            Ok(r) => answer(r),
            Err(_) => json!({ "ok": false, "error": "Reefora Drop core stopped unexpectedly." }).to_string(),
        });
    });
}
