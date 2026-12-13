//! MeshDrop Bluetooth: registers the MeshDrop RFCOMM profile with BlueZ and hands every connection
//! to MeshDrop over a private unix socket (argv[1]). Replaces meshdrop-bt.py, same protocol:
//!
//! stdin, JSON lines: {"t":"bonded","id"}, {"t":"dial","id","address"},
//! {"t":"audio-stop","id","address"}, {"t":"audio-start","id","address"}.
//! stdout, JSON lines: {"ready":true} or {"error"} (then exits); {"id","bonded":[{address,name}]};
//! {"id","error"}; {"id","ok":true}; {"audio":[{address,name}]}; {"scanning":bool}; {"busy":bool};
//! {"connected":"AA:.."}. Each connection opens the unix socket, writes one JSON line
//! {"address","dial"?} and then carries the RFCOMM bytes both ways. Stops when stdin closes.

use anyhow::Result;
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

// a test build may register under another UUID, next to a running MeshDrop
const UUID: &str = match option_env!("MESHDROP_BT_TEST_UUID") {
    Some(uuid) => uuid,
    None => "6d657368-6472-6f70-0001-000000000001",
};
const PROFILE_PATH: &str = match option_env!("MESHDROP_BT_TEST_UUID") {
    Some(_) => "/io/github/hafijbge/meshdrop/bttest",
    None => "/io/github/hafijbge/meshdrop/bt",
};
const KINDS: [&str; 2] = ["phone", "computer"];
const A2DP_SINK: &str = "0000110b-0000-1000-8000-00805f9b34fb";
const A2DP_SOURCE: &str = "0000110a-0000-1000-8000-00805f9b34fb";

type Props = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

static OUT: Mutex<()> = Mutex::new(());

fn out(value: Json) {
    let _line = OUT.lock().unwrap();
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{value}");
    let _ = stdout.flush();
}

pub(crate) fn address_of(path: &str) -> String {
    path.rsplit('/').next().unwrap_or("").replace("dev_", "").replace('_', ":")
}

fn string(props: &Props, key: &str) -> Option<String> {
    match props.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn flag(props: &Props, key: &str) -> bool {
    matches!(props.get(key).map(|v| &**v), Some(Value::Bool(true)))
}

fn strings(props: &Props, key: &str) -> Vec<String> {
    match props.get(key).map(|v| &**v) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| if let Value::Str(s) = v { Some(s.to_string()) } else { None }).collect(),
        _ => vec![],
    }
}

fn name(d: &Props, fallback: &str) -> String {
    [string(d, "Alias"), string(d, "Name"), string(d, "Address")].into_iter().flatten().find(|s| !s.is_empty()).unwrap_or_else(|| fallback.to_string())
}

/// A device that offers MeshDrop, or a phone or computer that may (headphones never).
pub(crate) fn meshdrop_kind(uuids: &[String], icon: &str) -> bool {
    uuids.iter().any(|u| u.to_lowercase() == UUID) || KINDS.contains(&icon.split('-').next().unwrap_or(""))
}

fn is_meshdrop(d: &Props) -> bool {
    meshdrop_kind(&strings(d, "UUIDs"), &string(d, "Icon").unwrap_or_default())
}

struct Shared {
    bus: Connection,
    bridge: String,
    /// address -> dial id, while a dial to that device is in flight
    dialing: Mutex<HashMap<String, u64>>,
    /// device path -> open sockets (shut on RequestDisconnection)
    conns: Mutex<HashMap<String, Vec<UnixStream>>>,
    last: Mutex<(Option<Json>, Option<bool>, Option<bool>)>,
}

impl Shared {
    fn objects(&self) -> zbus::Result<Objects> {
        Proxy::new(&self.bus, "org.bluez", "/", "org.freedesktop.DBus.ObjectManager")?.call("GetManagedObjects", &())
    }

    fn device_path(&self, address: &str) -> zbus::Result<Option<OwnedObjectPath>> {
        Ok(self.objects()?.into_iter().find_map(|(path, ifaces)| {
            let d = ifaces.get("org.bluez.Device1")?;
            (string(d, "Address")?.eq_ignore_ascii_case(address)).then_some(path)
        }))
    }

    fn bonded(&self, id: u64) {
        match self.objects() {
            Ok(objects) => {
                let mut found: Vec<Json> = objects
                    .iter()
                    .filter_map(|(path, ifaces)| {
                        let d = ifaces.get("org.bluez.Device1")?;
                        if !(flag(d, "Paired") || flag(d, "Bonded")) || !is_meshdrop(d) {
                            return None;
                        }
                        let address = string(d, "Address").unwrap_or_else(|| address_of(path.as_str()));
                        Some(json!({"address": address, "name": name(d, &address)}))
                    })
                    .collect();
                found.sort_by(|a, b| a["address"].as_str().cmp(&b["address"].as_str()));
                out(json!({"id": id, "bonded": found}));
            }
            Err(e) => out(json!({"id": id, "error": e.to_string()})),
        }
    }

