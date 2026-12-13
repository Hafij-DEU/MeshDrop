//! Remote input through the XDG RemoteDesktop portal (GNOME Wayland). Replaces meshdrop-input.py.
//!
//! argv: the restore-token file (later starts skip GNOME's "Allow remote interaction" dialog).
//! stdin, JSON lines: {"t":"move","dx","dy"}, {"t":"button","button":272,"down":true},
//! {"t":"axis","dx","dy"}, {"t":"key","keysym":65293,"down":true}.
//! stdout, JSON lines: {"ready":true} once the session runs, {"error":"..."} on failure.

use anyhow::Result;
use serde_json::{json, Value as Json};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

const BUS: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.RemoteDesktop";

fn out(value: Json) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{value}");
    let _ = stdout.flush();
}

fn fail(message: String) -> ! {
    out(json!({ "error": message }));
    std::process::exit(1);
}

struct Portal<'a> {
    bus: &'a Connection,
    proxy: Proxy<'a>,
    sender: String,
    counter: u32,
}

impl Portal<'_> {
    /// Calls a portal method that answers with a Request, and waits for its Response.
    fn request<B>(&mut self, method: &str, body: impl FnOnce(Value<'static>) -> B) -> HashMap<String, OwnedValue>
    where
        B: serde::Serialize + DynamicType,
    {
        self.counter += 1;
        let token = format!("meshdrop{}_{}", std::process::id(), self.counter);
        let path = format!("/org/freedesktop/portal/desktop/request/{}/{token}", self.sender);
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.portal.Request")
            .and_then(|b| b.member("Response"))
            .and_then(|b| b.path(path.as_str()))
            .map(|b| b.build())
            .unwrap_or_else(|e| fail(format!("portal: {e}")));
        let mut responses = MessageIterator::for_match_rule(rule, self.bus, Some(4)).unwrap_or_else(|e| fail(format!("portal: {e}")));
        if let Err(e) = self.proxy.call_method(method, &body(Value::from(token.clone()))) {
            fail(format!("portal: {e}"));
        }
        let Some(Ok(message)) = responses.next() else { fail("portal: no answer".into()) };
        let (code, results): (u32, HashMap<String, OwnedValue>) =
            message.body().deserialize().unwrap_or_else(|e| fail(format!("portal: {e}")));
        if code != 0 {
            fail(if code == 1 { "the remote control request was declined".into() } else { format!("the portal refused ({code})") });
        }
        results
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let token_file = args.first().cloned();
    let bus = Connection::session().unwrap_or_else(|e| fail(format!("portal: {e}")));
    let sender = bus.unique_name().map(|n| n.as_str()[1..].replace('.', "_")).unwrap_or_default();
    let proxy = Proxy::new(&bus, BUS, PATH, IFACE)?;
    let mut portal = Portal { bus: &bus, proxy, sender, counter: 0 };

    let session_token = format!("meshdropsession{}", std::process::id());
    let created = portal.request("CreateSession", |token| {
        (HashMap::from([("handle_token", token), ("session_handle_token", Value::from(session_token.clone()))]),)
    });
    let session: OwnedObjectPath = created
        .get("session_handle")
        .and_then(|v| match &**v {
            Value::Str(s) => OwnedObjectPath::try_from(s.as_str()).ok(),
            Value::ObjectPath(p) => Some(p.clone().into()),
            _ => None,
        })
        .unwrap_or_else(|| fail("portal: no session".into()));

    let saved = token_file.as_deref().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    portal.request("SelectDevices", |token| {
        let mut options = HashMap::from([("handle_token", token), ("types", Value::from(3u32)), ("persist_mode", Value::from(2u32))]);
        if let Some(saved) = &saved {
            options.insert("restore_token", Value::from(saved.clone()));
        }
        (session.as_ref(), options)
    });
    let started = portal.request("Start", |token| (session.as_ref(), "", HashMap::from([("handle_token", token)])));
    if let (Some(file), Some(Value::Str(token))) = (&token_file, started.get("restore_token").map(|v| &**v)) {
        let _ = std::fs::write(file, token.as_str());
    }
    out(json!({ "ready": true }));

    let session: ObjectPath<'_> = session.as_ref();
    let none = || HashMap::<&str, Value>::new();
    // lines come from their own thread, so a scroll can be closed once it pauses
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    // a scroll is a run of axis events closed by one "finish" (as a touchpad's fingers lifting): apps
    // such as GTK ones take a finish on every event as a scroll that ended before it moved
    let mut scrolling = false;
    loop {
        let line = if scrolling {
            match rx.recv_timeout(std::time::Duration::from_millis(120)) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    scrolling = false;
                    let _ = portal.proxy.call_method("NotifyPointerAxis", &(&session, HashMap::from([("finish", Value::from(true))]), 0.0f64, 0.0f64));
                    continue;
                }
                Err(_) => break,
            }
        } else {
            match rx.recv() {
                Ok(line) => line,
                Err(_) => break,
            }
        };
        let Ok(m) = serde_json::from_str::<Json>(&line) else { continue };
        let f = |k: &str| m.get(k).and_then(Json::as_f64).unwrap_or(0.0);
        let down = u32::from(m.get("down").and_then(Json::as_bool).unwrap_or(false));
        let result = match m.get("t").and_then(Json::as_str) {
            Some("move") => portal.proxy.call_method("NotifyPointerMotion", &(&session, none(), f("dx"), f("dy"))),
            Some("button") => match m.get("button").and_then(Json::as_i64) {
                Some(b) => portal.proxy.call_method("NotifyPointerButton", &(&session, none(), b as i32, down)),
                None => continue,
            },
            Some("axis") => {
                scrolling = true;
                portal.proxy.call_method("NotifyPointerAxis", &(&session, none(), f("dx"), f("dy")))
            }
            Some("key") => match m.get("keysym").and_then(Json::as_i64) {
                Some(k) => portal.proxy.call_method("NotifyKeyboardKeysym", &(&session, none(), k as i32, down)),
                None => continue,
            },
            _ => continue,
        };
        if let Err(e) = result {
            out(json!({ "error": format!("input: {e}") }));
        }
    }
    Ok(())
}
