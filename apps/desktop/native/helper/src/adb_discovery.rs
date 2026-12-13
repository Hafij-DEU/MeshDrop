//! One-shot Avahi lookup for devices already paired with MeshDrop's ADB.

use anyhow::Result;
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
    let bus = Connection::system()?;
    // listen before the browser exists, so no early announcement is missed
    let rule = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(AVAHI)?.interface(BROWSER)?.build();
    let signals = MessageIterator::for_match_rule(rule, &bus, Some(256))?;
    let server = Proxy::new(&bus, AVAHI, "/", "org.freedesktop.Avahi.Server")?;
    let browser: OwnedObjectPath = server.call("ServiceBrowserNew", &(-1i32, 0i32, SERVICE, "local", 0u32))?;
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
    std::thread::sleep(Duration::from_millis(1600));
    let items: Vec<Item> = seen.lock().unwrap().iter().filter(|item| wanted(&item.2, &paired)).cloned().collect();
    let mut results = Vec::new();
    for (interface, protocol, name, kind, domain) in items {
        type Resolved = (i32, i32, String, String, String, String, i32, String, u16, Vec<Vec<u8>>, u32);
        let Ok(resolved) = server.call::<_, _, Resolved>(
            "ResolveService",
            &(interface, protocol, name.as_str(), kind.as_str(), domain.as_str(), 0i32, 0u32),
        ) else {
            continue;
        };
        results.push(json!({"name": name, "address": resolved.7, "port": resolved.8}));
    }
    if let Ok(browser_proxy) = Proxy::new(&bus, AVAHI, browser.as_str(), BROWSER) {
        let _: zbus::Result<()> = browser_proxy.call("Free", &());
    }
    println!("{}", serde_json::Value::Array(results));
    Ok(())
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