    fn device_call(&self, id: u64, address: &str, method: &str, uuid: &str, dial: bool) {
        let path = match self.device_path(address) {
            Ok(Some(path)) => path,
            Ok(None) => return out(json!({"id": id, "error": "not paired"})),
            Err(e) => return out(json!({"id": id, "error": e.to_string()})),
        };
        if dial {
            self.dialing.lock().unwrap().insert(address.to_string(), id);
        }
        let result = Proxy::new(&self.bus, "org.bluez", path, "org.bluez.Device1").and_then(|p| p.call::<_, _, ()>(method, &(uuid,)));
        match result {
            // BlueZ knows the service only after it has read the phone's SDP record; until then the
            // phone has to dial this PC. On success the connection itself arrives.
            Err(e) => {
                if dial {
                    let mut dialing = self.dialing.lock().unwrap();
                    if dialing.get(address) == Some(&id) {
                        dialing.remove(address);
                    }
                }
                out(json!({"id": id, "error": e.to_string()}));
            }
            Ok(()) if !dial => out(json!({"id": id, "ok": true})),
            Ok(()) => {}
        }
    }

    fn report_audio(&self) {
        let Ok(objects) = self.objects() else { return };
        let mut found = BTreeMap::new();
        let mut busy = false;
        for ifaces in objects.values() {
            let Some(t) = ifaces.get("org.bluez.MediaTransport1") else { continue };
            let uuid = string(t, "UUID").unwrap_or_default().to_lowercase();
            if uuid == A2DP_SOURCE {
                // this PC sends sound to headphones or a speaker: paging now would stall it
                busy = true;
            }
            if uuid != A2DP_SINK {
                continue;
            }
            let device = match t.get("Device").map(|v| &**v) {
                Some(Value::ObjectPath(p)) => p.to_string(),
                _ => String::new(),
            };
            let empty = Props::new();
            let d = objects
                .iter()
                .find(|(p, _)| p.as_str() == device)
                .and_then(|(_, i)| i.get("org.bluez.Device1"))
                .unwrap_or(&empty);
            let address = string(d, "Address").unwrap_or_else(|| address_of(&device));
            found.insert(address.clone(), json!({"address": address, "name": name(d, &address)}));
        }
        let audio = Json::Array(found.into_values().collect());
        let mut last = self.last.lock().unwrap();
        if last.0.as_ref() != Some(&audio) {
            last.0 = Some(audio.clone());
            out(json!({ "audio": audio }));
        }
        if last.2 != Some(busy) {
            last.2 = Some(busy);
            out(json!({ "busy": busy }));
        }
    }

    fn report_scanning(&self) {
        let Ok(objects) = self.objects() else { return };
        let on = objects.values().any(|i| i.get("org.bluez.Adapter1").is_some_and(|a| flag(a, "Discovering")));
        let mut last = self.last.lock().unwrap();
        if last.1 != Some(on) {
            last.1 = Some(on);
            out(json!({ "scanning": on }));
        }
    }

    fn device_changed(&self, path: &str, changed: &Props) {
        if !flag(changed, "Connected") {
            return;
        }
        let Ok(objects) = self.objects() else { return };
        let Some(d) = objects.iter().find(|(p, _)| p.as_str() == path).and_then(|(_, i)| i.get("org.bluez.Device1")) else { return };
        if (flag(d, "Paired") || flag(d, "Bonded")) && is_meshdrop(d) {
            out(json!({ "connected": string(d, "Address").unwrap_or_else(|| address_of(path)) }));
        }
    }
}

fn bridge(shared: Arc<Shared>, rfcomm: UnixStream, address: String, dial: Option<u64>) {
    let mut head = json!({ "address": address });
    if let Some(dial) = dial {
        head["dial"] = json!(dial);
    }
    let Ok(mut local) = UnixStream::connect(&shared.bridge).and_then(|mut u| writeln!(u, "{head}").map(|_| u)) else {
        let _ = rfcomm.shutdown(Shutdown::Both);
        return;
    };
    let (Ok(mut rf_read), Ok(mut local_read)) = (rfcomm.try_clone(), local.try_clone()) else { return };
    let mut rf_write = rfcomm;
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut rf_read, &mut local);
        let _ = rf_read.shutdown(Shutdown::Both);
        let _ = local.shutdown(Shutdown::Both);
    });
    let _ = std::io::copy(&mut local_read, &mut rf_write);
    let _ = local_read.shutdown(Shutdown::Both);
    let _ = rf_write.shutdown(Shutdown::Both);
    let _ = up.join();
}

struct Profile(Arc<Shared>);

