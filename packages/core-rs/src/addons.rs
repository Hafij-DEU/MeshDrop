//! Add-on transports (`packages/core/src/addons.ts`): other apps' share protocols (Quick Share, ...)
//! that ship apart from MeshDrop and are loaded by the desktop app. An add-on finds its own peers,
//! sends to them, and turns their incoming sends into offers the user accepts or declines. The engine
//! shows add-on peers next to the LocalSend ones (untrusted, LAN only) and routes sends and offers
//! back to the add-on. Add-ons are JavaScript modules run by the desktop app; this is the contract
//! the Rust engine speaks with them through the host.

use crate::sender::BoxFut;
use serde_json::{json, Value};

/// The add-on contract version this MeshDrop speaks; an add-on built for another one is not loaded.
pub const ADDON_API_VERSION: u32 = 1;

/// A device an add-on can send to right now. `id` is unique within the add-on.
#[derive(Debug, Clone, PartialEq)]
pub struct AddonPeer {
    pub id: String,
    pub alias: String,
    pub device_type: Option<String>,
    pub last_seen: u64,
}

impl AddonPeer {
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "id": self.id, "alias": self.alias, "lastSeen": self.last_seen });
        if let Some(t) = &self.device_type {
            v["deviceType"] = json!(t);
        }
        v
    }
}

/// An incoming send waiting for the user. `pin`: a code both screens show, when the protocol has one.
/// `files` are guest-file records ({name, size, ...}) as the add-on reports them.
#[derive(Debug, Clone, PartialEq)]
pub struct AddonOffer {
    pub id: String,
    pub alias: String,
    pub files: Vec<Value>,
    pub text: Option<String>,
    pub pin: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AddonEvent {
    Peers,
    Offer(AddonOffer),
    Received { id: String, alias: String, files: Vec<String>, text: Option<String> },
    Rejected { id: String },
}

/// What the engine needs from one add-on transport. `id` is short and stable ("quickshare");
/// device ids are `<id>:<peer id>`.
pub trait AddonTransport: Send + Sync {
    fn id(&self) -> &str;
    /// What the UI calls it ("Quick Share").
    fn label(&self) -> &str;
    fn peers(&self) -> Vec<AddonPeer>;
    /// Resolves once the peer has the files; an error is a message for the user (declined or failed).
    fn send<'a>(&'a self, peer_id: &'a str, paths: &'a [String], text: Option<&'a str>, on_progress: Box<dyn Fn(u64, u64) + Send + Sync>) -> BoxFut<'a, Result<(), String>>;
    fn pending(&self) -> Vec<AddonOffer>;
    fn has(&self, offer_id: &str) -> bool;
    fn accept<'a>(&'a self, offer_id: &'a str) -> BoxFut<'a, Result<(), String>>;
    fn reject<'a>(&'a self, offer_id: &'a str) -> BoxFut<'a, Result<(), String>>;
}

/// The device id the engine shows for an add-on peer.
pub fn device_id(transport: &str, peer: &str) -> String {
    format!("{transport}:{peer}")
}
