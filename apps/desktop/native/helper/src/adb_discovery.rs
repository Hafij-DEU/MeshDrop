//! One-shot Avahi lookup for devices already paired with MeshDrop's ADB.

use anyhow::Result;
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::OwnedObjectPath;
use zbus::MatchRule;

const SERVICE: &str = "_adb-tls-connect._tcp";
const AVAHI: &str = "org.freedesktop.Avahi";
const BROWSER: &str = "org.freedesktop.Avahi.ServiceBrowser";

/// (interface, protocol, name, type, domain), as Avahi announces it.
type Item = (i32, i32, String, String, String);

/// The same filter as before: the paired name itself, or `<paired guid>-<1..16 letters or digits>`.
pub(crate) fn wanted(name: &str, paired: &HashSet<String>) -> bool {
    if paired.contains(name) {
        return true;
    }
    let (guid, suffix) = name.rsplit_once('-').unwrap_or(("", name));
    paired.contains(guid) && (1..=16).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn run() -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let paired: HashSet<String> = serde_json::from_str(&input)?;
    let list = browse(SERVICE, |name| wanted(name, &paired), false)?;
    println!("{}", list.into_iter().map(|(name, address, port)| json!({"name": name, "address": address, "port": port})).collect::<serde_json::Value>());
    Ok(())
}

/// `connect|pairing [NAME]`. Ubuntu's adb is built without mDNS: its own `adb mdns services` is always empty.
pub fn run_services(args: &[String]) -> Result<()> {
    let service = match args.first().map(String::as_str) {
        Some("connect") => SERVICE,
        Some("pairing") => "_adb-tls-pairing._tcp",
        _ => anyhow::bail!("usage: meshdrop-helper adb-mdns connect|pairing [NAME]"),
    };
    let name = args.get(1);
    for (name, address, port) in browse(service, |n| name.is_none_or(|w| n.starts_with(w.as_str())), name.is_some())? {
        println!("{name}\t{service}\t{address}:{port}");
    }
    Ok(())
}

/// The announcements of a service with a name to `keep`: name, IPv4 address, port. `first`: one is enough.
fn browse(service: &str, keep: impl Fn(&str) -> bool, first: bool) -> Result<Vec<(String, String, u16)>> {
    let bus = Connection::system()?;
    // listen before the browser exists, so no early announcement is missed
    let rule = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(AVAHI)?.interface(BROWSER)?.build();
    let signals = MessageIterator::for_match_rule(rule, &bus, Some(256))?;
    let server = Proxy::new(&bus, AVAHI, "/", "org.freedesktop.Avahi.Server")?;
    let browser: OwnedObjectPath = server.call("ServiceBrowserNew", &(-1i32, 0i32, service, "local", 0u32))?;
    let seen: Arc<Mutex<BTreeSet<Item>>> = Arc::default();
    {
        let seen = Arc::clone(&seen);
        let path = browser.clone();
        std::thread::spawn(move || {
            for message in signals.flatten() {
                let header = message.header();
                if header.path().map(|p| p.as_str()) != Some(path.as_str()) {
                    continue;
                }
                let member = header.member().map(|m| m.to_string()).unwrap_or_default();
                let Ok((interface, protocol, name, kind, domain, _flags)) =
                    message.body().deserialize::<(i32, i32, String, String, String, u32)>()
                else {
                    continue;
                };
                let item = (interface, protocol, name, kind, domain);
                match member.as_str() {
                    "ItemNew" => drop(seen.lock().unwrap().insert(item)),
                    "ItemRemove" => drop(seen.lock().unwrap().remove(&item)),
                    _ => {}
                }
            }
        });
    }
    let found = || -> Vec<Item> { seen.lock().unwrap().iter().filter(|item| keep(&item.2)).cloned().collect() };
    let until = Instant::now() + Duration::from_millis(1600);
    while Instant::now() < until && !(first && !found().is_empty()) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let items = found();
    // all at once: Avahi waits 5 s for a phone that is known by name and no longer answers
    let (tx, rx) = std::sync::mpsc::channel();
    for (interface, protocol, name, kind, domain) in items {
        let (tx, bus) = (tx.clone(), bus.clone());
        std::thread::spawn(move || {
            type Resolved = (i32, i32, String, String, String, String, i32, String, u16, Vec<Vec<u8>>, u32);
            let Ok(server) = Proxy::new(&bus, AVAHI, "/", "org.freedesktop.Avahi.Server") else { return };
            let found = server.call::<_, _, Resolved>(
                "ResolveService",
                &(interface, protocol, name.as_str(), kind.as_str(), domain.as_str(), 0i32, 0u32),
            );
            if let Ok(r) = found {
                let _ = tx.send((name, r.7, r.8));
            }
        });
    }
    drop(tx);
    let until = Instant::now() + Duration::from_millis(1500);
    let mut results = Vec::new();
    while let Ok(r) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        results.push(r);
    }
    if let Ok(browser_proxy) = Proxy::new(&bus, AVAHI, browser.as_str(), BROWSER) {
        let _: zbus::Result<()> = browser_proxy.call("Free", &());
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::wanted;

    #[test]
    fn filter_matches_python_helper() {
        let paired = ["adb-ABC123".to_string()].into_iter().collect();
        assert!(wanted("adb-ABC123", &paired));
        assert!(wanted("adb-ABC123-x7Kq2", &paired));
        assert!(!wanted("adb-ABC123-bad_suffix", &paired));
        assert!(!wanted("adb-ABC123-12345678901234567", &paired));
        assert!(!wanted("adb-OTHER", &paired));
    }
}