#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    fn release(&self) {}

    fn new_connection(&self, device: OwnedObjectPath, fd: zbus::zvariant::OwnedFd, _properties: Props) -> zbus::fdo::Result<()> {
        let fd: std::os::fd::OwnedFd = fd.into();
        let rfcomm = UnixStream::from(fd);
        rfcomm.set_nonblocking(false).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let address = address_of(device.as_str());
        if let Ok(copy) = rfcomm.try_clone() {
            self.0.conns.lock().unwrap().entry(device.to_string()).or_default().push(copy);
        }
        let dial = self.0.dialing.lock().unwrap().remove(&address);
        let shared = Arc::clone(&self.0);
        std::thread::spawn(move || bridge(shared, rfcomm, address, dial));
        Ok(())
    }

    fn request_disconnection(&self, device: OwnedObjectPath) {
        for s in self.0.conns.lock().unwrap().remove(device.as_str()).unwrap_or_default() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

fn watch(shared: &Arc<Shared>, rule: MatchRule<'static>, on: impl Fn(&Shared, &zbus::Message) + Send + 'static) -> Result<()> {
    let signals = MessageIterator::for_match_rule(rule, &shared.bus, Some(64))?;
    let shared = Arc::clone(shared);
    std::thread::spawn(move || {
        for message in signals.flatten() {
            on(&shared, &message);
        }
    });
    Ok(())
}

fn properties_rule(interface: &'static str) -> zbus::Result<MatchRule<'static>> {
    Ok(MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.bluez")?
        .interface("org.freedesktop.DBus.Properties")?
        .member("PropertiesChanged")?
        .arg(0, interface)?
        .build())
}

pub fn run(args: &[String]) -> Result<()> {
    let Some(bridge_path) = args.first().cloned() else { anyhow::bail!("usage: meshdrop-helper bluetooth SOCKET") };
    let fail = |e: &dyn std::fmt::Display| -> ! {
        out(json!({ "error": format!("Bluetooth is not available: {e}") }));
        std::process::exit(1);
    };
    let bus = Connection::system().unwrap_or_else(|e| fail(&e));
    let shared = Arc::new(Shared { bus, bridge: bridge_path, dialing: Mutex::default(), conns: Mutex::default(), last: Mutex::default() });
    shared.bus.object_server().at(PROFILE_PATH, Profile(Arc::clone(&shared))).unwrap_or_else(|e| fail(&e));
    let manager = Proxy::new(&shared.bus, "org.bluez", "/org/bluez", "org.bluez.ProfileManager1").unwrap_or_else(|e| fail(&e));
    let options = HashMap::from([
        ("Name", Value::from("MeshDrop")),
        ("AutoConnect", Value::from(false)),
        ("RequireAuthentication", Value::from(true)),
        ("RequireAuthorization", Value::from(false)),
    ]);
    let profile = OwnedObjectPath::try_from(PROFILE_PATH)?;
    if let Err(e) = manager.call::<_, _, ()>("RegisterProfile", &(&profile, UUID, options)) {
        fail(&e);
    }
    out(json!({ "ready": true }));

    // transports come and go as a phone picks this PC as its audio output, or leaves it
    let objects_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.bluez")?
        .interface("org.freedesktop.DBus.ObjectManager")?
        .path("/")?
        .build();
    watch(&shared, objects_rule, |s, _| s.report_audio())?;
    shared.report_audio();
    watch(&shared, properties_rule("org.bluez.Adapter1")?, |s, _| s.report_scanning())?;
    shared.report_scanning();
    watch(&shared, properties_rule("org.bluez.Device1")?, |s, m| {
        let path = m.header().path().map(|p| p.to_string()).unwrap_or_default();
        if let Ok((_iface, changed, _)) = m.body().deserialize::<(String, Props, Vec<String>)>() {
            s.device_changed(&path, &changed);
        }
    })?;

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Json>(&line) else { continue };
        let id = req.get("id").and_then(Json::as_u64).unwrap_or(0);
        let address = req.get("address").and_then(Json::as_str).map(str::to_uppercase);
        let shared = Arc::clone(&shared);
        match (req.get("t").and_then(Json::as_str), address) {
            (Some("bonded"), _) => shared.bonded(id),
            (Some("dial"), Some(a)) => drop(std::thread::spawn(move || shared.device_call(id, &a, "ConnectProfile", UUID, true))),
            (Some("audio-stop"), Some(a)) => drop(std::thread::spawn(move || shared.device_call(id, &a, "DisconnectProfile", A2DP_SOURCE, false))),
            (Some("audio-start"), Some(a)) => drop(std::thread::spawn(move || shared.device_call(id, &a, "ConnectProfile", A2DP_SOURCE, false))),
            _ => {}
        }
    }
    let _: zbus::Result<()> = manager.call("UnregisterProfile", &(&profile,));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_kinds() {
        assert_eq!(address_of("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"), "AA:BB:CC:DD:EE:FF");
        assert!(meshdrop_kind(&[], "phone"));
        assert!(meshdrop_kind(&[], "computer-laptop"));
        assert!(!meshdrop_kind(&[], "audio-headphones"));
        assert!(meshdrop_kind(&[UUID.to_uppercase()], "audio-card"));
    }
}
