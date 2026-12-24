//! The phone's playback as a local MPRIS media player (org.mpris.MediaPlayer2.MeshDropPhone).
//!
//! stdin, JSON lines from MeshDrop: `{"session": {serial, model, package, status, title, artist,
//! album, actions}}` or `{"session": null}`, and `{"id": N, "ok": bool}` answers.
//! stdout, JSON lines to MeshDrop: `{"id": N, "action": "Play"}` when a media key or the shell
//! asks the player to act. `actions` is Android's PlaybackState action mask.

use anyhow::Result;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use zbus::blocking::Connection;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const BUS_NAME: &str = "org.mpris.MediaPlayer2.MeshDropPhone";
const OBJECT: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Session {
    serial: String,
    model: String,
    package: String,
    status: String,
    title: String,
    artist: String,
    album: String,
    actions: u64,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.mpris.MediaPlayer2.Error")]
enum MprisError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NoPlayer(String),
    NotSupported(String),
    Unavailable(String),
}

#[derive(Default)]
struct Shared {
    session: Mutex<Option<Session>>,
    pending: Mutex<HashMap<u64, async_broadcast::Sender<bool>>>,
    serial: AtomicU64,
    out: Mutex<()>,
}

fn owned(value: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(value).expect("plain values convert")
}

pub(crate) fn root_properties(session: Option<&Session>) -> HashMap<&'static str, OwnedValue> {
    let identity = session.map_or("Reefora Drop Phone".to_string(), |s| format!("Reefora Drop · {}", s.model));
    HashMap::from([
        ("CanQuit", owned(false.into())),
        ("CanRaise", owned(false.into())),
        ("HasTrackList", owned(false.into())),
        ("Identity", owned(identity.into())),
        ("DesktopEntry", owned("meshdrop".into())),
        ("SupportedUriSchemes", owned(Vec::<String>::new().into())),
        ("SupportedMimeTypes", owned(Vec::<String>::new().into())),
    ])
}

fn metadata(session: Option<&Session>) -> HashMap<String, OwnedValue> {
    let Some(s) = session else { return HashMap::new() };
    let digest = Sha256::digest(format!("{}\0{}\0{}\0{}", s.serial, s.package, s.title, s.artist));
    let track = format!("{OBJECT}/track/{}", &digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..24]);
    let title = if s.title.is_empty() { "Phone audio".to_string() } else { s.title.clone() };
    let artist: Vec<String> = if s.artist.is_empty() { vec![] } else { vec![s.artist.clone()] };
    HashMap::from([
        ("mpris:trackid".to_string(), owned(ObjectPath::try_from(track).expect("valid path").into())),
        ("xesam:title".to_string(), owned(title.into())),
        ("xesam:artist".to_string(), owned(artist.into())),
        ("xesam:album".to_string(), owned(s.album.clone().into())),
    ])
}

pub(crate) fn player_properties(session: Option<&Session>) -> HashMap<&'static str, OwnedValue> {
    let actions = session.map_or(0, |s| s.actions);
    HashMap::from([
        ("PlaybackStatus", owned(session.map_or("Stopped".to_string(), |s| s.status.clone()).into())),
        ("LoopStatus", owned("None".into())),
        ("Rate", owned(1.0f64.into())),
        ("Shuffle", owned(false.into())),
        ("Metadata", owned(metadata(session).into())),
        ("Volume", owned(1.0f64.into())),
        ("Position", owned(0i64.into())),
        ("MinimumRate", owned(1.0f64.into())),
        ("MaximumRate", owned(1.0f64.into())),
        ("CanGoNext", owned((actions & 32 != 0).into())),
        ("CanGoPrevious", owned((actions & 16 != 0).into())),
        ("CanPlay", owned((actions & (4 | 512) != 0).into())),
        ("CanPause", owned((actions & (2 | 512) != 0).into())),
        ("CanSeek", owned(false.into())),
        ("CanControl", owned(session.is_some().into())),
    ])
}

impl Shared {
    async fn control(&self, name: &str, mask: u64) -> Result<(), MprisError> {
        let actions = match &*self.session.lock().unwrap() {
            None => return Err(MprisError::NoPlayer("No phone player is connected.".into())),
            Some(s) => s.actions,
        };
        if actions & mask == 0 {
            return Err(MprisError::NotSupported("The phone player does not support this action.".into()));
        }
        let id = self.serial.fetch_add(1, Ordering::SeqCst) + 1;
        let (sender, mut receiver) = async_broadcast::broadcast(1);
        self.pending.lock().unwrap().insert(id, sender);
        {
            let _line = self.out.lock().unwrap();
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", serde_json::json!({"id": id, "action": name}));
            let _ = out.flush();
        }
        match receiver.recv().await {
            Ok(true) => Ok(()),
            _ => Err(MprisError::Unavailable("The phone could not be reached.".into())),
        }
    }
}

struct Root(Arc<Shared>);

impl Shared {
    fn with<T>(&self, f: impl FnOnce(Option<&Session>) -> T) -> T {
        f(self.session.lock().unwrap().as_ref())
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}
    fn quit(&self) {}
    #[zbus(property)]
    fn can_quit(&self) -> bool { false }
    #[zbus(property)]
    fn can_raise(&self) -> bool { false }
    #[zbus(property)]
    fn has_track_list(&self) -> bool { false }
    #[zbus(property)]
    fn identity(&self) -> String {
        self.0.with(|s| s.map_or("Reefora Drop Phone".to_string(), |s| format!("Reefora Drop · {}", s.model)))
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> String { "meshdrop".into() }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> { vec![] }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> { vec![] }
}

struct Player(Arc<Shared>);

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    async fn next(&self) -> Result<(), MprisError> { self.0.control("Next", 32).await }
    async fn previous(&self) -> Result<(), MprisError> { self.0.control("Previous", 16).await }
    async fn play(&self) -> Result<(), MprisError> { self.0.control("Play", 4).await }
    async fn pause(&self) -> Result<(), MprisError> { self.0.control("Pause", 2).await }
    async fn play_pause(&self) -> Result<(), MprisError> { self.0.control("PlayPause", 512 | 4 | 2).await }
    async fn stop(&self) -> Result<(), MprisError> { self.0.control("Stop", 1).await }
    #[zbus(property)]
    fn playback_status(&self) -> String { self.0.with(|s| s.map_or("Stopped".to_string(), |s| s.status.clone())) }
    #[zbus(property)]
    fn loop_status(&self) -> String { "None".into() }
    #[zbus(property)]
    fn rate(&self) -> f64 { 1.0 }
    #[zbus(property)]
    fn shuffle(&self) -> bool { false }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> { self.0.with(metadata) }
    #[zbus(property)]
    fn volume(&self) -> f64 { 1.0 }
    #[zbus(property)]
    fn position(&self) -> i64 { 0 }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 { 1.0 }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 { 1.0 }
    #[zbus(property)]
    fn can_go_next(&self) -> bool { self.0.with(|s| s.is_some_and(|s| s.actions & 32 != 0)) }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool { self.0.with(|s| s.is_some_and(|s| s.actions & 16 != 0)) }
    #[zbus(property)]
    fn can_play(&self) -> bool { self.0.with(|s| s.is_some_and(|s| s.actions & (4 | 512) != 0)) }
    #[zbus(property)]
    fn can_pause(&self) -> bool { self.0.with(|s| s.is_some_and(|s| s.actions & (2 | 512) != 0)) }
    #[zbus(property)]
    fn can_seek(&self) -> bool { false }
    #[zbus(property)]
    fn can_control(&self) -> bool { self.0.with(|s| s.is_some()) }
}


pub fn run() -> Result<()> {
    let shared = Arc::new(Shared::default());
    let connection = zbus::blocking::connection::Builder::session()?
        .serve_at(OBJECT, Root(Arc::clone(&shared)))?
        .serve_at(OBJECT, Player(Arc::clone(&shared)))?
        .build()?;
    let mut owned_name = false;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let Ok(serde_json::Value::Object(message)) = serde_json::from_str(&line) else { continue };
        // "session": null (no phone playing) must not read as a missing field
        if let Some(session) = message.get("session") {
            let Ok(session) = serde_json::from_value::<Option<Session>>(session.clone()) else { continue };
            update(&connection, &shared, session, &mut owned_name)?;
        } else if let Some(id) = message.get("id").and_then(serde_json::Value::as_u64) {
            if let Some(sender) = shared.pending.lock().unwrap().remove(&id) {
                let _ = sender.try_broadcast(message.get("ok") == Some(&serde_json::Value::Bool(true)));
            }
        }
    }
    Ok(())
}

fn update(connection: &Connection, shared: &Shared, session: Option<Session>, owned_name: &mut bool) -> Result<()> {
    {
        let mut current = shared.session.lock().unwrap();
        if *current == session {
            return Ok(());
        }
        *current = session.clone();
    }
    let Some(session) = session else {
        if std::mem::take(owned_name) {
            if let Err(error) = connection.release_name(BUS_NAME) {
                eprintln!("meshdrop-helper: release {BUS_NAME}: {error}");
            }
        }
        return Ok(());
    };
    if !*owned_name {
        connection.request_name(BUS_NAME)?;
        *owned_name = true;
        return Ok(());
    }
    for (iface, props) in [(ROOT, root_properties(Some(&session))), (PLAYER, player_properties(Some(&session)))] {
        let changed: HashMap<&str, OwnedValue> = props;
        connection.emit_signal(
            None::<zbus::names::BusName<'_>>,
            OBJECT,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            &(iface, changed, Vec::<String>::new()),
        )?;
    }
    Ok(())
}
